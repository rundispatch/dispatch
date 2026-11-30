//! Discovery without hooks (`docs/plan-0.4.13.md` §3 B): in a project watched
//! by `dispatch start`, a worktree Claude Code made after the watch began,
//! locked by a session whose process runs, becomes Work by itself. The fake
//! worktrees here carry what Claude Code records (observed with 2.1.296): a
//! linked worktree under `.claude/worktrees/<name>`, `CLAUDE_BASE`, and a
//! `claude session` lock naming a process. A running session is this test
//! process, with its own `ps -o lstart=` in UTC.
#![cfg(unix)]

use std::{
    fs,
    io::Write,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant, SystemTime},
};

use serde_json::Value;
use sha2::{Digest, Sha256};

/// `dir` as the extended regular expression `pkill -f` and `pgrep -f` take,
/// matching only itself: each special character is escaped.
fn pattern(dir: &Path) -> String {
    let mut pattern = String::new();
    for c in dir.to_str().expect("a UTF-8 temporary path").chars() {
        if r"\.[()*+?{|^$".contains(c) {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}

/// Signals every process whose command line names `dir` once this test
/// process is gone, even killed: a cancelled check or Ctrl+C kills the test's
/// process group, so `Drop` never runs, and the owner `dispatch start`
/// spawned leads a session of its own. The reaper, in a group of its own,
/// waits for its stdin to close, which this process holds open while it
/// lives. On any other end, `Drop` kills it.
fn reaper(dir: &Path) -> Child {
    Command::new("/bin/sh")
        .args(["-c", r#"read _; exec pkill -f -- "$1""#, "reaper"])
        .arg(pattern(dir))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap()
}

struct Project {
    _temp: tempfile::TempDir,
    root: PathBuf,
    state: PathBuf,
    /// `HOME` for Dispatch, when the test gives it one of its own.
    home: Option<PathBuf>,
    reaper: Child,
}

/// Releases a deliberately blocked project check even if an assertion fails.
struct CheckGate(PathBuf);

impl CheckGate {
    fn release(&self) {
        fs::write(&self.0, b"released\n").unwrap();
    }
}

impl Drop for CheckGate {
    fn drop(&mut self) {
        let _ = fs::write(&self.0, b"released\n");
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Waits for what it waits for: only a hang reaches the bound.
fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(300);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether `log` names worktree `name` other than in Git's error while Git
/// adds it: Git makes the worktree's `commondir` and then writes it, and for
/// that moment `git worktree list` and `git status` fail, naming the file.
fn names(log: &str, name: &str) -> bool {
    log.replace(&format!(".git/worktrees/{name}/commondir"), "")
        .contains(name)
}

/// The lock a running `claude --worktree <name>` session holds.
fn session_lock(name: &str, pid: u32) -> String {
    let output = Command::new("ps")
        .env("TZ", "UTC0")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let start = String::from_utf8(output.stdout).unwrap();
    format!("claude session {name} (pid {pid} start {})", start.trim())
}

/// A session lock whose process has exited.
fn dead_lock(name: &str) -> String {
    let mut child = Command::new("true").spawn().unwrap();
    let pid = child.id();
    let lock = session_lock(name, std::process::id()).replace(
        &format!("pid {}", std::process::id()),
        &format!("pid {pid}"),
    );
    child.wait().unwrap();
    lock
}

impl Project {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "pub fn f() -> i32 {\n    1\n}\n").unwrap();
        fs::write(root.join("dispatch.yml"), "coherence:\n  poll_secs: 1\n").unwrap();
        fs::write(root.join(".gitignore"), ".claude/\n").unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        Self {
            root: fs::canonicalize(&root).unwrap(),
            state: temp.path().join("state"),
            home: None,
            reaper: reaper(temp.path()),
            _temp: temp,
        }
    }

    /// A project whose Dispatch runs with a `HOME` of the test's own.
    fn with_home() -> Self {
        let mut project = Self::new();
        let home = project._temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        project.home = Some(fs::canonicalize(home).unwrap());
        project
    }

    fn dispatch(&self, args: &[&str]) -> Output {
        let mut command = Command::new(assert_cmd::cargo_bin!("dispatch"));
        if let Some(home) = &self.home {
            command.env("HOME", home);
        }
        command
            .arg("--state-dir")
            .arg(&self.state)
            .args(args)
            .current_dir(&self.root)
            .output()
            .unwrap()
    }

    /// `dispatch start`. Its owner runs with `-vv`, so each owner tick,
    /// discovery's scan and liveness included, ends with a `tick:` line in
    /// the owner's log (`ticks`).
    fn start(&self) -> Output {
        self.dispatch(&["-vv", "start"])
    }

    /// `dispatch start`, returning once the owner's first scan is done.
    fn watch(&self) {
        let output = self.start();
        assert!(output.status.success(), "{}", text(&output));
        assert!(
            self.inventory().is_some(),
            "start returned before discovery was ready"
        );
    }

    /// Owner ticks ended so far, by the owner's log.
    fn ticks_ended(&self) -> usize {
        fs::read_to_string(self.watcher_file("log"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(" tick: "))
            .count()
    }

    /// Wait until several owner ticks have run from start to end since now.
    /// The tick under way now may have begun earlier, so it does not count.
    fn ticks(&self) {
        let ended = self.ticks_ended();
        wait_until("three owner ticks", || self.ticks_ended() > ended + 3);
    }

    fn watcher_file(&self, suffix: &str) -> PathBuf {
        let key = hex::encode(Sha256::digest(self.root.to_string_lossy().as_bytes()));
        self.state.join("watchers").join(format!("{key}.{suffix}"))
    }

    fn inventory(&self) -> Option<Value> {
        let bytes = fs::read(self.watcher_file("inventory.json")).ok()?;
        Some(serde_json::from_slice(&bytes).unwrap())
    }

    /// The paths the inventory lists, by worktree name.
    fn listed(&self) -> Vec<String> {
        let inventory = self.inventory().expect("an inventory");
        let mut names: Vec<String> = inventory["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                let path = PathBuf::from(entry["path"].as_str().unwrap());
                path.file_name().unwrap().to_string_lossy().into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// The owner's log, without the diagnostics `-vv` adds.
    fn owner_log(&self) -> String {
        let log = fs::read_to_string(self.watcher_file("log")).unwrap_or_default();
        log.lines()
            .filter(|line| {
                !matches!(
                    line.split_whitespace().nth(1),
                    Some("TRACE" | "DEBUG" | "INFO")
                )
            })
            .map(|line| format!("{line}\n"))
            .collect()
    }

    /// Where Claude Code makes worktree `name`.
    fn worktree(&self, name: &str) -> PathBuf {
        self.root.join(".claude/worktrees").join(name)
    }

    /// A linked worktree at `.claude/worktrees/<name>` from `HEAD`, as a
    /// person would make it: no `CLAUDE_BASE`, no lock.
    fn add_worktree(&self, name: &str) -> PathBuf {
        let branch = format!("worktree-{name}");
        let path = format!(".claude/worktrees/{name}");
        git(
            &self.root,
            &["worktree", "add", "--quiet", "-B", &branch, &path],
        );
        fs::canonicalize(self.worktree(name)).unwrap()
    }

    /// The worktree's Git metadata directory, from its `.git` file.
    fn gitdir(&self, worktree: &Path) -> PathBuf {
        let file = fs::read_to_string(worktree.join(".git")).unwrap();
        PathBuf::from(file.trim().strip_prefix("gitdir: ").unwrap())
    }

    /// What Claude Code records in a worktree it made: `CLAUDE_BASE`, and
    /// the lock, if any. The lock first: the worktree is Claude's once
    /// `CLAUDE_BASE` is there, so no tick sees it without that lock.
    fn mark_claude(&self, worktree: &Path, lock: Option<&str>) {
        let gitdir = self.gitdir(worktree);
        let head = git(worktree, &["rev-parse", "HEAD"]);
        self.lock(worktree, lock);
        fs::write(gitdir.join("CLAUDE_BASE"), format!("{head}\n")).unwrap();
    }

    fn lock(&self, worktree: &Path, lock: Option<&str>) {
        let locked = self.gitdir(worktree).join("locked");
        match lock {
            Some(reason) => fs::write(locked, reason).unwrap(),
            None => {
                let _ = fs::remove_file(locked);
            }
        }
    }

    /// A worktree Claude Code made, with `lock`.
    fn claude_worktree(&self, name: &str, lock: Option<&str>) -> PathBuf {
        let worktree = self.add_worktree(name);
        self.mark_claude(&worktree, lock);
        worktree
    }

    fn running(&self, name: &str) -> PathBuf {
        self.claude_worktree(name, Some(&session_lock(name, std::process::id())))
    }

    fn runs(&self) -> Vec<Value> {
        let Ok(entries) = fs::read_dir(self.state.join("runs")) else {
            return Vec::new();
        };
        entries
            .filter_map(|entry| fs::read(entry.unwrap().path().join("metadata.json")).ok())
            .map(|bytes| serde_json::from_slice(&bytes).unwrap())
            .collect()
    }

    fn runs_in(&self, worktree: &Path) -> Vec<Value> {
        let mut runs: Vec<Value> = self
            .runs()
            .into_iter()
            .filter(|run| run["attachment"]["workspace"].as_str() == worktree.to_str())
            .collect();
        runs.sort_by_key(|run| run["id"].as_str().unwrap().to_owned());
        runs
    }

    /// The events written in full: the owner may be appending one as this
    /// reads, and a line is whole once its newline is.
    fn events(&self, id: &str) -> Vec<Value> {
        fs::read_to_string(self.state.join("runs").join(id).join("events.jsonl"))
            .unwrap()
            .split_inclusive('\n')
            .filter_map(|line| line.strip_suffix('\n'))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn hook(&self, event: Value) -> String {
        let mut child = Command::new(assert_cmd::cargo_bin!("dispatch"))
            .arg("--state-dir")
            .arg(&self.state)
            .args(["hook", "claude"])
            // The registration deadline is not under test here: only a hang
            // reaches this budget, so a slow machine still registers.
            .env("DISPATCH_REGISTRATION_BUDGET_MS", "600000")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(event.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{}", text(&output));
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Claude Code's `SessionStart` for a session in `worktree`.
    fn session_start(&self, worktree: &Path, session: &str) -> String {
        self.hook(serde_json::json!({
            "session_id": session, "transcript_path": "/dev/null", "cwd": worktree,
            "hook_event_name": "SessionStart", "source": "startup",
        }))
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = self.dispatch(&["stop"]);
        let _ = self.reaper.kill();
        let _ = self.reaper.wait();
    }
}

#[test]
fn a_worktree_made_while_watched_with_a_running_session_becomes_one_work() {
    let p = Project::new();
    p.watch();
    let base = git(&p.root, &["rev-parse", "HEAD"]);
    // The session committed one change and left another uncommitted, and the
    // project moved meanwhile: S0 is the merge base, neither tip.
    let worktree = p.add_worktree("a");
    fs::write(
        worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    git(&worktree, &["commit", "--quiet", "-am", "agent"]);
    fs::write(worktree.join("notes.txt"), "uncommitted\n").unwrap();
    fs::write(p.root.join("elsewhere.txt"), "the project moved\n").unwrap();
    git(&p.root, &["add", "-A"]);
    git(&p.root, &["commit", "--quiet", "-m", "moved"]);
    let lock = session_lock("a", std::process::id());
    p.mark_claude(&worktree, Some(&lock));

    wait_until("discovered Work", || !p.runs().is_empty());
    let [run] = p.runs().try_into().unwrap();
    let id = run["id"].as_str().unwrap().to_owned();
    let attachment = &run["attachment"];
    assert_eq!(attachment["workspace"], worktree.to_str().unwrap());
    assert_eq!(
        attachment["provenance"],
        serde_json::json!({"discovered": {"commit": base}})
    );
    assert_eq!(attachment["confidence"], "full");
    assert_eq!(attachment["workspace_owner"], "runtime");
    assert_eq!(attachment["agent"], "claude");
    assert_eq!(run["task"], "claude session in a");
    let pid = std::process::id();
    let [session] = attachment["sessions"]
        .as_array()
        .unwrap()
        .clone()
        .try_into()
        .unwrap();
    assert_eq!(session["provider"], "claude");
    assert_eq!(session["session_id"], format!("lock:a@{pid}"));
    assert_eq!(session["source"], "discovered");
    assert_eq!(session["ended_at"], Value::Null);
    // The session began when its process did, as the lock says.
    let started = chrono::DateTime::parse_from_rfc3339(session["started_at"].as_str().unwrap())
        .unwrap()
        .with_timezone(&chrono::Utc);
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(
        words(&format!(
            "claude session a (pid {pid} start {})",
            started.format("%a %b %e %H:%M:%S %Y")
        )),
        words(&lock)
    );
    assert_eq!(run["created_at"], session["started_at"]);
    let created = p
        .events(&id)
        .into_iter()
        .find(|event| event["event_type"] == "attach.created")
        .unwrap();
    assert_eq!(created["payload"]["via"], "discovery");
    assert!(p.listed().is_empty());

    // Δ is the session's work against S0: both its changes, not the
    // project's move.
    let finished = p.dispatch(&["finish", &id]);
    assert!(finished.status.success(), "{}", text(&finished));
    let run = p.runs().into_iter().next().unwrap();
    let mut changed: Vec<String> =
        serde_json::from_value(run["candidates"][0]["diff_stats"]["changed_files"].clone())
            .unwrap();
    changed.sort();
    assert_eq!(changed, ["notes.txt", "src/lib.rs"]);

    // Its session still runs, but its Work is finished: never registered
    // again, nor listed.
    p.ticks();
    assert_eq!(p.runs().len(), 1);
    assert!(p.listed().is_empty());
}

#[test]
fn worktrees_there_at_the_first_scan_are_listed_not_registered_for_the_whole_watch() {
    let p = Project::new();
    let early = p.running("early");
    // A session that ended before the watch began: listed too, never Work.
    p.claude_worktree("early-ended", Some(&dead_lock("early-ended")));
    let base = git(&early, &["rev-parse", "HEAD"]);
    p.watch();
    assert_eq!(p.listed(), ["early", "early-ended"]);
    let inventory = p.inventory().unwrap();
    let entry = inventory["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == early.to_str().unwrap())
        .unwrap();
    assert_eq!(entry["path"], early.to_str().unwrap());
    assert_eq!(entry["base"], base);
    assert_eq!(
        entry["lock"],
        session_lock("early", std::process::id()).as_str()
    );
    let record: Value = serde_json::from_slice(&fs::read(p.watcher_file("json")).unwrap()).unwrap();
    assert_eq!(inventory["watch_started_at"], record["started_at"]);
    assert_eq!(inventory["watch_owner"], record["identity"]);
    p.ticks();
    assert!(p.runs().is_empty());

    // The owner dies without stopping the watch; the next owner keeps the
    // watch's inventory.
    let pid = record["identity"]["pid"].as_i64().unwrap() as i32;
    // SAFETY: the owner this test started.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    let restarted = || {
        let output = p.start();
        output.status.success() && text(&output).contains("✓ Watching")
    };
    wait_until("a restarted owner", restarted);
    p.ticks();
    assert!(p.runs().is_empty());
    assert_eq!(p.inventory().unwrap(), inventory);

    // `dispatch stop` ends the watch and its inventory; the next watch takes
    // its own, still without registering anything already there.
    assert!(p.dispatch(&["stop"]).status.success());
    assert!(p.inventory().is_none());
    p.watch();
    assert_eq!(p.listed(), ["early", "early-ended"]);
    assert_ne!(
        p.inventory().unwrap()["watch_started_at"],
        record["started_at"]
    );
    p.ticks();
    assert!(p.runs().is_empty());
}

#[test]
fn only_a_session_lock_registers_and_human_worktrees_are_never_listed() {
    let p = Project::new();
    p.watch();
    // A `claude -p` run that began and ended between two ticks leaves its
    // lock: Work, its session already over.
    let ended = p.claude_worktree("ended", Some(&dead_lock("ended")));
    p.claude_worktree("other", Some("moving it"));
    let unlocked = p.claude_worktree("unlocked", None);
    // A person's worktree under the same directory, even locked by a live
    // process in Claude's format.
    let human = p.add_worktree("human");
    p.lock(&human, Some(&session_lock("human", std::process::id())));

    wait_until("two listed worktrees", || {
        p.inventory().is_some_and(|_| p.listed().len() == 2)
    });
    assert_eq!(p.listed(), ["other", "unlocked"]);
    wait_until("Work for the ended session", || {
        p.runs_in(&ended).len() == 1
    });
    let [run] = p.runs().try_into().unwrap();
    let attachment = &run["attachment"];
    assert!(
        attachment["provenance"]["discovered"]["commit"].is_string(),
        "{attachment}"
    );
    assert_eq!(attachment["confidence"], "full");
    let [session] = attachment["sessions"]
        .as_array()
        .unwrap()
        .clone()
        .try_into()
        .unwrap();
    assert!(session["ended_at"].is_string(), "{session}");
    assert_eq!(session["end_reason"], "process_gone");
    let status = text(&p.dispatch(&["status", run["id"].as_str().unwrap()]));
    assert!(status.contains("session ended — finish"), "{status}");
    let log = p.owner_log();
    assert_eq!(
        log.matches("unlocked was made by Claude Code").count(),
        1,
        "{log}"
    );
    assert!(log.contains("(moving it)"), "{log}");
    assert!(!names(&log, "human"), "{log}");

    // Listed is final: a session that later locks a listed worktree does not
    // make it Work. Its process started after Git made the worktree, since
    // listing waits out the grace.
    let mut later = Command::new("sleep").arg("600").spawn().unwrap();
    p.lock(&unlocked, Some(&session_lock("unlocked", later.id())));
    p.ticks();
    later.kill().unwrap();
    later.wait().unwrap();
    assert_eq!(p.runs().len(), 1);
    assert_eq!(p.listed(), ["other", "unlocked"]);
    // Unless it is the session that made it: this test process, which started
    // before Git made the worktree and, as on a busy machine, locked it only
    // after the grace.
    p.lock(
        &unlocked,
        Some(&session_lock("unlocked", std::process::id())),
    );
    wait_until("Work for its maker", || p.runs_in(&unlocked).len() == 1);
    // The scan records the Work, then writes the inventory without it.
    wait_until("its maker's worktree unlisted", || {
        !p.listed().iter().any(|name| name == "unlocked")
    });
    assert_eq!(p.listed(), ["other"]);
    // Each was noted once, however many ticks saw it.
    assert_eq!(
        p.owner_log()
            .matches("other was made by Claude Code")
            .count(),
        1
    );
}

#[test]
fn a_worktree_git_is_still_adding_is_looked_at_again_however_old() {
    let p = Project::new();
    p.watch();
    // A Claude worktree as `git worktree add` leaves it until its checkout
    // writes the index: Git's own lock on it and, on a busy machine, its
    // `.git` file already older than the grace.
    let worktree = p.add_worktree("slow");
    let gitdir = p.gitdir(&worktree);
    let index = fs::read(gitdir.join("index")).unwrap();
    fs::remove_file(gitdir.join("index")).unwrap();
    fs::File::options()
        .write(true)
        .open(worktree.join(".git"))
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(60))
        .unwrap();
    p.mark_claude(&worktree, Some("initializing"));
    // Before its checkout, Git makes the worktree's `commondir` and then
    // writes it: for that moment `git worktree list` fails, naming it, and
    // discovery looks again next tick.
    let commondir = fs::read(gitdir.join("commondir")).unwrap();
    fs::write(gitdir.join("commondir"), "").unwrap();
    wait_until("Git's error", || p.owner_log().contains("slow/commondir"));
    fs::write(gitdir.join("commondir"), commondir).unwrap();
    p.ticks();
    assert!(p.listed().is_empty());
    assert!(p.runs().is_empty());
    let log = p.owner_log();
    assert!(!names(&log, "slow"), "{log}");

    // Git's lock gives way to the session's that made it, the index last so
    // that no tick sees the checkout done under Git's lock.
    p.lock(&worktree, Some(&session_lock("slow", std::process::id())));
    fs::write(gitdir.join("index"), index).unwrap();
    wait_until("Work for its session", || p.runs_in(&worktree).len() == 1);
    assert!(p.listed().is_empty());
}

#[test]
fn a_hook_and_discovery_give_one_work_whichever_sees_the_worktree_first() {
    let p = Project::new();
    p.watch();

    // The hook first: the worktree is not yet recognizable when it registers.
    let hooked = p.add_worktree("hooked");
    let reply = p.session_start(&hooked, "s-hooked");
    assert!(reply.contains("tracking this worktree as Work"), "{reply}");
    p.mark_claude(&hooked, Some(&session_lock("hooked", std::process::id())));

    // Discovery first, then the session's hook joins its Work and names it,
    // as it would had it registered the Work itself.
    let found = p.running("found");
    wait_until("discovered Work", || p.runs_in(&found).len() == 1);
    let reply = p.session_start(&found, "s-found");
    let id = p.runs_in(&found)[0]["id"].as_str().unwrap().to_owned();
    assert!(
        reply.contains(&format!("tracking this worktree as Work {id}")),
        "{reply}"
    );

    p.ticks();
    let [hooked_run] = p.runs_in(&hooked).try_into().unwrap();
    assert_eq!(
        hooked_run["attachment"]["provenance"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["workspace_at_start"]
    );
    let [found_run] = p.runs_in(&found).try_into().unwrap();
    let sessions: Vec<&str> = found_run["attachment"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        sessions,
        [
            format!("lock:found@{}", std::process::id()).as_str(),
            "s-found"
        ]
    );
    assert_eq!(p.runs().len(), 2);
    assert!(p.listed().is_empty());
}

/// Removal and recreation at one path. A listed worktree that is removed
/// leaves the inventory, so one made there later is new. Work whose
/// worktree was removed, once finished, leaves the path free for new Work.
/// Work that finished while its worktree stayed keeps it: a later session
/// there is not registered, since its S0 could not be known.
#[test]
fn a_worktree_removed_and_made_again_at_one_path_is_new_only_when_dispatch_saw_it_go() {
    let p = Project::new();
    let path = p.claude_worktree("r", None);
    p.watch();
    assert_eq!(p.listed(), ["r"]);

    git(
        &p.root,
        &["worktree", "remove", "--force", path.to_str().unwrap()],
    );
    wait_until("the removed worktree unlisted", || p.listed().is_empty());
    p.running("r");
    wait_until("Work in the new worktree", || p.runs_in(&path).len() == 1);
    let first = p.runs_in(&path)[0]["id"].as_str().unwrap().to_owned();

    // Claude removes it with nothing changed: the Work ends, and the
    // removal is recorded.
    p.hook(serde_json::json!({
        "hook_event_name": "WorktreeRemove", "session_id": "s", "cwd": p.root,
        "worktree_path": path, "name": "r",
    }));
    git(
        &p.root,
        &["worktree", "remove", "-f", "-f", path.to_str().unwrap()],
    );
    let first_run = || {
        p.runs_in(&path)
            .into_iter()
            .find(|run| run["id"] == first.as_str())
            .unwrap()
    };
    assert_eq!(first_run()["outcome"]["lifecycle"], "finished");
    p.running("r");
    wait_until("Work in the third worktree", || p.runs_in(&path).len() == 2);
    let second = p.runs_in(&path)[1]["id"].as_str().unwrap().to_owned();
    assert_ne!(second, first);

    // Closed while its worktree stays and its session runs: not again.
    let closed = p.dispatch(&["close", &second, "--reason", "unfinished"]);
    assert!(closed.status.success(), "{}", text(&closed));
    p.ticks();
    assert_eq!(p.runs_in(&path).len(), 2);
    assert!(p.listed().is_empty());
}

/// A project that is a plain directory has no worktrees to look for, and
/// its owner says nothing about them.
#[test]
fn a_plain_directory_is_watched_without_discovery_errors() {
    let p = Project::new();
    fs::remove_dir_all(p.root.join(".git")).unwrap();
    let output = p.start();
    assert!(output.status.success(), "{}", text(&output));
    p.ticks();
    let log = p.owner_log();
    assert!(!log.contains("worktree"), "{log}");
    assert!(p.inventory().is_none());
}

#[test]
fn a_registration_in_flight_is_left_alone_and_a_failure_is_noted_once_then_retried() {
    let p = Project::new();
    p.watch();

    // Someone holds the workspace's registration lock: discovery waits for
    // it rather than registering beside it.
    let held = p.worktree("held");
    let key = hex::encode(Sha256::digest(held.to_string_lossy().as_bytes()));
    let lock = p.state.join("locks").join(format!("workspace-{key}.lock"));
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    let file = fs::File::create(&lock).unwrap();
    // The registration lock is an advisory `flock`, as `OperationLock` takes it.
    // SAFETY: the descriptor stays open while the lock is held.
    assert_eq!(
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let held = p.running("held");
    p.ticks();
    assert!(p.runs().is_empty());
    assert!(p.listed().is_empty());
    // Unlocked before it closes: a child another test's thread is starting
    // holds a copy of the descriptor until it execs.
    // SAFETY: unlocks only the descriptor this test locked.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
    drop(file);
    wait_until("Work once the lock is free", || p.runs_in(&held).len() == 1);

    // A registration that fails is noted once, what failed first, and tried
    // again each tick.
    let config = fs::read_to_string(p.root.join("dispatch.yml")).unwrap();
    fs::write(p.root.join("dispatch.yml"), "coherence: [\n").unwrap();
    let broken = p.running("broken");
    p.ticks();
    assert!(p.runs_in(&broken).is_empty());
    let log = p.owner_log();
    let noted: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("is not tracked yet"))
        .collect();
    let [line] = noted[..] else { panic!("{log}") };
    let failed = format!(
        " discovery: failed to parse config {}: ",
        p.root.join("dispatch.yml").display()
    );
    let retried = format!(
        "; the Claude Code session in {} is not tracked yet, looked at again next tick",
        broken.display()
    );
    assert!(line.contains(&failed) && line.ends_with(&retried), "{log}");
    fs::write(p.root.join("dispatch.yml"), config).unwrap();
    wait_until("Work once it can register", || {
        p.runs_in(&broken).len() == 1
    });
}

/// Found in the 0.4.13 real-agent trial: a `claude -p --worktree` session was
/// discovered while it ran, then exited before liveness first looked, so
/// nothing ever recorded its process and its session stayed open. Discovery
/// records the running session's process as the Work's agent, so the end is
/// seen however soon it comes.
#[test]
fn a_discovered_session_that_ends_at_once_is_still_seen_to_end() {
    let p = Project::new();
    p.watch();
    let mut agent = Command::new("sleep").arg("600").spawn().unwrap();
    let worktree = p.claude_worktree("quick", Some(&session_lock("quick", agent.id())));
    wait_until("the session's Work", || p.runs_in(&worktree).len() == 1);
    let run = p.runs_in(&worktree).remove(0);
    assert_eq!(
        run["attachment"]["agent_process"]["pid"],
        agent.id(),
        "{run}"
    );
    // Gone before the owner's next tick, as the trial's run was.
    agent.kill().unwrap();
    agent.wait().unwrap();
    wait_until("the session's end", || {
        p.runs_in(&worktree)[0]["attachment"]["sessions"][0]["end_reason"] == "process_gone"
    });
    let run = p.runs_in(&worktree).remove(0);
    assert_eq!(
        run["outcome"]["lifecycle"], "working",
        "ending a session finishes nothing"
    );
}

/// Found in the 0.4.14 trials: `dispatch finish` moments after a discovered
/// `claude -p` session's process exited, before the owner looked again, left
/// the session open for good. Finished while its process still runs, the
/// session's end is recorded once the process is gone.
#[test]
fn a_session_that_outlives_finish_is_still_seen_to_end() {
    let p = Project::new();
    p.watch();
    let mut agent = Command::new("sleep").arg("600").spawn().unwrap();
    let worktree = p.claude_worktree("late", Some(&session_lock("late", agent.id())));
    wait_until("the session's Work", || p.runs_in(&worktree).len() == 1);
    let id = p.runs_in(&worktree)[0]["id"].as_str().unwrap().to_owned();
    let finished = p.dispatch(&["finish", &id]);
    assert!(finished.status.success(), "{}", text(&finished));
    agent.kill().unwrap();
    agent.wait().unwrap();
    // The end is recorded, then the agent let go of, in one owner tick.
    wait_until("the session's end", || {
        let attachment = &p.runs_in(&worktree)[0]["attachment"];
        attachment["sessions"][0]["end_reason"] == "process_gone"
            && attachment["agent_process"].is_null()
    });
    let run = p.runs_in(&worktree).remove(0);
    assert_eq!(run["outcome"]["lifecycle"], "finished");
    let ended: Vec<Value> = p
        .events(&id)
        .into_iter()
        .filter(|event| event["event_type"] == "runtime.session_ended")
        .collect();
    assert_eq!(ended.len(), 1, "{ended:?}");
}

/// What Codex 0.155.1 left in a worktree's Git metadata (`docs/plan-0.4.14.md`
/// §3 C).
const CODEX_THREAD: &str = "01a13b38-0758-7861-93a0-594c6fc24aa2";

impl Project {
    /// A linked worktree at `path`, outside the project, from `HEAD`:
    /// detached when `branch` is `None`.
    fn add_worktree_at(&self, path: &Path, branch: Option<&str>) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let path_arg = path.to_str().unwrap();
        match branch {
            Some(branch) => git(
                &self.root,
                &["worktree", "add", "--quiet", "-b", branch, path_arg],
            ),
            None => git(
                &self.root,
                &["worktree", "add", "--quiet", "--detach", path_arg],
            ),
        };
        fs::canonicalize(path).unwrap()
    }

    /// Where `codex exec --worktree` makes one: `~/.codex/worktrees/<id>/<project>`.
    fn codex_path(&self, id: &str) -> PathBuf {
        let temp = fs::canonicalize(self._temp.path()).unwrap();
        temp.join("codex-home/worktrees").join(id).join("project")
    }

    fn mark_codex(&self, worktree: &Path, marker: &str) {
        fs::write(self.gitdir(worktree).join("codex-thread.json"), marker).unwrap();
    }

    /// A worktree as Codex makes it: detached, outside the project, marked.
    fn codex_worktree(&self, id: &str) -> PathBuf {
        let worktree = self.add_worktree_at(&self.codex_path(id), None);
        self.mark_codex(
            &worktree,
            &format!(r#"{{"version":1,"ownerThreadId":"{CODEX_THREAD}"}}"#),
        );
        worktree
    }

    /// `$HOME/<under>/<name>`, the project's own directory name in `under`.
    fn in_home(&self, under: &str, name: &str) -> PathBuf {
        let home = self.home.as_ref().expect("a project with a home");
        home.join(under).join("project").join(name)
    }

    fn status(&self, id: &str) -> String {
        text(&self.dispatch(&["status", id]))
    }

    fn attach_workspace(&self, worktree: &Path, agent: &str) -> String {
        let output = self.dispatch(&[
            "attach",
            "--workspace",
            worktree.to_str().unwrap(),
            "--root",
            self.root.to_str().unwrap(),
            "--agent",
            agent,
            "--allow-unsafe-local",
        ]);
        assert!(output.status.success(), "{}", text(&output));
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("ATTACHED "))
            .expect("attach prints ATTACHED <id>")
            .to_owned()
    }

    /// Make the owner's first coherence tick run checks until the test opens
    /// a gate. The pre-removal hook keeps an exact patch before watching, so
    /// the owner can enter `finish_by_consent` on its first tick.
    fn watch_with_blocked_check(&self) -> (String, CheckGate) {
        let started = self._temp.path().join("check-started");
        let release = self._temp.path().join("check-release");
        fs::write(
            self.root.join("verify.sh"),
            format!(
                "#!/bin/sh\n: > '{}'\nwhile [ ! -f '{}' ]; do sleep 0.1; done\n",
                started.display(),
                release.display()
            ),
        )
        .unwrap();
        fs::write(
            self.root.join("dispatch.yml"),
            "checks:\n  verify: ['sh verify.sh']\ncoherence:\n  poll_secs: 60\n",
        )
        .unwrap();
        git(&self.root, &["add", "-A"]);
        git(&self.root, &["commit", "--quiet", "-m", "gated checks"]);
        let state = dispatch::state::State::discover(Some(self.state.clone())).unwrap();
        dispatch::consent::grant(&state, &self.root).unwrap();

        let worktree = self.add_worktree("consented");
        let id = self.attach_workspace(&worktree, "claude");
        fs::write(
            worktree.join("src/lib.rs"),
            "pub fn f() -> i32 {\n    2\n}\n",
        )
        .unwrap();
        self.hook(serde_json::json!({
            "hook_event_name": "WorktreeRemove", "session_id": "consented",
            "cwd": self.root, "worktree_path": worktree, "name": "consented",
        }));
        git(
            &self.root,
            &[
                "worktree",
                "remove",
                "--force",
                ".claude/worktrees/consented",
            ],
        );

        let gate = CheckGate(release);
        self.watch();
        wait_until("the consented check to start", || started.exists());
        (id, gate)
    }
}

/// Work whose agent's runtime names no process: never "agent running", no
/// recorded agent process, its one session open, no session end however many
/// ticks pass, and the hint that the end cannot be seen.
fn assert_end_unobservable(p: &Project, worktree: &Path, name: &str) {
    p.ticks();
    let [run] = p.runs_in(worktree).try_into().unwrap();
    let id = run["id"].as_str().unwrap();
    assert_eq!(run["outcome"]["lifecycle"], "working", "{run}");
    assert_eq!(run["attachment"]["agent_process"], Value::Null, "{run}");
    let [session] = run["attachment"]["sessions"]
        .as_array()
        .unwrap()
        .clone()
        .try_into()
        .unwrap();
    assert_eq!(session["ended_at"], Value::Null, "{session}");
    let kinds: Vec<Value> = p
        .events(id)
        .into_iter()
        .map(|event| event["event_type"].clone())
        .collect();
    assert!(
        !kinds.contains(&"runtime.session_ended".into()),
        "{kinds:?}"
    );
    assert!(
        !kinds.contains(&"runtime.agent_running".into()),
        "{kinds:?}"
    );
    let status = p.status(id);
    assert!(!status.contains("agent running"), "{status}");
    assert!(
        status.contains(&format!(
            "the end of a {name} session is not observable — when it is done, finish to freeze \
             its changes (dispatch finish {id}); or close it: dispatch close {id} --reason unfinished"
        )),
        "{status}"
    );
}

/// Found in the 0.4.14 P0 trial: the 0.4.13 owner never mentioned the
/// worktree `codex exec --worktree` made. Its marker, wherever the worktree
/// is, makes it Work, with the thread as its session.
#[test]
fn a_codex_worktree_made_while_watched_becomes_work_with_its_thread() {
    let p = Project::new();
    p.watch();
    let base = git(&p.root, &["rev-parse", "HEAD"]);
    // Git has made it and Codex not yet marked it; the project moves on.
    let worktree = p.add_worktree_at(&p.codex_path("7db1"), None);
    fs::write(p.root.join("elsewhere.txt"), "the project moved\n").unwrap();
    git(&p.root, &["add", "-A"]);
    git(&p.root, &["commit", "--quiet", "-m", "moved"]);
    p.ticks();
    assert!(p.runs().is_empty());
    assert!(p.listed().is_empty());
    p.mark_codex(
        &worktree,
        &format!(r#"{{"version":1,"ownerThreadId":"{CODEX_THREAD}"}}"#),
    );

    wait_until("discovered Work", || p.runs_in(&worktree).len() == 1);
    let [run] = p.runs().try_into().unwrap();
    let attachment = &run["attachment"];
    assert_eq!(
        attachment["provenance"],
        serde_json::json!({"discovered": {"commit": base}})
    );
    assert_eq!(attachment["confidence"], "full");
    assert_eq!(attachment["workspace_owner"], "runtime");
    assert_eq!(attachment["agent"], "codex");
    let session = &attachment["sessions"][0];
    assert_eq!(session["provider"], "codex");
    assert_eq!(session["session_id"], CODEX_THREAD);
    assert_eq!(session["source"], "discovered");
    // The owner notes the Work once it is published, so the note may follow.
    let found = format!("found a Codex session in {}", worktree.display());
    wait_until("the owner's note", || p.owner_log().contains(&found));
    let log = p.owner_log();
    assert!(log.contains("its end is not observable"), "{log}");
    assert_end_unobservable(&p, &worktree, "Codex");
    assert!(p.listed().is_empty());
}

#[test]
fn a_codex_worktree_there_before_watching_is_listed_not_tracked() {
    let p = Project::new();
    let worktree = p.codex_worktree("0a1b");
    p.watch();
    assert_eq!(p.listed(), ["project"]);
    let inventory = p.inventory().unwrap();
    assert_eq!(inventory["entries"][0]["path"], worktree.to_str().unwrap());
    p.ticks();
    assert!(p.runs().is_empty());
    let log = p.owner_log();
    assert!(
        log.contains(
            "1 worktree(s) an agent's runtime made were already here; listed, not tracked"
        ),
        "{log}"
    );
}

/// Found in the 0.4.14 P0 trial: `cursor-agent --worktree <name>` leaves no
/// marker and no lock. Only its documented place, on its own branch, is Cursor
/// Agent's.
#[test]
fn a_cursor_worktree_in_its_documented_place_on_its_branch_becomes_work() {
    let p = Project::with_home();
    p.watch();
    let base = git(&p.root, &["rev-parse", "HEAD"]);
    let worktree = p.add_worktree_at(
        &p.in_home(".cursor/worktrees", "p0-cursor"),
        Some("p0-cursor"),
    );

    wait_until("discovered Work", || p.runs_in(&worktree).len() == 1);
    let [run] = p.runs().try_into().unwrap();
    let attachment = &run["attachment"];
    assert_eq!(
        attachment["provenance"],
        serde_json::json!({"discovered": {"commit": base}})
    );
    assert_eq!(attachment["agent"], "cursor");
    assert_eq!(attachment["sessions"][0]["provider"], "cursor");
    assert_eq!(attachment["sessions"][0]["session_id"], "p0-cursor");
    assert_end_unobservable(&p, &worktree, "Cursor Agent");
}

/// Nothing but a reliable sign makes Work: not Cursor's place on another
/// branch, another place under `~/.cursor`, a person's own worktree, or a
/// Codex marker that cannot be read.
#[test]
fn worktrees_without_a_reliable_sign_never_become_work() {
    let p = Project::with_home();
    p.watch();
    let other_branch = p.add_worktree_at(&p.in_home(".cursor/worktrees", "b"), Some("not-b"));
    let elsewhere = p.add_worktree_at(&p.in_home(".cursor/elsewhere", "c"), Some("c"));
    let plain = p.add_worktree_at(&p._temp.path().join("plain"), Some("plain"));
    let malformed = p.add_worktree_at(&p.codex_path("dead"), None);
    p.mark_codex(&malformed, r#"{"version":1,"ownerThread":"x"}"#);
    // A worktree that does become Work, so the owner has seen the others.
    let codex = p.codex_worktree("beef");
    wait_until("the Codex Work", || p.runs_in(&codex).len() == 1);
    p.ticks();
    assert_eq!(p.runs().len(), 1);
    for worktree in [&other_branch, &elsewhere, &plain, &malformed] {
        assert!(p.runs_in(worktree).is_empty(), "{}", worktree.display());
    }
    assert!(p.listed().is_empty());
}

/// Discovery keeps running with a long coherence interval even while the
/// owner is occupied by a consented Work item's project check.
#[test]
fn a_codex_worktree_becomes_work_while_the_owner_runs_checks() {
    let p = Project::new();
    let (checking, gate) = p.watch_with_blocked_check();
    let worktree = p.codex_worktree("a15f");

    wait_until("Codex Work during the blocked check", || {
        p.runs_in(&worktree).len() == 1
    });
    let [run] = p.runs_in(&worktree).try_into().unwrap();
    assert_eq!(run["attachment"]["agent"], "codex");
    assert_eq!(run["attachment"]["sessions"][0]["session_id"], CODEX_THREAD);
    assert!(!gate.0.exists(), "the check gate stayed closed");
    let checking_run = p
        .runs()
        .into_iter()
        .find(|run| run["id"] == checking)
        .unwrap();
    assert_eq!(checking_run["outcome"]["lifecycle"], "working");

    gate.release();
    wait_until("the consented check to finish", || {
        p.runs()
            .iter()
            .any(|run| run["id"] == checking && run["outcome"]["lifecycle"] == "finished")
    });
}

/// A runtime that removes its own worktree needs its latest followed Δ even
/// while the coherence tick is occupied by a different Work item's checks.
#[test]
fn a_vanishing_hermes_worktree_keeps_the_second_followed_edit() {
    let p = Project::new();
    let (checking, gate) = p.watch_with_blocked_check();
    let worktree = p.add_worktree_at(
        &p._temp.path().join("hermes-worktree"),
        Some("manual-hermes"),
    );
    let id = p.attach_workspace(&worktree, "hermes");
    let followed = p.state.join("runs").join(&id).join("delta-live.patch");

    fs::write(
        worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    wait_until("the first Hermes edit to be followed", || {
        fs::read_to_string(&followed).is_ok_and(|patch| patch.contains("+    2"))
    });
    fs::write(
        worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    3\n}\n",
    )
    .unwrap();
    wait_until("the second Hermes edit to be followed", || {
        fs::read_to_string(&followed).is_ok_and(|patch| patch.contains("+    3"))
    });
    git(
        &p.root,
        &["worktree", "remove", "--force", worktree.to_str().unwrap()],
    );

    wait_until("the vanished worktree to be noted", || {
        p.runs_in(&worktree)
            .first()
            .is_some_and(|run| run["attachment"]["workspace_removed"]["exact"] == false)
    });
    let last =
        fs::read_to_string(p.state.join("runs").join(&id).join("delta-last-seen.patch")).unwrap();
    assert!(last.contains("+    3"), "{last}");
    assert!(!last.contains("+    2"), "{last}");
    assert!(!gate.0.exists(), "the check gate stayed closed");

    gate.release();
    wait_until("the consented check to finish", || {
        p.runs()
            .iter()
            .any(|run| run["id"] == checking && run["outcome"]["lifecycle"] == "finished")
    });
}
