//! Process identity and liveness: a pid plus its start time and the boot it
//! belongs to, so a recycled pid is never mistaken for the process Dispatch
//! recorded. Used by attached work (owner and agent), `serve` adoption, native
//! crash repair and the executor's process-group cleanup. Every child
//! Dispatch spawns goes through `spawning` or `output`.

use std::{
    io,
    process::{Command, Output, Stdio},
    sync::{Mutex, PoisonError},
};

/// Held across each spawn. A spawn creates its child's pipes, and std on
/// macOS marks them close-on-exec only after creating them, so a child
/// another thread spawned in between would hold them: a reader of the first
/// child's output would then wait for EOF until the second child exits.
static SPAWN: Mutex<()> = Mutex::new(());

/// Run `spawn`, which spawns one child, with no other spawn of this process
/// in progress.
pub(crate) fn spawning<T>(spawn: impl FnOnce() -> T) -> T {
    let _alone = SPAWN.lock().unwrap_or_else(PoisonError::into_inner);
    spawn()
}

/// `Command::output`, spawned through `spawning`: stdin null, stdout and
/// stderr captured.
pub(crate) fn output(command: &mut Command) -> io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    spawning(|| command.spawn())?.wait_with_output()
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start: Option<String>,
    pub boot: Option<String>,
    pub process_group: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityState {
    ExactLive,
    Gone,
    Reused,
    Unknown,
}

impl ProcessIdentity {
    pub fn current() -> Self {
        process_identity(std::process::id())
    }
}

pub fn process_identity(pid: u32) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        start: process_start(pid),
        boot: boot_identity(),
        process_group: i32::try_from(pid).ok(),
    }
}

pub fn identity_state(expected: &ProcessIdentity) -> IdentityState {
    if !pid_exists(expected.pid) {
        return IdentityState::Gone;
    }
    let current = process_identity(expected.pid);
    match (
        &expected.start,
        &expected.boot,
        &current.start,
        &current.boot,
    ) {
        (Some(a), Some(b), Some(c), Some(d)) if a == c && (b == d || drifting_boot(b)) => {
            IdentityState::ExactLive
        }
        (Some(_), Some(_), Some(_), Some(_)) => IdentityState::Reused,
        _ => IdentityState::Unknown,
    }
}

/// Before 0.4.6, macOS identities recorded `kern.boottime`, which drifts while
/// the machine runs, so it can no longer be compared. Such a record is matched
/// by its pid and exact start time alone; a recycled pid does not share both.
fn drifting_boot(boot: &str) -> bool {
    boot.starts_with("{ sec = ")
}

pub fn process_group_exists(group: Option<i32>) -> Option<bool> {
    #[cfg(unix)]
    {
        let group = group?;
        // SAFETY: signal zero only queries the process-group existence.
        let result = unsafe { libc::kill(-group, 0) };
        if result == 0 {
            Some(true)
        } else {
            let error = std::io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::ESRCH) => Some(false),
                Some(libc::EPERM) => Some(true),
                _ => None,
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = group;
        None
    }
}

pub(crate) fn pid_exists(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        // SAFETY: signal zero does not modify the target process.
        unsafe {
            libc::kill(pid, 0) == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

#[cfg(target_os = "linux")]
fn boot_identity() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|value| value.trim().to_owned())
}

#[cfg(target_os = "linux")]
fn process_start(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let tail = stat.rsplit_once(')')?.1;
    tail.split_whitespace().nth(19).map(str::to_owned)
}

/// The boot session's UUID: fixed for the life of a boot, as Linux's
/// `boot_id` is. (`kern.boottime` is not: the clock adjusts it by fractions of
/// a second while the machine runs.)
#[cfg(target_os = "macos")]
fn boot_identity() -> Option<String> {
    command_output("/usr/sbin/sysctl", &["-n", "kern.bootsessionuuid"])
}

#[cfg(target_os = "macos")]
fn process_start(pid: u32) -> Option<String> {
    command_output("/bin/ps", &["-o", "lstart=", "-p", &pid.to_string()])
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn boot_identity() -> Option<String> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn process_start(_pid: u32) -> Option<String> {
    None
}

#[cfg(target_os = "macos")]
fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = output(Command::new(program).args(args)).ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::Duration};

    use super::*;
    use crate::{
        CheckPhase, CheckStatus,
        config::ExecutionConfig,
        executor::{CommandSpec, ExecutionRequest, ExecutionStatus, Executor, run_checks},
    };

    #[test]
    fn a_record_with_the_old_drifting_boot_time_still_names_its_process() {
        let mut identity = ProcessIdentity::current();
        if identity.start.is_none() || identity.boot.is_none() {
            return;
        }
        identity.boot = Some("{ sec = 1788733769, usec = 196719 } Sun Sep  6 18:29:29 2026".into());
        assert_eq!(identity_state(&identity), IdentityState::ExactLive);
        identity.start = Some("Thu Jan  1 00:00:00 1970".into());
        assert_eq!(identity_state(&identity), IdentityState::Reused);
        identity.boot = Some("another boot".into());
        assert_eq!(identity_state(&identity), IdentityState::Reused);
    }

    #[test]
    fn current_process_identity_is_exact_when_supported() {
        let identity = ProcessIdentity::current();
        if identity.start.is_some() && identity.boot.is_some() {
            assert_eq!(identity_state(&identity), IdentityState::ExactLive);
        }
    }

    /// Git (every watcher's and owner's command), an agent, a check and a
    /// command whose output is captured (`ps`, `sysctl`) spawn nothing while
    /// another spawn is in progress, and spawn once it ends.
    #[test]
    fn git_agents_and_checks_wait_for_a_spawn_in_progress() {
        const CHILD: &str = "DISPATCH_TEST_HOLD_SPAWN";
        if std::env::var_os(CHILD).is_none() {
            // The lock is process-wide: never hold the test runner's.
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "process::tests::git_agents_and_checks_wait_for_a_spawn_in_progress",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            // A renamed test would run nothing in the child and still exit 0.
            assert!(
                output.status.success() && stdout.contains("test result: ok. 1 passed;"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let operations: [(&str, Operation); 4] = [
            ("repository", git),
            ("agent", agent),
            ("check", check),
            ("output", captured),
        ];
        let (done, finished) = std::sync::mpsc::channel();
        spawning(|| {
            for (made, operation) in operations {
                let (done, workspace) = (done.clone(), temp.path().to_owned());
                std::thread::spawn(move || done.send((made, operation(&workspace))));
            }
            // Without the lock, each is done within milliseconds.
            if let Ok((made, _)) = finished.recv_timeout(Duration::from_secs(2)) {
                panic!("{made} was spawned while another spawn was in progress");
            }
            for (made, _) in operations {
                assert!(!temp.path().join(made).exists(), "{made}");
            }
        });
        for _ in operations {
            let (made, succeeded) = finished.recv_timeout(Duration::from_secs(120)).unwrap();
            assert!(succeeded && temp.path().join(made).exists(), "{made}");
        }
    }

    /// Spawns a child that makes the file it is named for in a workspace;
    /// whether the child succeeded.
    type Operation = fn(&Path) -> bool;

    fn git(workspace: &Path) -> bool {
        let mut init = crate::source::plain_git_command();
        init.args(["init", "--quiet"])
            .arg(workspace.join("repository"));
        crate::source::run_git(init, None, "git init").is_ok_and(|output| output.status.success())
    }

    fn agent(workspace: &Path) -> bool {
        let agent = ExecutionRequest::new(
            CommandSpec::new("/bin/sh").args(["-c", "echo > agent"]),
            workspace,
            workspace.join("agent.stdout"),
            workspace.join("agent.stderr"),
        );
        block_on(Executor::new(ExecutionConfig::default()).execute(agent))
            .is_ok_and(|result| result.status == ExecutionStatus::Succeeded)
    }

    fn check(workspace: &Path) -> bool {
        let checks = ["echo > check".to_owned()];
        let logs = workspace.join("checks");
        let results = block_on(run_checks(
            workspace,
            &checks,
            CheckPhase::Verify,
            &logs,
            60,
        ));
        results
            .iter()
            .all(|result| result.status == CheckStatus::Passed)
    }

    fn captured(workspace: &Path) -> bool {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo > output"]).current_dir(workspace);
        output(&mut command).is_ok_and(|output| output.status.success())
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }
}
