//! One terminal `dispatch setup` saves checks, grants exact check consent,
//! installs observation hooks, and watches a project. Without a terminal,
//! explicit check commands can still be saved but no consent is granted.
#![cfg(unix)]

use std::{
    fs,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

use dispatch::{
    consent::{self, CheckConsent},
    state::State,
};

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
    temp: tempfile::TempDir,
    root: PathBuf,
    state: PathBuf,
    reaper: Child,
}

impl Project {
    /// A plain directory with nothing of Dispatch's: no `dispatch.yml`, no
    /// hooks, no profile. It has a check Dispatch would detect, which leaves
    /// a mark if anything runs it.
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        fs::create_dir_all(temp.path().join("home")).unwrap();
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("verify.sh"),
            format!("touch {}\n", temp.path().join("ran").display()),
        )
        .unwrap();
        Self {
            root: fs::canonicalize(&root).unwrap(),
            state: temp.path().join("state"),
            reaper: reaper(temp.path()),
            temp,
        }
    }

    /// Run without a terminal: stdin is closed and output goes to files, so
    /// the call ends when `dispatch` does. A pipe could stay open after it:
    /// on macOS a pipe is marked close-on-exec only after it is made, and a
    /// process another test spawns in between keeps it.
    fn dispatch(&self, args: &[&str]) -> Output {
        let home = self.temp.path().join("home");
        let stdout = self.temp.path().join("stdout");
        let stderr = self.temp.path().join("stderr");
        let status = Command::new(assert_cmd::cargo_bin!("dispatch"))
            .arg("--state-dir")
            .arg(&self.state)
            .args(args)
            .current_dir(&self.root)
            .env("HOME", &home)
            .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .env("CODEX_HOME", home.join(".codex"))
            .env("HERMES_HOME", home.join(".hermes"))
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout).unwrap())
            .stderr(fs::File::create(&stderr).unwrap())
            .status()
            .unwrap();
        Output {
            status,
            stdout: fs::read(stdout).unwrap(),
            stderr: fs::read(stderr).unwrap(),
        }
    }

    /// Records in `projects/` whose name starts with `prefix`: `""` for
    /// check consent, beside `native-` and `launch-` consent.
    fn records(&self, prefix: &str) -> usize {
        fs::read_dir(self.state.join("projects")).map_or(0, |entries| {
            let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
            names
                .filter(|name| match prefix {
                    "" => !name.contains('-'),
                    prefix => name.starts_with(prefix),
                })
                .count()
        })
    }

    fn consents(&self) -> usize {
        self.records("")
    }

    fn assert_nothing_ran(&self) {
        assert!(!self.temp.path().join("ran").exists(), "project code ran");
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = self.dispatch(&["stop"]);
        let _ = self.reaper.kill();
        let _ = self.reaper.wait();
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn files(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Starts without a terminal and checks it is watching, quietly, and said
/// once that there are no checks.
fn starts_at_once(project: &Project) {
    let before = files(&project.root);
    let started = Instant::now();
    let output = project.dispatch(&["start"]);
    let said = text(&output);
    assert!(output.status.success(), "{said}");
    assert!(started.elapsed() < Duration::from_secs(10), "{said}");
    assert!(said.contains("✓ Watching"), "{said}");
    assert_eq!(
        said.matches("No checks are configured").count(),
        1,
        "{said}"
    );
    assert!(said.contains("dispatch setup --checks --verify"), "{said}");
    // Nothing is added to the project: no config, no Git, no .gitignore.
    assert_eq!(files(&project.root), before);
    assert_eq!(project.consents(), 0);
    project.assert_nothing_ran();
}

#[test]
fn a_first_start_without_a_terminal_watches_at_once_and_grants_nothing() {
    let project = Project::new();
    starts_at_once(&project);
    let stopped = text(&project.dispatch(&["stop"]));
    assert!(stopped.contains("stopped watching"), "{stopped}");
}

#[test]
fn an_unborn_repository_still_starts_without_a_commit() {
    let project = Project::new();
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(&project.root)
            .output()
            .unwrap()
    };
    assert!(git(&["init", "-q"]).status.success());
    starts_at_once(&project);
    // Still unborn: Dispatch made no commit.
    assert!(
        !git(&["rev-parse", "--verify", "-q", "HEAD"])
            .status
            .success()
    );
}

#[test]
fn setup_without_a_terminal_saves_exact_checks_and_keeps_the_rest() {
    let project = Project::new();
    let config = project.root.join("dispatch.yml");
    fs::write(
        &config,
        "execution:\n  timeout_secs: 123\nchecks:\n  verify: ['old']\n",
    )
    .unwrap();
    let before = files(&project.root);
    let output = project.dispatch(&["setup", "--checks", "--verify", "a --x", "--verify", "b"]);
    let said = text(&output);
    assert!(output.status.success(), "{said}");
    // Only the configuration is written: no lock or other file beside it.
    assert_eq!(files(&project.root), before);
    assert!(
        said.contains("dispatch setup --checks in a terminal"),
        "{said}"
    );
    assert!(said.contains("--allow-unsafe-local"), "{said}");
    let saved: serde_yaml::Value = serde_yaml::from_slice(&fs::read(&config).unwrap()).unwrap();
    assert_eq!(
        saved["checks"]["verify"],
        serde_yaml::to_value(["a --x", "b"]).unwrap()
    );
    assert_eq!(saved["execution"]["timeout_secs"], 123);
    assert_eq!(project.consents(), 0);
    project.assert_nothing_ran();

    // Without --verify there is nothing to save, and no terminal to ask.
    let output = project.dispatch(&["setup", "--checks"]);
    assert!(!output.status.success());
    assert!(text(&output).contains("--verify"), "{}", text(&output));
}

#[test]
fn setup_without_a_terminal_cannot_grant_or_install_anything() {
    let project = Project::new();
    let output = project.dispatch(&["setup"]);
    assert!(!output.status.success());
    assert!(text(&output).contains("terminal"), "{}", text(&output));
    assert!(!project.root.join("dispatch.yml").exists());
    assert_eq!(project.consents(), 0);
    assert_eq!(project.records("launch-"), 0);
    assert!(
        !project
            .temp
            .path()
            .join("home/.claude/settings.json")
            .exists()
    );
    // No agent's configuration either: hooks, or Dispatch's MCP server.
    assert_eq!(
        files(&project.temp.path().join("home")),
        Vec::<String>::new()
    );
    assert!(!project.state.join("watchers").exists());
    project.assert_nothing_ran();
}

#[test]
fn saving_other_checks_this_way_ends_consent_given_for_the_old_ones() {
    let project = Project::new();
    fs::write(
        project.root.join("dispatch.yml"),
        "checks:\n  verify: ['a']\n",
    )
    .unwrap();
    let state = State::discover(Some(project.state.clone())).unwrap();
    consent::grant(&state, &project.root).unwrap();

    let output = project.dispatch(&["setup", "--checks", "--verify", "a", "--verify", "b"]);
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(
        consent::consent(&state, &project.root).unwrap(),
        CheckConsent::Changed {
            approved: vec!["a".into()],
            now: vec!["a".into(), "b".into()],
        }
    );
}

#[test]
fn first_use_on_a_terminal() {
    let output = Command::new("python3")
        .arg(format!(
            "{}/tests/fixtures/first_use.py",
            env!("CARGO_MANIFEST_DIR")
        ))
        .arg(assert_cmd::cargo_bin!("dispatch"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
