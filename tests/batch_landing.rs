//! Batch landing: `dispatch accept` with no id, when two or more results of a
//! Git project wait for review. The fixture is a Git repository (`root`) with
//! real Rust declarations, so footprints, edges and verdicts are real; each
//! piece of Work is a linked worktree attached as foreign work that the test
//! edits directly, playing an agent Dispatch did not launch. The same fixture
//! covers what accept with no id does with one result, and what every kind of
//! landing records, read by `docs/queries/file-changed.sql`.
#![cfg(unix)]

use std::{
    fs,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde_json::Value;
use sha2::{Digest, Sha256};

const AUTH: &str = "pub fn validate(token: &str) -> bool {\n    let a = 1;\n    let b = 2;\n    \
let c = 3;\n    let d = 4;\n    let e = 5;\n    let f = 6;\n    let g = 7;\n    let h = 8;\n    \
!token.is_empty() && a + b + c + d + e + f + g + h > 0\n}\n\npub fn refresh(token: &str) -> String {\n    \
token.to_owned()\n}\n";
const SIGNATURE: (&str, &str) = (
    "validate(token: &str)",
    "validate(token: &str, strict: bool)",
);
const CALLER: &str = "pub fn serve() {}\n\npub fn login(t: &str) -> bool {\n    validate(t)\n}\n";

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
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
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
    temp: tempfile::TempDir,
    root: PathBuf,
    state: PathBuf,
    reaper: Child,
}

impl Project {
    /// `verify` is the root's `checks.verify`; `{root}` in a command is the
    /// test's temporary directory.
    fn new(verify: &[&str]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/auth.rs"), AUTH).unwrap();
        fs::write(root.join("src/api.rs"), "pub fn serve() {}\n").unwrap();
        fs::write(root.join("src/cli.rs"), "pub fn main() {}\n").unwrap();
        let commands = verify
            .iter()
            .map(|command| format!("    - {command:?}\n"))
            .collect::<String>();
        let checks = if verify.is_empty() {
            String::new()
        } else {
            format!("checks:\n  verify:\n{commands}")
        };
        fs::write(
            root.join("dispatch.yml"),
            format!("{checks}coherence:\n  poll_secs: 1\n"),
        )
        .unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        Self {
            root: fs::canonicalize(&root).unwrap(),
            state: temp.path().join("state"),
            reaper: reaper(temp.path()),
            temp,
        }
    }

    fn dispatch(&self, args: &[&str]) -> Output {
        Command::new(assert_cmd::cargo_bin!("dispatch"))
            .arg("--state-dir")
            .arg(&self.state)
            .args(args)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.dispatch(args);
        assert!(
            output.status.success(),
            "dispatch {args:?}: {}",
            text(&output)
        );
        stdout(&output)
    }

    fn fails(&self, args: &[&str]) -> Output {
        let output = self.dispatch(args);
        assert!(
            !output.status.success(),
            "dispatch {args:?}: {}",
            text(&output)
        );
        output
    }

    /// A linked worktree attached as foreign Work, not yet finished.
    fn attach(&self, name: &str, files: &[(&str, &str)]) -> String {
        let workspace = self.temp.path().join(name);
        git(
            &self.root,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                name,
                workspace.to_str().unwrap(),
            ],
        );
        let out = self.ok(&[
            "attach",
            "--workspace",
            workspace.to_str().unwrap(),
            "--agent",
            name,
            "--allow-unsafe-local",
        ]);
        for (path, contents) in files {
            fs::write(workspace.join(path), contents).unwrap();
        }
        out.lines()
            .find_map(|line| line.strip_prefix("ATTACHED "))
            .expect("attach prints ATTACHED <id>")
            .to_owned()
    }

    /// `attach`, then `finish`: a result waiting for review.
    fn work(&self, name: &str, files: &[(&str, &str)]) -> String {
        let id = self.attach(name, files);
        self.ok(&["finish", &id]);
        id
    }

    /// `dispatch accept` without a terminal: it proposes, decides nothing,
    /// and names the batch digest to accept.
    fn propose(&self) -> (String, String) {
        let output = self.fails(&["accept"]);
        let err = stderr(&output);
        assert!(err.contains("nothing was decided"), "{}", text(&output));
        let digest = err
            .split("dispatch accept --expect ")
            .nth(1)
            .expect("the command to accept the batch")
            .trim()
            .to_owned();
        (stdout(&output), digest)
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root.join(path)).unwrap_or_default()
    }

    fn run(&self, id: &str) -> Value {
        serde_json::from_slice(
            &fs::read(self.state.join("runs").join(id).join("metadata.json")).unwrap(),
        )
        .unwrap()
    }

    fn delta(&self, id: &str) -> String {
        hex::encode(Sha256::digest(
            fs::read(self.state.join("runs").join(id).join("delta.patch")).unwrap(),
        ))
    }

    /// Every event as (run id, kind, payload), in the order committed.
    fn events(&self) -> Vec<(String, String, Value)> {
        let db = rusqlite::Connection::open(self.state.join("dispatch.db")).unwrap();
        let mut statement = db
            .prepare("SELECT run_id, event_type, payload_json FROM events ORDER BY id")
            .unwrap();
        statement
            .query_map([], |row| {
                let payload: String = row.get(2)?;
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    serde_json::from_str(&payload).unwrap(),
                ))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn of(&self, kind: &str) -> Vec<(String, Value)> {
        self.events()
            .into_iter()
            .filter(|(_, event, _)| event == kind)
            .map(|(id, _, payload)| (id, payload))
            .collect()
    }

    /// The merged-check runs accept made, real or reused, as (run, payload).
    fn merged_runs(&self) -> Vec<(String, Value)> {
        self.of("coherence.merged_checks")
            .into_iter()
            .filter(|(_, payload)| payload["by"] == "accept")
            .collect()
    }

    fn source_commits(&self) -> Vec<String> {
        if git(&self.root, &["for-each-ref", "refs/dispatch/source"]).is_empty() {
            return Vec::new();
        }
        git(
            &self.root,
            &["reflog", "--format=%H", "refs/dispatch/source"],
        )
        .lines()
        .map(str::to_owned)
        .collect()
    }

    fn lock_is_free(&self, path: &Path) -> bool {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .unwrap();
        // SAFETY: the descriptor is open for the whole call.
        let free = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 };
        // Unlocked before it closes: a child another test's thread is
        // starting holds a copy of the descriptor until it execs.
        // SAFETY: unlocks only this probe's descriptor.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        free
    }

    fn source_lock(&self) -> PathBuf {
        let key = hex::encode(Sha256::digest(self.root.to_string_lossy().as_bytes()));
        self.state.join("locks").join(format!("source-{key}.lock"))
    }

    /// The only `result.applied` of `id`.
    fn applied(&self, id: &str) -> Value {
        let applied: Vec<Value> = self
            .of("result.applied")
            .into_iter()
            .filter(|(run, _)| run == id)
            .map(|(_, payload)| payload)
            .collect();
        assert_eq!(applied.len(), 1, "{id}: {applied:?}");
        applied[0].clone()
    }

    /// `docs/queries/file-changed.sql` on the state, read-only: each result
    /// set's rows, every value as text (`NULL` for SQL NULL).
    fn file_changed(&self) -> Vec<Vec<Vec<String>>> {
        use rusqlite::{Batch, OpenFlags, fallible_iterator::FallibleIterator, types::Value};
        let connection = rusqlite::Connection::open_with_flags(
            self.state.join("dispatch.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let mut batch = Batch::new(
            &connection,
            include_str!("../docs/queries/file-changed.sql"),
        );
        let mut sets = Vec::new();
        while let Some(mut statement) = batch.next().unwrap() {
            let columns = statement.column_count();
            let rows = statement
                .query_map([], |row| {
                    (0..columns)
                        .map(|i| {
                            Ok(match row.get::<_, Value>(i)? {
                                Value::Null => "NULL".to_owned(),
                                Value::Integer(n) => n.to_string(),
                                Value::Text(text) => text,
                                other => panic!("unexpected {other:?}"),
                            })
                        })
                        .collect::<rusqlite::Result<Vec<String>>>()
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            sets.push(rows);
        }
        sets
    }
}

/// `line`, as a row of the query: its values separated by whitespace.
fn row(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_owned).collect()
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = self.dispatch(&["stop"]);
        let _ = self.reaper.kill();
        let _ = self.reaper.wait();
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn text(output: &Output) -> String {
    format!("{}{}", stdout(output), stderr(output))
}

/// The proposal's line for its member at `position`, from 1, after
/// "  <position>. ": "<id>  Δ <12 hex>  <task>". Matched as a whole line
/// prefix, so no digest or id elsewhere in the output can stand in for it.
fn member(proposal: &str, position: usize) -> Option<&str> {
    let prefix = format!("  {position}. ");
    proposal.lines().find_map(|line| line.strip_prefix(&prefix))
}

/// The proposal's lines under the heading line `heading`, up to the next
/// line that is not indented; `None` without that heading.
fn section<'a>(proposal: &'a str, heading: &str) -> Option<Vec<&'a str>> {
    let mut lines = proposal.lines().skip_while(|line| *line != heading);
    lines.next()?;
    Some(lines.take_while(|line| line.starts_with(' ')).collect())
}

/// A changer and its user: the changer comes first though it finished last,
/// and the user is left out as REFRESH, judged against the changer.
#[test]
fn a_change_lands_before_what_uses_it_and_the_user_is_left_out() {
    let p = Project::new(&["true"]);
    let user = p.work("wt-user", &[("src/api.rs", CALLER)]);
    let changer = p.work(
        "wt-changer",
        &[("src/auth.rs", &AUTH.replacen(SIGNATURE.0, SIGNATURE.1, 1))],
    );

    let (proposal, digest) = p.propose();
    assert!(
        member(&proposal, 1).is_some_and(|line| line.starts_with(&format!("{changer}  Δ "))),
        "{proposal}"
    );
    assert!(member(&proposal, 2).is_none(), "{proposal}");
    // Why it comes first: before the user, named by a prefix of its id.
    let why = proposal
        .lines()
        .find_map(|line| line.strip_prefix("       before "))
        .and_then(|why| why.split_once(": "));
    assert!(
        why.is_some_and(|(who, what)| who.len() >= 8
            && user.starts_with(who)
            && what == "this Work changes the signature of validate (src/auth.rs), which it uses"),
        "{proposal}"
    );
    let left = section(&proposal, "Left out:").expect(&proposal);
    assert!(
        left.first()
            .is_some_and(|line| line.starts_with(&format!("  {user}  ")))
            && left
                .get(1)
                .is_some_and(|line| line.starts_with("       REFRESH: fact_broken: ")),
        "{proposal}"
    );

    p.ok(&["accept", "--expect", &digest]);
    assert!(p.read("src/auth.rs").contains(SIGNATURE.1));
    assert_eq!(p.read("src/api.rs"), "pub fn serve() {}\n");
    assert_eq!(p.run(&changer)["outcome"]["review"], "accepted");
    assert_eq!(p.run(&user)["outcome"]["review"], "pending");
    assert_eq!(p.run(&user)["outcome"]["application"], "not_applied");
}

/// Three independent results: one merged-check run on all of them, every
/// one applied as one patch, the verified blobs in the root, one commit in
/// `refs/dispatch/source` with an entry per member, and each member recorded
/// as a single accept records it, naming the batch.
#[test]
fn independent_results_land_together_on_one_check_run() {
    let p = Project::new(&["true", "test -f src/auth.rs"]);
    let files = [
        ("wt-a", "src/a.rs", "pub fn a() -> i32 {\n    1\n}\n"),
        ("wt-b", "src/b.rs", "pub fn b() -> i32 {\n    2\n}\n"),
        (
            "wt-c",
            "src/cli.rs",
            "pub fn main() {\n    println!(\"c\");\n}\n",
        ),
    ];
    let ids: Vec<String> = files
        .iter()
        .map(|(name, path, contents)| p.work(name, &[(path, contents)]))
        .collect();
    let head = git(&p.root, &["rev-parse", "HEAD"]);
    let index = fs::read(p.root.join(".git/index")).unwrap();

    let (proposal, digest) = p.propose();
    for (position, id) in ids.iter().enumerate() {
        let shown = format!("{id}  Δ {}  ", &p.delta(id)[..12]);
        assert!(
            member(&proposal, position + 1).is_some_and(|line| line.starts_with(&shown)),
            "{proposal}"
        );
    }
    assert!(member(&proposal, 4).is_none(), "{proposal}");
    let out = p.ok(&["accept", "--expect", &digest]);
    assert!(out.contains("Applied 3 results"), "{out}");

    for (_, path, contents) in &files {
        assert_eq!(p.read(path), *contents);
    }
    // Only the working tree changed: no commit, nothing staged.
    assert_eq!(git(&p.root, &["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read(p.root.join(".git/index")).unwrap(), index);

    let merged = p.merged_runs();
    assert_eq!(merged.len(), 1, "{merged:?}");
    assert_eq!(merged[0].0, ids[0]);
    assert_eq!(merged[0].1["passed"], true);
    assert!(merged[0].1["batch"].as_str().unwrap().starts_with(&digest));
    let reused = p.of("checks.reused");
    assert_eq!(
        reused.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        [&ids[1], &ids[2]]
    );
    for (id, payload) in &reused {
        assert_eq!(payload["reused_run"], ids[0].as_str());
        assert_eq!(payload["delta_digest"], p.delta(id));
        assert_eq!(payload["tree"], merged[0].1["tree_id"]);
    }
    for (id, payload) in p.of("batch.verified") {
        assert!(ids.contains(&id));
        assert_eq!(
            (payload["passed"].clone(), payload["runs"].clone()),
            (true.into(), 1.into())
        );
    }

    // One commit names the landing, for every member.
    let commits = p.source_commits();
    assert_eq!(commits.len(), 1, "{commits:?}");
    let key = hex::encode(Sha256::digest(p.root.to_string_lossy().as_bytes()));
    let sources: Value = serde_json::from_slice(
        &fs::read(p.state.join("projects").join(key).join("sources.json")).unwrap(),
    )
    .unwrap();
    let entries = sources.as_array().unwrap();
    assert_eq!(entries.len(), 3);
    for (entry, id) in entries.iter().zip(&ids) {
        assert_eq!(entry["landed_run"], id.as_str());
        assert_eq!(entry["commit"], commits[0].as_str());
    }

    // A fourth result, accepted on its own, is recorded the same way, but
    // for the batch.
    let single = p.work("wt-d", &[("src/d.rs", "pub fn d() {}\n")]);
    p.ok(&["accept", &single]);
    let landing_kinds = ["result.applied", "interaction.landed", "review.accepted"];
    let kinds = |id: &str| -> Vec<String> {
        p.events()
            .into_iter()
            .filter(|(run, kind, _)| run == id && landing_kinds.contains(&kind.as_str()))
            .map(|(_, kind, _)| kind)
            .collect()
    };
    let outcome = |id: &str| {
        let mut outcome = p.run(id)["outcome"].clone();
        outcome["phase"] = Value::Null;
        (outcome, p.run(id)["status"].clone())
    };
    for id in &ids {
        assert_eq!(kinds(id), kinds(&single), "{id}");
        assert_eq!(outcome(id), outcome(&single), "{id}");
    }
    // What landed instead of each Δ is the batch's one patch, as a 3-way
    // landing records its own.
    let batch_only = [
        "batch",
        "landed_patch",
        "landed_digest",
        "confirmed",
        "unconfirmed",
    ];
    for kind in landing_kinds {
        let single_keys: Vec<String> = p
            .of(kind)
            .into_iter()
            .find(|(id, _)| *id == single)
            .map(|(_, payload)| payload.as_object().unwrap().keys().cloned().collect())
            .unwrap();
        for (id, payload) in p.of(kind).into_iter().filter(|(id, _)| ids.contains(id)) {
            let mut keys: Vec<String> = payload.as_object().unwrap().keys().cloned().collect();
            assert!(
                payload["batch"].as_str().unwrap().starts_with(&digest),
                "{kind} {id}"
            );
            keys.retain(|key| !batch_only.contains(&key.as_str()));
            assert_eq!(keys, single_keys, "{kind} {id}");
        }
    }
    for (id, payload) in p.of("review.accepted") {
        assert_eq!(payload["delta_digest"], p.delta(&id));
    }

    // Each member records its own Δ and verdict, and the one landing: the
    // batch's patch, the run that checked all of it, and the source's tree
    // before and after, which is the tree that run checked.
    let landed = &p.of("batch.landed")[0].1;
    for id in &ids {
        let applied = p.applied(id);
        assert_eq!(applied["delta_digest"], p.delta(id));
        assert_eq!(applied["landed_patch"], landed["patch"]);
        assert_eq!(applied["landed_digest"], landed["patch_digest"]);
        assert_eq!(applied["gate"]["path"], "batch");
        assert_eq!(applied["gate"]["validity"]["decision"], "continue");
        assert_eq!(applied["gate"]["checks"]["tree"], merged[0].1["tree_id"]);
        assert_eq!(applied["gate"]["checks"]["logs"], merged[0].1["logs"]);
        let trees = &applied["trees"];
        assert_eq!(trees["expected"], merged[0].1["tree_id"], "{id}");
        assert_eq!(trees["after"], trees["expected"], "{id}");
        assert_eq!(trees["matches"], true, "{id}");
    }
    let sets = p.file_changed();
    assert_eq!(sets[0], Vec::<Vec<String>>::new(), "nothing to reconcile");
    let batch = landed["batch"].as_str().unwrap();
    let in_batch = |line: &[String]| line[2] == batch;
    assert_eq!(sets[1].iter().filter(|line| in_batch(line)).count(), 3);
    assert_eq!(
        sets[2].iter().find(|line| line[1] == batch),
        Some(&row(&format!(
            "file_changed_by_landing {batch} batch 3 0 0 exact {} 1",
            landed["patch_digest"].as_str().unwrap()
        )))
    );
    // landed_works, landings, with a hit, exact, lower bound, inapplicable,
    // unknown, trees that differ, trees not seen
    assert_eq!(sets[3], [row("file_changed_totals 4 2 0 2 0 0 0 0 0")]);
}

/// Two results that change the same declaration: the later one is left out,
/// judged against the first.
#[test]
fn of_two_results_that_edit_one_declaration_the_later_is_left_out() {
    let p = Project::new(&["true"]);
    let first = p.work(
        "wt-a",
        &[(
            "src/auth.rs",
            &AUTH.replacen("let a = 1;", "let a = 10;", 1),
        )],
    );
    let later = p.work(
        "wt-b",
        &[(
            "src/auth.rs",
            &AUTH.replacen("let h = 8;", "let h = 80;", 1),
        )],
    );

    let (proposal, digest) = p.propose();
    assert!(
        member(&proposal, 1).is_some_and(|line| line.starts_with(&format!("{first}  Δ ")))
            && member(&proposal, 2).is_none(),
        "{proposal}"
    );
    let left = section(&proposal, "Left out:").expect(&proposal);
    assert!(
        left.first()
            .is_some_and(|line| line.starts_with(&format!("  {later}  ")))
            && left[1..]
                .iter()
                .any(|line| line.starts_with("       REFRESH: same_symbol_edited: ")),
        "{proposal}"
    );

    p.ok(&["accept", "--expect", &digest]);
    assert!(p.read("src/auth.rs").contains("let a = 10;"));
    assert!(p.read("src/auth.rs").contains("let h = 8;"));
    assert_eq!(p.run(&later)["outcome"]["review"], "pending");
}

/// The second result's Δ no longer applies on top of the first, which changed
/// a line its hunk holds as context though no line it edits: it is staged
/// 3-way from its S0, checked with the first, and both land.
#[test]
fn a_result_whose_context_the_one_before_it_changed_lands_3_way() {
    const LIB: &str =
        "pub fn one() -> i32 {\n    1\n}\n\n// three\npub fn three() -> i32 {\n    3\n}\n";
    let p = Project::new(&["true"]);
    fs::write(p.root.join("src/lib.rs"), LIB).unwrap();
    git(&p.root, &["add", "-A"]);
    git(&p.root, &["commit", "--quiet", "-m", "lib"]);
    let context = LIB.replace("// three\n", "// three, the last\n");
    let first = p.work("wt-a", &[("src/lib.rs", &context)]);
    let body = LIB.replace("    3\n", "    30\n");
    let second = p.work("wt-b", &[("src/lib.rs", &body)]);
    let frozen = p.delta(&second);

    let (proposal, digest) = p.propose();
    assert!(
        member(&proposal, 1).is_some_and(|line| line.starts_with(&format!("{first}  Δ ")))
            && member(&proposal, 2).is_some_and(|line| line.starts_with(&format!("{second}  Δ ")))
            && member(&proposal, 3).is_none(),
        "{proposal}"
    );
    assert!(section(&proposal, "Left out:").is_none(), "{proposal}");
    p.ok(&["accept", "--expect", &digest]);

    assert_eq!(p.read("src/lib.rs"), context.replace("    3\n", "    30\n"));
    let merged = p.merged_runs();
    assert_eq!(merged.len(), 1, "{merged:?}");
    assert_eq!(merged[0].1["passed"], true);
    // Δ stays exactly as the person reviewed it.
    assert_eq!(p.delta(&second), frozen);
    for id in [&first, &second] {
        assert_eq!(p.run(id)["outcome"]["review"], "accepted");
    }
}

/// What `--expect` refuses, applying nothing: a digest that is not the
/// batch's, a batch whose results changed since it was shown, and a
/// member's own Δ digest, which names one Work, not a batch.
#[test]
fn accept_refuses_another_batch_a_changed_set_and_a_members_delta() {
    let p = Project::new(&["true"]);
    let a = p.work("wt-a", &[("src/a.rs", "pub fn a() {}\n")]);
    let b = p.work("wt-b", &[("src/b.rs", "pub fn b() {}\n")]);
    let (_, digest) = p.propose();
    let unchanged = || {
        assert!(!p.root.join("src/a.rs").exists() && !p.root.join("src/b.rs").exists());
        assert!(p.of("review.accepted").is_empty() && p.of("result.applied").is_empty());
        assert!(p.merged_runs().is_empty());
    };

    let refused = stderr(&p.fails(&["accept", "--expect", "0123456789ab"]));
    assert!(refused.contains("nothing was applied"), "{refused}");
    unchanged();

    let own = &p.delta(&a)[..12];
    let refused = stderr(&p.fails(&["accept", "--expect", own]));
    assert!(
        refused.contains(&format!("dispatch accept {a} --expect {own}")),
        "{refused}"
    );
    unchanged();

    let c = p.work("wt-c", &[("src/c.rs", "pub fn c() {}\n")]);
    let refused = p.fails(&["accept", "--expect", &digest]);
    assert!(
        stderr(&refused).contains("changed since batch"),
        "{}",
        text(&refused)
    );
    assert!(
        member(&stdout(&refused), 3).is_some_and(|line| line.starts_with(&format!("{c}  Δ "))),
        "{}",
        text(&refused)
    );
    unchanged();
    for id in [&a, &b, &c] {
        assert_eq!(p.run(id)["outcome"]["review"], "pending");
    }
}

/// When the checks fail on the whole batch, bisection finds the first
/// prefix that fails, checking each tree once; the prefix before it lands,
/// and the failing result is named with its logs.
#[test]
fn a_failing_batch_lands_the_prefix_before_the_first_failing_result() {
    let p = Project::new(&["true", "test ! -e src/a.rs -o ! -e src/c.rs"]);
    let a = p.work("wt-a", &[("src/a.rs", "pub fn a() {}\n")]);
    let b = p.work("wt-b", &[("src/b.rs", "pub fn b() {}\n")]);
    let c = p.work("wt-c", &[("src/c.rs", "pub fn c() {}\n")]);
    // Someone else's change lands first, so no tree here was checked before.
    fs::write(p.root.join("notes.txt"), "elsewhere\n").unwrap();

    let (_, digest) = p.propose();
    let output = p.fails(&["accept", "--expect", &digest]);
    let out = stdout(&output);
    assert!(
        out.contains(&format!(
            "The first result the merged checks fail with: {c}"
        )),
        "{}",
        text(&output)
    );
    assert!(out.contains("test ! -e src/a.rs -o ! -e src/c.rs"), "{out}");
    assert!(stderr(&output).contains(&format!("Work {c} and the results after it did not land")));

    assert!(p.root.join("src/a.rs").exists() && p.root.join("src/b.rs").exists());
    assert!(!p.root.join("src/c.rs").exists());
    assert_eq!(p.run(&c)["outcome"]["review"], "pending");
    for id in [&a, &b] {
        assert_eq!(p.run(id)["outcome"]["review"], "accepted");
    }
    // The whole batch, then the first result, then the first two.
    let merged = p.merged_runs();
    let checked: Vec<(usize, bool)> = merged
        .iter()
        .map(|(id, payload)| {
            assert_eq!(id, &a);
            let members = payload["members"].as_array().unwrap().len();
            (members, payload["passed"].as_bool().unwrap())
        })
        .collect();
    assert_eq!(checked, [(3, false), (1, true), (2, true)]);
    let verified = p.of("batch.verified");
    assert_eq!(verified.len(), 3);
    for (_, payload) in &verified {
        assert_eq!(payload["runs"], 3);
        assert_eq!(payload["lands"], 2);
        assert_eq!(payload["failed"], c.as_str());
    }

    // Two landed as one patch, which took the source to the tree the run on
    // the first two checked; the third landed nothing.
    let applied: Vec<String> = p
        .of("result.applied")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(applied, [a.clone(), b.clone()]);
    let prefix = &merged[2].1;
    let landed = &p.of("batch.landed")[0].1;
    for id in [&a, &b] {
        let applied = p.applied(id);
        assert_eq!(applied["landed_digest"], landed["patch_digest"]);
        assert_eq!(
            applied["gate"]["checks"],
            serde_json::json!({
                "passed": true,
                "tree": prefix["tree_id"],
                "logs": prefix["logs"],
                "reused_run": null,
            })
        );
        assert_eq!(applied["trees"]["expected"], prefix["tree_id"]);
        assert_eq!(applied["trees"]["after"], prefix["tree_id"]);
        // Never the whole batch's tree, on which the checks failed.
        assert_ne!(applied["trees"]["after"], verified[0].1["tree"]);
    }
    let sets = p.file_changed();
    assert_eq!(sets[0], Vec::<Vec<String>>::new(), "nothing to reconcile");
    let batch = landed["batch"].as_str().unwrap();
    assert_eq!(
        sets[1].iter().map(|line| &line[1..3]).collect::<Vec<_>>(),
        [[a.clone(), batch.to_owned()], [b.clone(), batch.to_owned()]]
    );
    assert_eq!(sets[3], [row("file_changed_totals 2 1 0 1 0 0 0 0 0")]);
}

/// When the first result fails with the source, nothing lands, and the
/// message says the source's own checks may be failing.
#[test]
fn when_the_first_result_fails_nothing_lands() {
    let p = Project::new(&["test ! -e src/a.rs -o ! -e marker"]);
    let a = p.work("wt-a", &[("src/a.rs", "pub fn a() {}\n")]);
    let b = p.work("wt-b", &[("src/b.rs", "pub fn b() {}\n")]);
    fs::write(p.root.join("marker"), "the source moved\n").unwrap();

    let (_, digest) = p.propose();
    let output = p.fails(&["accept", "--expect", &digest]);
    assert!(
        stderr(&output).contains("the source's own checks may be failing"),
        "{}",
        text(&output)
    );
    assert!(!p.root.join("src/a.rs").exists() && !p.root.join("src/b.rs").exists());
    assert_eq!(p.merged_runs().len(), 2);
    for id in [&a, &b] {
        assert_eq!(p.run(id)["outcome"]["review"], "pending");
        assert_eq!(p.run(id)["outcome"]["application"], "not_applied");
    }
    assert!(p.source_commits().is_empty());
    assert_eq!(
        p.file_changed(),
        [
            vec![],
            vec![],
            vec![],
            vec![row("file_changed_totals 0 0 0 0 0 0 0 0 0")]
        ]
    );
}

/// Watched, each member's landing lists the Work still in progress as a
/// counterpart, and never another member of its batch.
#[test]
fn members_that_landed_together_are_not_each_others_counterparts() {
    let p = Project::new(&["true"]);
    let a = p.work("wt-a", &[("src/a.rs", "pub fn a() {}\n")]);
    let b = p.work("wt-b", &[("src/b.rs", "pub fn b() {}\n")]);
    let live = p.attach("wt-live", &[("src/cli.rs", "pub fn main() { }\n")]);
    p.ok(&["start"]);
    let projection = p.state.join("watchers");
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let listed = fs::read_dir(&projection)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .find(|path| path.to_string_lossy().ends_with(".interactions.json"))
            .and_then(|path| serde_json::from_slice::<Value>(&fs::read(path).ok()?).ok());
        let has = |view: &Value, id: &str, delta: &str| {
            view["participants"]
                .as_array()
                .unwrap()
                .iter()
                .any(|participant| {
                    participant["run_id"] == id && participant["delta_sha256"] == delta
                })
        };
        if listed.as_ref().is_some_and(|view| {
            has(view, &a, &p.delta(&a))
                && has(view, &b, &p.delta(&b))
                && view["participants"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|x| x["run_id"] == live.as_str())
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the owner lists the Work: {listed:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }

    let (_, digest) = p.propose();
    p.ok(&["accept", "--expect", &digest]);
    let landed = p.of("interaction.landed");
    assert_eq!(landed.len(), 2, "{landed:?}");
    let batch = p.of("batch.landed");
    for (id, landing) in landed {
        assert_eq!(landing["status"], "observed", "{landing}");
        assert!(landing["batch"].as_str().unwrap().starts_with(&digest));
        let counterparts: Vec<&str> = landing["counterparts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|counterpart| counterpart["run_id"].as_str().unwrap())
            .collect();
        assert_eq!(counterparts, [live.as_str()], "{id}");
        assert_eq!(landing["world_before"], batch[0].1["world_before"]);
        assert_eq!(landing["world_after"], batch[0].1["world_after"]);
        assert_ne!(landing["world_before"], landing["world_after"]);
    }
}

/// A plain directory, and a project where only one waiting result may land
/// with others, decide as they always did: two results waiting is a refusal
/// that names each, and no batch is proposed.
#[test]
fn a_directory_source_and_one_eligible_result_behave_as_before() {
    let p = Project::new(&["test ! -e src/bad.rs"]);
    p.work("wt-a", &[("src/a.rs", "pub fn a() {}\n")]);
    let failing = p.work("wt-bad", &[("src/bad.rs", "pub fn bad() {}\n")]);
    assert_eq!(p.run(&failing)["outcome"]["verification"], "failed");
    let refused = stderr(&p.fails(&["accept"]));
    assert!(refused.contains("2 results wait for review"), "{refused}");

    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("plain");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("original.txt"), "baseline\n").unwrap();
    let state = temp.path().join("state");
    let dispatch = |args: &[&str]| {
        Command::new(assert_cmd::cargo_bin!("dispatch"))
            .arg("--state-dir")
            .arg(&state)
            .args(args)
            .current_dir(&source)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    for _ in 0..2 {
        let output = dispatch(&[
            "run",
            source.to_str().unwrap(),
            "--allow-unsafe-local",
            "--task",
            "Create the fake artifact.",
            "--agent",
            "fake-good",
        ]);
        assert!(output.status.success(), "{}", text(&output));
    }
    let output = dispatch(&["accept"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("2 results wait for review"),
        "{}",
        text(&output)
    );
    assert!(!source.join("dispatch-fake-good.txt").exists());
    assert!(p.of("batch.proposed").is_empty());
}

/// On a terminal, `accept` asks with Cancel focused, holding no lock while
/// it waits. Declining applies nothing; confirming lands the batch.
#[test]
fn the_menu_holds_no_lock_and_only_a_confirmation_lands() {
    let p = Project::new(&["true"]);
    let a = p.work("wt-a", &[("src/a.rs", "pub fn a() {}\n")]);
    let b = p.work("wt-b", &[("src/b.rs", "pub fn b() {}\n")]);

    let mut terminal = Terminal::open(&p, &["--plain", "accept"]);
    terminal.wait_for("Cancel");
    assert!(p.lock_is_free(&p.source_lock()));
    for id in [&a, &b] {
        assert!(p.lock_is_free(&p.state.join("runs").join(id).join(".operation.lock")));
    }
    terminal.answer("\n", "Nothing was decided.");
    assert!(!p.root.join("src/a.rs").exists() && !p.root.join("src/b.rs").exists());
    assert!(p.of("review.accepted").is_empty());
    assert_eq!(p.of("batch.proposed").len(), 2);

    let mut terminal = Terminal::open(&p, &["--plain", "accept"]);
    terminal.wait_for("Cancel");
    terminal.answer("1\n", "Review recorded for each.");
    assert!(p.root.join("src/a.rs").exists() && p.root.join("src/b.rs").exists());
    assert_eq!(p.of("review.accepted").len(), 2);
}

/// Each kind of single landing is one `result.applied` the query reads: on
/// an unmoved source, on a moved one, with an edited file that changed,
/// merged 3-way, and over an overridden REFRESH. Each records its Δ, how the
/// gate let it land, the merged checks it landed on, and the source's tree
/// before and after, which is the tree its patch makes of it.
#[test]
fn each_single_landing_records_what_landed_on_what_and_why() {
    const LIB: &str =
        "pub fn one() -> i32 {\n    1\n}\n\n// three\npub fn three() -> i32 {\n    3\n}\n";
    let notes: String = (1..=20).map(|n| format!("line {n}\n")).collect();
    let p = Project::new(&["true"]);
    let commit = |path: &str, contents: &str| {
        fs::write(p.root.join(path), contents).unwrap();
        git(&p.root, &["add", "-A"]);
        git(&p.root, &["commit", "--quiet", "-m", path]);
    };
    commit("src/lib.rs", LIB);
    commit("notes.md", &notes);
    let land = |id: &str, extra: &[&str]| {
        let delta = p.delta(id);
        p.ok(&[&["accept", id, "--expect", &delta[..12]][..], extra].concat());
    };

    let unmoved = p.work("wt-u", &[("src/u.rs", "pub fn u() {}\n")]);
    land(&unmoved, &[]);
    let moved = p.work("wt-m", &[("src/m.rs", "pub fn m() {}\n")]);
    commit(
        "src/cli.rs",
        "pub fn main() {\n    println!(\"moved\");\n}\n",
    );
    land(&moved, &[]);
    let edited = p.work(
        "wt-e",
        &[("notes.md", &notes.replace("line 2\n", "line 2, edited\n"))],
    );
    commit(
        "notes.md",
        &notes.replace("line 19\n", "line 19, the root's\n"),
    );
    land(&edited, &[]);
    let three_way = p.work(
        "wt-t",
        &[("src/lib.rs", &LIB.replace("    3\n", "    30\n"))],
    );
    commit(
        "src/lib.rs",
        &LIB.replace("// three\n", "// three, the last\n"),
    );
    land(&three_way, &[]);
    let overridden = p.work("wt-o", &[("src/api.rs", CALLER)]);
    commit("src/auth.rs", &AUTH.replacen(SIGNATURE.0, SIGNATURE.1, 1));
    land(
        &overridden,
        &["--despite-refresh", "--explanation", "it holds"],
    );

    let ids = [&unmoved, &moved, &edited, &three_way, &overridden];
    for id in ids {
        let applied = p.applied(id);
        assert_eq!(applied["delta_digest"], p.delta(id), "{id}");
        let trees = &applied["trees"];
        assert_eq!(trees["matches"], true, "{id}: {trees}");
        assert_ne!(trees["before"], trees["after"], "{id}");
        if id != &unmoved {
            assert_eq!(applied["gate"]["checks"]["passed"], true, "{id}");
            assert_eq!(applied["gate"]["checks"]["tree"], trees["expected"], "{id}");
        }
    }
    let gate = p.applied(&unmoved)["gate"].clone();
    assert_eq!(gate["path"], "compatible");
    assert_eq!(gate["validity"]["world_changed"], false);
    assert_eq!(gate["checks"]["own_tree"], true);
    assert!(p.applied(&unmoved)["coherence"].is_null());
    let reasons = &p.applied(&edited)["coherence"]["reasons"];
    assert_eq!(reasons[0]["code"], "file_changed", "{reasons}");
    let landed = p.applied(&three_way);
    assert_eq!(
        landed["coherence"]["reasons"][0]["code"],
        "merged_three_way"
    );
    assert_eq!(landed["confirmed"], true);
    assert_ne!(landed["landed_digest"], landed["delta_digest"]);
    let applied = p.applied(&overridden);
    assert_eq!(applied["gate"]["path"], "overridden");
    assert_eq!(applied["gate"]["overridden"]["decision"], "refresh");
    assert_eq!(applied["coherence"]["decision"], "continue");

    let sets = p.file_changed();
    assert_eq!(sets[0], Vec::<Vec<String>>::new(), "nothing to reconcile");
    let expected = [
        (&unmoved, "compatible 0 exact $.gate.validity"),
        (&moved, "compatible 0 exact $.coherence"),
        (&edited, "compatible 1 exact $.coherence"),
        (&three_way, "compatible 0 exact $.coherence"),
        (&overridden, "overridden 0 exact $.gate.overridden"),
    ];
    assert_eq!(
        sets[1],
        expected.map(|(id, line)| row(&format!("file_changed_by_work {id} {id} human {line} 1")))
    );
    assert_eq!(sets[2].len(), 5, "{:?}", sets[2]);
    assert_eq!(sets[3], [row("file_changed_totals 5 5 1 5 0 0 0 0 0")]);
}

/// Automatic application holds an edited file that changed for a person:
/// it records the merged checks it ran by `auto_apply`, and its hold names
/// them. A person's accept then lands it on that recorded pass.
#[test]
fn an_automatic_hold_records_its_checks_and_a_person_lands_on_them() {
    let notes: String = (1..=20).map(|n| format!("line {n}\n")).collect();
    let p = Project::new(&["true"]);
    fs::write(p.root.join("notes.md"), &notes).unwrap();
    git(&p.root, &["add", "-A"]);
    git(&p.root, &["commit", "--quiet", "-m", "notes"]);
    let id = p.work(
        "wt-e",
        &[("notes.md", &notes.replace("line 2\n", "line 2, edited\n"))],
    );
    fs::write(
        p.root.join("notes.md"),
        notes.replace("line 19\n", "line 19, the root's\n"),
    )
    .unwrap();

    let state = dispatch::state::State {
        root: p.state.clone(),
    };
    let outcome = dispatch::orchestrator::auto_apply(&state, &id).unwrap();
    assert!(
        matches!(&outcome, dispatch::orchestrator::ApplyOutcome::Blocked { reason, .. }
            if reason == "file_changed_requires_review"),
        "{outcome:?}"
    );
    let ran: Vec<Value> = p
        .of("coherence.merged_checks")
        .into_iter()
        .filter(|(_, payload)| payload["by"] == "auto_apply")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(ran.len(), 1, "{ran:?}");
    assert_eq!(ran[0]["passed"], true);
    let held = &p.of("auto_apply.blocked")[0].1;
    assert_eq!(held["checks"]["tree"], ran[0]["tree_id"]);
    assert_eq!(held["checks"]["logs"], ran[0]["logs"]);
    assert_eq!(p.run(&id)["outcome"]["application"], "held_for_review");

    p.ok(&["accept", &id, "--expect", &p.delta(&id)[..12]]);
    let reused = &p.of("checks.reused")[0].1;
    assert_eq!(reused["by"], "accept");
    let applied = p.applied(&id);
    assert_eq!(applied["gate"]["checks"]["reused_run"], id.as_str());
    assert_eq!(applied["gate"]["checks"]["tree"], ran[0]["tree_id"]);
    assert_eq!(applied["trees"]["after"], ran[0]["tree_id"]);
    assert!(applied.get("applied_by").is_none(), "{applied}");
}

/// Attached Work under strict accept, whose root was already ahead of its S0
/// when it was attached: strict accept fingerprints that root. Unmoved since,
/// a result whose own checks failed is refused for them, never by saying the
/// merged result is its own tree, which it is not; once the root moved, the
/// refusal is that it moved. Nothing is applied or reviewed.
#[test]
fn strict_accept_of_work_whose_root_was_ahead_at_attach() {
    let p = Project::new(&["test ! -f bad"]);
    let yml = fs::read_to_string(p.root.join("dispatch.yml")).unwrap();
    let strict = yml.replace("coherence:\n", "coherence:\n  accept: strict\n");
    fs::write(p.root.join("dispatch.yml"), strict).unwrap();
    git(&p.root, &["commit", "--quiet", "-am", "strict accept"]);
    let workspace = p.temp.path().join("wt-bad");
    git(
        &p.root,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "wt-bad",
            workspace.to_str().unwrap(),
        ],
    );
    // The root moves ahead of the worktree's branch point before the attach.
    fs::write(
        p.root.join("src/cli.rs"),
        "pub fn main() {\n    ahead();\n}\n",
    )
    .unwrap();
    git(&p.root, &["commit", "--quiet", "-am", "ahead"]);
    let attached = p.ok(&[
        "attach",
        "--workspace",
        workspace.to_str().unwrap(),
        "--agent",
        "wt-bad",
        "--allow-unsafe-local",
    ]);
    let id = attached
        .lines()
        .find_map(|line| line.strip_prefix("ATTACHED "))
        .unwrap()
        .to_owned();
    fs::write(workspace.join("src/one.rs"), "pub fn one() {}\n").unwrap();
    fs::write(workspace.join("bad"), "").unwrap();
    p.ok(&["finish", &id]);
    assert_eq!(p.run(&id)["outcome"]["verification"], "failed");

    let said = text(&p.fails(&["accept", &id]));
    assert!(
        said.contains(&format!(
            "{id} was not applied: its own checks failed, and strict accept runs no merged checks in their place."
        )) && !said.contains("own tree"),
        "{said}"
    );
    fs::write(p.root.join("src/api.rs"), "pub fn serve() { }\n").unwrap();
    let said = text(&p.fails(&["accept", &id]));
    assert!(
        said.contains("source has changed since this run was created")
            && !said.contains("its own checks failed, and"),
        "{said}"
    );
    assert!(!p.root.join("src/one.rs").exists());
    assert_eq!(p.run(&id)["outcome"]["review"], "pending");
    assert!(p.of("result.applied").is_empty());
}

/// Off a terminal at either end, an accept that names neither a result nor
/// a digest only shows the one result waiting and the command that lands
/// it, with an override too; on a terminal at both, it lands it as it
/// always did. Two results that cannot land together, with an override,
/// are refused as before, naming each.
#[test]
fn a_bare_accept_previews_unless_stdin_and_stdout_are_a_terminal() {
    let p = Project::new(&["true"]);
    let id = p.work("wt-a", &[("src/a.rs", "pub fn a() {}\n")]);
    let command = format!("dispatch accept {id} --expect {}", &p.delta(&id)[..12]);
    let shown = format!("{id}  ");
    let override_ = ["--despite-refresh", "--explanation", "it holds"];
    for extra in [&[][..], &override_[..]] {
        let args = [&["accept"][..], extra].concat();
        let piped = p.fails(&args);
        assert!(stdout(&piped).starts_with(&shown), "{}", text(&piped));
        assert!(stderr(&piped).contains(&command), "{}", text(&piped));
        for stdin_tty in [true, false] {
            let (said, success) = half_terminal(&p, &args, stdin_tty);
            assert!(!success, "{said}");
            assert!(said.contains(&shown) && said.contains(&command), "{said}");
        }
    }
    assert!(!p.root.join("src/a.rs").exists());
    assert_eq!(p.run(&id)["outcome"]["review"], "pending");
    assert!(p.of("result.applied").is_empty() && p.merged_runs().is_empty());

    let mut terminal = Terminal::open(&p, &["--plain", "accept"]);
    terminal.answer("", "Review recorded");
    assert!(p.root.join("src/a.rs").exists());

    p.work("wt-b", &[("src/b.rs", "pub fn b() {}\n")]);
    p.work("wt-c", &[("src/c.rs", "pub fn c() {}\n")]);
    let refused = stderr(&p.fails(&[&["accept"][..], &override_[..]].concat()));
    assert!(refused.contains("2 results wait for review"), "{refused}");
}

/// `dispatch <args>` with one end on a pseudo-terminal, the other not: stdin
/// when `stdin_tty`, else stdout and stderr. All it printed, and whether it
/// succeeded.
fn half_terminal(p: &Project, args: &[&str], stdin_tty: bool) -> (String, bool) {
    let (mut master, mut slave) = (0, 0);
    // SAFETY: openpty writes two new descriptors, owned below.
    let opened = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(opened, 0);
    for fd in [master, slave] {
        // SAFETY: `fd` was just opened.
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
            0
        );
    }
    // SAFETY: both descriptors were just opened and are owned here only.
    let (mut master, slave) =
        unsafe { (fs::File::from_raw_fd(master), fs::File::from_raw_fd(slave)) };
    let mut command = Command::new(assert_cmd::cargo_bin!("dispatch"));
    command
        .arg("--state-dir")
        .arg(&p.state)
        .args(args)
        .current_dir(&p.root)
        .env("TERM", "dumb");
    if stdin_tty {
        let output = command.stdin(slave).output().unwrap();
        return (text(&output), output.status.success());
    }
    // Read as it comes: what is unread when the last other end closes may
    // be lost.
    let reader = std::thread::spawn(move || {
        let mut said = Vec::new();
        let mut buffer = [0u8; 4096];
        while let Ok(read) = master.read(&mut buffer) {
            if read == 0 {
                break;
            }
            said.extend_from_slice(&buffer[..read]);
        }
        said
    });
    let mut child = command
        .stdin(Stdio::null())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave)
        .spawn()
        .unwrap();
    // The command holds the terminal's other end until it is dropped, and
    // the reader stops once no other end is open.
    drop(command);
    let status = child.wait().unwrap();
    let said = reader.join().unwrap();
    (
        String::from_utf8_lossy(&said).into_owned(),
        status.success(),
    )
}

/// Dispatch on a pseudo-terminal, its output gathered as it comes.
struct Terminal {
    child: std::process::Child,
    master: fs::File,
    output: Arc<Mutex<Vec<u8>>>,
}

impl Terminal {
    fn open(p: &Project, args: &[&str]) -> Self {
        let (mut master, mut slave) = (0, 0);
        // SAFETY: openpty writes two new descriptors, owned below.
        let opened = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(opened, 0);
        // Children other tests spawn meanwhile must not keep this terminal.
        for fd in [master, slave] {
            // SAFETY: `fd` was just opened.
            assert_eq!(
                unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
                0
            );
        }
        // SAFETY: both descriptors were just opened and are owned here only.
        let (master, slave) =
            unsafe { (fs::File::from_raw_fd(master), fs::File::from_raw_fd(slave)) };
        let child = Command::new(assert_cmd::cargo_bin!("dispatch"))
            .arg("--state-dir")
            .arg(&p.state)
            .args(args)
            .current_dir(&p.root)
            .env("TERM", "dumb")
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave)
            .spawn()
            .unwrap();
        let output = Arc::new(Mutex::new(Vec::new()));
        let (mut reader, gathered) = (master.try_clone().unwrap(), Arc::clone(&output));
        std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(read) = reader.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                gathered.lock().unwrap().extend_from_slice(&buffer[..read]);
            }
        });
        Self {
            child,
            master,
            output,
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    fn wait_for(&mut self, what: &str) {
        let mut deadline = Instant::now() + Duration::from_secs(300);
        while !self.text().contains(what) {
            // Once Dispatch has exited, all it printed is already on its way.
            if self.child.try_wait().unwrap().is_some() {
                deadline = deadline.min(Instant::now() + Duration::from_secs(10));
            }
            assert!(
                Instant::now() < deadline,
                "waiting for {what:?}: {}",
                self.text()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Type `input`, then wait for Dispatch to say `said` and exit with
    /// success; everything it printed.
    fn answer(&mut self, input: &str, said: &str) -> String {
        self.master.write_all(input.as_bytes()).unwrap();
        self.wait_for(said);
        let deadline = Instant::now() + Duration::from_secs(300);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "dispatch did not exit: {}",
                self.text()
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(status.success(), "{}", self.text());
        self.text()
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
