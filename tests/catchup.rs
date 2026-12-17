//! Catch-up in place, through `dispatch hook claude` as Claude Code runs it:
//! the `Stop` hook that keeps a turn going with an ask, the waiter that wakes
//! an idle session with one (`hook claude-wait`), and, end to end, a stand-in
//! Claude Code session that lands a change to a signature a stand-in Claude
//! Code or Hermes session uses, which is asked once, merges, and continues.
//! Payloads are the P0 probes', paths replaced. Every waiter or stand-in
//! process a test starts is killed when the test ends, however it ends.
#![cfg(unix)]

use std::{
    fs,
    io::Write,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

use serde_json::Value;
use sha2::{Digest, Sha256};

const LIB: &str = "pub fn scale(n: i32) -> i32 {\n    n * 2\n}\n";
const ASK: &str = "Dispatch: Work 01AAAAAA (Claude Code) landed a change this Work relies on.";

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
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
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn key(path: &Path) -> String {
    hex::encode(Sha256::digest(path.to_str().unwrap().as_bytes()))
}

/// What an ask calls Work `id` in a project whose other Work is `others`,
/// by the rule of `state::short_ids`: at least 8 characters, and one more
/// than it shares with any of the others. A ULID's first 10 characters are
/// its time in milliseconds, and 8 hold all but the last 10 bits of it, so
/// Work begun in the same 1,024 ms shares 8.
fn short_id<'a>(id: &'a str, others: &[&str]) -> &'a str {
    let shared = others
        .iter()
        .map(|other| {
            id.bytes()
                .zip(other.bytes())
                .take_while(|(a, b)| a == b)
                .count()
        })
        .max()
        .unwrap_or(0);
    &id[..(shared + 1).max(8).min(id.len())]
}

#[test]
fn the_expected_short_id_follows_the_rule_of_the_ask() {
    let a = "01M7BQD9K4FX75FSQ3DKFB1A9M";
    // Begun in the same 1,024 ms as A, and not.
    assert_eq!(short_id(a, &["01M7BQD9J8YSSP2RC8K67H52B"]), "01M7BQD9K");
    assert_eq!(short_id(a, &["01M7BQDA08YSSP2RC8K67H52B"]), "01M7BQD9");
    assert_eq!(short_id(a, &[]), "01M7BQD9");
}

/// A JSON object with `fields` in this order, as the runtimes send them.
fn payload(fields: &[(&str, Value)]) -> String {
    let fields: Vec<String> = fields
        .iter()
        .map(|(name, value)| format!("{}: {value}", Value::from(*name)))
        .collect();
    format!("{{{}}}", fields.join(", "))
}

/// `Stop` as Claude Code 2.1.296 sends it, in its order: `stop_hook_active`
/// before the last message, however long that is.
fn stop(session: &str, cwd: &Path, active: bool, last: &str) -> String {
    payload(&[
        ("session_id", session.into()),
        (
            "transcript_path",
            format!("/home/u/.claude/projects/p/{session}.jsonl").into(),
        ),
        ("cwd", cwd.to_str().unwrap().into()),
        ("scratchpad_dir", "/tmp/scratch".into()),
        ("prompt_id", "89faab27-c846-4882-8c28-7ab6b3b34855".into()),
        ("permission_mode", "auto".into()),
        ("effort", serde_json::json!({"level": "xhigh"})),
        ("hook_event_name", "Stop".into()),
        ("stop_hook_active", active.into()),
        ("last_assistant_message", last.into()),
        ("background_tasks", serde_json::json!([])),
        ("session_crons", serde_json::json!([])),
    ])
}

/// `pre_verify` as Hermes Agent 0.18.2 sends it, in its order: the main
/// checkout as `cwd`, the turn's `attempt`, then its final `response`.
fn pre_verify(root: &Path, worktree: &Path, attempt: u64, response: &str) -> String {
    let extra = payload(&[
        ("platform", "cli".into()),
        ("model", "gpt-6.1-sol".into()),
        ("coding", false.into()),
        ("attempt", attempt.into()),
        ("final_response", response.into()),
        (
            "changed_paths",
            serde_json::json!([worktree.join("src/report.rs")]),
        ),
        ("telemetry_schema_version", "hermes.observer.v1".into()),
    ]);
    let head = payload(&[
        ("hook_event_name", "pre_verify".into()),
        ("tool_name", Value::Null),
        ("tool_input", Value::Null),
        ("session_id", "20261109_203614_66344e".into()),
        ("cwd", root.to_str().unwrap().into()),
    ]);
    format!("{}, \"extra\": {extra}}}", &head[..head.len() - 1])
}

/// A process the test started, killed when the test ends.
struct Process(std::process::Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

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
    watched: Option<Held>,
    reaper: Child,
}

/// The serve lock `hold_watch` took. Dropped, it unlocks, as Dispatch's
/// `OperationLock` does, before its descriptor closes: a child another test's
/// thread is starting holds a copy of every descriptor until it execs, and a
/// lock let go of only by closing stays held that long.
struct Held(fs::File);

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: unlocks only the descriptor this guard locked.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

impl Project {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), LIB).unwrap();
        fs::write(root.join("dispatch.yml"), "coherence:\n  poll_secs: 1\n").unwrap();
        fs::write(root.join(".gitignore"), ".claude/\n").unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let mut project = Self {
            root: fs::canonicalize(&root).unwrap(),
            state: temp.path().join("state"),
            watched: None,
            reaper: reaper(temp.path()),
            _temp: temp,
        };
        project.hold_watch();
        project
    }

    fn serve_lock(&self) -> PathBuf {
        let name = format!("serve-{}.lock", key(&self.root));
        self.state.join("locks").join(name)
    }

    /// Hold the project's serve lock, as an owner would.
    fn hold_watch(&mut self) {
        fs::create_dir_all(self.state.join("locks")).unwrap();
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.serve_lock())
            .unwrap();
        // SAFETY: the descriptor stays open while the lock is held.
        let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(locked, 0);
        self.watched = Some(Held(file));
    }

    /// Run the owner: let go of the serve lock, and start it.
    fn start_owner(&mut self) {
        self.watched = None;
        self.ok(&["start"]);
    }

    fn stop_owner(&mut self) {
        self.ok(&["stop"]);
        self.hold_watch();
    }

    fn dispatch(&self) -> Command {
        let mut command = Command::new(assert_cmd::cargo_bin!("dispatch"));
        command
            .arg("--state-dir")
            .arg(&self.state)
            .current_dir(&self.root);
        command
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.dispatch().args(args).output().unwrap();
        assert!(output.status.success(), "dispatch {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// `dispatch hook claude` with `input`, and what it printed.
    fn claude(&self, input: &str) -> Value {
        let mut child = self
            .dispatch()
            .args(["hook", "claude"])
            .env("DISPATCH_REGISTRATION_BUDGET_MS", "600000")
            .env_remove("DISPATCH_REGISTRATION_FAULT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output: Output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        match String::from_utf8_lossy(&output.stdout).trim() {
            "" => Value::Null,
            reply => serde_json::from_str(reply).unwrap(),
        }
    }

    /// `dispatch hook hermes` with `input`, Hermes's worktree in
    /// `TERMINAL_CWD`, and what it printed.
    fn hermes(&self, input: &str, worktree: &Path) -> Value {
        let mut child = self
            .dispatch()
            .args(["hook", "hermes"])
            .env("TERMINAL_CWD", worktree)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output: Output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        match String::from_utf8_lossy(&output.stdout).trim() {
            "" => Value::Null,
            reply => serde_json::from_str(reply).unwrap(),
        }
    }

    /// The Work in `workspace`, once there is one.
    fn work_in(&self, workspace: &Path) -> Option<String> {
        fs::read_dir(self.state.join("runs"))
            .ok()?
            .filter_map(|entry| fs::read(entry.ok()?.path().join("metadata.json")).ok())
            .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .find(|run| run["attachment"]["workspace"].as_str() == workspace.to_str())
            .map(|run| run["id"].as_str().unwrap().to_owned())
    }

    /// `dispatch hook claude-wait`, the waiter, after `Stop` in `cwd`.
    fn waiter(&self, session: &str, cwd: &Path, most: u64) -> Waiter {
        self.hook(
            "claude-wait",
            &["--max-wait", &most.to_string()],
            session,
            cwd,
        )
    }

    /// `dispatch hook <runtime> <options>`, given `Stop` in `cwd`.
    fn hook(&self, runtime: &str, options: &[&str], session: &str, cwd: &Path) -> Waiter {
        let mut child = self
            .dispatch()
            .args(["hook", runtime])
            .args(options)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = stop(session, cwd, false, "done");
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        Waiter(Some(child))
    }

    /// The waiter `session` registered as its session's newest.
    fn registered(&self, session: &str) -> PathBuf {
        self.state.join("waiters").join(session)
    }

    /// A worktree the way `claude --worktree` makes one, with no session.
    fn worktree(&self, name: &str) -> PathBuf {
        let worktree = format!(".claude/worktrees/{name}");
        git(
            &self.root,
            &["worktree", "add", "--quiet", "-b", name, &worktree],
        );
        fs::canonicalize(self.root.join(worktree)).unwrap()
    }

    /// The Work in `worktree`, whose session alone takes what waits for it.
    fn work(&self, worktree: &Path) -> String {
        self.work_in(worktree).expect("Work in the worktree")
    }

    /// Mark `worktree` as holding Work the owner follows for catch-up, as
    /// the owner does for live Claude Code Work.
    fn follow(&self, worktree: &Path) {
        let record = self
            .state
            .join("catchup/work")
            .join(format!("{}.json", key(worktree)));
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        let text = serde_json::json!({"version": 1, "run_id": self.work(worktree), "asked": []});
        fs::write(record, text.to_string()).unwrap();
    }

    /// Leave an ask to catch up for the Work in `worktree`, as the owner does.
    fn ask(&self, worktree: &Path) {
        let catchup = self.state.join("catchup");
        fs::create_dir_all(catchup.join("delivered")).unwrap();
        let id = self.work(worktree);
        let ask = serde_json::json!({"version": 1, "run_id": id, "landings": [], "text": ASK});
        fs::write(
            catchup.join(format!("{}.json", key(worktree))),
            ask.to_string(),
        )
        .unwrap();
    }

    /// Leave `entries`, `(id, kind, text)`, in the inbox of the Work in
    /// `worktree`, as the owner and `dispatch mcp`'s `send` leave them.
    fn inbox(&self, worktree: &Path, entries: &[(&str, &str, &str)]) {
        let notes: Vec<Value> = entries
            .iter()
            .map(|(id, kind, text)| serde_json::json!({"id": id, "text": text, "kind": kind}))
            .collect();
        let id = self.work(worktree);
        let inbox = serde_json::json!({"version": 1, "run_id": id, "notes": notes});
        let directory = self.state.join("inbox");
        fs::create_dir_all(directory.join("delivered")).unwrap();
        let path = directory.join(format!("{}.json", key(worktree)));
        fs::write(path.with_extension("tmp"), inbox.to_string()).unwrap();
        fs::rename(path.with_extension("tmp"), path).unwrap();
    }

    /// The inboxes hooks took, by name.
    fn inbox_delivered(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.state.join("inbox/delivered"))
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
            .collect();
        names.sort();
        names
    }

    fn delivered(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.state.join("catchup/delivered"))
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
            .collect();
        names.sort();
        names
    }

    /// A worktree whose Claude Code session started, and its Work.
    fn session(&self, name: &str) -> (PathBuf, String) {
        let worktree = self.worktree(name);
        let reply = self.claude(&payload(&[
            ("session_id", name.into()),
            (
                "transcript_path",
                format!("/home/u/.claude/projects/p/{name}.jsonl").into(),
            ),
            ("cwd", worktree.to_str().unwrap().into()),
            ("hook_event_name", "SessionStart".into()),
            ("source", "startup".into()),
            ("model", "claude-opus-5-5".into()),
        ]));
        let id = reply["systemMessage"]
            .as_str()
            .and_then(|notice| notice.strip_prefix("Dispatch is tracking this worktree as Work "))
            .and_then(|rest| rest.split(';').next())
            .unwrap_or_else(|| panic!("not registered: {reply}"))
            .to_owned();
        (worktree, id)
    }

    fn events(&self, id: &str, kind: &str) -> Vec<Value> {
        let db = rusqlite::Connection::open(self.state.join("dispatch.db")).unwrap();
        let mut statement = db
            .prepare("SELECT payload_json FROM events WHERE run_id = ?1 AND event_type = ?2")
            .unwrap();
        statement
            .query_map([id, kind], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|payload| serde_json::from_str(&payload.unwrap()).unwrap())
            .collect()
    }

    fn run(&self, id: &str) -> Value {
        let path = self.state.join("runs").join(id).join("metadata.json");
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    /// The commit of the project's `landing`th recorded source, oldest first.
    fn recorded(&self, landing: usize) -> String {
        let sources = self
            .state
            .join("projects")
            .join(key(&self.root))
            .join("sources.json");
        let sources: Value = serde_json::from_slice(&fs::read(sources).unwrap()).unwrap();
        sources[landing]["commit"].as_str().unwrap().to_owned()
    }

    /// The owner's interaction view, once it has written one.
    fn view(&self) -> Option<Value> {
        fs::read_dir(self.state.join("watchers"))
            .ok()?
            .filter_map(|entry| Some(entry.ok()?.path()))
            .find(|path| path.to_string_lossy().ends_with(".interactions.json"))
            .and_then(|path| serde_json::from_slice(&fs::read(path).ok()?).ok())
    }

    /// Whether the owner's view lists `id` with the patch it finished with.
    fn lists_frozen(&self, id: &str) -> bool {
        let patch = fs::read(self.run(id)["candidates"][0]["diff_path"].as_str().unwrap()).unwrap();
        let digest = hex::encode(Sha256::digest(patch));
        self.view().is_some_and(|view| {
            view["participants"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["run_id"] == id && p["delta_sha256"] == digest.as_str())
        })
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = self.dispatch().arg("stop").output();
        let _ = self.reaper.kill();
        let _ = self.reaper.wait();
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(300);
    while !done() {
        assert!(Instant::now() < deadline, "never: {what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A waiter this test started, killed when the test ends if it has not
/// left by itself.
struct Waiter(Option<std::process::Child>);

impl Waiter {
    /// How it left, once it does.
    fn left(mut self) -> Output {
        let child = self.0.as_mut().unwrap();
        until("the waiter left", || child.try_wait().unwrap().is_some());
        self.0.take().unwrap().wait_with_output().unwrap()
    }

    fn waiting(&mut self) -> bool {
        self.0.as_mut().unwrap().try_wait().unwrap().is_none()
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

fn quiet(output: &Output) -> bool {
    output.status.code() == Some(0) && output.stdout.is_empty() && output.stderr.is_empty()
}

#[test]
fn the_waiter_wakes_its_session_with_an_ask_that_comes_while_it_waits() {
    let p = Project::new();
    let (worktree, _) = p.session("s1");
    p.follow(&worktree);
    let waiter = p.waiter("s1", &worktree.join("src"), 3_600);
    until("the waiter waits", || p.registered("s1").exists());
    p.ask(&worktree);
    let output = waiter.left();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stderr), format!("{ASK}\n"));
    assert!(output.stdout.is_empty(), "nothing on stdout");
    let delivered = p.delivered();
    assert!(
        delivered.len() == 1 && delivered[0].ends_with(".wake.json"),
        "{delivered:?}"
    );
}

/// Notes alone never wake an idle session; a message from an orchestrating
/// session does, and the notes waiting with it go with it, in order.
#[test]
fn the_waiter_wakes_its_session_for_a_message_after_the_notes_ahead_of_it() {
    let p = Project::new();
    let (worktree, _) = p.session("s1");
    p.follow(&worktree);
    let mut waiter = p.waiter("s1", &worktree, 3_600);
    until("the waiter waits", || p.registered("s1").exists());
    let note = ("n1", "note", "Work 01ABC (Claude Code) changed fn f.");
    p.inbox(&worktree, &[note]);
    // Long enough for a few looks: a shorter wait can only miss a wrong
    // wake, never fail this test.
    std::thread::sleep(Duration::from_secs(3));
    assert!(waiter.waiting(), "a note woke the session");
    let message = "Message from the orchestrating session (claude-code):\nRebase first.";
    // As the inbox holds them: the notes, then the messages.
    p.inbox(
        &worktree,
        &[note, ("n2", "note", "Two."), ("m1", "message", message)],
    );
    let output = waiter.left();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "nothing on stdout");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!("{}\nTwo.\n{message}\n", note.2)
    );
    assert_eq!(p.inbox_delivered().len(), 1);
    assert!(p.inbox_delivered()[0].ends_with(".wake.json"));
    assert!(p.delivered().is_empty(), "no ask");
}

/// A message that no longer fits after the notes ahead of it is the next
/// delivery's: the waiter wakes the session with the notes alone.
#[test]
fn a_waiter_wakes_with_the_notes_alone_when_the_message_does_not_fit_after_them() {
    let p = Project::new();
    let (worktree, _) = p.session("s1");
    p.follow(&worktree);
    let waiter = p.waiter("s1", &worktree, 3_600);
    until("the waiter waits", || p.registered("s1").exists());
    let note = "n".repeat(131);
    // The most a message from claude-code holds: 8,000 with its label.
    let label = "Message from the orchestrating session (claude-code):";
    let message = format!("{label}\n{}", "m".repeat(8_000 - label.len() - 1));
    p.inbox(
        &worktree,
        &[("n1", "note", &note), ("m1", "message", &message)],
    );
    let output = waiter.left();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stderr), format!("{note}\n"));
    // It took both; the owner puts the message back for the next one.
    let taken = p
        .state
        .join("inbox/delivered")
        .join(&p.inbox_delivered()[0]);
    let taken: Value = serde_json::from_slice(&fs::read(taken).unwrap()).unwrap();
    assert_eq!(taken["notes"].as_array().unwrap().len(), 2);
}

#[test]
fn a_waiter_steps_aside_for_a_newer_one_of_its_session_alone() {
    let p = Project::new();
    let ((worktree, _), (elsewhere, _)) = (p.session("s1"), p.session("s2"));
    p.follow(&worktree);
    p.follow(&elsewhere);
    let first = p.waiter("s1", &worktree, 3_600);
    until("the first waits", || p.registered("s1").exists());
    let mut other = p.waiter("s2", &elsewhere, 3_600);
    until("another session's waits", || p.registered("s2").exists());
    let before = fs::metadata(p.registered("s1"))
        .unwrap()
        .modified()
        .unwrap();
    let mut newer = p.waiter("s1", &worktree, 3_600);
    until("the newer waits", || {
        fs::metadata(p.registered("s1")).is_ok_and(|m| m.modified().unwrap() != before)
    });
    assert!(quiet(&first.left()));
    assert!(newer.waiting() && other.waiting());
    // The newest delivers; the other session's waits on.
    p.ask(&worktree);
    assert_eq!(newer.left().status.code(), Some(2));
    assert!(other.waiting());
}

/// A process this test did not start, killed when the test ends unless it
/// was seen to be gone.
struct Orphan(u32, bool);

impl Orphan {
    fn alive(&self) -> bool {
        // SAFETY: signal zero only asks whether the process exists.
        unsafe { libc::kill(self.0 as i32, 0) == 0 }
    }
}

impl Drop for Orphan {
    fn drop(&mut self) {
        if !self.1 {
            // SAFETY: the pid was this test's waiter, not yet seen gone.
            unsafe { libc::kill(self.0 as i32, libc::SIGKILL) };
        }
    }
}

#[test]
fn a_waiter_leaves_when_the_session_that_started_it_is_gone() {
    let p = Project::new();
    let (worktree, _) = p.session("s1");
    p.follow(&worktree);
    let input = p._temp.path().join("stop.json");
    fs::write(&input, stop("s1", &worktree, false, "done")).unwrap();
    // A stand-in session: a shell that starts the waiter, waits until it
    // waits, five minutes at most, and ends.
    let output = Command::new("sh")
        .arg("-c")
        .arg(
            r#""$@" < "$INPUT" > /dev/null 2>&1 & echo $!
            i=0
            while [ ! -e "$REGISTERED" ]; do
                i=$((i+1)); [ "$i" -le 3000 ] || exit 1; sleep 0.1
            done"#,
        )
        .arg("sh")
        .arg(assert_cmd::cargo_bin!("dispatch"))
        .arg("--state-dir")
        .arg(&p.state)
        .args(["hook", "claude-wait", "--max-wait", "3600"])
        .env("INPUT", &input)
        .env("REGISTERED", p.registered("s1"))
        .output()
        .unwrap();
    let pid = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap();
    let mut orphan = Orphan(pid, false);
    assert!(
        output.status.success(),
        "the waiter never waited: {output:?}"
    );
    until("the waiter left with its session", || !orphan.alive());
    orphan.1 = true;
    // It left without taking an ask that came later.
    p.ask(&worktree);
    assert!(p.delivered().is_empty());
}

#[test]
fn a_waiter_leaves_at_once_with_nothing_to_wait_for_and_after_its_longest_wait() {
    let mut p = Project::new();
    let (worktree, _) = p.session("s1");
    p.ask(&worktree);
    // The owner keeps no record for this workspace: no Work to ask.
    assert!(quiet(&p.waiter("s1", &worktree, 3_600).left()));
    // The checkout itself never has Work.
    p.follow(&worktree);
    assert!(quiet(&p.waiter("s1", &p.root, 3_600).left()));
    assert!(!p.registered("s1").exists(), "nothing waited");
    // A project nobody watches.
    p.watched = None;
    assert!(quiet(&p.waiter("s1", &worktree, 3_600).left()));
    assert!(!p.registered("s1").exists());
    p.hold_watch();
    // Everything to wait for, but only two seconds to.
    fs::remove_file(
        p.state
            .join("catchup")
            .join(format!("{}.json", key(&worktree))),
    )
    .unwrap();
    let started = Instant::now();
    assert!(quiet(&p.waiter("s1", &worktree, 2).left()));
    assert!(started.elapsed() >= Duration::from_secs(2));
    assert!(p.registered("s1").exists(), "it waited");
}

/// A Dispatch that does not know a hook's runtime, as an older one does not
/// know `claude-wait`, refuses it with status 1: Claude Code wakes a session
/// only for a background hook's status 2.
#[test]
fn a_runtime_this_dispatch_does_not_know_wakes_no_session() {
    let p = Project::new();
    let (worktree, _) = p.session("s1");
    p.follow(&worktree);
    p.ask(&worktree);
    let output = p.hook("claude-later", &[], "s1", &worktree).left();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unknown agent runtime: claude-later"),
        "{stderr}"
    );
    assert!(output.stdout.is_empty());
    assert!(p.delivered().is_empty(), "the ask is still there");
}

#[test]
fn a_stop_of_any_size_delivers_the_ask() {
    let p = Project::new();
    let (worktree, _) = p.session("s1");
    p.ask(&worktree);
    let huge = stop("s1", &worktree, false, &"x".repeat(1024 * 1024));
    assert_eq!(
        p.claude(&huge),
        serde_json::json!({"decision": "block", "reason": ASK})
    );
    // Nothing more to ask: as before, too large to follow.
    let reply = p.claude(&huge);
    let message = reply["systemMessage"].as_str().unwrap_or_default();
    assert!(message.contains("could not track this session"), "{reply}");
}

#[test]
fn a_live_agent_is_asked_once_to_catch_up_merges_and_its_work_continues() {
    let mut p = Project::new();
    let (wa, a) = p.session("a");
    let (wb, b) = p.session("b");
    // A changes scale's signature; B adds a use of it.
    let changed = LIB.replace("scale(n: i32)", "scale(n: i32, by: i32)");
    fs::write(wa.join("src/lib.rs"), changed.replace("n * 2", "n * by")).unwrap();
    let report = "pub fn report() -> i32 {\n    crate::scale(3)\n}\n";
    fs::write(wb.join("src/report.rs"), report).unwrap();

    p.start_owner();
    until("the owner sees B use what A changes", || {
        p.view().is_some_and(|view| {
            view["edges"].as_array().unwrap().iter().any(|edge| {
                edge["interactions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|i| i["rule"] == "uses")
            })
        })
    });
    p.ok(&["finish", &a]);
    until("the owner lists A's frozen patch", || p.lists_frozen(&a));
    p.ok(&["accept", &a]);
    until("B is asked", || !p.events(&b, "catchup.written").is_empty());

    // The turn B ends is kept going, once, with the ask.
    let reply = p.claude(&stop("b", &wb, false, "Done."));
    assert_eq!(reply["decision"], "block", "{reply}");
    let reason = reply["reason"].as_str().unwrap();
    let sources = p
        .state
        .join("projects")
        .join(key(&p.root))
        .join("sources.json");
    let sources: Value = serde_json::from_slice(&fs::read(sources).unwrap()).unwrap();
    let commit = sources[0]["commit"].as_str().unwrap();
    let lines: Vec<&str> = reason.lines().collect();
    assert_eq!(lines.len(), 4, "{reason}");
    let short = short_id(&a, &[&b]);
    assert_eq!(
        lines[0],
        format!("Dispatch: Work {short} (Claude Code) landed a change this Work relies on.")
    );
    assert_eq!(
        lines[1],
        format!(
            "- scale (src/lib.rs), which this Work uses: {short} changed its signature, \
             pub fn scale(n: i32) -> i32 → pub fn scale(n: i32, by: i32) -> i32"
        )
    );
    assert_eq!(
        lines[2],
        format!(
            "These changes are in refs/dispatch/source (commit {}).",
            &commit[..8]
        )
    );
    // The command names the whole commit: Claude Code refuses to run one
    // that names the ref in a worktree.
    assert_eq!(
        lines[3],
        format!(
            "To catch up: commit your work, run git merge {commit}, update what uses them, and \
             run the project's checks. Dispatch asks once per landing."
        )
    );
    assert_eq!(p.claude(&stop("b", &wb, true, "Merged.")), Value::Null);
    assert_eq!(p.claude(&stop("b", &wb, false, "Done.")), Value::Null);

    // B does as asked: commits, merges the commit it was given, and updates
    // its use of scale.
    let given = lines[3]
        .split_once("run git merge ")
        .and_then(|(_, rest)| rest.split_once(','))
        .map(|(commit, _)| commit)
        .unwrap();
    git(&wb, &["add", "-A"]);
    git(&wb, &["commit", "--quiet", "-m", "report"]);
    git(&wb, &["merge", "--quiet", "--no-edit", given]);
    fs::write(
        wb.join("src/report.rs"),
        report.replace("scale(3)", "scale(3, 2)"),
    )
    .unwrap();
    git(
        &wb,
        &["commit", "--quiet", "-am", "report with the new scale"],
    );
    until("B's S0 moved to the landing", || {
        p.events(&b, "attach.s0_moved")
            .iter()
            .any(|moved| moved["landed_run"] == a.as_str())
    });
    until("B continues", || {
        p.run(&b)["coherence"]["validity"]["decision"] == "continue"
    });
    until("the ask is recorded as delivered", || {
        !p.events(&b, "catchup.delivered").is_empty()
    });
    p.stop_owner();
    let delivered = p.events(&b, "catchup.delivered");
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0]["via"], "stop");
    assert_eq!(delivered[0]["landings"], serde_json::json!([a]));
    assert_eq!(p.events(&b, "catchup.written").len(), 1, "once per landing");
    assert!(p.events(&b, "catchup.expired").is_empty());
}

/// The rows of `docs/queries/catchup-measured.sql`'s result set `name`, as
/// text.
fn measured(p: &Project, name: &str) -> Vec<Vec<String>> {
    use rusqlite::{fallible_iterator::FallibleIterator, types::Value as Cell};
    let db = rusqlite::Connection::open(p.state.join("dispatch.db")).unwrap();
    let queries = include_str!("../docs/queries/catchup-measured.sql");
    let mut batch = rusqlite::Batch::new(&db, queries);
    let mut found = Vec::new();
    while let Some(mut statement) = batch.next().unwrap() {
        let columns = statement.column_count();
        let rows = statement.query_map([], |row| {
            (0..columns)
                .map(|i| {
                    Ok(match row.get::<_, Cell>(i)? {
                        Cell::Null => "NULL".to_owned(),
                        Cell::Integer(n) => n.to_string(),
                        Cell::Text(text) => text,
                        other => panic!("unexpected {other:?}"),
                    })
                })
                .collect::<rusqlite::Result<Vec<String>>>()
        });
        let rows = rows.unwrap().map(Result::unwrap);
        found.extend(rows.filter(|row| row[0] == name));
    }
    found
}

/// B's verdict is the REFRESH it was when it merges as asked: the person
/// changed `scale` again after A's landing was recorded. The first verdict
/// after S0 moves is stored all the same, once, and `catchup_s0` gives it;
/// B is asked once.
#[test]
fn the_first_verdict_after_a_catch_up_merge_is_measured_though_it_holds() {
    let mut p = Project::new();
    let (wa, a) = p.session("a");
    let (wb, b) = p.session("b");
    let changed = LIB.replace("scale(n: i32)", "scale(n: i32, by: i32)");
    fs::write(wa.join("src/lib.rs"), changed.replace("n * 2", "n * by")).unwrap();
    let report = "pub fn report() -> i32 {\n    crate::scale(3)\n}\n";
    fs::write(wb.join("src/report.rs"), report).unwrap();

    p.start_owner();
    until("the owner lists B", || {
        p.view().is_some_and(|view| {
            let participants = view["participants"].as_array().unwrap();
            participants.iter().any(|p| p["run_id"] == b.as_str())
        })
    });
    p.ok(&["finish", &a]);
    until("the owner lists A's frozen patch", || p.lists_frozen(&a));
    p.ok(&["accept", &a]);
    until("B is asked", || !p.events(&b, "catchup.written").is_empty());
    let validity = |p: &Project| p.run(&b)["coherence"]["validity"].clone();
    until("B is stale", || validity(&p)["decision"] == "refresh");
    let landed = validity(&p)["world_digest"].clone();
    let lib = p.root.join("src/lib.rs");
    let again = fs::read_to_string(&lib)
        .unwrap()
        .replace("by: i32)", "by: i32, at: i32)");
    fs::write(&lib, again).unwrap();
    until("B is stale at the world the person changed", || {
        validity(&p)["world_digest"] != landed
    });
    let stale = validity(&p);

    let reply = p.claude(&stop("b", &wb, false, "Done."));
    assert_eq!(reply["decision"], "block", "{reply}");
    let reason = reply["reason"].as_str().unwrap();
    let given = reason
        .split_once("run git merge ")
        .and_then(|(_, rest)| rest.split_once(','))
        .map(|(commit, _)| commit.to_owned())
        .unwrap();
    git(&wb, &["add", "-A"]);
    git(&wb, &["commit", "--quiet", "-m", "report"]);
    git(&wb, &["merge", "--quiet", "--no-edit", &given]);
    until("the first verdict after B's S0 moved is measured", || {
        measured(&p, "catchup_s0")
            .iter()
            .any(|row| row[7] != "NULL")
    });
    until("the ask is recorded as delivered", || {
        !p.events(&b, "catchup.delivered").is_empty()
    });
    p.stop_owner();

    let rows = measured(&p, "catchup_s0");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row[1], b);
    assert_eq!(row[2], format!("[\"{a}\"]"));
    assert_eq!(row[3], "stop");
    assert_ne!(row[5], "NULL", "S0 moved");
    assert_eq!(row[7], "refresh");
    // The same REFRESH at the same world, for the same reason, worded from
    // the S0 it moved to.
    let now = validity(&p);
    for unchanged in ["decision", "world_digest"] {
        assert_eq!(now[unchanged], stale[unchanged], "{unchanged}");
    }
    let reasons = |validity: &Value| -> Vec<Value> {
        let reasons = validity["reasons"].as_array().unwrap().iter();
        reasons
            .map(|reason| serde_json::json!([reason["code"], reason["path"], reason["fact_id"]]))
            .collect()
    };
    assert_eq!(reasons(&now), reasons(&stale));
    assert_eq!(p.events(&b, "catchup.written").len(), 1, "once per landing");
    assert_eq!(p.events(&b, "catchup.delivered").len(), 1);
    let db = rusqlite::Connection::open(p.state.join("dispatch.db")).unwrap();
    let after: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM events AS verdict, events AS moved \
             WHERE moved.run_id = ?1 AND moved.event_type = 'attach.s0_moved' \
               AND verdict.run_id = ?1 AND verdict.id > moved.id \
               AND json_extract(verdict.payload_json, '$.coherence.decision') IS NOT NULL",
            [&b],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(after, 1, "stored once");
}

#[test]
fn a_hermes_agent_is_asked_once_at_its_first_verify_merges_and_its_work_continues() {
    let mut p = Project::new();
    // As Hermes does before it makes a worktree.
    fs::write(p.root.join(".gitignore"), ".claude/\n.worktrees/\n").unwrap();
    git(&p.root, &["commit", "--quiet", "-am", "ignore worktrees"]);
    let (wa, a) = p.session("a");
    let changed = LIB.replace("scale(n: i32)", "scale(n: i32, by: i32)");
    fs::write(wa.join("src/lib.rs"), changed.replace("n * 2", "n * by")).unwrap();
    p.start_owner();

    // B: `hermes chat --worktree` after watching began, its worktree locked
    // by its process (a stand-in), where it adds a use of scale.
    let hermes = Process(Command::new("sleep").arg("600").spawn().unwrap());
    let worktree = ".worktrees/hermes-0a1b2c3d";
    let branch = "hermes/hermes-0a1b2c3d";
    git(
        &p.root,
        &["worktree", "add", "--quiet", "-b", branch, worktree],
    );
    let lock = format!("hermes pid={}", hermes.0.id());
    git(&p.root, &["worktree", "lock", "--reason", &lock, worktree]);
    let wb = fs::canonicalize(p.root.join(worktree)).unwrap();
    until("the owner finds B", || p.work_in(&wb).is_some());
    let b = p.work_in(&wb).unwrap();
    let report = "pub fn report() -> i32 {\n    crate::scale(3)\n}\n";
    fs::write(wb.join("src/report.rs"), report).unwrap();
    until("the owner sees B use what A changes", || {
        p.view().is_some_and(|view| {
            view["edges"].as_array().unwrap().iter().any(|edge| {
                edge["interactions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|i| i["rule"] == "uses")
            })
        })
    });
    p.ok(&["finish", &a]);
    until("the owner lists A's frozen patch", || p.lists_frozen(&a));
    p.ok(&["accept", &a]);
    until("B is asked", || !p.events(&b, "catchup.written").is_empty());

    // A nudge after the turn's first is the person's: the ask waits. The
    // first, however long the turn's final response, keeps it going, once.
    let verify =
        |attempt, response: &str| p.hermes(&pre_verify(&p.root, &wb, attempt, response), &wb);
    assert_eq!(verify(1, "Done."), Value::Null);
    let reply = verify(0, &"x".repeat(1024 * 1024));
    assert_eq!(reply["action"], "continue", "{reply}");
    let message = reply["message"].as_str().unwrap();
    let lines: Vec<&str> = message.lines().collect();
    assert_eq!(lines.len(), 4, "{message}");
    assert_eq!(
        lines[0],
        format!(
            "Dispatch: Work {} (Claude Code) landed a change this Work relies on.",
            short_id(&a, &[&b])
        )
    );
    assert_eq!(verify(1, "Merged."), Value::Null);
    assert_eq!(verify(0, "Done."), Value::Null);
    until("the ask is recorded as delivered", || {
        !p.events(&b, "catchup.delivered").is_empty()
    });
    let status = p.ok(&["status", &b]);
    let asked = format!(
        "\nCatch-up\n  asked to catch up with {} at ",
        short_id(&a, &[&b])
    );
    assert!(status.contains(&asked), "{status}");

    // B does as asked: commits, merges the commit it was given, and updates
    // its use of scale.
    let given = lines[3]
        .split_once("run git merge ")
        .and_then(|(_, rest)| rest.split_once(','))
        .map(|(commit, _)| commit)
        .unwrap();
    git(&wb, &["add", "-A"]);
    git(&wb, &["commit", "--quiet", "-m", "report"]);
    git(&wb, &["merge", "--quiet", "--no-edit", given]);
    fs::write(
        wb.join("src/report.rs"),
        report.replace("scale(3)", "scale(3, 2)"),
    )
    .unwrap();
    git(
        &wb,
        &["commit", "--quiet", "-am", "report with the new scale"],
    );
    until("B's S0 moved to the landing", || {
        p.events(&b, "attach.s0_moved")
            .iter()
            .any(|moved| moved["landed_run"] == a.as_str())
    });
    until("B continues", || {
        p.run(&b)["coherence"]["validity"]["decision"] == "continue"
    });
    assert!(!p.ok(&["status", &b]).contains("Catch-up"), "followed");
    p.stop_owner();
    let delivered = p.events(&b, "catchup.delivered");
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0]["via"], "verify");
    assert_eq!(delivered[0]["landings"], serde_json::json!([a]));
    assert_eq!(p.events(&b, "catchup.written").len(), 1, "once per landing");
    assert!(p.events(&b, "catchup.expired").is_empty());
}

/// A stale result whose session ended in its worktree, and whose S0 moved
/// once: `check` says to resume the session there and merge the newest
/// recorded source, named by its whole commit. Done so, the session goes on
/// as new Work from the same S0, the result closes as superseded, and the
/// merge moves the new Work's S0: it continues, with no agent run again.
#[test]
fn a_stale_result_is_resumed_in_its_worktree_merges_and_continues() {
    let mut p = Project::new();
    let (wa, a) = p.session("a");
    let (wb, b) = p.session("b");
    let (wc, c) = p.session("c");
    let changed = LIB.replace("scale(n: i32)", "scale(n: i32, by: i32)");
    fs::write(wa.join("src/lib.rs"), changed.replace("n * 2", "n * by")).unwrap();
    let report = "pub fn report() -> i32 {\n    crate::scale(3)\n}\n";
    fs::write(wb.join("src/report.rs"), report).unwrap();
    fs::write(wc.join("src/notes.rs"), "pub const NOTE: i32 = 1;\n").unwrap();
    p.start_owner();

    // C lands first, and B merges it: B's S0 moves once.
    p.ok(&["finish", &c]);
    p.ok(&["accept", &c]);
    git(&wb, &["add", "-A"]);
    git(&wb, &["commit", "--quiet", "-m", "report"]);
    git(&wb, &["merge", "--quiet", "--no-edit", &p.recorded(0)]);
    until("B's S0 moved to C's landing", || {
        p.events(&b, "attach.s0_moved")
            .iter()
            .any(|moved| moved["landed_run"] == c.as_str())
    });
    // Then A lands a change to scale's signature, which B uses.
    p.ok(&["finish", &a]);
    p.ok(&["accept", &a]);
    let commit = p.recorded(1);
    resumed_merges_and_continues(&mut p, &wb, &b, &a, &commit);
}

/// The same with an S0 that never moved: the new Work keeps the time of the
/// S0 it goes on from, B's start, so A's landing, made after that and before
/// the resume, is newer than S0, and its merge moves S0.
#[test]
fn a_stale_result_whose_s0_never_moved_is_resumed_merges_and_continues() {
    let mut p = Project::new();
    let (wa, a) = p.session("a");
    let (wb, b) = p.session("b");
    let changed = LIB.replace("scale(n: i32)", "scale(n: i32, by: i32)");
    fs::write(wa.join("src/lib.rs"), changed.replace("n * 2", "n * by")).unwrap();
    let report = "pub fn report() -> i32 {\n    crate::scale(3)\n}\n";
    fs::write(wb.join("src/report.rs"), report).unwrap();
    git(&wb, &["add", "-A"]);
    git(&wb, &["commit", "--quiet", "-m", "report"]);
    p.start_owner();

    // A lands a change to scale's signature, which B uses.
    p.ok(&["finish", &a]);
    p.ok(&["accept", &a]);
    let commit = p.recorded(0);
    resumed_merges_and_continues(&mut p, &wb, &b, &a, &commit);
    assert!(
        p.run(&b)["baseline_history"].is_null(),
        "B's S0 never moved"
    );
}

/// When the resumed session undoes that merge, S0 moves back to the S0 it
/// went on from, with that S0's time, B's start: A's landing is newer than
/// it still, so a second merge moves S0 to it again, and the Work continues.
#[test]
fn an_undone_merge_moves_a_resumed_s0_back_to_its_time_and_a_new_merge_moves_it_again() {
    let mut p = Project::new();
    let (wa, a) = p.session("a");
    let (wb, b) = p.session("b");
    let changed = LIB.replace("scale(n: i32)", "scale(n: i32, by: i32)");
    fs::write(wa.join("src/lib.rs"), changed.replace("n * 2", "n * by")).unwrap();
    let report = "pub fn report() -> i32 {\n    crate::scale(3)\n}\n";
    fs::write(wb.join("src/report.rs"), report).unwrap();
    git(&wb, &["add", "-A"]);
    git(&wb, &["commit", "--quiet", "-m", "report"]);
    p.start_owner();
    p.ok(&["finish", &a]);
    p.ok(&["accept", &a]);
    let commit = p.recorded(0);
    resumed_merges_and_continues(&mut p, &wb, &b, &a, &commit);
    let new = p.run(&b)["outcome"]["closed"]["replacement"]
        .as_str()
        .unwrap()
        .to_owned();

    // The merge undone, S0 moves back to the S0 B began from, with B's time.
    p.start_owner();
    git(&wb, &["reset", "--quiet", "--hard", "HEAD~1"]);
    // On what the assertions read: the move's event is committed before its
    // metadata.json is written.
    until("the new Work's S0 moved back", || {
        !p.run(&new)["baseline_history"][1].is_null()
    });
    let back = &p.run(&new)["baseline_history"][1];
    assert_eq!(back["back"], true);
    assert_eq!(back["recorded_at"], p.run(&b)["created_at"]);
    until("the new Work is stale again", || {
        p.run(&new)["coherence"]["validity"]["decision"] == "refresh"
    });

    // A's landing is newer than that, so merged again it moves S0 to it.
    git(&wb, &["merge", "--quiet", "--no-edit", &commit]);
    until("the new Work's S0 moved to the landing again", || {
        let moves = p.events(&new, "attach.s0_moved");
        moves.len() > 2
            && moves
                .last()
                .is_some_and(|moved| moved["to"] == commit && moved["landed_run"] == a.as_str())
    });
    until("the new Work continues again", || {
        p.run(&new)["coherence"]["validity"]["decision"] == "continue"
    });
    p.stop_owner();
}

/// B's session ends in `wb`, its work committed, and B is finished stale
/// after A's landing at `commit`. `check` says to resume the session there
/// and merge `commit`, named in full, and accept's refusal says the same.
/// Done so, the session goes on as new Work from B's S0, B closes as
/// superseded by it, and the merge moves the new Work's S0 to A's landing:
/// it continues, with no agent run again.
fn resumed_merges_and_continues(p: &mut Project, wb: &Path, b: &str, a: &str, commit: &str) {
    let end = payload(&[
        ("session_id", "b".into()),
        (
            "transcript_path",
            "/home/u/.claude/projects/p/b.jsonl".into(),
        ),
        ("cwd", wb.to_str().unwrap().into()),
        ("hook_event_name", "SessionEnd".into()),
        ("reason", "prompt_input_exit".into()),
    ]);
    assert_eq!(p.claude(&end), Value::Null);
    until("B's session is recorded as ended", || {
        !p.run(b)["attachment"]["sessions"][0]["ended_at"].is_null()
    });
    p.ok(&["finish", b]);
    let check = p.ok(&["check", b]);
    assert!(check.contains("Coherence: REFRESH"), "{check}");
    let next = check
        .lines()
        .find(|line| line.starts_with("Next: "))
        .unwrap();
    assert_eq!(
        next,
        format!(
            "Next: resume its session in {}, then commit there and run git merge {commit}; the \
             session goes on as new Work from this Work's S0, and this Work closes as \
             superseded; Dispatch then moves that S0 and checks it again  (or dispatch reject {b})",
            wb.display()
        )
    );
    // Accept refuses it and names the same step.
    let refused = p.dispatch().args(["accept", b]).output().unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    let (step, _) = next["Next: ".len()..].split_once("  (or ").unwrap();
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(&format!("Next: {step} (or dispatch reject {b}).")),
        "{stderr}"
    );

    // Its session resumes there, and does as the step says.
    let resumed = p.claude(&payload(&[
        ("session_id", "b".into()),
        (
            "transcript_path",
            "/home/u/.claude/projects/p/b.jsonl".into(),
        ),
        ("cwd", wb.to_str().unwrap().into()),
        ("hook_event_name", "SessionStart".into()),
        ("source", "resume".into()),
        ("model", "claude-opus-5-5".into()),
    ]));
    let new = resumed["systemMessage"]
        .as_str()
        .and_then(|notice| notice.strip_prefix("Dispatch is tracking this worktree as Work "))
        .and_then(|rest| rest.split(';').next())
        .unwrap_or_else(|| panic!("not registered: {resumed}"))
        .to_owned();
    assert_ne!(new, b);
    until("B closes as superseded", || {
        p.run(b)["outcome"]["closed"]["reason"] == "superseded"
    });
    assert_eq!(p.run(b)["outcome"]["closed"]["replacement"], new.as_str());
    // Its work is committed already.
    git(wb, &["merge", "--quiet", "--no-edit", commit]);
    until("the new Work's S0 moved to the landing", || {
        p.events(&new, "attach.s0_moved")
            .iter()
            .any(|moved| moved["landed_run"] == a)
    });
    until("the new Work continues", || {
        p.run(&new)["coherence"]["validity"]["decision"] == "continue"
    });
    p.stop_owner();
}
