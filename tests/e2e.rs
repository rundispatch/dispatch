use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use assert_cmd::cargo_bin_cmd;
use rusqlite::Connection;
use serde_json::Value;

#[test]
fn non_git_native_run_applies_safely_end_to_end() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("plain-source");
    let state = temp.path().join("dispatch-state");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("original.txt"), "unchanged baseline\n").unwrap();
    fs::write(
        source.join("dispatch.yml"),
        "execution:\n  timeout_secs: 600\nchecks:\n  verify:\n    - test -f dispatch-fake-good.txt || test -f dispatch-fake-bad.txt\n",
    )
    .unwrap();
    let run = |task: &str, agent: &str| {
        let output = cargo_bin_cmd!("dispatch")
            .args(["--state-dir"])
            .arg(&state)
            .arg("run")
            .arg(&source)
            .arg("--allow-unsafe-local")
            .args(["--task", task, "--agent", agent, "--json"])
            .assert()
            .success()
            .get_output()
            .clone();
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        result["run_id"].as_str().unwrap().to_owned()
    };

    let run_id = run("Make a deterministic candidate artifact.", "fake-good");
    // The work happened in an isolated copy; the source is untouched.
    assert_eq!(
        fs::read_to_string(source.join("original.txt")).unwrap(),
        "unchanged baseline\n"
    );
    assert!(!source.join("dispatch-fake-good.txt").exists());
    let metadata_path = state.join("runs").join(&run_id).join("metadata.json");
    let metadata: Value = serde_json::from_slice(&fs::read(&metadata_path).unwrap()).unwrap();
    assert_eq!(metadata["source_kind"], "directory");
    assert_eq!(metadata["outcome"]["work_result"], "ready");
    assert!(metadata["baseline_checks"].as_array().unwrap().is_empty());
    let candidate = &metadata["candidates"][0];
    assert_eq!(candidate["status"], "completed");
    assert_eq!(candidate["checks"][0]["status"], "passed");
    assert_eq!(candidate["diff_stats"]["files_changed"], 1);
    assert!(
        Path::new(candidate["workspace_path"].as_str().unwrap())
            .join("original.txt")
            .is_file()
    );
    assert!(Path::new(candidate["diff_path"].as_str().unwrap()).is_file());

    // A human accept applies the result and keeps the explanation verbatim.
    let explanation = "\nThe exact regression behavior is right.\nKeep this spacing verbatim.  \n";
    let explanation_path = temp.path().join("reasoning.txt");
    fs::write(&explanation_path, explanation).unwrap();
    cargo_bin_cmd!("dispatch")
        .args(["--state-dir"])
        .arg(&state)
        .args(["accept", &run_id, "--reason", "correctness"])
        .arg("--explanation-file")
        .arg(&explanation_path)
        .assert()
        .success();
    assert!(source.join("dispatch-fake-good.txt").is_file());
    assert_eq!(
        fs::read_to_string(source.join("original.txt")).unwrap(),
        "unchanged baseline\n"
    );
    let database = Connection::open(state.join("dispatch.db")).unwrap();
    let stored_explanation: String = database
        .query_row(
            "SELECT explanation FROM goal_feedback_revisions WHERE run_id = ?1",
            [&run_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored_explanation, explanation);

    // A later run snapshots the now-current source. A change that occupies
    // the result's own output afterwards makes it stale; nothing is applied.
    let second_run = run("Create another fake artifact.", "fake-bad");
    for name in ["dispatch-fake-good.txt", "dispatch-fake-bad.txt"] {
        fs::write(source.join(name), "user wrote this after the run\n").unwrap();
    }
    cargo_bin_cmd!("dispatch")
        .args(["--state-dir"])
        .arg(&state)
        .args(["accept", &second_run])
        .assert()
        .failure()
        .stderr(predicates::str::contains("this work is stale"));
    assert_eq!(
        fs::read_to_string(source.join("dispatch-fake-bad.txt")).unwrap(),
        "user wrote this after the run\n"
    );
}

#[cfg(unix)]
fn drain(mut pipe: impl std::io::Read + Send + 'static) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let _ = std::io::copy(&mut pipe, &mut std::io::sink());
    })
}

#[cfg(unix)]
#[test]
fn interrupt_cancels_children_and_persists_terminal_status() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let state = temp.path().join("state");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("input.txt"), "baseline\n").unwrap();
    fs::write(
        source.join("dispatch.yml"),
        "execution:\n  timeout_secs: 600\n",
    )
    .unwrap();

    let mut child = Command::new(assert_cmd::cargo_bin!("dispatch"))
        .args(["--state-dir"])
        .arg(&state)
        .arg("run")
        .arg(&source)
        .args([
            "--task",
            "Wait until interrupted.",
            "--agent",
            "fake-timeout",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Drained while waiting: a child blocked writing into a full pipe nobody
    // reads would never exit (pipes can be as small as 512 bytes).
    let drains = [
        drain(child.stdout.take().unwrap()),
        drain(child.stderr.take().unwrap()),
    ];

    let deadline = Instant::now() + Duration::from_secs(300);
    let metadata_path = loop {
        if let Some(path) = first_metadata_path(&state) {
            let metadata: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            if metadata["status"] == "running" {
                break path;
            }
        }
        assert!(
            Instant::now() < deadline,
            "run never reached running status"
        );
        thread::sleep(Duration::from_millis(20));
    };

    // SAFETY: this targets only the Dispatch child spawned by this test.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let exit_deadline = Instant::now() + Duration::from_secs(300);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= exit_deadline {
            let _ = child.kill();
            panic!("Dispatch did not exit after SIGINT");
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert!(!status.success());
    for drain in drains {
        drain.join().unwrap();
    }

    let metadata: Value = serde_json::from_slice(&fs::read(metadata_path).unwrap()).unwrap();
    // The native engine records a user interrupt as cancelled work.
    assert_eq!(metadata["execution"]["failure"], "cancelled");
    assert_eq!(metadata["outcome"]["lifecycle"], "finished");
    assert_eq!(metadata["outcome"]["work_result"], "cancelled");
    assert_eq!(metadata["outcome"]["verification"], "not_run");
    assert_eq!(metadata["candidates"][0]["status"], "cancelled");
    assert_eq!(metadata["attempts"][0]["outcome"], "cancelled");
}

fn first_metadata_path(state: &Path) -> Option<PathBuf> {
    fs::read_dir(state.join("runs"))
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("metadata.json"))
        .find(|path| path.is_file())
}

/// Runs `git` in `dir` as a person would, under a fixed identity and with
/// none of this machine's Git configuration.
fn person_git(dir: &Path, args: &[&str]) {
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
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A Git source at `temp/source` with one commit of `a.txt` and a
/// `dispatch.yml` whose one check is `check`, and `exclude` as its
/// `.git/info/exclude`.
fn git_source(temp: &Path, check: &str, exclude: &str) -> PathBuf {
    let source = temp.join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("a.txt"), "a\n").unwrap();
    fs::write(
        source.join("dispatch.yml"),
        format!("checks:\n  verify:\n    - {check}\n"),
    )
    .unwrap();
    person_git(&source, &["init", "--quiet"]);
    person_git(&source, &["add", "-A"]);
    person_git(&source, &["commit", "--quiet", "-m", "initial"]);
    fs::write(source.join(".git/info/exclude"), exclude).unwrap();
    source
}

/// The metadata of a native `fake-good` run of `source`, which succeeded.
fn fake_good_run(state: &Path, source: &Path) -> Value {
    let output = cargo_bin_cmd!("dispatch")
        .arg("--state-dir")
        .arg(state)
        .arg("run")
        .arg(source)
        .arg("--allow-unsafe-local")
        .args(["--task", "Write a file.", "--agent", "fake-good", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    let run_id = result["run_id"].as_str().unwrap();
    let metadata = state.join("runs").join(run_id).join("metadata.json");
    serde_json::from_slice(&fs::read(metadata).unwrap()).unwrap()
}

/// A file that only `.git/info/exclude` ignores, as Claude Code's own lines
/// there do, is in the candidate and ignored there as in the baseline: the
/// agent and its checks see it, and Δ does not hold it.
#[cfg(unix)]
#[test]
fn a_file_only_info_exclude_ignores_is_in_the_candidate_for_the_agent_and_checks() {
    let temp = tempfile::tempdir().unwrap();
    let source = git_source(
        temp.path(),
        "test \"$(cat local.txt)\" = abc",
        "/local.txt\n",
    );
    fs::write(source.join("local.txt"), "abc\n").unwrap();

    let metadata = fake_good_run(&temp.path().join("state"), &source);
    let candidate = &metadata["candidates"][0];
    assert_eq!(candidate["status"], "completed");
    assert_eq!(candidate["checks"][0]["status"], "passed");
    assert_eq!(
        candidate["diff_stats"]["changed_files"],
        serde_json::json!(["dispatch-fake-good.txt"])
    );
    let workspace = Path::new(candidate["workspace_path"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(workspace.join("local.txt")).unwrap(),
        "abc\n"
    );
}

/// Another worktree of the source inside it, under the `.claude/worktrees/`
/// its `info/exclude` ignores as Claude Code writes it, is in neither the
/// baseline nor the candidate, and stays as it was in the source.
#[cfg(unix)]
#[test]
fn an_ignored_worktree_inside_the_source_is_never_copied_into_a_run() {
    let temp = tempfile::tempdir().unwrap();
    let source = git_source(temp.path(), "test -f a.txt", "**/.claude/worktrees/\n");
    person_git(
        &source,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "wt",
            ".claude/worktrees/wt",
        ],
    );
    let worktree = source.join(".claude/worktrees/wt");
    fs::create_dir(worktree.join("target")).unwrap();
    fs::write(worktree.join("target/out.bin"), "build output\n").unwrap();

    let metadata = fake_good_run(&temp.path().join("state"), &source);
    let candidate = &metadata["candidates"][0];
    assert_eq!(candidate["status"], "completed");
    assert_eq!(candidate["checks"][0]["status"], "passed");
    for root in [&metadata["baseline_path"], &candidate["workspace_path"]] {
        let root = Path::new(root.as_str().unwrap());
        assert!(root.join("a.txt").is_file(), "{}", root.display());
        assert!(
            !root.join(".claude/worktrees/wt").exists(),
            "{}",
            root.display()
        );
    }
    assert!(worktree.join(".git").is_file());
    assert!(worktree.join("target/out.bin").is_file());
}
