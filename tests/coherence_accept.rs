//! Acceptance against a source that moved after the run's snapshot: harmless
//! drift no longer blocks apply, invalidating drift still does, and strict mode
//! keeps the old any-drift refusal. Also what a bare accept off a terminal
//! shows, and what a landing, by a person or automatically, records of the
//! checks it landed on. Uses the built-in `fake-good` harness, which creates
//! one empty file, `dispatch-fake-good.txt`.
#![cfg(unix)]

use std::{
    fs,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

use assert_cmd::cargo_bin_cmd;
use dispatch::{
    orchestrator::{self, ApplyOutcome},
    state::State,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

struct Fixture {
    _temp: tempfile::TempDir,
    source: PathBuf,
    state: PathBuf,
    run_id: String,
}

impl Fixture {
    fn new(git: bool, extra_config: &str) -> Self {
        Self::launched(git, extra_config, 0)
    }

    /// A run whose own checks failed (`dispatch run` exits 3).
    fn failing(git: bool, extra_config: &str) -> Self {
        let fixture = Self::launched(git, extra_config, 3);
        assert_eq!(fixture.metadata()["outcome"]["verification"], "failed");
        fixture
    }

    fn launched(git: bool, extra_config: &str, exit: i32) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let state = temp.path().join("state");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("original.txt"), "baseline\n").unwrap();
        fs::write(
            source.join("dispatch.yml"),
            format!("execution:\n  timeout_secs: 600\n{extra_config}"),
        )
        .unwrap();
        if git {
            fs::write(source.join(".gitignore"), "target/\n").unwrap();
            for args in [
                &["init", "--quiet"][..],
                &["add", "-A"],
                &[
                    "-c",
                    "user.name=T",
                    "-c",
                    "user.email=t@t",
                    "commit",
                    "--quiet",
                    "-m",
                    "i",
                ],
            ] {
                assert!(
                    Command::new("git")
                        .arg("-C")
                        .arg(&source)
                        .args(args)
                        .status()
                        .unwrap()
                        .success()
                );
            }
        }
        let output = cargo_bin_cmd!("dispatch")
            .arg("--state-dir")
            .arg(&state)
            .arg("run")
            .arg(&source)
            .arg("--allow-unsafe-local")
            .args([
                "--task",
                "Create the fake artifact.",
                "--agent",
                "fake-good",
            ])
            .assert()
            .code(exit)
            .get_output()
            .clone();
        let run_id = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("RUN "))
            .expect("run output includes an ID")
            .to_owned();
        Self {
            _temp: temp,
            source,
            state,
            run_id,
        }
    }

    fn metadata(&self) -> Value {
        let path = self
            .state
            .join("runs")
            .join(&self.run_id)
            .join("metadata.json");
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    /// A refused accept records no human review: the review stays pending,
    /// with no review revision and no `review.accepted` event.
    fn assert_review_still_pending(&self) {
        assert_eq!(self.metadata()["outcome"]["review"], "pending");
        let db = rusqlite::Connection::open(self.state.join("dispatch.db")).unwrap();
        let count =
            |sql: &str| -> i64 { db.query_row(sql, [&self.run_id], |row| row.get(0)).unwrap() };
        assert_eq!(
            count("SELECT COUNT(*) FROM goal_feedback_revisions WHERE run_id = ?1"),
            0
        );
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM events WHERE run_id = ?1 AND event_type = 'review.accepted'"
            ),
            0
        );
    }

    /// Another run of the same task from the current source.
    fn another_run(&self) -> String {
        let output = cargo_bin_cmd!("dispatch")
            .arg("--state-dir")
            .arg(&self.state)
            .arg("run")
            .arg(&self.source)
            .arg("--allow-unsafe-local")
            .args([
                "--task",
                "Create the fake artifact.",
                "--agent",
                "fake-good",
            ])
            .assert()
            .success()
            .get_output()
            .clone();
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("RUN "))
            .expect("run output includes an ID")
            .to_owned()
    }

    fn apply(&self) -> assert_cmd::assert::Assert {
        cargo_bin_cmd!("dispatch")
            .arg("--state-dir")
            .arg(&self.state)
            .args(["accept", &self.run_id])
            .assert()
    }

    /// `dispatch <args>` in the source, with nothing on stdin and its output
    /// captured: off a terminal.
    fn dispatch(&self, args: &[&str]) -> Output {
        Command::new(assert_cmd::cargo_bin!("dispatch"))
            .arg("--state-dir")
            .arg(&self.state)
            .args(args)
            .current_dir(&self.source)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// `dispatch accept` naming no result, off a terminal.
    fn bare_accept(&self, extra: &[&str]) -> Output {
        self.dispatch(&[&["accept"][..], extra].concat())
    }

    /// Automatic application of the result, as an owner applies it.
    fn auto_apply(&self) -> ApplyOutcome {
        let state = State {
            root: self.state.clone(),
        };
        orchestrator::auto_apply(&state, &self.run_id).unwrap()
    }

    /// An edit of the source that nothing in the result relies on.
    fn move_source(&self) {
        fs::write(self.source.join("notes.txt"), "someone else's work\n").unwrap();
    }

    fn run_dir(&self) -> PathBuf {
        self.state.join("runs").join(&self.run_id)
    }

    /// The SHA-256 of the frozen Δ.
    fn delta(&self) -> String {
        let patch = self.metadata()["candidates"][0]["diff_path"].clone();
        hex::encode(Sha256::digest(fs::read(patch.as_str().unwrap()).unwrap()))
    }

    /// The payloads of the run's events of `kind`, in the order committed.
    fn of(&self, kind: &str) -> Vec<Value> {
        let db = rusqlite::Connection::open(self.state.join("dispatch.db")).unwrap();
        let mut statement = db
            .prepare(
                "SELECT payload_json FROM events WHERE run_id = ?1 AND event_type = ?2 ORDER BY id",
            )
            .unwrap();
        statement
            .query_map([&self.run_id, kind], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|payload| serde_json::from_str(&payload.unwrap()).unwrap())
            .collect()
    }

    fn event_count(&self) -> i64 {
        rusqlite::Connection::open(self.state.join("dispatch.db"))
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM events WHERE run_id = ?1",
                [&self.run_id],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// The run's only `result.applied`.
    fn applied(&self) -> Value {
        let applied = self.of("result.applied");
        assert_eq!(applied.len(), 1, "{applied:?}");
        applied[0].clone()
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn unrelated_source_edit_no_longer_blocks_apply() {
    let fixture = Fixture::new(false, "");
    fs::write(fixture.source.join("notes.txt"), "someone else's work\n").unwrap();
    fs::write(fixture.source.join("original.txt"), "edited elsewhere\n").unwrap();

    fixture.apply().success();

    assert!(fixture.source.join("dispatch-fake-good.txt").is_file());
    assert_eq!(
        fs::read_to_string(fixture.source.join("original.txt")).unwrap(),
        "edited elsewhere\n"
    );
    assert_eq!(fixture.metadata()["status"], "applied");
}

#[test]
fn ignored_build_output_is_not_drift() {
    let fixture = Fixture::new(true, "");
    fs::create_dir_all(fixture.source.join("target")).unwrap();
    fs::write(
        fixture.source.join("target/out.bin"),
        "built after the run\n",
    )
    .unwrap();

    fixture.apply().success();

    assert!(fixture.source.join("dispatch-fake-good.txt").is_file());
    assert_eq!(fixture.metadata()["status"], "applied");
}

#[test]
fn conflicting_source_change_blocks_apply_and_leaves_source_unchanged() {
    let fixture = Fixture::new(false, "");
    let occupied = fixture.source.join("dispatch-fake-good.txt");
    fs::write(&occupied, "someone else wrote this first\n").unwrap();

    let assert = fixture.apply().failure();

    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(stderr.contains("stale"), "unexpected error: {stderr}");
    assert_eq!(
        fs::read_to_string(&occupied).unwrap(),
        "someone else wrote this first\n"
    );
    let metadata = fixture.metadata();
    assert_ne!(metadata["status"], "applied");
    assert_eq!(
        metadata["outcome"]["application"],
        "blocked_by_source_drift"
    );
    assert_eq!(metadata["coherence"]["validity"]["decision"], "refresh");
    assert_eq!(
        metadata["coherence"]["validity"]["reasons"][0]["code"],
        "patch_conflict"
    );
    // The refusal names the file, says the merged checks never ran, and keeps
    // Git's whole complaint beside the run.
    let reason = &metadata["coherence"]["validity"]["reasons"][0];
    assert_eq!(reason["path"], "dispatch-fake-good.txt");
    assert!(
        reason["detail"]
            .as_str()
            .unwrap()
            .contains("patch-conflict.txt"),
        "{reason}"
    );
    let full = fs::read_to_string(
        fixture
            .state
            .join("runs")
            .join(&fixture.run_id)
            .join("patch-conflict.txt"),
    )
    .unwrap();
    assert!(
        full.contains("error: dispatch-fake-good.txt: already exists in working directory"),
        "{full}"
    );
    assert!(
        stderr.contains("Merged checks: not run — accept refuses REFRESH work before them"),
        "{stderr}"
    );
    fixture.assert_review_still_pending();
    // Still the latest pending result: a bare accept finds it again, and off
    // a terminal says why it cannot land, with no command.
    let bare = fixture.bare_accept(&[]);
    let (shown, said) = (self::stdout(&bare), self::stderr(&bare));
    assert!(!bare.status.success());
    assert!(
        shown.starts_with(&format!("{}  ", fixture.run_id))
            && shown.contains("  Coherence: REFRESH\n  patch_conflict: "),
        "{shown}"
    );
    assert!(
        said.contains("it cannot land now, so nothing was decided")
            && !said.contains("dispatch accept"),
        "{said}"
    );
    fixture.assert_review_still_pending();
}

#[test]
fn patch_already_present_in_source_stops() {
    let fixture = Fixture::new(false, "");
    fs::write(fixture.source.join("dispatch-fake-good.txt"), "").unwrap();

    let assert = fixture.apply().failure();

    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(stderr.contains("STOP"), "unexpected error: {stderr}");
    assert_eq!(
        fixture.metadata()["coherence"]["validity"]["decision"],
        "stop"
    );
    fixture.assert_review_still_pending();
}

#[test]
fn stop_names_the_run_that_already_landed_the_change() {
    let fixture = Fixture::new(false, "");
    let second = fixture.another_run();
    fixture.apply().success();

    let check = cargo_bin_cmd!("dispatch")
        .arg("--state-dir")
        .arg(&fixture.state)
        .args(["check", &second, "--json"])
        .output()
        .unwrap();
    let shown: Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(shown["validity"]["decision"], "stop", "{shown}");
    assert_eq!(shown["landed_by"], fixture.run_id.as_str(), "{shown}");

    let accept = cargo_bin_cmd!("dispatch")
        .arg("--state-dir")
        .arg(&fixture.state)
        .args(["accept", &second])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&accept.get_output().stderr).into_owned();
    assert!(
        stderr.contains(&format!("(landed by run {})", fixture.run_id)),
        "unexpected error: {stderr}"
    );
}

#[test]
fn strict_mode_keeps_the_any_drift_refusal() {
    let fixture = Fixture::new(false, "coherence:\n  accept: strict\n");
    fs::write(fixture.source.join("notes.txt"), "unrelated\n").unwrap();

    let assert = fixture.apply().failure();

    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        stderr.contains("source has changed since this run was created"),
        "unexpected error: {stderr}"
    );
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    assert!(
        stdout.contains("Merged checks: not run — accept is strict (coherence.accept: strict)"),
        "{stdout}"
    );
    assert!(!fixture.source.join("dispatch-fake-good.txt").exists());
    assert_eq!(
        fixture.metadata()["outcome"]["application"],
        "blocked_by_source_drift"
    );
    assert!(fixture.metadata()["coherence"].is_null());
}

/// A frozen configuration that cannot be read makes accept strict, and
/// accept says that is why the merged checks did not run.
#[test]
fn an_unreadable_configuration_makes_accept_strict_and_says_so() {
    let fixture = Fixture::new(false, "");
    fs::write(
        fixture
            .state
            .join("runs")
            .join(&fixture.run_id)
            .join("config.snapshot.yml"),
        "coherence: [not a map",
    )
    .unwrap();

    let assert = fixture.apply().success();

    let stdout = String::from_utf8_lossy(&assert.get_output().stdout).into_owned();
    assert!(
        stdout.contains(
            "Merged checks: not run — the run's frozen configuration cannot be read, so accept is strict"
        ),
        "{stdout}"
    );
    assert!(fixture.source.join("dispatch-fake-good.txt").is_file());
}

#[test]
fn unmoved_source_applies_exactly_as_before() {
    let fixture = Fixture::new(false, "");

    fixture.apply().success();

    assert!(fixture.source.join("dispatch-fake-good.txt").is_file());
    assert!(fixture.metadata()["coherence"].is_null());
    // A plain directory has no Git trees to observe.
    assert_eq!(
        fixture.applied()["trees"],
        serde_json::json!({"before": null, "expected": null, "after": null, "matches": null})
    );
}

/// Off a terminal, an accept that names neither a result nor a digest
/// decides nothing, with an override too: it names the only result, its
/// verdict and the command that lands it, records nothing and runs no merged
/// checks. A stale digest still decides nothing, and the digest alone still
/// accepts the only result.
#[test]
fn a_bare_accept_off_a_terminal_previews_the_only_result() {
    let fixture = Fixture::new(true, "checks:\n  verify: ['true']\n");
    fixture.move_source();
    let (id, events) = (&fixture.run_id, fixture.event_count());
    let digest = &fixture.delta()[..12];

    for extra in [&[][..], &["--despite-refresh", "--explanation", "it holds"]] {
        let preview = fixture.bare_accept(extra);
        assert!(!preview.status.success(), "{extra:?}");
        assert_eq!(
            stdout(&preview),
            format!("{id}  Create the fake artifact.\n  Coherence: CONTINUE\n"),
            "{extra:?}"
        );
        let said = stderr(&preview);
        assert!(
            said.contains(&format!(
                "nothing was decided: to land it, run dispatch accept {id} --expect {digest}\n"
            )),
            "{extra:?}: {said}"
        );
    }
    assert_eq!(fixture.event_count(), events, "the preview records nothing");
    assert!(!fixture.run_dir().join("coherence-checks").exists());
    assert!(!fixture.source.join("dispatch-fake-good.txt").exists());
    assert_eq!(fixture.metadata()["outcome"]["application"], "not_applied");
    fixture.assert_review_still_pending();

    let stale = fixture.dispatch(&["accept", "--expect", "000000000000"]);
    assert!(
        !stale.status.success() && stderr(&stale).contains("nothing was applied"),
        "{}",
        stderr(&stale)
    );
    fixture.assert_review_still_pending();
    let landed = fixture.dispatch(&["accept", "--expect", digest]);
    assert!(landed.status.success(), "{}", stderr(&landed));
    assert!(fixture.source.join("dispatch-fake-good.txt").is_file());
    assert_eq!(fixture.metadata()["outcome"]["review"], "accepted");
}

/// Strict accept, and a frozen configuration that cannot be read, land only
/// onto the source as it was fingerprinted when the Work began. There, a
/// result whose own checks failed is refused for them, without saying the
/// merged result is the Work's own tree; once the source changed, the
/// refusal is that change, whatever its checks did. Neither applies or
/// reviews anything, and the preview and the next step say the same.
#[test]
fn strict_accept_names_a_changed_source_before_the_works_own_checks() {
    const FAILS: &str = "checks:\n  verify: ['test ! -f dispatch-fake-good.txt']\n";
    for strict in [true, false] {
        let config = if strict {
            format!("{FAILS}coherence:\n  accept: strict\n")
        } else {
            FAILS.to_owned()
        };
        let fixture = Fixture::failing(true, &config);
        if !strict {
            fs::write(
                fixture.run_dir().join("config.snapshot.yml"),
                "coherence: [not a map",
            )
            .unwrap();
        }
        let id = &fixture.run_id;
        let unchanged = |case: &str| {
            assert!(
                !fixture.source.join("dispatch-fake-good.txt").exists(),
                "{case}"
            );
            assert_eq!(fixture.metadata()["outcome"]["review"], "pending", "{case}");
            assert!(fixture.of("result.applied").is_empty(), "{case}");
        };

        let refused = fixture.dispatch(&["accept", id]);
        let said = stderr(&refused);
        assert!(
            !refused.status.success()
                && said.contains(&format!(
                    "{id} was not applied: its own checks failed, and strict accept runs no merged checks in their place."
                ))
                && !said.contains("own tree"),
            "strict {strict}: {said}"
        );
        assert!(fixture.of("application.failed").is_empty(), "{said}");
        unchanged("unmoved");
        let step =
            format!("Next: dispatch show {id} for its checks' output, then dispatch reject {id}");
        let checked = stdout(&fixture.dispatch(&["check", id]));
        assert!(checked.contains(&step), "strict {strict}: {checked}");
        let preview = fixture.bare_accept(&[]);
        assert!(stdout(&preview).contains("\n  its own checks failed\n"));
        assert!(stderr(&preview).contains("it cannot land now"));

        fixture.move_source();
        let refused = fixture.dispatch(&["accept", id]);
        let said = stderr(&refused);
        assert!(
            !refused.status.success()
                && said.contains("source has changed since this run was created")
                && !said.contains("its own checks"),
            "strict {strict}: {said}"
        );
        assert_eq!(
            fixture.metadata()["outcome"]["application"],
            "blocked_by_source_drift"
        );
        unchanged("moved");
        let checked = stdout(&fixture.dispatch(&["check", id]));
        assert!(
            checked.contains(&format!("Next: dispatch refresh {id}")),
            "strict {strict}: {checked}"
        );
        let preview = stdout(&fixture.bare_accept(&[]));
        assert!(
            preview.contains(
                "\n  the source changed since the Work began, and accept is strict for it\n"
            ),
            "strict {strict}: {preview}"
        );
    }
}

/// Automatic application records the merged checks it runs as accept
/// records its own, by `auto_apply`, a pass and a reused pass alike, and its
/// `result.applied` names the proof it landed on: the tree they verified,
/// which is the tree the source was expected to become and became, as for a
/// person's accept of the same change.
#[test]
fn automatic_application_records_the_merged_checks_it_landed_on() {
    const CHECKS: &str = "checks:\n  verify: ['true']\n";
    let automatic = Fixture::new(true, CHECKS);
    automatic.move_source();
    assert!(matches!(
        automatic.auto_apply(),
        ApplyOutcome::Applied { .. }
    ));
    let ran = automatic.of("coherence.merged_checks");
    assert_eq!(ran.len(), 1, "{ran:?}");
    assert_eq!(ran[0]["by"], "auto_apply");
    assert_eq!(ran[0]["passed"], true);
    assert_eq!(ran[0]["delta_digest"], automatic.delta());
    let applied = automatic.applied();
    assert_eq!(applied["applied_by"], "auto_apply");
    assert_eq!(applied["delta_digest"], automatic.delta());
    assert_eq!(applied["gate"]["path"], "compatible");
    assert_eq!(
        applied["gate"]["checks"],
        serde_json::json!({
            "passed": true,
            "tree": ran[0]["tree_id"],
            "logs": ran[0]["logs"],
            "reused_run": null,
        })
    );
    assert!(applied["gate"].get("validity").is_none(), "{applied}");
    assert_eq!(applied["coherence"]["analysis"], "integration");
    let trees = &applied["trees"];
    assert_eq!(trees["expected"], ran[0]["tree_id"], "{trees}");
    assert_eq!(trees["after"], trees["expected"], "{trees}");
    assert_eq!(trees["matches"], true);
    assert_ne!(trees["before"], trees["after"]);

    // A person's accept of the same change on the same source records the
    // same trees.
    let human = Fixture::new(true, CHECKS);
    human.move_source();
    human.apply().success();
    let accepted = human.applied();
    assert!(accepted.get("applied_by").is_none(), "{accepted}");
    assert_eq!(accepted["trees"], applied["trees"]);
    assert_eq!(accepted["gate"]["checks"]["tree"], ran[0]["tree_id"]);

    // A pass of that tree already recorded runs nothing and is named.
    let reused = Fixture::new(true, CHECKS);
    reused.move_source();
    let checked = reused.dispatch(&["check", &reused.run_id, "--merged"]);
    assert!(checked.status.success(), "{}", stderr(&checked));
    assert!(matches!(reused.auto_apply(), ApplyOutcome::Applied { .. }));
    let ran = reused.of("coherence.merged_checks");
    assert_eq!(ran.len(), 1, "only check --merged ran them: {ran:?}");
    let reuses = reused.of("checks.reused");
    assert_eq!(reuses.len(), 1, "{reuses:?}");
    assert_eq!(reuses[0]["by"], "auto_apply");
    assert_eq!(reuses[0]["reused_run"], reused.run_id.as_str());
    let checks = &reused.applied()["gate"]["checks"];
    assert_eq!(checks["reused_run"], reused.run_id.as_str());
    assert_eq!(checks["tree"], ran[0]["tree_id"]);
    assert_eq!(checks["logs"], ran[0]["logs"]);
}

/// Merged checks that fail are recorded by `auto_apply` with their results,
/// and its refusal names them; checks that could not start record no run,
/// and the refusal says they did not pass while its verdict says why. The
/// source is unchanged either way.
#[test]
fn automatic_application_records_merged_checks_that_fail_or_cannot_run() {
    let failing = Fixture::new(true, "checks:\n  verify: ['test ! -f notes.txt']\n");
    failing.move_source();
    assert!(matches!(
        failing.auto_apply(),
        ApplyOutcome::Blocked { reason, .. } if reason == "verdict_refresh"
    ));
    let ran = failing.of("coherence.merged_checks");
    assert_eq!(ran.len(), 1, "{ran:?}");
    assert_eq!(ran[0]["by"], "auto_apply");
    assert_eq!(ran[0]["passed"], false);
    assert_eq!(ran[0]["results"][0]["status"], "failed");
    let blocked = &failing.of("auto_apply.blocked")[0];
    assert_eq!(
        blocked["checks"],
        serde_json::json!({
            "passed": false,
            "tree": ran[0]["tree_id"],
            "logs": ran[0]["logs"],
            "reused_run": null,
        })
    );
    assert_eq!(blocked["coherence"]["decision"], "refresh");

    let broken = Fixture::new(true, "checks:\n  verify: ['true']\n");
    broken.move_source();
    // Where the merged tree is built is not a directory.
    fs::write(broken.state.join("check-workspaces"), "").unwrap();
    assert!(matches!(
        broken.auto_apply(),
        ApplyOutcome::Blocked { reason, .. } if reason == "verdict_refresh"
    ));
    assert!(broken.of("coherence.merged_checks").is_empty());
    assert!(broken.of("checks.reused").is_empty());
    let blocked = &broken.of("auto_apply.blocked")[0];
    assert_eq!(blocked["checks"], serde_json::json!({"passed": false}));
    let reasons = blocked["coherence"]["reasons"].as_array().unwrap();
    assert!(
        reasons.iter().any(|reason| reason["detail"]
            .as_str()
            .unwrap()
            .starts_with("integration checks could not run")),
        "{blocked}"
    );
    for fixture in [&failing, &broken] {
        assert!(!fixture.source.join("dispatch-fake-good.txt").exists());
        assert!(fixture.of("result.applied").is_empty());
    }
}

/// On a source that has not moved since a launched run began, accept and
/// automatic application land by the fingerprint rules alone: no verdict and
/// no merged checks, and `result.applied` says what stands in for them, the
/// Work's own checks, on what is shown to be its own tree.
#[test]
fn an_unmoved_source_lands_on_the_works_own_checks() {
    for automatic in [false, true] {
        let fixture = Fixture::new(true, "checks:\n  verify: ['true']\n");
        if automatic {
            assert!(matches!(fixture.auto_apply(), ApplyOutcome::Applied { .. }));
        } else {
            fixture.apply().success();
        }
        let applied = fixture.applied();
        assert_eq!(
            applied["gate"],
            serde_json::json!({
                "path": "legacy",
                "checks": {
                    "skipped": "the source has not moved since the Work began, so the merged result is the Work's own tree",
                    "own_checks": "passed",
                    "own_tree": true,
                },
            }),
            "automatic {automatic}"
        );
        assert!(applied["coherence"].is_null());
        assert_eq!(applied["delta_digest"], fixture.delta());
        assert_eq!(applied["trees"]["matches"], true, "{applied}");
        assert!(fixture.of("coherence.merged_checks").is_empty());
    }
}
