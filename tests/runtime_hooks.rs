//! `dispatch hook claude`: Claude Code's session hooks make Work appear by
//! themselves in a watched project. The payloads are the ones Claude Code
//! sends; the worktree sits where `claude --worktree` puts it, inside the
//! checkout under `.claude/worktrees/`.
#![cfg(unix)]

use std::{
    fs,
    io::Write,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
};

use serde_json::Value;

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
    worktree: PathBuf,
    state: PathBuf,
    reaper: Child,
}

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

impl Project {
    fn new(config: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "pub fn f() -> i32 {\n    1\n}\n").unwrap();
        fs::write(
            root.join("dispatch.yml"),
            format!("coherence:\n  poll_secs: 1\n{config}"),
        )
        .unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let worktree = root.join(".claude/worktrees/x");
        git(
            &root,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "worktree-x",
                ".claude/worktrees/x",
            ],
        );
        Self {
            root: fs::canonicalize(&root).unwrap(),
            worktree: fs::canonicalize(&worktree).unwrap(),
            state: temp.path().join("state"),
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

    fn watch(&self) {
        let output = self.dispatch(&["start"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Run the hook with raw input and return everything it did.
    fn hook_output(&self, input: &[u8]) -> Output {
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
        // The hook stops reading at its input bound, so writing an oversized
        // event may find the pipe closed; what it replies is what counts.
        if let Err(error) = child.stdin.take().unwrap().write_all(input) {
            assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe, "{error}");
        }
        child.wait_with_output().unwrap()
    }

    fn remove(&self) -> Output {
        self.hook_output(
            serde_json::json!({
                "hook_event_name": "WorktreeRemove", "session_id": "s1", "cwd": self.root,
                "worktree_path": self.worktree, "name": "x",
            })
            .to_string()
            .as_bytes(),
        )
    }

    fn run_dir(&self, id: &str) -> PathBuf {
        self.state.join("runs").join(id)
    }

    /// Run the hook with raw input; the hook itself must always succeed.
    fn hook_raw(&self, input: &[u8]) -> String {
        let output = self.hook_output(input);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn hook(&self, event: Value) -> String {
        self.hook_raw(event.to_string().as_bytes())
    }

    /// Wait until the owner has taken every mark a hook left for it: a
    /// session's end is recorded on its tick, not by the hook.
    fn marks_taken(&self) {
        let marks = self.state.join("marks");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        while fs::read_dir(&marks).is_ok_and(|mut entries| entries.next().is_some()) {
            assert!(
                std::time::Instant::now() < deadline,
                "the owner never took the marks"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    fn start(&self, session: &str, source: &str, cwd: &Path) -> String {
        self.hook(serde_json::json!({
            "hook_event_name": "SessionStart", "session_id": session, "source": source,
            "cwd": cwd, "transcript_path": "/dev/null", "model": "claude-sonnet-5",
        }))
    }

    fn runs(&self) -> Vec<Value> {
        let Ok(entries) = fs::read_dir(self.state.join("runs")) else {
            return Vec::new();
        };
        entries
            .map(|entry| {
                let path = entry.unwrap().path().join("metadata.json");
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
            })
            .collect()
    }

    fn only_run(&self) -> Value {
        let runs = self.runs();
        assert_eq!(runs.len(), 1, "{runs:?}");
        runs.into_iter().next().unwrap()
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
fn an_unwatched_project_is_never_touched() {
    let p = Project::new("");
    assert_eq!(p.start("s1", "startup", &p.worktree), "");
    assert!(p.runs().is_empty());
}

#[test]
fn a_session_in_the_checkout_itself_gets_a_notice_and_no_work() {
    let p = Project::new("");
    p.watch();
    let reply: Value = serde_json::from_str(&p.start("s1", "startup", &p.root)).unwrap();
    let notice = reply["systemMessage"].as_str().unwrap();
    assert!(notice.contains("directly in your checkout"), "{notice}");
    assert!(p.runs().is_empty());
}

#[test]
fn a_session_in_its_own_worktree_becomes_work_with_s0_before_its_edits() {
    let p = Project::new("checks:\n  verify: ['true']\n");
    p.watch();
    // The worktree as the session finds it is S0, uncommitted file and all.
    fs::write(p.worktree.join("before.txt"), "there before the session\n").unwrap();
    let reply = p.start("s1", "startup", &p.worktree.join("src"));
    assert!(reply.contains("tracking this worktree"), "{reply}");

    let run = p.only_run();
    let attachment = &run["attachment"];
    assert_eq!(run["mode"], "attached");
    assert_eq!(attachment["workspace"], p.worktree.to_str().unwrap());
    assert_eq!(attachment["integration_root"], p.root.to_str().unwrap());
    assert_eq!(attachment["workspace_owner"], "runtime");
    assert_eq!(attachment["confidence"], "full");
    assert!(attachment["provenance"]["workspace_at_start"]["commit"].is_string());
    assert_eq!(attachment["agent"], "claude");
    assert_eq!(attachment["sessions"][0]["session_id"], "s1");
    assert_eq!(attachment["sessions"][0]["model"], "claude-sonnet-5");
    assert_eq!(run["environment"]["unsafe_local"], false);

    // The session's own edit is Δ; what was there before it is not.
    fs::write(
        p.worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    let id = run["id"].as_str().unwrap();
    let refused = p.dispatch(&["finish", id]);
    assert!(
        !refused.status.success(),
        "checks need a person's authority"
    );
    let finish = p.dispatch(&["finish", id, "--allow-unsafe-local"]);
    assert!(
        finish.status.success(),
        "{}",
        String::from_utf8_lossy(&finish.stderr)
    );
    let patch = fs::read_to_string(p.state.join("runs").join(id).join("delta.patch")).unwrap();
    assert!(
        patch.contains("+    2") && !patch.contains("before.txt"),
        "{patch}"
    );
}

#[test]
fn repeated_and_later_sessions_land_on_one_work() {
    let p = Project::new("");
    p.watch();
    p.start("s1", "startup", &p.worktree);
    p.start("s1", "startup", &p.worktree);
    assert_eq!(p.start("s2", "resume", &p.worktree), "");
    p.hook(serde_json::json!({
        "hook_event_name": "SessionEnd", "session_id": "s1", "reason": "clear",
        "cwd": p.worktree,
    }));
    p.marks_taken();

    // The project view reads it as discovered work with no open session.
    let history = text(&p.dispatch(&["history"]));
    assert!(history.contains("discovered claude"), "{history}");
    let run = p.only_run();
    let sessions = run["attachment"]["sessions"].as_array().unwrap();
    let ids: Vec<&str> = sessions
        .iter()
        .map(|s| s["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["s1", "s2"]);
    assert_eq!(sessions[0]["end_reason"], "clear");
    assert!(sessions[1]["ended_at"].is_null());
    // An ended session does not end the Work.
    assert_eq!(run["outcome"]["lifecycle"], "working");
}

#[test]
fn a_resume_into_a_worktree_dispatch_has_not_seen_is_partial() {
    let p = Project::new("");
    p.watch();
    p.start("s9", "resume", &p.worktree);
    assert_eq!(p.only_run()["attachment"]["confidence"], "partial");
}

#[test]
fn malformed_hook_input_is_refused_whole_and_never_fails_the_session() {
    let p = Project::new("");
    p.watch();
    for reply in [
        p.start("../escape", "startup", &p.worktree),
        p.hook(serde_json::json!({
            "hook_event_name": "SessionStart", "session_id": "s1", "cwd": "relative/dir",
        })),
        p.hook_raw(&vec![b' '; 70 * 1024]),
        p.hook_raw(b"not json"),
    ] {
        assert!(reply.contains("could not track this session"), "{reply}");
    }
    assert!(p.runs().is_empty());
    // An event Dispatch does not use is silently ignored.
    let other = p.hook(serde_json::json!({
        "hook_event_name": "Stop", "session_id": "s1", "cwd": p.worktree,
    }));
    assert_eq!(other, "");
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn removing_the_worktree_keeps_its_exact_changes_before_the_hook_returns() {
    let p = Project::new("checks:\n  verify: ['test -f src/lib.rs']\n");
    p.watch();
    p.start("s1", "startup", &p.worktree);
    let id = p.only_run()["id"].as_str().unwrap().to_owned();
    fs::write(
        p.worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();

    let output = p.remove();
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("kept this worktree's changes"),
        "{}",
        text(&output)
    );
    // The commands it suggests work however many runs share a prefix.
    for command in [
        format!("dispatch finish {id}"),
        format!("dispatch close {id} --reason workspace-removed"),
    ] {
        assert!(text(&output).contains(&command), "{}", text(&output));
    }
    // Once the hook has returned, the exact Δ and the removal are durable.
    let patch = fs::read_to_string(p.run_dir(&id).join("delta.patch")).unwrap();
    assert!(patch.contains("+    2"), "{patch}");
    let run = p.only_run();
    assert_eq!(run["attachment"]["workspace_removed"]["exact"], true);
    assert_eq!(
        run["outcome"]["lifecycle"], "working",
        "removal does not end the work"
    );
    let status = text(&p.dispatch(&["status", &id]));
    assert!(status.contains("made by: the agent's runtime"), "{status}");
    assert!(status.contains("exact changes are kept"), "{status}");

    // Claude deletes it; the work is still finished and applied from what
    // was kept, its checks run in a workspace rebuilt from S0 and Δ.
    git(
        &p.root,
        &["worktree", "remove", "--force", ".claude/worktrees/x"],
    );
    let finish = p.dispatch(&["finish", &id, "--allow-unsafe-local"]);
    assert!(finish.status.success(), "{}", text(&finish));
    let run = p.only_run();
    assert_eq!(run["outcome"]["work_result"], "ready");
    assert_eq!(run["outcome"]["verification"], "passed");
    let accept = p.dispatch(&["accept", &id]);
    assert!(accept.status.success(), "{}", text(&accept));
    assert_eq!(
        fs::read_to_string(p.root.join("src/lib.rs")).unwrap(),
        "pub fn f() -> i32 {\n    2\n}\n"
    );
}

#[test]
fn a_removed_worktree_with_no_changes_closes() {
    let p = Project::new("");
    p.watch();
    p.start("s1", "startup", &p.worktree);
    let output = p.remove();
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("held no changes"),
        "{}",
        text(&output)
    );
    let run = p.only_run();
    assert_eq!(run["outcome"]["lifecycle"], "finished");
    assert_eq!(run["outcome"]["work_result"], "cancelled");
}

#[test]
fn when_the_changes_cannot_be_kept_the_removal_is_stopped() {
    use std::os::unix::fs::PermissionsExt;

    let p = Project::new("");
    p.watch();
    p.start("s1", "startup", &p.worktree);
    let id = p.only_run()["id"].as_str().unwrap().to_owned();
    fs::write(
        p.worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    let run_dir = p.run_dir(&id);
    fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o500)).unwrap();

    let output = p.remove();
    fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("stopped the removal"),
        "{}",
        text(&output)
    );
    assert!(p.worktree.join("src/lib.rs").is_file());
    assert!(p.only_run()["attachment"]["workspace_removed"].is_null());
}

#[test]
fn a_worktree_that_vanishes_unannounced_can_be_finished_from_last_seen_changes() {
    let p = Project::new("checks:\n  verify: ['test -f src/lib.rs && printf checked']\n");
    p.watch();
    p.start("s1", "startup", &p.worktree);
    let id = p.only_run()["id"].as_str().unwrap().to_owned();
    fs::write(
        p.worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    // Let the owner follow the edit, then delete the worktree behind its back.
    // The owner writes the Work's live patch only after it has taken the
    // patch it would keep as last seen, so that file says it has followed.
    let followed = p.run_dir(&id).join("delta-live.patch");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while !fs::read_to_string(&followed).is_ok_and(|patch| patch.contains("+    2")) {
        assert!(
            std::time::Instant::now() < deadline,
            "the owner never followed the edit"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    git(
        &p.root,
        &["worktree", "remove", "--force", ".claude/worktrees/x"],
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while p.only_run()["attachment"]["workspace_removed"].is_null() {
        assert!(
            std::time::Instant::now() < deadline,
            "the owner never noticed"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    assert_eq!(
        p.only_run()["attachment"]["workspace_removed"]["exact"],
        false
    );
    let last = fs::read_to_string(p.run_dir(&id).join("delta-last-seen.patch")).unwrap();
    assert!(last.contains("+    2"), "{last}");
    let waiting = text(&p.dispatch(&["status", &id]));
    assert!(
        waiting.contains("only the changes last seen were kept; finish them yourself"),
        "{waiting}"
    );
    let finish = p.dispatch(&["finish", &id, "--allow-unsafe-local"]);
    assert!(finish.status.success(), "{}", text(&finish));
    let run = p.only_run();
    let at = run["attachment"]["workspace_removed"]["last_seen_at"]
        .as_str()
        .expect("the patch capture time");
    let labelled = |output: Output| {
        assert!(output.status.success(), "{}", text(&output));
        let shown = text(&output);
        assert!(shown.contains("last seen") && shown.contains(at), "{shown}");
    };
    labelled(finish);
    labelled(p.dispatch(&["status", &id]));
    let status = p.dispatch(&["status", &id, "--json"]);
    assert!(status.status.success(), "{}", text(&status));
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(
        status["workspace_removed"],
        run["attachment"]["workspace_removed"]
    );
    labelled(p.dispatch(&["diff", &id]));
    fs::write(p.root.join("unrelated.txt"), "source moved\n").unwrap();
    labelled(p.dispatch(&["check", &id]));
    let checked = p.dispatch(&["check", &id, "--json"]);
    assert!(checked.status.success(), "{}", text(&checked));
    let checked: Value = serde_json::from_slice(&checked.stdout).unwrap();
    assert_eq!(
        checked["workspace_removed"],
        run["attachment"]["workspace_removed"]
    );
    let digest = checked["delta_digest"].as_str().unwrap();
    labelled(p.dispatch(&["accept", &id, "--expect", digest]));
    assert_eq!(run["outcome"]["lifecycle"], "finished");
    assert_eq!(run["outcome"]["review"], "pending");
    assert_eq!(p.only_run()["outcome"]["application"], "applied");
    assert!(
        fs::read_to_string(p.root.join("src/lib.rs"))
            .unwrap()
            .contains("    2")
    );
    // Lines written in full: the owner may be appending one as this reads.
    let events = fs::read_to_string(p.run_dir(&id).join("events.jsonl")).unwrap();
    let events: Vec<Value> = events
        .split_inclusive('\n')
        .filter_map(|line| line.strip_suffix('\n'))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        events
            .iter()
            .any(|event| event["event_type"] == "attach.finished"
                && event["payload"]["workspace_removed"]["last_seen_at"] == at)
    );
    assert!(
        events
            .iter()
            .any(|event| event["event_type"] == "coherence.merged_checks"
                && event["payload"]["by"] == "accept"),
        "{events:?}"
    );
}

/// Claude Code's `ExitWorktree` tool with `action: remove` deletes the worktree
/// without running `WorktreeRemove`; its `PreToolUse` is the last chance.
#[test]
fn leaving_a_worktree_by_removing_it_keeps_its_exact_changes() {
    let p = Project::new("");
    p.watch();
    p.start("s1", "startup", &p.worktree);
    let id = p.only_run()["id"].as_str().unwrap().to_owned();
    fs::write(
        p.worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    let tool = |name: &str, action: &str| {
        p.hook_output(
            serde_json::json!({
                "hook_event_name": "PreToolUse", "session_id": "s1", "cwd": p.worktree,
                "tool_name": name, "tool_input": {"action": action, "discard_changes": true},
            })
            .to_string()
            .as_bytes(),
        )
    };
    // Other tools, and leaving while keeping the worktree, change nothing.
    for output in [tool("Bash", "remove"), tool("ExitWorktree", "keep")] {
        assert!(output.status.success());
        assert!(output.stdout.is_empty(), "{}", text(&output));
    }
    assert!(p.only_run()["attachment"]["workspace_removed"].is_null());

    let output = tool("ExitWorktree", "remove");
    assert!(output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("kept this worktree's changes"),
        "{}",
        text(&output)
    );
    assert_eq!(
        p.only_run()["attachment"]["workspace_removed"]["exact"],
        true
    );
    let patch = fs::read_to_string(p.run_dir(&id).join("delta.patch")).unwrap();
    assert!(patch.contains("+    2"), "{patch}");
}

/// A resumed session reports the checkout before it re-enters its worktree,
/// so only a fresh start is told it works in the checkout.
#[test]
fn a_resumed_session_in_the_checkout_is_not_told_it_is_shared() {
    let p = Project::new("");
    p.watch();
    assert_eq!(p.start("s1", "resume", &p.root), "");
    assert!(p.runs().is_empty());
}

/// A person's `finish --allow-unsafe-local` is the authority the merged-tree
/// checks need at accept: discovered work must not be accepted on the file and
/// symbol analysis alone when the project moved under it.
#[test]
fn accepting_discovered_work_runs_its_checks_on_the_merged_tree() {
    let p = Project::new("checks:\n  verify: ['test ! -f forbidden.txt']\n");
    p.watch();
    p.start("s1", "startup", &p.worktree);
    let id = p.only_run()["id"].as_str().unwrap().to_owned();
    fs::write(
        p.worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    let finish = p.dispatch(&["finish", &id, "--allow-unsafe-local"]);
    assert!(finish.status.success(), "{}", text(&finish));
    assert_eq!(p.only_run()["outcome"]["verification"], "passed");

    // The project moves in a way only the merged tree's checks can see.
    fs::write(p.root.join("forbidden.txt"), "added by someone else\n").unwrap();
    let accept = p.dispatch(&["accept", &id]);
    assert!(
        !accept.status.success(),
        "accepted without its merged-tree checks"
    );
    assert!(
        text(&accept).contains("test ! -f forbidden.txt"),
        "{}",
        text(&accept)
    );
    assert_eq!(
        fs::read_to_string(p.root.join("src/lib.rs")).unwrap(),
        "pub fn f() -> i32 {\n    1\n}\n"
    );
}

/// The project owner holds a run's lock for a moment while it checks the
/// Work; a person's finish waits for it rather than failing.
#[test]
fn finish_waits_for_the_owner_to_let_go_of_the_run() {
    use std::os::fd::AsRawFd;

    let p = Project::new("");
    p.watch();
    p.start("s1", "startup", &p.worktree);
    let id = p.only_run()["id"].as_str().unwrap().to_owned();
    fs::write(
        p.worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(p.run_dir(&id).join(".operation.lock"))
        .unwrap();
    // Held elsewhere for longer than a refusal would take.
    let held = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
    assert_eq!(held, 0);
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        // Unlocked before it closes: a child another test's thread is
        // starting holds a copy of the descriptor until it execs.
        // SAFETY: unlocks only the descriptor this test locked.
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) };
        drop(lock);
    });
    let finish = p.dispatch(&["finish", &id]);
    release.join().unwrap();
    assert!(finish.status.success(), "{}", text(&finish));
    assert_eq!(p.only_run()["outcome"]["work_result"], "ready");
}

/// With the person's consent for exactly the project's checks, Work a runtime
/// registers may run them; a change to the checks voids that for new Work.
#[test]
fn consent_for_the_projects_checks_gives_discovered_work_its_authority() {
    let p = Project::new("checks:\n  verify: ['true']\n");
    p.watch();
    let state = dispatch::state::State::discover(Some(p.state.clone())).unwrap();
    dispatch::consent::grant(&state, &p.root).unwrap();
    p.start("s1", "startup", &p.worktree);
    let run = p.only_run();
    let id = run["id"].as_str().unwrap().to_owned();
    assert_eq!(run["environment"]["unsafe_local"], true);
    assert_eq!(
        run["attachment"]["capabilities"]["integrate"], false,
        "never auto-apply"
    );
    let db = rusqlite::Connection::open(p.state.join("dispatch.db")).unwrap();
    let by: String = db
        .query_row(
            "SELECT json_extract(payload_json, '$.by') FROM events WHERE run_id = ?1 AND event_type = 'attach.authorized'",
            [&id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(by, "project consent");

    // The checks change: new Work asks first, and the project says why.
    fs::write(
        p.root.join("dispatch.yml"),
        "coherence:\n  poll_secs: 1\nchecks:\n  verify: ['true', 'sh ./other.sh']\n",
    )
    .unwrap();
    git(
        &p.root,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "worktree-y",
            ".claude/worktrees/y",
        ],
    );
    let other = fs::canonicalize(p.root.join(".claude/worktrees/y")).unwrap();
    p.start("s2", "startup", &other);
    let second = p
        .runs()
        .into_iter()
        .find(|run| run["id"] != id.as_str())
        .unwrap();
    assert_eq!(second["environment"]["unsafe_local"], false);
    let status = text(&p.dispatch(&["status", &id]));
    assert!(status.contains("check consent no longer holds"), "{status}");
}

impl Project {
    fn consent(&self) {
        let state = dispatch::state::State::discover(Some(self.state.clone())).unwrap();
        dispatch::consent::grant(&state, &self.root).unwrap();
    }

    /// Wait for the owner to change the only run until `ready` holds.
    fn until(&self, what: &str, ready: impl Fn(&Value) -> bool) -> Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        loop {
            let run = self.only_run();
            if ready(&run) {
                return run;
            }
            assert!(std::time::Instant::now() < deadline, "never {what}: {run}");
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
}

#[test]
fn consented_work_is_verified_by_itself_when_its_worktree_is_removed() {
    let p = Project::new("checks:\n  verify: ['test -f src/lib.rs']\n");
    p.consent();
    p.watch();
    p.start("s1", "startup", &p.worktree);
    fs::write(
        p.worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    let removed = p.remove();
    assert!(removed.status.success());
    assert!(
        text(&removed).contains("will run the project's checks"),
        "{}",
        text(&removed)
    );
    let run = p.until("verified", |run| run["outcome"]["lifecycle"] == "finished");
    assert_eq!(run["outcome"]["work_result"], "ready", "{run}");
    assert_eq!(run["outcome"]["verification"], "passed", "{run}");
    assert_eq!(run["attachment"]["finish_reason"], "by_consent");
    // Review stays the person's: nothing was applied.
    assert_eq!(run["outcome"]["review"], "pending");
    assert_eq!(run["outcome"]["application"], "not_applied");
    assert_eq!(
        fs::read_to_string(p.root.join("src/lib.rs")).unwrap(),
        "pub fn f() -> i32 {\n    1\n}\n"
    );
}

#[test]
fn failing_checks_leave_consented_work_ready_with_its_failure() {
    let p = Project::new("checks:\n  verify: ['test ! -f src/lib.rs']\n");
    p.consent();
    p.watch();
    p.start("s1", "startup", &p.worktree);
    fs::write(
        p.worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    assert!(p.remove().status.success());
    let run = p.until("verified", |run| run["outcome"]["lifecycle"] == "finished");
    assert_eq!(run["outcome"]["verification"], "failed", "{run}");
}

#[test]
fn consent_voided_after_registration_leaves_the_work_waiting() {
    let p = Project::new("checks:\n  verify: ['true']\n");
    p.consent();
    p.watch();
    p.start("s1", "startup", &p.worktree);
    fs::write(
        p.worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    fs::write(
        p.root.join("dispatch.yml"),
        "coherence:\n  poll_secs: 1\nchecks:\n  verify: ['true', 'sh ./new.sh']\n",
    )
    .unwrap();
    assert!(p.remove().status.success());
    std::thread::sleep(std::time::Duration::from_secs(4));
    let run = p.only_run();
    assert_eq!(run["outcome"]["lifecycle"], "working", "{run}");
    assert_eq!(run["attachment"]["workspace_removed"]["exact"], true);
}

#[test]
fn an_empty_worktree_that_vanishes_unannounced_closes_with_no_changes() {
    let p = Project::new("");
    p.watch();
    p.start("s1", "startup", &p.worktree);
    // Let the owner follow it once, empty, then delete it behind its back.
    // The owner writes the Work's live patch only after it has taken the
    // patch it would keep as last seen, so that file says it has followed.
    let id = p.only_run()["id"].as_str().unwrap().to_owned();
    let followed = p.run_dir(&id).join("delta-live.patch");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while !followed.is_file() {
        assert!(
            std::time::Instant::now() < deadline,
            "the owner never followed the worktree"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    git(
        &p.root,
        &["worktree", "remove", "--force", ".claude/worktrees/x"],
    );
    let run = p.until("closed", |run| run["outcome"]["lifecycle"] == "finished");
    assert_eq!(run["outcome"]["work_result"], "cancelled", "{run}");
    assert_eq!(run["attachment"]["workspace_removed"]["exact"], false);
}

/// Unfinished Work whose worktree was removed waits for a person: rejecting it
/// is refused, as it has no result to judge, and names `close`, which closes
/// it with no review and keeps its exact changes in the run.
#[test]
fn closing_removed_work_keeps_its_changes_and_records_no_review() {
    let p = Project::new("");
    p.watch();
    p.start("s1", "startup", &p.worktree);
    let id = p.only_run()["id"].as_str().unwrap().to_owned();
    fs::write(
        p.worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    assert!(p.remove().status.success());
    let reject = p.dispatch(&["reject", &id]);
    assert!(!reject.status.success());
    assert!(
        text(&reject).contains(&format!("dispatch close {id} --reason workspace-removed")),
        "{}",
        text(&reject)
    );
    assert_eq!(p.only_run()["outcome"]["lifecycle"], "working");
    // `unfinished` does not describe Work whose workspace is gone.
    let wrong = p.dispatch(&["close", &id, "--reason", "unfinished"]);
    assert!(!wrong.status.success());
    assert!(
        text(&wrong).contains("it takes workspace-removed or superseded"),
        "{}",
        text(&wrong)
    );
    let close = p.dispatch(&[
        "close",
        &id,
        "--reason",
        "workspace-removed",
        "--explanation",
        "the session moved on",
    ]);
    assert!(close.status.success(), "{}", text(&close));
    assert!(
        text(&close).contains("its changes stay at"),
        "{}",
        text(&close)
    );
    let run = p.only_run();
    assert_eq!(run["outcome"]["lifecycle"], "finished");
    assert_eq!(run["outcome"]["work_result"], "cancelled");
    assert_eq!(run["outcome"]["closed"]["reason"], "workspace_removed");
    assert_eq!(
        run["outcome"]["closed"]["explanation"],
        "the session moved on"
    );
    assert_eq!(run["attempts"][0]["outcome"], "workspace_removed");
    let patch = fs::read_to_string(p.run_dir(&id).join("delta.patch")).unwrap();
    assert!(patch.contains("+    2"), "{patch}");
    let db = rusqlite::Connection::open(p.state.join("dispatch.db")).unwrap();
    let (closed, reviews, feedback): (i64, i64, i64) = db
        .query_row(
            "SELECT (SELECT COUNT(*) FROM events WHERE run_id = ?1 AND event_type = 'work.closed'),
                    (SELECT COUNT(*) FROM events WHERE run_id = ?1 AND event_type LIKE 'review.%'),
                    (SELECT COUNT(*) FROM goal_feedback_revisions WHERE run_id = ?1)",
            [&id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!((closed, reviews, feedback), (1, 0, 0));
    let status = text(&p.dispatch(&["status", &id]));
    assert!(
        status.contains("Closed           workspace removed"),
        "{status}"
    );
}

/// A session that ends leaves its Work open: `status` says so, and how to
/// finish, resume or close it. `/exit` and `/clear` finish nothing, and a
/// resumed session carries on with the same unsealed Work.
#[test]
fn an_ended_session_leaves_its_work_to_finish_resume_or_close() {
    let p = Project::new("");
    p.watch();
    p.start("s1", "startup", &p.worktree);
    let id = p.only_run()["id"].as_str().unwrap().to_owned();
    fs::write(
        p.worktree.join("src/lib.rs"),
        "pub fn f() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    let end = |reason: &str| {
        p.hook(serde_json::json!({
            "hook_event_name": "SessionEnd", "session_id": "s1", "reason": reason,
            "cwd": p.worktree,
        }));
        p.marks_taken();
    };
    end("prompt_input_exit");
    let status = text(&p.dispatch(&["status", &id]));
    assert!(status.contains("session ended — finish"), "{status}");
    for command in [
        format!("dispatch finish {id}"),
        format!("dispatch close {id} --reason unfinished"),
    ] {
        assert!(status.contains(&command), "{status}");
    }
    let run = p.only_run();
    assert_eq!(run["outcome"]["lifecycle"], "working");
    assert_eq!(
        fs::read_to_string(p.run_dir(&id).join("delta.patch")).unwrap(),
        "",
        "nothing is frozen at exit"
    );

    p.start("s1", "resume", &p.worktree);
    let status = text(&p.dispatch(&["status", &id]));
    assert!(!status.contains("session ended"), "{status}");
    end("clear");
    let run = p.only_run();
    assert_eq!(run["id"], id.as_str());
    assert_eq!(run["outcome"]["lifecycle"], "working");
    assert_eq!(run["attachment"]["sessions"].as_array().unwrap().len(), 2);
}

/// The session of `p4-payloads/` (Claude Code 2.1.296): `claude --worktree`.
const WORKTREE_SESSION: &str = "b3baca80-2977-4c5f-97bb-dee523191685";

impl Project {
    /// A `SessionStart` as Claude Code sends it for a session in `cwd`.
    fn claude_start(&self, session: &str, cwd: &Path) -> String {
        self.hook(serde_json::json!({
            "session_id": session,
            "transcript_path": format!("/dev/null/{session}.jsonl"),
            "cwd": cwd,
            "scratchpad_dir": format!("/tmp/scratch/{session}/scratchpad"),
            "hook_event_name": "SessionStart",
            "source": "startup",
            "model": "claude-opus-5-5",
        }))
    }

    /// The `SessionEnd` Claude Code sends when `/exit` keeps the worktree:
    /// `cwd` is the main checkout, not the worktree. Returns the reply once
    /// the owner has recorded the end.
    fn claude_exit(&self, session: &str) -> String {
        let reply = self.hook(serde_json::json!({
            "session_id": session,
            "transcript_path": format!("/dev/null/{session}.jsonl"),
            "cwd": self.root,
            "scratchpad_dir": format!("/tmp/scratch/{session}/scratchpad"),
            "prompt_id": "b5bbe6c2-793f-4d20-a19f-29ace51dc1ca",
            "hook_event_name": "SessionEnd",
            "reason": "prompt_input_exit",
        }));
        self.marks_taken();
        reply
    }

    fn session_ends(&self, id: &str) -> i64 {
        let db = rusqlite::Connection::open(self.state.join("dispatch.db")).unwrap();
        db.query_row(
            "SELECT COUNT(*) FROM events WHERE run_id = ?1 AND event_type = 'runtime.session_ended'",
            [id],
            |row| row.get(0),
        )
        .unwrap()
    }
}

/// What a session end may change: the Work's sessions and whether it is done.
fn sessions_and_lifecycle(run: &Value) -> (Value, Value) {
    (
        run["attachment"]["sessions"].clone(),
        run["outcome"]["lifecycle"].clone(),
    )
}

/// Claude Code reports a worktree session's end from the main checkout; it is
/// matched to its Work by session.
#[test]
fn a_worktree_sessions_end_reported_from_the_checkout_is_recorded_by_session() {
    let p = Project::new("");
    p.watch();
    let reply = p.claude_start(WORKTREE_SESSION, &p.worktree);
    assert!(reply.contains("tracking this worktree"), "{reply}");
    let id = p.only_run()["id"].as_str().unwrap().to_owned();

    assert_eq!(p.claude_exit(WORKTREE_SESSION), "");
    let run = p.only_run();
    let session = &run["attachment"]["sessions"][0];
    assert_eq!(session["session_id"], WORKTREE_SESSION);
    assert_eq!(session["end_reason"], "prompt_input_exit");
    assert!(session["ended_at"].is_string(), "{run}");
    assert_eq!(run["outcome"]["lifecycle"], "working");
    assert_eq!(p.session_ends(&id), 1);
    let status = text(&p.dispatch(&["status", &id]));
    assert!(status.contains("session ended — finish"), "{status}");
}

/// An end in the checkout that names no session Dispatch follows stays silent.
#[test]
fn an_end_in_the_checkout_for_an_unknown_session_changes_nothing() {
    let p = Project::new("");
    p.watch();
    p.claude_start(WORKTREE_SESSION, &p.worktree);
    let id = p.only_run()["id"].as_str().unwrap().to_owned();
    let before = sessions_and_lifecycle(&p.only_run());

    assert_eq!(p.claude_exit("4bfa5dad-bb42-4bf1-a0af-840400c8bb34"), "");
    assert_eq!(sessions_and_lifecycle(&p.only_run()), before);
    assert_eq!(p.session_ends(&id), 0);
}

/// A session that already ended, or Work already finished, is left as it is.
#[test]
fn an_end_for_an_ended_session_or_finished_work_changes_nothing() {
    let p = Project::new("");
    p.watch();
    p.claude_start(WORKTREE_SESSION, &p.worktree);
    let id = p.only_run()["id"].as_str().unwrap().to_owned();
    p.claude_exit(WORKTREE_SESSION);
    let ended = sessions_and_lifecycle(&p.only_run());
    assert_eq!(p.claude_exit(WORKTREE_SESSION), "");
    assert_eq!(sessions_and_lifecycle(&p.only_run()), ended);
    assert_eq!(p.session_ends(&id), 1);

    // Resumed, then finished while open: its end finds no unfinished Work.
    let resumed = p.hook(serde_json::json!({
        "hook_event_name": "SessionStart", "session_id": WORKTREE_SESSION,
        "source": "resume", "cwd": p.worktree,
    }));
    assert_eq!(resumed, "");
    let finish = p.dispatch(&["finish", &id]);
    assert!(finish.status.success(), "{}", text(&finish));
    let finished = p.only_run();
    assert_eq!(finished["outcome"]["lifecycle"], "finished");
    assert!(finished["attachment"]["sessions"][1]["ended_at"].is_null());
    let finished = sessions_and_lifecycle(&finished);
    assert_eq!(p.claude_exit(WORKTREE_SESSION), "");
    assert_eq!(sessions_and_lifecycle(&p.only_run()), finished);
    assert_eq!(p.session_ends(&id), 1);
}

impl Project {
    fn watcher_file(&self, suffix: &str) -> PathBuf {
        use sha2::Digest;
        let key = hex::encode(sha2::Sha256::digest(self.root.to_string_lossy().as_bytes()));
        self.state.join("watchers").join(format!("{key}.{suffix}"))
    }

    fn record(&self) -> Option<Value> {
        serde_json::from_slice(&fs::read(self.watcher_file("json")).ok()?).ok()
    }

    fn owner_pid(&self) -> Option<i32> {
        Some(self.record()?["identity"]["pid"].as_i64()? as i32)
    }

    /// A `SessionStart` in the worktree from a hook whose `PATH` is not the
    /// one `dispatch start` had, as Claude Code's or Hermes's would be.
    fn session_start_elsewhere(&self) -> Output {
        let mut child = Command::new(assert_cmd::cargo_bin!("dispatch"))
            .arg("--state-dir")
            .arg(&self.state)
            .args(["hook", "claude"])
            .env("DISPATCH_REGISTRATION_BUDGET_MS", "600000")
            .env("PATH", hook_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let event = serde_json::json!({
            "hook_event_name": "SessionStart", "session_id": "s1", "source": "startup",
            "cwd": self.worktree, "transcript_path": "/dev/null", "model": "claude-sonnet-5",
        });
        child
            .stdin
            .take()
            .unwrap()
            .write_all(event.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn kill_owner(&self) -> i32 {
        let pid = self.owner_pid().unwrap();
        // SAFETY: the owner this test started.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        wait_until("the owner to exit", || !alive(pid));
        pid
    }
}

/// The hook's `PATH`: this one, behind a directory of its own.
fn hook_path() -> String {
    format!("/nonexistent/hook-bin:{}", std::env::var("PATH").unwrap())
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only probes.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while !ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// A session starting while the project's owner is dead (killed, or the
/// machine rebooted) brings it back and is still registered. The hook says
/// only what it says in any watched project: the line about the owner goes
/// to the owner's log, since Claude adds `SessionStart` stdout to the model's
/// context. The owner runs with the environment `dispatch start` had, which
/// it records itself, not the hook's.
#[test]
fn a_session_start_brings_back_a_dead_owner_and_is_registered() {
    let p = Project::new("");
    p.watch();
    let path = std::env::var("PATH").unwrap();
    assert_eq!(p.record().unwrap()["environment"]["PATH"], path.as_str());
    let pid = p.kill_owner();

    let output = p.session_start_elsewhere();
    assert!(output.status.success(), "{}", text(&output));
    assert!(output.stderr.is_empty(), "{}", text(&output));
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    let id = p.only_run()["id"].as_str().unwrap().to_owned();
    assert_eq!(
        reply,
        serde_json::json!({"systemMessage": format!(
            "Dispatch is tracking this worktree as Work {id}; see it with dispatch watch."
        )})
    );

    wait_until("the owner to come back", || {
        p.owner_pid().is_some_and(|new| new != pid && alive(new))
    });
    assert_eq!(p.record().unwrap()["environment"]["PATH"], path.as_str());
    let log = fs::read_to_string(p.watcher_file("log")).unwrap();
    assert!(
        log.contains(&format!(
            "Watching {} again: its owner had stopped.",
            p.root.display()
        )),
        "{log}"
    );
    let status = text(&p.dispatch(&["status", &id]));
    assert!(
        status.contains("Project: watched in the background"),
        "{status}"
    );
}

/// After `dispatch stop` nothing comes back: the project is not watched.
#[test]
fn a_stopped_project_stays_unwatched() {
    let p = Project::new("");
    p.watch();
    assert!(p.dispatch(&["stop"]).status.success());
    assert_eq!(p.start("s1", "startup", &p.worktree), "");
    assert!(p.runs().is_empty());
    assert!(p.owner_pid().is_none());
}

/// A dead owner whose project's configuration no longer reads is not brought
/// back: the hook spawns nothing, says why in the owner's log, and replies as
/// in any project nobody watches. The record stays.
#[test]
fn a_session_start_spawns_no_owner_for_a_broken_configuration() {
    let p = Project::new("");
    p.watch();
    let pid = p.kill_owner();
    fs::write(p.root.join("dispatch.yml"), "coherence: [\n").unwrap();

    let output = p.session_start_elsewhere();
    assert!(output.status.success(), "{}", text(&output));
    assert!(output.stdout.is_empty(), "{}", text(&output));
    assert!(output.stderr.is_empty(), "{}", text(&output));
    assert!(p.runs().is_empty());
    assert_eq!(p.owner_pid(), Some(pid), "the record stays");
    let log = fs::read_to_string(p.watcher_file("log")).unwrap();
    let reason = log.lines().last().unwrap();
    assert!(
        reason.contains(&format!("Could not watch {} again: ", p.root.display())),
        "{log}"
    );
    assert!(reason.contains("dispatch.yml"), "{log}");
}
