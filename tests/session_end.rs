//! A session's end and its resume (contract C). With the person's consent for
//! the project's checks, the owner finishes Work once its session ended and
//! its process is gone, as a task that never holds up the owner's ticks; a
//! session that starts again over that result goes on from the same S0, and
//! the result closes as superseded. The payloads are shaped as Claude Code
//! 2.1.296 sends them (the P0 probe), with paths replaced; the session's
//! process is a stand-in that holds the worktree's `claude session` lock.
#![cfg(unix)]

use std::{
    fs,
    io::Write,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

use serde_json::Value;
use sha2::{Digest, Sha256};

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

fn alive(pid: u32) -> bool {
    // SAFETY: signal zero only asks whether the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// The lock `claude --worktree <name>` holds while process `pid` runs, in
/// the format discovery reads.
fn session_lock(pid: u32, name: &str) -> String {
    let output = Command::new("ps")
        .env("TZ", "UTC0")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let start = String::from_utf8(output.stdout).unwrap();
    format!(
        "claude session {name} (pid {pid} start {})",
        start.split_whitespace().collect::<Vec<_>>().join(" ")
    )
}

/// The lock of a Claude Code process whose hooks are this test's: a hook a
/// test runs is this process's child, as a session's hooks are its Claude
/// Code process's.
fn hooks_lock(name: &str) -> String {
    session_lock(std::process::id(), name)
}

/// A waiter a test started, stopped when the test ends unless it left.
struct Waiter(Option<Child>);

impl Waiter {
    /// How it left, once it does.
    fn left(mut self) -> Output {
        self.0.take().unwrap().wait_with_output().unwrap()
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// A stand-in for a Claude Code process: it runs until it is stopped, and
/// is reaped then, so its pid is gone, not a zombie.
struct Agent(Child);

impl Agent {
    fn start() -> Self {
        Self(Command::new("sleep").arg("600").spawn().unwrap())
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    /// The lock `claude --worktree <name>` holds while this process runs.
    fn lock(&self, name: &str) -> String {
        session_lock(self.pid(), name)
    }

    fn stop(mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The session of the probe's `claude --worktree probe-a`.
const SESSION: &str = "96fce6bd-fe23-4b1c-bd1e-b171635c421b";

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
    /// Where the stand-in checks leave what they did.
    marks: PathBuf,
    reaper: Child,
}

impl Project {
    /// A watched-to-be project whose check is `check`, a shell command run
    /// by `sh -lc` with `$MARKS` meaning `marks`.
    fn new(check: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let marks = fs::canonicalize(temp.path()).unwrap().join("marks");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(&marks).unwrap();
        fs::write(root.join("src/lib.rs"), "pub fn f() -> i32 {\n    1\n}\n").unwrap();
        let check = check.replace("$MARKS", &marks.display().to_string());
        fs::write(
            root.join("dispatch.yml"),
            format!("coherence:\n  poll_secs: 1\nchecks:\n  verify: ['{check}']\n"),
        )
        .unwrap();
        fs::write(root.join(".gitignore"), ".claude/\n").unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        Self {
            root: fs::canonicalize(&root).unwrap(),
            state: temp.path().join("state"),
            marks,
            reaper: reaper(temp.path()),
            _temp: temp,
        }
    }

    fn dispatch(&self, args: &[&str]) -> Output {
        Command::new(assert_cmd::cargo_bin!("dispatch"))
            .arg("--state-dir")
            .arg(&self.state)
            .args(args)
            .current_dir(&self.root)
            .output()
            .unwrap()
    }

    /// `dispatch start`, its owner with `-vv` so each tick logs a line.
    fn watch(&self) {
        let output = self.dispatch(&["-vv", "start"]);
        assert!(output.status.success(), "{}", text(&output));
    }

    fn consent(&self) {
        let state = dispatch::state::State::discover(Some(self.state.clone())).unwrap();
        dispatch::consent::grant(&state, &self.root).unwrap();
    }

    fn watcher_file(&self, suffix: &str) -> PathBuf {
        let key = hex::encode(Sha256::digest(self.root.to_string_lossy().as_bytes()));
        self.state.join("watchers").join(format!("{key}.{suffix}"))
    }

    fn ticks_ended(&self) -> usize {
        fs::read_to_string(self.watcher_file("log"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(" tick: "))
            .count()
    }

    /// Wait until several owner ticks have run from start to end since now.
    fn ticks(&self) {
        let ended = self.ticks_ended();
        wait_until("three owner ticks", || self.ticks_ended() > ended + 3);
    }

    /// A worktree as `claude --worktree <name>` makes it: under
    /// `.claude/worktrees/`, with `CLAUDE_BASE`, locked by `agent`.
    fn worktree(&self, name: &str, agent: &Agent) -> PathBuf {
        git(
            &self.root,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                &format!("worktree-{name}"),
                &format!(".claude/worktrees/{name}"),
            ],
        );
        let worktree = fs::canonicalize(self.root.join(".claude/worktrees").join(name)).unwrap();
        let head = git(&worktree, &["rev-parse", "HEAD"]);
        fs::write(
            self.gitdir(&worktree).join("CLAUDE_BASE"),
            format!("{head}\n"),
        )
        .unwrap();
        self.lock(&worktree, Some(&agent.lock(name)));
        worktree
    }

    fn gitdir(&self, worktree: &Path) -> PathBuf {
        let file = fs::read_to_string(worktree.join(".git")).unwrap();
        PathBuf::from(file.trim().strip_prefix("gitdir: ").unwrap())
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

    fn hook(&self, event: Value) -> String {
        // The registration deadline is not under test here.
        self.hook_within(event, 600_000)
    }

    /// `hook`, its registration given `budget` milliseconds.
    fn hook_within(&self, event: Value, budget: u64) -> String {
        let mut child = Command::new(assert_cmd::cargo_bin!("dispatch"))
            .arg("--state-dir")
            .arg(&self.state)
            .args(["hook", "claude"])
            .env("DISPATCH_REGISTRATION_BUDGET_MS", budget.to_string())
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

    /// `SessionStart`, as the probe recorded it, in `cwd`.
    fn session_start(&self, cwd: &Path, session: &str, source: &str) -> String {
        self.hook(serde_json::json!({
            "session_id": session,
            "transcript_path": format!("/dev/null/{session}.jsonl"),
            "cwd": cwd,
            "scratchpad_dir": format!("/tmp/scratch/{session}/scratchpad"),
            "hook_event_name": "SessionStart",
            "source": source,
            "model": "claude-opus-5-5",
        }))
    }

    /// `SessionEnd`, as the probe recorded it: `cwd` is the main checkout
    /// after a normal exit, the worktree otherwise.
    fn session_end(&self, cwd: &Path, session: &str, reason: &str) -> String {
        self.hook(serde_json::json!({
            "session_id": session,
            "transcript_path": format!("/dev/null/{session}.jsonl"),
            "cwd": cwd,
            "scratchpad_dir": format!("/tmp/scratch/{session}/scratchpad"),
            "prompt_id": "7974f0b8-4112-4e80-ba44-4c7054892b1a",
            "hook_event_name": "SessionEnd",
            "reason": reason,
        }))
    }

    fn runs(&self) -> Vec<Value> {
        let Ok(entries) = fs::read_dir(self.state.join("runs")) else {
            return Vec::new();
        };
        let mut runs: Vec<Value> = entries
            .filter_map(|entry| fs::read(entry.unwrap().path().join("metadata.json")).ok())
            .map(|bytes| serde_json::from_slice(&bytes).unwrap())
            .collect();
        runs.sort_by_key(|run| run["id"].as_str().unwrap().to_owned());
        runs
    }

    fn run(&self, id: &str) -> Value {
        let path = self.state.join("runs").join(id).join("metadata.json");
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn only_id(&self) -> String {
        let runs = self.runs();
        assert_eq!(runs.len(), 1, "{runs:?}");
        runs[0]["id"].as_str().unwrap().to_owned()
    }

    /// Wait for the owner to change run `id` until `ready` holds.
    fn until(&self, id: &str, what: &str, ready: impl Fn(&Value) -> bool) -> Value {
        let mut run = Value::Null;
        wait_until(what, || {
            run = self.run(id);
            ready(&run)
        });
        run
    }

    /// The events of `kind` written in full: the owner may be appending one
    /// as this reads, and a line is whole once its newline is.
    fn events(&self, id: &str, kind: &str) -> Vec<Value> {
        fs::read_to_string(self.state.join("runs").join(id).join("events.jsonl"))
            .unwrap()
            .split_inclusive('\n')
            .filter_map(|line| line.strip_suffix('\n'))
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|event| event["event_type"] == kind)
            .collect()
    }

    /// How many times the stand-in check ran.
    fn checks_run(&self) -> usize {
        fs::read_to_string(self.marks.join("ran"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// Edit the worktree as an agent would.
    fn edit(&self, worktree: &Path, value: i32) {
        fs::write(
            worktree.join("src/lib.rs"),
            format!("pub fn f() -> i32 {{\n    {value}\n}}\n"),
        )
        .unwrap();
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::write(self.marks.join("gate"), b"released\n");
        let _ = self.dispatch(&["stop"]);
        let _ = self.reaper.kill();
        let _ = self.reaper.wait();
    }
}

/// A check that counts its runs.
const COUNTED: &str = "echo ran >> $MARKS/ran";

/// A check that says it started, with its pid, and waits until the test
/// opens the gate.
const GATED: &str = "echo $$ > $MARKS/started; while [ ! -f $MARKS/gate ]; do sleep 0.1; done; echo ran >> $MARKS/ran";

fn finished(run: &Value) -> bool {
    run["outcome"]["lifecycle"] == "finished"
}

/// A session that registered Work in a Claude worktree locked by `agent`,
/// once the owner has seen that agent run. The worktree was there before
/// the watch began, so only the hook registers it: discovery would after
/// its grace, and a slow hook would then join that Work.
fn registered(p: &Project, worktree: &Path, agent: &Agent) -> String {
    let reply = p.session_start(worktree, SESSION, "startup");
    assert!(reply.contains("tracking this worktree"), "{reply}");
    let id = p.only_id();
    p.until(&id, "the agent seen running", |run| {
        run["attachment"]["agent_process"]["pid"] == agent.pid()
    });
    id
}

/// `/exit`: the lock goes, then `SessionEnd` from the main checkout, then
/// the process.
fn exit(p: &Project, worktree: &Path, agent: Agent) {
    p.lock(worktree, None);
    assert_eq!(p.session_end(&p.root, SESSION, "prompt_input_exit"), "");
    agent.stop();
}

#[test]
fn an_end_with_the_process_gone_finishes_the_work_and_its_checks_run_once() {
    let p = Project::new(COUNTED);
    p.consent();
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let id = registered(&p, &worktree, &agent);
    p.edit(&worktree, 2);
    exit(&p, &worktree, agent);

    let run = p.until(&id, "finished by consent", finished);
    assert_eq!(run["outcome"]["work_result"], "ready", "{run}");
    assert_eq!(run["outcome"]["verification"], "passed", "{run}");
    assert_eq!(run["attachment"]["finish_reason"], "by_consent");
    assert_eq!(run["attachment"]["workspace_removed"], Value::Null);
    assert_eq!(run["outcome"]["review"], "pending");
    assert_eq!(run["outcome"]["application"], "not_applied");
    let patch = fs::read_to_string(p.state.join("runs").join(&id).join("delta.patch")).unwrap();
    assert!(patch.contains("+    2"), "{patch}");
    assert_eq!(
        fs::read_to_string(p.root.join("src/lib.rs")).unwrap(),
        "pub fn f() -> i32 {\n    1\n}\n",
        "nothing is applied"
    );
    p.ticks();
    assert_eq!(p.checks_run(), 1);
    // Its event may be written a moment after the record, as in
    // `assert_reopened`.
    wait_until("the finishing event", || {
        !p.events(&id, "attach.finished").is_empty()
    });
    assert_eq!(p.events(&id, "attach.finished").len(), 1);
}

/// `/clear` ends a session in a process that keeps running: nothing
/// finishes, and the session that follows joins the same Work.
#[test]
fn an_end_with_the_process_alive_finishes_nothing() {
    let p = Project::new(COUNTED);
    p.consent();
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let id = registered(&p, &worktree, &agent);
    p.edit(&worktree, 2);
    assert_eq!(p.session_end(&worktree, SESSION, "clear"), "");
    // The owner's fast pass records the end, apart from its ticks; then
    // several ticks, any of which would start a finish.
    p.until(&id, "its session's end", |run| {
        run["attachment"]["sessions"][0]["ended_at"].is_string()
    });
    p.ticks();
    let run = p.run(&id);
    assert_eq!(run["outcome"]["lifecycle"], "working", "{run}");
    assert!(run["attachment"]["sessions"][0]["ended_at"].is_string());
    assert_eq!(p.checks_run(), 0);

    let cleared = "091aab7f-0000-4000-8000-000000000000";
    assert_eq!(p.session_start(&worktree, cleared, "clear"), "");
    assert_eq!(p.only_id(), id);
    assert_eq!(
        p.run(&id)["attachment"]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    agent.stop();
}

/// A closed terminal (`other`) leaves the lock behind, naming a pid that is
/// gone: that counts as gone.
#[test]
fn a_lock_left_behind_by_a_gone_pid_counts_as_gone() {
    let p = Project::new(COUNTED);
    p.consent();
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let id = registered(&p, &worktree, &agent);
    p.edit(&worktree, 2);
    let lock = fs::read_to_string(p.gitdir(&worktree).join("locked")).unwrap();
    assert_eq!(p.session_end(&worktree, SESSION, "other"), "");
    agent.stop();
    assert_eq!(
        fs::read_to_string(p.gitdir(&worktree).join("locked")).unwrap(),
        lock,
        "the lock is still there"
    );
    let run = p.until(&id, "finished by consent", finished);
    assert_eq!(run["outcome"]["verification"], "passed", "{run}");
    assert_eq!(p.checks_run(), 1);
}

#[test]
fn without_consent_a_session_end_is_only_recorded() {
    let p = Project::new(COUNTED);
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let id = registered(&p, &worktree, &agent);
    p.edit(&worktree, 2);
    exit(&p, &worktree, agent);
    p.until(&id, "the agent seen gone", |run| {
        run["attachment"]["agent_process"].is_null()
    });
    p.ticks();
    let run = p.run(&id);
    assert_eq!(run["outcome"]["lifecycle"], "working", "{run}");
    // The lock goes before `SessionEnd`: a tick between them records the
    // end first, and the first end recorded stands.
    let reason = &run["attachment"]["sessions"][0]["end_reason"];
    assert!(
        reason == "prompt_input_exit" || reason == "lock_released",
        "{run}"
    );
    assert_eq!(p.checks_run(), 0);
}

/// While a finish's checks run, the owner's ticks go on, and another Work's
/// verdict follows the source as it moves. The finish here is the one a
/// removed worktree gets, which the owner once waited for within its tick.
#[test]
fn ticks_and_other_verdicts_go_on_while_a_finish_runs() {
    let p = Project::new(GATED);
    p.consent();
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    // Other Work, its session still open, editing what the source will move.
    let other_agent = Agent::start();
    let other = p.worktree("y", &other_agent);
    p.watch();
    let id = registered(&p, &worktree, &agent);
    p.edit(&worktree, 2);

    let reply = p.session_start(&other, "d992b6e4-0000-4000-8000-000000000000", "startup");
    assert!(reply.contains("tracking this worktree"), "{reply}");
    let other_id = p
        .runs()
        .into_iter()
        .map(|run| run["id"].as_str().unwrap().to_owned())
        .find(|other| *other != id)
        .unwrap();
    fs::write(other.join("src/lib.rs"), "pub fn f() -> i32 {\n    3\n}\n").unwrap();
    p.until(&other_id, "a first verdict", |run| {
        run["coherence"]["validity"]["world_changed"] == false
    });

    let removed = p.hook(serde_json::json!({
        "hook_event_name": "WorktreeRemove", "session_id": SESSION, "cwd": p.root,
        "worktree_path": worktree, "name": "x",
    }));
    assert!(
        removed.contains("will run the project's checks"),
        "{removed}"
    );
    wait_until("the finish's check started", || {
        p.marks.join("started").is_file()
    });
    let ticked = p.ticks_ended();
    wait_until("ticks while the check runs", || {
        p.ticks_ended() > ticked + 3
    });
    fs::write(p.root.join("src/lib.rs"), "pub fn f() -> i32 {\n    4\n}\n").unwrap();
    git(&p.root, &["commit", "--quiet", "-am", "moved"]);
    p.until(&other_id, "the other verdict follows the move", |run| {
        run["coherence"]["validity"]["world_changed"] == true
    });
    assert_eq!(p.run(&id)["outcome"]["lifecycle"], "working");
    assert_eq!(p.checks_run(), 0, "the check is still waiting");

    fs::write(p.marks.join("gate"), b"released\n").unwrap();
    let run = p.until(&id, "finished by consent", finished);
    assert_eq!(run["outcome"]["work_result"], "ready", "{run}");
    assert_eq!(p.checks_run(), 1);
    agent.stop();
    other_agent.stop();
}

/// The S0 commit a run records in the project's repository.
fn s0(run: &Value) -> String {
    let provenance = &run["attachment"]["provenance"];
    provenance["workspace_at_start"]["commit"]
        .as_str()
        .or(provenance["discovered"]["commit"].as_str())
        .unwrap_or_else(|| panic!("no S0 commit: {run}"))
        .to_owned()
}

/// The ID of the run other than `id`.
fn other_than(p: &Project, id: &str) -> String {
    let runs = p.runs();
    assert_eq!(runs.len(), 2, "{runs:?}");
    runs.into_iter()
        .map(|run| run["id"].as_str().unwrap().to_owned())
        .find(|other| other != id)
        .unwrap()
}

/// The old Work closed as superseded by the new one, its Δ kept, and the new
/// one began from the old S0, so its Δ holds both sessions' changes.
fn assert_reopened(p: &Project, old: &str, new: &str) {
    let old_run = p.until(old, "the old Work closed", |run| {
        run["outcome"]["closed"].is_object()
    });
    let new_run = p.run(new);
    assert_eq!(old_run["outcome"]["closed"]["reason"], "superseded");
    assert_eq!(old_run["outcome"]["closed"]["replacement"], new);
    assert_eq!(old_run["outcome"]["review"], "not_requested");
    assert_eq!(old_run["outcome"]["application"], "not_applied");
    let kept = fs::read_to_string(p.state.join("runs").join(old).join("delta.patch")).unwrap();
    assert!(kept.contains("+    2"), "{kept}");
    // Its event may be written a moment after the record.
    wait_until("the closing event", || {
        !p.events(old, "work.closed").is_empty()
    });
    let [closed] = p.events(old, "work.closed").try_into().unwrap();
    assert_eq!(closed["payload"]["by"], "reopen");
    assert_eq!(closed["payload"]["replacement"], new);

    assert_eq!(s0(&new_run), s0(&old_run));
    assert_eq!(
        new_run["attachment"]["provenance"],
        old_run["attachment"]["provenance"]
    );
    assert_eq!(new_run["outcome"]["lifecycle"], "working");
    let [reopened] = p.events(new, "work.reopened").try_into().unwrap();
    assert_eq!(reopened["payload"]["reopens"], old);
    // S0 is the source before either session: the old change is in Δ.
    let baseline = PathBuf::from(new_run["baseline_path"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(baseline.join("src/lib.rs")).unwrap(),
        "pub fn f() -> i32 {\n    1\n}\n"
    );
    // Removed once the old Work is closed, a moment after.
    wait_until("the note gone", || {
        !p.state.join("reopen").join(old).exists()
    });
}

/// Here a person finished the Work, and the session ends after.
#[test]
fn a_session_that_starts_again_after_a_finish_goes_on_from_the_old_s0() {
    let p = Project::new(COUNTED);
    p.consent();
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let old = registered(&p, &worktree, &agent);
    p.edit(&worktree, 2);
    let finish = p.dispatch(&["finish", &old]);
    assert!(finish.status.success(), "{}", text(&finish));
    exit(&p, &worktree, agent);

    // `claude --worktree x --resume <id>`: the new process locks the
    // worktree, then `SessionStart` comes with the same session ID.
    let resumed = Agent::start();
    p.lock(&worktree, Some(&resumed.lock("x")));
    let reply = p.session_start(&worktree, SESSION, "resume");
    assert!(reply.contains("tracking this worktree"), "{reply}");
    let new = other_than(&p, &old);
    assert_reopened(&p, &old, &new);
    assert_eq!(p.checks_run(), 1, "only the old finish ran checks");
    // The new Work's Δ holds both sessions' changes.
    fs::write(worktree.join("notes.txt"), "later\n").unwrap();
    exit(&p, &worktree, resumed);
    let run = p.until(&new, "the new Work finished", finished);
    let mut changed: Vec<String> =
        serde_json::from_value(run["candidates"][0]["diff_stats"]["changed_files"].clone())
            .unwrap();
    changed.sort();
    assert_eq!(changed, ["notes.txt", "src/lib.rs"]);
}

/// A session that starts while a person's `dispatch finish` runs the checks
/// waits for that finish, which holds the Work, then goes on from its result
/// as a session starting just after it would. The check takes longer than a
/// tick holds the Work.
#[test]
fn a_session_that_starts_during_a_typed_finish_goes_on_from_its_result() {
    let p = Project::new("echo $$ > $MARKS/started; sleep 6; echo ran >> $MARKS/ran");
    p.consent();
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let old = registered(&p, &worktree, &agent);
    p.edit(&worktree, 2);
    let finish = Command::new(assert_cmd::cargo_bin!("dispatch"))
        .arg("--state-dir")
        .arg(&p.state)
        .args(["finish", &old])
        .current_dir(&p.root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until("the finish's check started", || {
        p.marks.join("started").is_file()
    });

    // `/clear`: the same process, a new session.
    let reply = p.session_start(&worktree, "after-clear", "clear");
    let finish = finish.wait_with_output().unwrap();
    assert!(finish.status.success(), "{}", text(&finish));
    let new = other_than(&p, &old);
    assert!(
        reply.contains(&format!("tracking this worktree as Work {new}")),
        "{reply}"
    );
    assert_reopened(&p, &old, &new);
    let sessions = p.run(&new)["attachment"]["sessions"].clone();
    assert_eq!(sessions[0]["session_id"], "after-clear", "{sessions}");
    assert_eq!(p.checks_run(), 1, "only the typed finish ran checks");
    agent.stop();
}

/// Once `git gc` has pruned the old S0, the session starts Work of its own,
/// says why it could not go on from the old one, and leaves that for review.
#[test]
fn a_session_whose_old_s0_is_gone_starts_work_of_its_own() {
    let p = Project::new(COUNTED);
    p.consent();
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let old = registered(&p, &worktree, &agent);
    p.edit(&worktree, 2);
    let finish = p.dispatch(&["finish", &old]);
    assert!(finish.status.success(), "{}", text(&finish));
    exit(&p, &worktree, agent);
    let pruned = s0(&p.run(&old));
    fs::remove_file(
        p.root
            .join(".git/objects")
            .join(&pruned[..2])
            .join(&pruned[2..]),
    )
    .unwrap();

    let resumed = Agent::start();
    p.lock(&worktree, Some(&resumed.lock("x")));
    let reply = p.session_start(&worktree, SESSION, "resume");
    assert!(reply.contains("tracking this worktree"), "{reply}");
    let new = other_than(&p, &old);
    let [refused] = p.events(&new, "work.not_reopened").try_into().unwrap();
    assert_eq!(refused["payload"]["reopens"], old);
    let reason = refused["payload"]["reason"].as_str().unwrap();
    assert!(
        reason.contains(&format!("its S0 commit {pruned} can no longer be read")),
        "{reason}"
    );
    assert!(p.events(&new, "work.reopened").is_empty());
    let new_run = p.run(&new);
    assert_ne!(s0(&new_run), pruned);
    assert_eq!(new_run["outcome"]["lifecycle"], "working");
    // Its S0 is the worktree as the session found it, old change and all.
    let baseline = PathBuf::from(new_run["baseline_path"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(baseline.join("src/lib.rs")).unwrap(),
        "pub fn f() -> i32 {\n    2\n}\n"
    );

    p.ticks();
    let old_run = p.run(&old);
    assert_eq!(old_run["outcome"]["closed"], Value::Null, "{old_run}");
    assert_eq!(old_run["outcome"]["review"], "pending");
    assert!(p.events(&old, "work.closed").is_empty());
    assert!(!p.state.join("reopen").join(&old).exists());
    resumed.stop();
}

/// Work a person finished, whose worktree a resumed session has locked
/// again and discovery has seen, before the session's `SessionStart`: under
/// load, discovery's next look comes first. The old Work, and the new Work
/// discovery made, with the resumed process. `prune` removes the old S0
/// first, as `git gc` would.
fn relocked_and_discovered(
    p: &Project,
    worktree: &Path,
    agent: Agent,
    prune: bool,
) -> (String, String, Agent) {
    let old = registered(p, worktree, &agent);
    p.edit(worktree, 2);
    let finish = p.dispatch(&["finish", &old]);
    assert!(finish.status.success(), "{}", text(&finish));
    exit(p, worktree, agent);
    if prune {
        let s0 = s0(&p.run(&old));
        fs::remove_file(p.root.join(".git/objects").join(&s0[..2]).join(&s0[2..])).unwrap();
    }
    let resumed = Agent::start();
    p.lock(worktree, Some(&resumed.lock("x")));
    wait_until("discovery's Work", || p.runs().len() == 2);
    let new = other_than(p, &old);
    let created = p.events(&new, "attach.created");
    assert_eq!(created[0]["payload"]["via"], "discovery");
    (old, new, resumed)
}

/// Whichever comes first, the session hears which Work it is: the hook
/// joins the Work discovery reopened and names it, as it would its own.
#[test]
fn a_session_discovery_reopened_first_is_told_its_work() {
    let p = Project::new(COUNTED);
    p.consent();
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let (old, new, resumed) = relocked_and_discovered(&p, &worktree, agent, false);

    let reply = p.session_start(&worktree, SESSION, "resume");
    assert!(
        reply.contains(&format!("tracking this worktree as Work {new}")),
        "{reply}"
    );
    assert_eq!(p.runs().len(), 2);
    assert_reopened(&p, &old, &new);
    let sessions = p.run(&new)["attachment"]["sessions"].clone();
    assert_eq!(sessions[1]["session_id"], SESSION, "{sessions}");
    // Once a hook has told a session, a later one in it is silent.
    assert_eq!(p.session_start(&worktree, SESSION, "clear"), "");
    resumed.stop();
}

/// With its old S0 pruned, discovery starts the Work from the worktree as
/// the session found it, as the hook would: the old change is the old
/// Work's to review, not the new Work's too.
#[test]
fn a_session_discovery_could_not_reopen_starts_from_the_worktree_as_found() {
    let p = Project::new(COUNTED);
    p.consent();
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let (old, new, resumed) = relocked_and_discovered(&p, &worktree, agent, true);

    let reply = p.session_start(&worktree, SESSION, "resume");
    assert!(
        reply.contains(&format!("tracking this worktree as Work {new}")),
        "{reply}"
    );
    let [refused] = p.events(&new, "work.not_reopened").try_into().unwrap();
    assert_eq!(refused["payload"]["reopens"], old);
    let baseline = PathBuf::from(p.run(&new)["baseline_path"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(baseline.join("src/lib.rs")).unwrap(),
        "pub fn f() -> i32 {\n    2\n}\n"
    );
    assert_eq!(p.run(&old)["outcome"]["review"], "pending");
    resumed.stop();
}

/// A person who types `finish` or `close` while the owner finishes the Work
/// by their consent is told so, not only that it is busy.
#[test]
fn a_typed_command_during_the_owners_finish_says_why_it_waits() {
    let p = Project::new(GATED);
    p.consent();
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let id = registered(&p, &worktree, &agent);
    p.edit(&worktree, 2);
    exit(&p, &worktree, agent);
    wait_until("the finish's check started", || {
        p.marks.join("started").is_file()
    });

    let why = format!(
        "Work {id} is being finished by its project's owner, as you allowed (checks running); \
         wait for it, or close it once it is ready"
    );
    for typed in [
        vec!["finish", id.as_str()],
        vec!["close", id.as_str(), "--reason", "unfinished"],
    ] {
        let output = p.dispatch(&typed);
        assert!(!output.status.success(), "{typed:?}");
        assert!(text(&output).contains(&why), "{typed:?}: {}", text(&output));
    }

    fs::write(p.marks.join("gate"), b"released\n").unwrap();
    let run = p.until(&id, "finished by consent", finished);
    assert_eq!(run["outcome"]["closed"], Value::Null, "{run}");
    // Removed once the finish lets go of the Work, a moment after.
    let finishing = p.state.join("runs").join(&id).join("finishing-by-consent");
    wait_until("the finish's mark gone", || !finishing.exists());
}

#[test]
fn a_session_that_starts_again_during_a_finish_cancels_its_checks() {
    let p = Project::new(GATED);
    p.consent();
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let old = registered(&p, &worktree, &agent);
    p.edit(&worktree, 2);
    exit(&p, &worktree, agent);
    wait_until("the finish's check started", || {
        fs::read_to_string(p.marks.join("started")).is_ok_and(|pid| !pid.trim().is_empty())
    });
    let check: u32 = fs::read_to_string(p.marks.join("started"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(alive(check));

    let resumed = Agent::start();
    p.lock(&worktree, Some(&resumed.lock("x")));
    let reply = p.session_start(&worktree, SESSION, "resume");
    assert!(reply.contains("tracking this worktree"), "{reply}");
    let new = other_than(&p, &old);
    assert_reopened(&p, &old, &new);
    wait_until("the check killed", || !alive(check));
    let old_run = p.run(&old);
    assert_eq!(old_run["outcome"]["work_result"], "cancelled", "{old_run}");
    assert_eq!(p.events(&old, "attach.finished").len(), 0);
    assert_eq!(p.checks_run(), 0, "the check never got past its gate");
    resumed.stop();
}

/// Without any hook: discovery registers the session, liveness sees it end,
/// the owner finishes it, and a new session's lock reopens it.
#[test]
fn discovery_reopens_work_when_a_new_session_locks_its_worktree() {
    let p = Project::new(COUNTED);
    p.consent();
    p.watch();
    // Made after the watch began, so discovery registers it.
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    wait_until("discovered Work", || !p.runs().is_empty());
    let old = p.only_id();
    p.edit(&worktree, 2);
    // A closed terminal: the lock stays, naming a process that is gone.
    agent.stop();
    let run = p.until(&old, "finished by consent", finished);
    assert_eq!(
        run["attachment"]["sessions"][0]["end_reason"],
        "process_gone"
    );

    let resumed = Agent::start();
    p.lock(&worktree, Some(&resumed.lock("x")));
    wait_until("the reopened Work", || p.runs().len() == 2);
    let new = other_than(&p, &old);
    assert_reopened(&p, &old, &new);
    let created = p.events(&new, "attach.created");
    assert_eq!(created[0]["payload"]["via"], "discovery");
    resumed.stop();
}

const NOTE: &str = "Work 01ABC (claude) landed fn f in src/lib.rs.";
const ASK: &str = "Dispatch: Work 01AAAAAA (Claude Code) landed a change this Work relies on.";

/// Leave a note and an ask to catch up for Work `id` in `worktree`, as the
/// owner writes them: the ask about a landing its S0 never moves past.
fn leave(p: &Project, worktree: &Path, id: &str) {
    let key = hex::encode(Sha256::digest(worktree.as_os_str().as_encoded_bytes()));
    let landed = serde_json::json!({
        "run_id": "01AAAAAAAAAAAAAAAAAAAAAAAA", "runtime": "Claude Code",
        "commit": "0000000000000000000000000000000000000000",
        "at": "2999-01-01T00:00:00Z", "targets": [],
    });
    let notes =
        serde_json::json!({"version": 1, "run_id": id, "notes": [{"id": "n1", "text": NOTE}]});
    let ask = serde_json::json!({"version": 1, "run_id": id, "landings": [landed], "text": ASK});
    for (directory, pending) in [("inbox", notes), ("catchup", ask)] {
        let directory = p.state.join(directory);
        fs::create_dir_all(directory.join("delivered")).unwrap();
        fs::write(directory.join(format!("{key}.json")), pending.to_string()).unwrap();
    }
}

/// Session `session` in `worktree` hears Work `id`'s note after a tool
/// call, waits on the person there, and is asked to catch up at its turn's
/// end: all of it Work `id`'s.
fn hears(p: &Project, worktree: &Path, session: &str, id: &str) {
    let payload = |event: &str, fields: Value| {
        let mut input = serde_json::json!({
            "session_id": session, "transcript_path": format!("/dev/null/{session}.jsonl"),
            "cwd": worktree, "hook_event_name": event,
        });
        for (name, value) in fields.as_object().unwrap() {
            input[name] = value.clone();
        }
        input
    };
    let tool = serde_json::json!({
        "tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_response": {"stdout": ""},
    });
    let reply = p.hook(payload("PostToolUse", tool));
    assert!(reply.contains(NOTE), "{reply}");
    let permission = serde_json::json!({
        "notification_type": "permission_prompt", "message": "Claude needs your permission",
    });
    assert_eq!(p.hook(payload("Notification", permission)), "");
    p.until(id, "its wait on the person", |run| {
        run["attachment"]["needs_you"]["session_id"] == session
    });
    let stop = serde_json::json!({"stop_hook_active": false, "last_assistant_message": "Done."});
    let reply: Value = serde_json::from_str(&p.hook(payload("Stop", stop))).unwrap();
    assert_eq!(
        reply,
        serde_json::json!({"decision": "block", "reason": ASK})
    );
}

/// Found in review: `claude --resume` from the main checkout, into Work in
/// progress whose session ended. The resumed process locks the worktree,
/// but its `SessionStart` reports the checkout, so no hook records it on the
/// Work: the worktree's lock, naming the process its hooks run under, is
/// what says the session works there.
#[test]
fn a_session_resumed_from_the_checkout_into_work_in_progress_is_its_works_by_the_lock() {
    let p = Project::new(COUNTED);
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let id = registered(&p, &worktree, &agent);
    exit(&p, &worktree, agent);
    p.until(&id, "its session's end", |run| {
        run["attachment"]["sessions"][0]["ended_at"].is_string()
    });
    p.lock(&worktree, Some(&hooks_lock("x")));
    assert_eq!(p.session_start(&p.root, SESSION, "resume"), "");
    leave(&p, &worktree, &id);
    hears(&p, &worktree, SESSION, &id);
}

/// The same resumed session, idle: its waiter, which runs under the process
/// the worktree's lock names, wakes it with a message for its Work.
#[test]
fn the_waiter_of_a_session_no_hook_recorded_wakes_it_by_the_lock() {
    let p = Project::new(COUNTED);
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let id = registered(&p, &worktree, &agent);
    let key = hex::encode(Sha256::digest(worktree.as_os_str().as_encoded_bytes()));
    let record = p.state.join("catchup/work").join(format!("{key}.json"));
    wait_until("the owner's record of the live Work", || record.exists());
    exit(&p, &worktree, agent);
    p.until(&id, "its session's end", |run| {
        run["attachment"]["sessions"][0]["ended_at"].is_string()
    });
    p.lock(&worktree, Some(&hooks_lock("x")));
    assert_eq!(p.session_start(&p.root, SESSION, "resume"), "");
    let mut waiter = Command::new(assert_cmd::cargo_bin!("dispatch"))
        .arg("--state-dir")
        .arg(&p.state)
        .args(["hook", "claude-wait", "--max-wait", "120"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map(|child| Waiter(Some(child)))
        .unwrap();
    let stop = serde_json::json!({
        "session_id": SESSION, "transcript_path": format!("/dev/null/{SESSION}.jsonl"),
        "cwd": worktree, "hook_event_name": "Stop", "stop_hook_active": false,
        "last_assistant_message": "Done.",
    });
    let mut stdin = waiter.0.as_mut().unwrap().stdin.take().unwrap();
    stdin.write_all(stop.to_string().as_bytes()).unwrap();
    drop(stdin);
    wait_until("the waiter waits", || {
        p.state.join("waiters").join(SESSION).exists()
    });
    let text = "Message from the orchestrating session (claude-code):\nWake up.";
    let message = serde_json::json!({"version": 1, "run_id": id, "notes": [
        {"id": "m1", "kind": "message", "text": text}]});
    let inbox = p.state.join("inbox");
    fs::create_dir_all(inbox.join("delivered")).unwrap();
    fs::write(inbox.join(format!("{key}.json")), message.to_string()).unwrap();
    let woke = waiter.left();
    assert_eq!(woke.status.code(), Some(2), "{woke:?}");
    assert_eq!(String::from_utf8_lossy(&woke.stderr), format!("{text}\n"));
    assert!(!inbox.join(format!("{key}.json")).exists(), "taken");
}

/// Found in review: the same resume into a result awaiting review, which
/// discovery reopens under the lock's session, `lock:x@<pid>`, the one
/// session that Work records.
#[test]
fn a_session_resumed_from_the_checkout_into_a_result_is_its_reopened_works_by_the_lock() {
    let p = Project::new(COUNTED);
    p.consent();
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let old = registered(&p, &worktree, &agent);
    p.edit(&worktree, 2);
    let finish = p.dispatch(&["finish", &old]);
    assert!(finish.status.success(), "{}", text(&finish));
    exit(&p, &worktree, agent);
    p.lock(&worktree, Some(&hooks_lock("x")));
    assert_eq!(p.session_start(&p.root, SESSION, "resume"), "");
    wait_until("the reopened Work", || p.runs().len() == 2);
    let new = other_than(&p, &old);
    assert_reopened(&p, &old, &new);
    let sessions = p.run(&new)["attachment"]["sessions"].clone();
    let [session] = &sessions.as_array().unwrap()[..] else {
        panic!("one session: {sessions}");
    };
    assert_eq!(
        session["session_id"],
        format!("lock:x@{}", std::process::id())
    );
    leave(&p, &worktree, &new);
    hears(&p, &worktree, SESSION, &new);
}

/// Found in review: `dispatch attach --workspace` of a worktree a running
/// session made before the watch began, so discovery only listed it. The
/// Work records no session; the worktree's lock names the session's.
#[test]
fn a_typed_attach_of_a_running_sessions_worktree_is_its_works_by_the_lock() {
    let p = Project::new(COUNTED);
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.lock(&worktree, Some(&hooks_lock("x")));
    p.watch();
    let output = p.dispatch(&[
        "attach",
        "--workspace",
        worktree.to_str().unwrap(),
        "--agent",
        "claude",
        "--allow-unsafe-local",
    ]);
    assert!(output.status.success(), "{}", text(&output));
    let id = p.only_id();
    let sessions = &p.run(&id)["attachment"]["sessions"];
    assert!(sessions.as_array().is_none_or(Vec::is_empty), "{sessions}");
    leave(&p, &worktree, &id);
    hears(&p, &worktree, SESSION, &id);
    agent.stop();
}

/// Found in review: a session resumed in the worktree while a typed command
/// holds its Work past the registration's budget, so its start records it
/// nowhere. The worktree's lock, its new process's, still says it works
/// there.
#[test]
fn a_session_whose_start_ran_out_of_time_is_its_works_by_the_lock() {
    use std::os::fd::AsRawFd;
    let p = Project::new(COUNTED);
    let agent = Agent::start();
    let worktree = p.worktree("x", &agent);
    p.watch();
    let id = registered(&p, &worktree, &agent);
    p.lock(&worktree, Some(&hooks_lock("x")));
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(p.state.join("runs").join(&id).join(".operation.lock"))
        .unwrap();
    // SAFETY: the descriptor stays open while the lock is held.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let start = serde_json::json!({
        "session_id": "s2", "transcript_path": "/dev/null/s2.jsonl", "cwd": worktree,
        "hook_event_name": "SessionStart", "source": "resume", "model": "claude-opus-5-5",
    });
    let reply = p.hook_within(start, 3_000);
    assert!(reply.contains("track"), "{reply}");
    // SAFETY: unlocks only the descriptor this test locked.
    unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) };
    let sessions = p.run(&id)["attachment"]["sessions"].clone();
    assert!(
        sessions
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["session_id"] != "s2"),
        "{sessions}"
    );
    leave(&p, &worktree, &id);
    hears(&p, &worktree, "s2", &id);
    agent.stop();
}

/// Attach the linked worktree at `path` by hand: its Work.
fn attach(p: &Project, path: &Path) -> String {
    let path = path.to_str().unwrap();
    let attached = p.dispatch(&["attach", "--workspace", path, "--allow-unsafe-local"]);
    assert!(attached.status.success(), "{}", text(&attached));
    String::from_utf8_lossy(&attached.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("ATTACHED "))
        .expect("attach prints ATTACHED <id>")
        .to_owned()
}

/// Work attached by hand lands `value` as f's body: the commit recorded
/// for that landing.
fn land(p: &Project, value: i32) -> String {
    let worktree = p._temp.path().join(format!("landed-{value}"));
    git(
        &p.root,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            worktree.to_str().unwrap(),
        ],
    );
    let id = attach(p, &worktree);
    p.edit(&worktree, value);
    for args in [["finish", &id], ["accept", &id]] {
        let output = p.dispatch(&args);
        assert!(output.status.success(), "{args:?}: {}", text(&output));
    }
    git(&p.root, &["rev-parse", "refs/dispatch/source"])
}

/// The step `check`, accept's refusal and the lone preview off a terminal
/// each give for `id`, a REFRESH and the only result waiting here: one step.
fn next_step(p: &Project, id: &str) -> String {
    let check = p.dispatch(&["check", id]);
    let check = String::from_utf8_lossy(&check.stdout);
    assert!(check.contains("Coherence: REFRESH"), "{check}");
    let step = check
        .lines()
        .find_map(|line| line.strip_prefix("Next: "))
        .and_then(|next| next.strip_suffix(&format!("  (or dispatch reject {id})")))
        .unwrap_or_else(|| panic!("{check}"))
        .to_owned();
    let next = format!("Next: {step} (or dispatch reject {id})");
    let refused = text(&p.dispatch(&["accept", id]));
    assert!(refused.contains(&format!("{next}.")), "{refused}");
    let preview = p.dispatch(&["accept"]);
    let shown = text(&preview);
    assert!(!preview.status.success(), "{shown}");
    assert!(shown.starts_with(&format!("{id}  ")), "{shown}");
    assert!(
        shown.contains(&format!(
            "it cannot land now, so nothing was decided. {next}"
        )),
        "{shown}"
    );
    step
}

/// The newest Work in `worktree`.
fn newest_in(p: &Project, worktree: &Path) -> String {
    let runs = p.runs().into_iter().rev();
    runs.filter(|run| run["attachment"]["workspace"] == worktree.to_str().unwrap())
        .map(|run| run["id"].as_str().unwrap().to_owned())
        .next()
        .expect("Work in the worktree")
}

/// Found in the 0.6.0 overlap trial: `check` told the person to run the
/// agent of Work that discovery registered again, though resuming its
/// session went on from it, while accept refused Work that its hook
/// registered with the step to resume it. Both, REFRESH after a landing, are
/// told by `check`, accept's refusal and the lone preview alike to resume
/// the session in the worktree and merge the landing, and the step holds:
/// the discovered session resumed goes on from its Work.
#[test]
fn discovered_and_hook_work_are_both_told_to_resume_and_merge_the_landing() {
    let p = Project::new(COUNTED);
    p.consent();
    let hook_agent = Agent::start();
    let hooked = p.worktree("x", &hook_agent);
    p.watch();
    let hook_work = registered(&p, &hooked, &hook_agent);
    let found_agent = Agent::start();
    let found = p.worktree("found", &found_agent);
    wait_until("discovered Work", || p.runs().len() == 2);
    let found_work = other_than(&p, &hook_work);
    let provenance = |id: &str| p.run(id)["attachment"]["provenance"].clone();
    assert!(provenance(&found_work)["discovered"].is_object());
    assert!(provenance(&hook_work)["workspace_at_start"].is_object());
    p.edit(&found, 2);
    p.edit(&hooked, 3);
    // The start a discovered session's lock gives may be up to two seconds
    // early: a landing is known to come after the session only past those.
    let started = &p.run(&found_work)["attachment"]["sessions"][0]["started_at"];
    let started: chrono::DateTime<chrono::Utc> = serde_json::from_value(started.clone()).unwrap();
    wait_until("two seconds past the discovered session's start", || {
        chrono::Utc::now() > started + chrono::TimeDelta::seconds(2)
    });
    let commit = land(&p, 4);
    let resume = |worktree: &Path| {
        format!(
            "resume its session in {}, then commit there and run git merge {commit}; the \
             session goes on as new Work from this Work's S0, and this Work closes as \
             superseded; Dispatch then moves that S0 and checks it again",
            worktree.display()
        )
    };

    // A closed terminal: the lock stays, naming a process that is gone.
    found_agent.stop();
    p.until(&found_work, "finished by consent", finished);
    assert_eq!(next_step(&p, &found_work), resume(&found));
    // Done as it says, the session goes on from that Work.
    let resumed = Agent::start();
    p.lock(&found, Some(&resumed.lock("found")));
    wait_until("the reopened Work", || p.runs().len() == 4);
    let reopened = newest_in(&p, &found);
    let closed = p.until(&found_work, "it closes as superseded", |run| {
        run["outcome"]["closed"].is_object()
    });
    assert_eq!(closed["outcome"]["closed"]["reason"], "superseded");
    assert_eq!(
        closed["outcome"]["closed"]["replacement"],
        reopened.as_str()
    );
    assert_eq!(s0(&p.run(&reopened)), s0(&closed));

    exit(&p, &hooked, hook_agent);
    p.until(&hook_work, "finished by consent", finished);
    assert_eq!(next_step(&p, &hook_work), resume(&hooked));
    resumed.stop();
}

/// Work no session goes on from is told to run its agent again, by
/// `check`, accept's refusal and the lone preview alike: Work from before
/// a landing that was attached by hand, or whose worktree is gone, and Work
/// that no landing came after.
#[test]
fn work_no_session_goes_on_from_is_told_alike_to_run_its_agent_again() {
    let p = Project::new(COUNTED);
    p.consent();
    let agent = Agent::start();
    let removed = p.worktree("x", &agent);
    p.watch();
    let gone = registered(&p, &removed, &agent);
    p.edit(&removed, 2);
    exit(&p, &removed, agent);
    p.until(&gone, "finished by consent", finished);
    let manual = p._temp.path().join("manual");
    git(
        &p.root,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            manual.to_str().unwrap(),
        ],
    );
    let by_hand = attach(&p, &manual);
    p.edit(&manual, 3);
    land(&p, 4);
    git(&p.root, &["commit", "--quiet", "-am", "the landing"]);
    let rerun = |id: &str| {
        format!(
            "run your agent again on the current source and attach it; once that Work is \
             finished: dispatch close {id} --reason superseded --replacement <new-id>"
        )
    };
    let decide = |args: &[&str]| {
        let output = p.dispatch(args);
        assert!(output.status.success(), "{args:?}: {}", text(&output));
    };

    git(
        &p.root,
        &["worktree", "remove", "--force", removed.to_str().unwrap()],
    );
    assert_eq!(next_step(&p, &gone), rerun(&gone));
    decide(&["reject", &gone]);
    decide(&["finish", &by_hand]);
    assert_eq!(next_step(&p, &by_hand), rerun(&by_hand));
    decide(&["reject", &by_hand]);

    // Begun after the landing, and stale by a commit no landing recorded.
    let agent = Agent::start();
    let later = p.worktree("later", &agent);
    wait_until("discovered Work", || p.runs().len() == 4);
    let unrecorded = newest_in(&p, &later);
    p.edit(&later, 5);
    p.edit(&p.root, 6);
    git(
        &p.root,
        &["commit", "--quiet", "-am", "not landed by Dispatch"],
    );
    agent.stop();
    p.until(&unrecorded, "finished by consent", finished);
    assert_eq!(next_step(&p, &unrecorded), rerun(&unrecorded));
}
