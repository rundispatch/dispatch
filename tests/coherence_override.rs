//! `dispatch accept --despite-refresh`: a human may apply work the file and
//! symbol analysis refused, only with an explanation and only after the
//! project's checks pass on the merged tree. STOP, a patch that no longer
//! applies and a failing check are never overridable. The agent is a script
//! (run as the `cursor` harness) that adds `admin.py`, which calls
//! `auth.validate(token)`.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use assert_cmd::cargo_bin_cmd;
use serde_json::Value;

const ADMIN: &str =
    "from auth import validate\n\n\ndef require_admin(token):\n    return validate(token)\n";

/// Only `cp` ever writes `path`, so no child another test's thread is
/// forking holds it open for writing, which fails running it with ETXTBSY.
fn executable(path: &Path, text: &str) {
    let staged = path.with_extension("script");
    fs::write(&staged, text).unwrap();
    let copied = Command::new("cp").arg(&staged).arg(path).status().unwrap();
    assert!(copied.success());
    fs::remove_file(&staged).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Fixture {
    _temp: tempfile::TempDir,
    source: PathBuf,
    state: PathBuf,
    run_id: String,
}

impl Fixture {
    /// A ready result whose Δ adds `admin.py`. `checks` is the `checks:` block.
    fn new(checks: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let state = temp.path().join("state");
        fs::create_dir_all(&source).unwrap();
        fs::write(
            source.join("auth.py"),
            "def validate(token):\n    return token\n",
        )
        .unwrap();
        let agent = temp.path().join("agent");
        executable(
            &agent,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then printf 'fixture 1.0\\n'; exit 0; fi\ncat > admin.py <<'PY'\n{ADMIN}PY\nprintf '{{\"type\":\"result\",\"model\":\"fixture\"}}\\n'\n"
            ),
        );
        fs::write(
            source.join("dispatch.yml"),
            format!(
                "execution:\n  timeout_secs: 600\n{checks}harnesses:\n  cursor:\n    executable: \"{}\"\n",
                agent.display()
            ),
        )
        .unwrap();
        let output = cargo_bin_cmd!("dispatch")
            .arg("--state-dir")
            .arg(&state)
            .arg("run")
            .arg(&source)
            .args(["--task", "Add require_admin.", "--agent", "cursor"])
            .args(["--allow-unsafe-local", "--json"])
            .output()
            .unwrap();
        let result: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("run failed: {}", String::from_utf8_lossy(&output.stderr)));
        Self {
            _temp: temp,
            source,
            state,
            run_id: result["run_id"].as_str().unwrap().to_owned(),
        }
    }

    fn accept(&self, extra: &[&str]) -> Output {
        cargo_bin_cmd!("dispatch")
            .arg("--state-dir")
            .arg(&self.state)
            .args(["accept", &self.run_id])
            .args(extra)
            .output()
            .unwrap()
    }

    fn metadata(&self) -> Value {
        let path = self
            .state
            .join("runs")
            .join(&self.run_id)
            .join("metadata.json");
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn overridden_events(&self) -> Vec<Value> {
        let db = rusqlite::Connection::open(self.state.join("dispatch.db")).unwrap();
        let mut statement = db
            .prepare("SELECT payload_json FROM events WHERE run_id = ?1 AND event_type = 'coherence.overridden'")
            .unwrap();
        statement
            .query_map([&self.run_id], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|payload| serde_json::from_str(&payload.unwrap()).unwrap())
            .collect()
    }
}

// -B: Linux Python would otherwise write __pycache__ into the workspace, and
// that bytecode would become part of the patch (macOS's system Python caches
// bytecode elsewhere).
const IMPORT_CHECK: &str = "checks:\n  verify:\n    - python3 -B -c 'import admin'\n";

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_human_can_apply_an_analysis_refresh_with_an_explanation_after_checks_pass() {
    let f = Fixture::new(IMPORT_CHECK);
    // `validate` gains a required parameter: the call in admin.py is broken
    // by the analysis, yet importing admin still works.
    fs::write(
        f.source.join("auth.py"),
        "def validate(token, ctx):\n    return token\n",
    )
    .unwrap();

    let refused = f.accept(&[]);
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("def validate(token): => def validate(token, ctx):"),
        "{}",
        stderr(&refused)
    );
    assert!(!f.source.join("admin.py").exists());

    let unexplained = f.accept(&["--despite-refresh"]);
    assert!(!unexplained.status.success());
    assert!(
        stderr(&unexplained).contains("needs --explanation"),
        "{}",
        stderr(&unexplained)
    );
    assert!(!f.source.join("admin.py").exists());

    let why =
        "the router always passes ctx by keyword; this call site is updated in the next change";
    let overridden = f.accept(&["--despite-refresh", "--explanation", why]);
    assert!(overridden.status.success(), "{}", stderr(&overridden));
    assert_eq!(
        fs::read_to_string(f.source.join("admin.py")).unwrap(),
        ADMIN
    );

    let metadata = f.metadata();
    assert_eq!(metadata["outcome"]["application"], "applied");
    assert_eq!(metadata["outcome"]["applied_by"], "human");
    assert_eq!(metadata["outcome"]["review"], "accepted");
    assert_eq!(metadata["coherence"]["overridden"]["decision"], "refresh");
    assert_eq!(metadata["coherence"]["validity"]["analysis"], "integration");
    let events = f.overridden_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["explanation"], why);
    assert_eq!(events[0]["coherence"]["reasons"][0]["code"], "fact_broken");
    let history = cargo_bin_cmd!("dispatch")
        .arg("--state-dir")
        .arg(&f.state)
        .arg("history")
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&history.stdout).contains("overridden"),
        "{}",
        String::from_utf8_lossy(&history.stdout)
    );
}

#[test]
fn a_failing_check_on_the_merged_tree_refuses_the_override() {
    let f = Fixture::new(IMPORT_CHECK);
    // `validate` is gone: the analysis says fact_missing, and importing admin
    // fails on the merged tree.
    fs::write(
        f.source.join("auth.py"),
        "def check(token):\n    return token\n",
    )
    .unwrap();

    let output = f.accept(&["--despite-refresh", "--explanation", "I checked"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("python3 -B -c 'import admin'` failed"),
        "{}",
        stderr(&output)
    );
    assert!(
        stderr(&output)
            .contains("it needs the checks to pass on the merged tree, and they did not")
            && !stderr(&output).contains("cannot be overridden"),
        "{}",
        stderr(&output)
    );
    assert!(!f.source.join("admin.py").exists());
    assert_eq!(f.metadata()["outcome"]["review"], "pending");
    assert!(f.overridden_events().is_empty());
}

#[test]
fn stop_is_never_overridable() {
    let f = Fixture::new(IMPORT_CHECK);
    fs::write(f.source.join("admin.py"), ADMIN).unwrap();

    let output = f.accept(&["--despite-refresh", "--explanation", "I checked"]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("STOP"), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("cannot be overridden"),
        "{}",
        stderr(&output)
    );
    assert!(f.overridden_events().is_empty());
}

#[test]
fn an_override_without_checks_to_run_is_refused() {
    let f = Fixture::new("");
    fs::write(
        f.source.join("auth.py"),
        "def validate(token, ctx):\n    return token\n",
    )
    .unwrap();

    let output = f.accept(&["--despite-refresh", "--explanation", "I checked"]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("none ran"), "{}", stderr(&output));
    assert!(!f.source.join("admin.py").exists());
    assert!(f.overridden_events().is_empty());
}

/// `validate`, then `three`, whose comment is context for the work's edit of
/// its body.
const LIB: &str = "pub fn validate(token: &str) -> bool {\n    !token.is_empty()\n}\n\n\
                   pub fn one() -> i32 {\n    1\n}\n\n// three\npub fn three() -> i32 {\n    3\n}\n";

/// `sh <script> <dir>`: one more run in `<dir>/count`, and a copy of the
/// `src/lib.rs` it saw as `<dir>/seen-<run>.rs`.
const RECORD: &str = "n=$(cat \"$1/count\" 2>/dev/null || echo 0); n=$((n+1)); \
                      echo $n > \"$1/count\"; cp src/lib.rs \"$1/seen-$n.rs\"\n";

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=T", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

/// Attached Git Work whose Δ calls `validate` from `three`, after which the
/// root changes `three`'s comment and `validate`'s signature: REFRESH
/// `fact_broken`, with Δ merged 3-way from S0. `{record}` and `{root}` in
/// `checks` are the recording check and the root.
struct ThreeWay {
    _temp: tempfile::TempDir,
    root: PathBuf,
    state: PathBuf,
    seen: PathBuf,
    id: String,
}

impl ThreeWay {
    fn new(checks: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let (root, state, seen) = (base.join("root"), base.join("state"), base.join("seen"));
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir(&seen).unwrap();
        fs::write(base.join("record.sh"), RECORD).unwrap();
        let record = format!("sh {} {}", base.join("record.sh").display(), seen.display());
        fs::write(root.join("src/lib.rs"), LIB).unwrap();
        fs::write(
            root.join("dispatch.yml"),
            checks
                .replace("{record}", &record)
                .replace("{root}", &root.display().to_string()),
        )
        .unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let workspace = base.join("wt");
        git(
            &root,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "agent",
                workspace.to_str().unwrap(),
            ],
        );
        let mut f = Self {
            _temp: temp,
            root,
            state,
            seen,
            id: String::new(),
        };
        let attached = f.dispatch(&[
            "attach",
            "--workspace",
            workspace.to_str().unwrap(),
            "--root",
            f.root.to_str().unwrap(),
            "--allow-unsafe-local",
        ]);
        assert!(attached.status.success(), "{}", stderr(&attached));
        f.id = String::from_utf8_lossy(&attached.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("ATTACHED "))
            .expect("attach prints ATTACHED <id>")
            .to_owned();
        fs::write(
            workspace.join("src/lib.rs"),
            LIB.replace("    3\n", "    if validate(\"x\") { 30 } else { 3 }\n"),
        )
        .unwrap();
        let finished = f.dispatch(&["finish", &f.id]);
        assert!(finished.status.success(), "{}", stderr(&finished));
        fs::write(f.root.join("src/lib.rs"), Self::root_lib()).unwrap();
        git(&f.root, &["commit", "--quiet", "-am", "someone else"]);
        f
    }

    /// The root's `src/lib.rs`: a changed comment above `three`, and a
    /// required parameter on `validate`.
    fn root_lib() -> String {
        LIB.replace("// three\n", "// three, the last\n")
            .replace("(token: &str)", "(token: &str, strict: bool)")
    }

    fn dispatch(&self, args: &[&str]) -> Output {
        cargo_bin_cmd!("dispatch")
            .arg("--state-dir")
            .arg(&self.state)
            .current_dir(&self.root)
            .args(args)
            .output()
            .unwrap()
    }

    fn overridden(&self) -> Output {
        self.dispatch(&[
            "accept",
            &self.id,
            "--despite-refresh",
            "--explanation",
            "strict defaults to false at every call site",
        ])
    }

    fn metadata(&self) -> Value {
        let path = self.state.join("runs").join(&self.id).join("metadata.json");
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn lib(&self) -> String {
        fs::read_to_string(self.root.join("src/lib.rs")).unwrap()
    }
}

fn reason_codes(validity: &Value) -> Vec<&str> {
    validity["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|reason| reason["code"].as_str().unwrap())
        .collect()
}

/// A strong analysis REFRESH whose Δ merges 3-way from S0 may be overridden.
/// The merged checks run on the merge, and what lands is exactly the tree
/// they passed on; the REFRESH is kept for audit.
#[test]
fn an_overridden_refresh_merged_3_way_lands_the_tree_the_merged_checks_passed_on() {
    let f = ThreeWay::new("checks:\n  verify:\n    - {record}\n");
    let check = f.dispatch(&["check", &f.id, "--json"]);
    let check: Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(check["validity"]["decision"], "refresh", "{check}");
    assert_eq!(
        reason_codes(&check["validity"]),
        ["fact_broken", "merged_three_way"]
    );

    // The merged checks pass on the merge once; the override reuses that pass.
    let checked = f.dispatch(&["check", &f.id, "--merged"]);
    assert!(checked.status.success(), "{}", stderr(&checked));
    let count = || fs::read_to_string(f.seen.join("count")).unwrap();
    let passed = count();

    let landed = f.overridden();

    assert!(landed.status.success(), "{}", stderr(&landed));
    assert_eq!(count(), passed, "the pass was reused");
    let merged =
        ThreeWay::root_lib().replace("    3\n", "    if validate(\"x\") { 30 } else { 3 }\n");
    let seen = fs::read_to_string(f.seen.join(format!("seen-{}.rs", passed.trim()))).unwrap();
    assert_eq!(seen, merged);
    assert_eq!(f.lib(), merged);
    assert!(
        String::from_utf8_lossy(&landed.stdout).contains("Merged 3-way from S0; what landed:"),
        "{}",
        String::from_utf8_lossy(&landed.stdout)
    );
    let metadata = f.metadata();
    assert_eq!(metadata["outcome"]["application"], "applied");
    assert_eq!(metadata["outcome"]["review"], "accepted");
    assert_eq!(
        reason_codes(&metadata["coherence"]["overridden"]),
        ["fact_broken", "merged_three_way"]
    );
    assert_eq!(metadata["coherence"]["validity"]["analysis"], "integration");
    assert_eq!(
        reason_codes(&metadata["coherence"]["validity"]),
        ["merged_three_way"]
    );
}

/// No pass, no override: the merged checks failing, not running, or passing
/// on a source that moved before the landing leave the source and the review
/// as they were.
#[test]
fn an_override_merged_3_way_without_a_pass_on_the_tree_that_would_land_is_refused() {
    let moved = "n=$(cat {root}/moved.txt 2>/dev/null || echo 0); echo $((n+1)) > {root}/moved.txt";
    for (name, checks, said) in [
        (
            "failing",
            "checks:\n  verify:\n    - '! grep -q strict src/lib.rs'\n".to_owned(),
            "it needs the checks to pass on the merged tree, and they did not",
        ),
        (
            "skipped",
            "checks:\n  verify: ['true']\ncoherence:\n  integration_checks: false\n".to_owned(),
            "none ran",
        ),
        (
            // The checks themselves move the root after they read it.
            "a changed target",
            format!("checks:\n  verify:\n    - '{moved}'\n"),
            "which no longer matches the tree",
        ),
    ] {
        let f = ThreeWay::new(&checks);

        let refused = f.overridden();

        assert!(!refused.status.success(), "{name}");
        assert!(
            stderr(&refused).contains(said) && !stderr(&refused).contains("cannot be overridden"),
            "{name}: {}",
            stderr(&refused)
        );
        assert_eq!(f.lib(), ThreeWay::root_lib(), "{name}");
        let metadata = f.metadata();
        assert_eq!(metadata["outcome"]["review"], "pending", "{name}");
        assert_ne!(metadata["outcome"]["application"], "applied", "{name}");
        assert!(metadata["coherence"]["overridden"].is_null(), "{name}");
    }
}
