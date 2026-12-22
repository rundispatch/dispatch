//! What hooks and the project owner pass each other as files, so that a hook
//! never opens the database, takes a lock or waits.
//!
//! - **Notes** for a live agent. The owner keeps at most one inbox per
//!   workspace, `inbox/<sha256 of its canonical path>.json`, with the notes
//!   still pending. A hook delivers them by renaming that file into
//!   `inbox/delivered/`: the rename is the claim, so each note reaches the
//!   agent once however many hooks race for it. Once the hook has read it,
//!   the owner records `note.delivered`, as it records `note.written` when it
//!   writes an inbox and `note.expired` when the Work stops being in progress
//!   first.
//! - **Messages** from an orchestrating session (`dispatch mcp`'s `send`),
//!   verbatim under a label line, recorded under `message.*`. They wait in the
//!   same inbox, after its notes: a delivery gives the notes, then the
//!   messages, each in the order written, so each message runs from its label
//!   to the next label or the end. An idle Claude Code session's waiter wakes
//!   it for a message; one that does not fit after the notes ahead of it goes
//!   in the next delivery.
//! - **Marks**: a session's end, or a wait on the person, that a hook
//!   reports. Each is one file under `marks/`, recorded on its Work by the
//!   owner's fast pass, which runs each second, or by the next owner if
//!   none runs.

use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ulid::Ulid;

use super::{attach, persist_event, registration};
use crate::{
    EventRecord, LifecycleState, NeedsYou, RunRecord,
    db::Database,
    lock::OperationLock,
    state::{State, write_atomically, write_durably},
};

pub const WRITTEN: &str = "note.written";

/// The most text one delivery carries, in characters as `length` counts
/// them: well under the 10,000 Claude Code takes in one `additionalContext`.
pub const MAX_TEXT: usize = 8_000;

/// The length of `text` as Claude Code, a JavaScript program, counts it: in
/// UTF-16 code units, two for a character outside the Basic Multilingual
/// Plane, such as most emoji.
pub(crate) fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// How long `send` waits for its Work's lock: as long as a typed command
/// does (`attach::typed_run_lock`). The owner holds it only a moment, to
/// record something, such as a new Work's first observation and verdict.
pub(crate) const SEND_WAIT: Duration = Duration::from_secs(5);

/// Under the state root.
const INBOX: &str = "inbox";
const MARKS: &str = "marks";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub kind: Kind,
}

/// Dispatch's own note, in fixed text, or an orchestrating session's
/// message, which is never counted as a note.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Note,
    Message,
}

impl Kind {
    /// What its events are named after (`note.written`, `message.delivered`),
    /// and the key their payloads give its id under.
    fn key(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Message => "message",
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Inbox {
    version: u32,
    run_id: String,
    notes: Vec<Note>,
}

/// The inbox of the workspace at `workspace`, a canonical path.
fn path(state: &State, workspace: &Path) -> PathBuf {
    let key = hex::encode(Sha256::digest(workspace.as_os_str().as_encoded_bytes()));
    state.root.join(INBOX).join(format!("{key}.json"))
}

/// The hook's side: take the inbox of `workspace` for delivery through
/// `via`, the runtime's event, and return its text, a line or more per note.
/// `None` when nothing is pending. Notes past `MAX_TEXT` are delivered, as
/// far as the agent knows, only later: the owner puts them back.
pub(crate) fn claim(state: &State, workspace: &Path, via: &str) -> Option<String> {
    let taken = take_unread(&path(state, workspace), via)?;
    let inbox: Inbox = serde_json::from_slice(&hand_over(&taken)?).ok()?;
    let notes = &inbox.notes[..fitting(&inbox.notes)];
    let text: Vec<&str> = notes.iter().map(|note| note.text.as_str()).collect();
    (!text.is_empty()).then(|| text.join("\n"))
}

/// A hook's claim of the file at `pending`, an inbox or an ask, for
/// delivery through `via`: renamed into `delivered/` under a dot-name, which
/// the owner never lists (`files`), until the hook has read it (`hand_over`).
/// Its path; `None` when nothing is pending.
pub(super) fn take_unread(pending: &Path, via: &str) -> Option<PathBuf> {
    // A name of its own, so a claim never replaces one the owner has not
    // recorded yet; its time is the delivery's.
    let taken = pending
        .with_file_name("delivered")
        .join(format!(".{}.{via}.json", Ulid::new()));
    fs::rename(pending, &taken).ok()?;
    Some(taken)
}

/// Read the file a hook took at `taken`, then rename it without its dot,
/// where the owner records it as delivered: the hook gives what the owner
/// records, and only once it has read it. A hook stopped in between leaves
/// the file under its dot-name, neither given nor recorded, and the owner
/// never reads it.
pub(super) fn hand_over(taken: &Path) -> Option<Vec<u8>> {
    let bytes = fs::read(taken).ok()?;
    let name = taken.file_name()?.to_str()?.strip_prefix('.')?;
    fs::rename(taken, taken.with_file_name(name)).ok()?;
    Some(bytes)
}

/// How many of `notes`, from the first, one delivery carries: as many as
/// keep its text within `MAX_TEXT`, and at least one.
fn fitting(notes: &[Note]) -> usize {
    let mut total = 0;
    let fit = notes
        .iter()
        .take_while(|note| {
            total += length(&note.text) + 1;
            total <= MAX_TEXT + 1
        })
        .count();
    fit.max(notes.len().min(1))
}

/// Add `notes`, as `(id, text)`, to the inbox of Work `run_id`'s workspace,
/// after any still pending there, and record `note.written` for each one not
/// pending already. `false`: the Work is busy, and nothing was written; the
/// owner tries again on a later tick.
pub fn write(state: &State, run_id: &str, notes: &[(String, String)]) -> Result<bool> {
    let notes = notes
        .iter()
        .map(|(id, text)| Note {
            id: id.clone(),
            text: text.clone(),
            kind: Kind::Note,
        })
        .collect();
    add(
        state,
        run_id,
        notes,
        |note| serde_json::json!({"note": note.id, "text": note.text}),
        |_| Ok(()),
        Duration::ZERO,
    )
}

/// Add `text`, a message from the orchestrating session of `client`, to the
/// inbox of Work `run_id`'s workspace: verbatim under the line that says whose
/// it is, and never cut. `live` refuses Work no longer live, judged again
/// under the run's lock. `message.written` records the text as sent. Its id;
/// `None` when the Work stays busy for `SEND_WAIT`, with nothing written.
pub(crate) fn send(
    state: &State,
    run_id: &str,
    client: &str,
    text: &str,
    live: impl FnOnce(&RunRecord) -> Result<()>,
) -> Result<Option<String>> {
    let client = Some(client).filter(|name| !name.trim().is_empty());
    let client = client.unwrap_or("unknown");
    let label = format!(
        "Message from the orchestrating session ({}):",
        super::one_line(client, 60)
    );
    let room = MAX_TEXT - length(&label) - 1;
    let size = length(text);
    anyhow::ensure!(
        size <= room,
        "text is {size} characters, more than the {room} one message holds; send it in parts."
    );
    let id = Ulid::new().to_string();
    let message = Note {
        id: id.clone(),
        text: format!("{label}\n{text}"),
        kind: Kind::Message,
    };
    let written = add(
        state,
        run_id,
        vec![message],
        |_| serde_json::json!({"message": id, "text": text, "client": client}),
        live,
        SEND_WAIT,
    )?;
    Ok(written.then_some(id))
}

/// `write` and `send`: add `notes` to Work `run_id`'s inbox, unless `check`
/// refuses the run as loaded under its lock, and record each one not pending
/// already with the payload `written` gives it. `false`: the lock stayed
/// held for `wait`.
fn add(
    state: &State,
    run_id: &str,
    notes: Vec<Note>,
    written: impl Fn(&Note) -> serde_json::Value,
    check: impl FnOnce(&RunRecord) -> Result<()>,
    wait: Duration,
) -> Result<bool> {
    for note in &notes {
        anyhow::ensure!(
            length(&note.text) <= MAX_TEXT,
            "note {} is longer than {MAX_TEXT} characters",
            note.id
        );
    }
    let Some(_lock) = OperationLock::acquire_within(&run_lock(state, run_id), wait)? else {
        return Ok(false);
    };
    let mut run = state.load_run(run_id)?;
    check(&run)?;
    let added = put(state, workspace(&run)?, run_id, notes)?;
    if !added.is_empty() {
        let db = Database::open(state.db_path())?;
        for note in added {
            let event = format!("{}.written", note.kind.key());
            record(state, &db, &mut run, &event, Utc::now(), written(&note))?;
        }
    }
    Ok(true)
}

/// The Work whose notes wait in the inbox of `workspace`, a canonical path:
/// only a session of that Work takes them.
pub(crate) fn recipient(state: &State, workspace: &Path) -> Option<String> {
    Some(read_pending(state, workspace)?.run_id)
}

/// The Work a message waits for in the inbox of `workspace`, a canonical
/// path: an idle Claude Code session's waiter wakes it for one.
pub(crate) fn messaged(state: &State, workspace: &Path) -> Option<String> {
    let inbox = read_pending(state, workspace)?;
    let message = inbox.notes.iter().any(|note| note.kind == Kind::Message);
    message.then_some(inbox.run_id)
}

fn read_pending(state: &State, workspace: &Path) -> Option<Inbox> {
    serde_json::from_slice(&fs::read(path(state, workspace)).ok()?).ok()
}

/// Merge `notes` into the inbox of `workspace`, Work `run_id`'s, and return
/// those it did not hold yet. The caller holds the run's lock.
fn put(state: &State, workspace: &Path, run_id: &str, notes: Vec<Note>) -> Result<Vec<Note>> {
    let pending = path(state, workspace);
    fs::create_dir_all(pending.with_file_name("delivered"))?;
    let held = pending.with_extension("merging");
    let mut inbox = take(&pending)?.unwrap_or_else(|| Inbox {
        version: 1,
        run_id: run_id.to_owned(),
        notes: Vec::new(),
    });
    if inbox.run_id != run_id {
        fs::rename(&held, &pending)?;
        anyhow::bail!(
            "the inbox of {} holds Work {}'s notes",
            workspace.display(),
            inbox.run_id
        );
    }
    let mut added = Vec::new();
    for note in notes {
        if !inbox.notes.iter().any(|known| known.id == note.id) {
            inbox.notes.push(note.clone());
            added.push(note);
        }
    }
    // The notes, then the messages, each in the order written: a message is
    // never followed by a note that would read as its tail.
    inbox.notes.sort_by_key(|note| note.kind == Kind::Message);
    if inbox.notes.is_empty() {
        let _ = fs::remove_file(&held);
        return Ok(added);
    }
    write_atomically(&held, &serde_json::to_vec(&inbox)?)?;
    fs::rename(&held, &pending)?;
    Ok(added)
}

/// Move the inbox at `pending` aside, where no hook takes it, and read it.
/// The notes are in one place at every moment: pending, aside, or both
/// only when a merge was interrupted after putting its result back, which
/// then holds everything the one aside does.
fn take(pending: &Path) -> Result<Option<Inbox>> {
    let held = pending.with_extension("merging");
    match fs::rename(pending, &held) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    match fs::read(&held) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// A session's end, or its wait on the person, as a hook reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mark {
    pub root: PathBuf,
    pub workspace: PathBuf,
    pub provider: String,
    pub session_id: String,
    /// The workspace's own lock named the session when the hook reported it
    /// (`RuntimeEvent::locked_here`).
    #[serde(default)]
    pub locked_here: bool,
    pub at: DateTime<Utc>,
    pub what: Marked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Marked {
    SessionEnd { reason: String },
    NeedsYou(NeedsYou),
}

/// The hook's side: leave `mark` for the project owner.
pub(crate) fn mark(state: &State, mark: &Mark) -> Result<()> {
    let path = state.root.join(MARKS).join(format!("{}.json", Ulid::new()));
    write_durably(&path, &serde_json::to_vec(mark)?)
}

/// The owner's fast step, each second, for the project at `root`: record
/// the marks hooks left, in the order they were made. One whose Work is busy
/// stays for a later pass, and holds back the later ones of its workspace;
/// each error goes to `errors`.
pub(crate) fn marks(state: &State, root: &Path, errors: &mut Vec<anyhow::Error>) {
    let mut waiting = HashSet::new();
    for path in files(&state.root.join(MARKS), "json") {
        let mark = fs::read(&path)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| Ok(serde_json::from_slice::<Mark>(&bytes)?));
        let mark = match mark {
            Ok(mark) if mark.root != root || waiting.contains(&mark.workspace) => continue,
            Ok(mark) => mark,
            Err(error) => {
                let _ = fs::remove_file(&path);
                errors.push(error.context(format!("unreadable mark {}", path.display())));
                continue;
            }
        };
        let applied = apply(state, &mark).and_then(|applied| {
            if applied.is_some() {
                fs::remove_file(&path)?;
            }
            Ok(applied)
        });
        if !matches!(applied, Ok(Some(_))) {
            waiting.insert(mark.workspace.clone());
        }
        if let Err(error) = applied {
            errors.push(error);
        }
    }
}

/// The owner's step, each tick, for the project whose Work is `runs`: record
/// the notes hooks delivered, and the notes whose Work is no longer in
/// progress. Whatever cannot be done now (its Work busy) stays for a later
/// tick; each error goes to `errors`. Returns whether anything was recorded.
pub(crate) fn settle(state: &State, runs: &[RunRecord], errors: &mut Vec<anyhow::Error>) -> bool {
    let mut recorded = false;
    let mut collect = |result: Result<bool>| match result {
        Ok(changed) => recorded |= changed,
        Err(error) => errors.push(error),
    };
    let inbox = state.root.join(INBOX);
    for path in files(&inbox.join("delivered"), "json") {
        collect(delivered(state, &path, runs));
    }
    for path in files(&inbox, "json")
        .into_iter()
        .chain(files(&inbox, "merging"))
    {
        collect(left(state, &path, runs));
    }
    recorded
}

/// The files in `directory` with `extension`, by name; never a temporary one.
pub(super) fn files(directory: &Path, extension: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.extension().is_some_and(|found| found == extension)
                && !path
                    .file_name()
                    .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
        })
        .collect();
    found.sort();
    found
}

/// Record `mark` on the Work it belongs to, if any is active: the Work its
/// session is open on, or else, when the workspace's own lock named the
/// session (a resume from the main checkout, which no hook records on the
/// Work), the Work in that workspace; never another Work in the directory
/// it reported from. Claude Code reports a worktree session's end from the
/// main checkout, and a session's shell may be in another Work's worktree.
/// A registration whose S0 is durable is published first; one being
/// registered right now leaves the mark for a later tick, as does Work
/// whose lock is held (`None`): the owner never waits on a typed command.
/// `Some(false)`: no Work to record it on.
fn apply(state: &State, mark: &Mark) -> Result<Option<bool>> {
    let (provider, session) = (mark.provider.as_str(), mark.session_id.as_str());
    registration::publish_session_first(state, &mark.root, provider, session, Duration::ZERO)?;
    let mut run_id = attach::find_session_attachment(state, &mark.root, provider, session)?;
    if run_id.is_none() && mark.locked_here {
        registration::publish_first(state, &mark.workspace, Duration::ZERO)?;
        run_id = attach::find_active_attachment(state, &mark.workspace)?;
    }
    let Some(run_id) = run_id else {
        return Ok(Some(false));
    };
    let recorded = match &mark.what {
        Marked::SessionEnd { reason } => {
            let at = mark.at;
            attach::record_session_end(
                state,
                &run_id,
                provider,
                session,
                reason,
                at,
                Duration::ZERO,
            )?
        }
        Marked::NeedsYou(waiting) => attach::record_needs_you(state, &run_id, waiting.clone())?,
    };
    Ok(recorded.then_some(true))
}

/// An inbox a hook took at `path`: its notes delivered, and any past what
/// the hook delivered put back for the next one.
fn delivered(state: &State, path: &Path, runs: &[RunRecord]) -> Result<bool> {
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let (id, via) = name.split_once('.').unwrap_or((&name, ""));
    let at = Ulid::from_string(id).map_or_else(|_| Utc::now(), |id| id.datetime().into());
    let inbox: Inbox = serde_json::from_slice(&fs::read(path)?)
        .with_context(|| format!("unreadable delivered notes {}", path.display()))?;
    let Some(run) = runs.iter().find(|run| run.id == inbox.run_id) else {
        return Ok(false);
    };
    let Ok(_lock) = OperationLock::acquire(&run_lock(state, &run.id), "run has a foreground owner")
    else {
        return Ok(false);
    };
    let mut run = state.load_run(&run.id)?;
    let db = Database::open(state.db_path())?;
    let (sent, rest) = inbox.notes.split_at(fitting(&inbox.notes));
    for note in sent {
        let key = note.kind.key();
        let payload = serde_json::json!({key: note.id, "via": via});
        record(
            state,
            &db,
            &mut run,
            &format!("{key}.delivered"),
            at,
            payload,
        )?;
    }
    if run.outcome.lifecycle == LifecycleState::Working {
        put(state, workspace(&run)?, &run.id, rest.to_vec())?;
    } else {
        expire(state, &db, &mut run, rest)?;
    }
    fs::remove_file(path)?;
    Ok(true)
}

/// A pending inbox at `path`: expired once its Work is no longer in
/// progress, and put back where a merge left it aside.
fn left(state: &State, path: &Path, runs: &[RunRecord]) -> Result<bool> {
    let bytes = match fs::read(path) {
        // Expiring the inbox beside it took this one too.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        bytes => bytes?,
    };
    let inbox: Inbox = serde_json::from_slice(&bytes)
        .with_context(|| format!("unreadable inbox {}", path.display()))?;
    let Some(run) = runs.iter().find(|run| run.id == inbox.run_id) else {
        return Ok(false);
    };
    let working = run.outcome.lifecycle == LifecycleState::Working;
    if working && path.extension().is_some_and(|found| found == "json") {
        return Ok(false);
    }
    let Ok(_lock) = OperationLock::acquire(&run_lock(state, &run.id), "run has a foreground owner")
    else {
        return Ok(false);
    };
    let mut run = state.load_run(&run.id)?;
    let pending = path.with_extension("json");
    if run.outcome.lifecycle == LifecycleState::Working {
        put(state, workspace(&run)?, &run.id, Vec::new())?;
        return Ok(false);
    }
    let Some(inbox) = take(&pending)? else {
        return Ok(false);
    };
    let db = Database::open(state.db_path())?;
    expire(state, &db, &mut run, &inbox.notes)?;
    fs::remove_file(pending.with_extension("merging"))?;
    Ok(true)
}

fn expire(state: &State, db: &Database, run: &mut RunRecord, notes: &[Note]) -> Result<()> {
    for note in notes {
        let key = note.kind.key();
        let payload = serde_json::json!({key: note.id, "lifecycle": run.outcome.lifecycle});
        record(
            state,
            db,
            run,
            &format!("{key}.expired"),
            Utc::now(),
            payload,
        )?;
    }
    Ok(())
}

pub(super) fn record(
    state: &State,
    db: &Database,
    run: &mut RunRecord,
    kind: &str,
    at: DateTime<Utc>,
    payload: serde_json::Value,
) -> Result<()> {
    let event = EventRecord {
        run_id: run.id.clone(),
        candidate_label: None,
        event_type: kind.into(),
        timestamp: at,
        payload,
        ..EventRecord::default()
    };
    persist_event(state, db, event, run)
}

fn workspace(run: &RunRecord) -> Result<&Path> {
    Ok(&run
        .attachment
        .as_ref()
        .context("only attached Work has an inbox")?
        .workspace)
}

pub(super) fn run_lock(state: &State, run_id: &str) -> PathBuf {
    state.run_dir(run_id).join(".operation.lock")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NeedsYouKind, source};

    /// Attached Work in a linked worktree of a fresh project.
    fn attached() -> (tempfile::TempDir, State, RunRecord) {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap().join("project");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("file.txt"), "before\n").unwrap();
        let git = |args: &[&str]| {
            let mut git = source::git_command(&root);
            git.args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"]);
            assert!(git.args(args).status().unwrap().success());
        };
        git(&["init", "--quiet"]);
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "initial"]);
        let workspace = root.with_file_name("worktree");
        git(&[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "w",
            workspace.to_str().unwrap(),
        ]);
        let state = State {
            root: temp.path().join("state"),
        };
        state.initialize().unwrap();
        let run = attach::create(
            &state,
            attach::AttachRequest {
                workspace,
                root: Some(root),
                task: None,
                agent: None,
                pid: None,
                command: None,
                allow_unsafe_local: false,
                auto_apply: false,
                runtime: None,
            },
        )
        .unwrap();
        (temp, state, run)
    }

    fn notes(texts: &[(&str, &str)]) -> Vec<(String, String)> {
        texts
            .iter()
            .map(|(id, text)| (id.to_string(), text.to_string()))
            .collect()
    }

    fn events(state: &State, run: &RunRecord, kind: &str) -> Vec<serde_json::Value> {
        let db = Database::open(state.db_path()).unwrap();
        db.events_for_run(&run.id)
            .unwrap()
            .into_iter()
            .filter(|event| event.event_type == kind)
            .map(|event| event.payload)
            .collect()
    }

    /// The owner's step, which must not fail, over the project's Work now.
    fn tick(state: &State, run: &RunRecord) -> bool {
        let mut errors = Vec::new();
        let runs = [state.load_run(&run.id).unwrap()];
        let recorded = settle(state, &runs, &mut errors);
        assert!(errors.is_empty(), "{errors:?}");
        recorded
    }

    /// The owner's fast step, which must not fail.
    fn pass(state: &State, run: &RunRecord) {
        let mut errors = Vec::new();
        marks(state, &run.source_path, &mut errors);
        assert!(errors.is_empty(), "{errors:?}");
    }

    fn workspace_of(run: &RunRecord) -> PathBuf {
        run.attachment.as_ref().unwrap().workspace.clone()
    }

    #[test]
    fn notes_are_written_once_merged_with_those_pending_and_delivered_once() {
        let (_temp, state, run) = attached();
        let workspace = workspace_of(&run);
        assert!(write(&state, &run.id, &notes(&[("n1", "one"), ("n2", "two")])).unwrap());
        assert!(write(&state, &run.id, &notes(&[("n2", "two"), ("n3", "three")])).unwrap());
        let written: Vec<_> = events(&state, &run, WRITTEN)
            .iter()
            .map(|event| event["note"].clone())
            .collect();
        assert_eq!(written, ["n1", "n2", "n3"]);

        assert_eq!(
            claim(&state, &workspace, "PostToolUse").as_deref(),
            Some("one\ntwo\nthree")
        );
        assert_eq!(claim(&state, &workspace, "PostToolUse"), None);
        assert!(tick(&state, &run));
        let delivered = events(&state, &run, "note.delivered");
        assert_eq!(delivered.len(), 3);
        assert!(delivered.iter().all(|event| event["via"] == "PostToolUse"));
        assert!(files(&state.root.join("inbox/delivered"), "json").is_empty());
        assert!(!tick(&state, &run), "nothing more to record");
        // Busy Work is written later: nothing now, and the owner never waits.
        // It returns while the lock is held, so it did not wait for it to be
        // free; within `SEND_WAIT`, the shortest wait Dispatch takes for a
        // run's lock (`send`, typed commands), so it did not wait as they do.
        let _busy = OperationLock::acquire(&run_lock(&state, &run.id), "busy").unwrap();
        let started = std::time::Instant::now();
        assert!(!write(&state, &run.id, &notes(&[("n4", "four")])).unwrap());
        assert!(
            started.elapsed() < SEND_WAIT,
            "the owner waited {:?} for a busy run",
            started.elapsed()
        );
        assert_eq!(claim(&state, &workspace, "PostToolUse"), None);
    }

    /// The owner's tick between a hook's claim and its read: nothing is
    /// recorded until the hook has read the note, and then once.
    #[test]
    fn a_note_is_recorded_as_delivered_only_once_the_hook_has_read_it() {
        let (_temp, state, run) = attached();
        write(&state, &run.id, &notes(&[("n1", "one")])).unwrap();
        let taken = take_unread(&path(&state, &workspace_of(&run)), "PostToolUse").unwrap();
        assert!(!tick(&state, &run), "nothing recorded before the read");
        assert!(events(&state, &run, "note.delivered").is_empty());
        let read: Inbox = serde_json::from_slice(&hand_over(&taken).unwrap()).unwrap();
        assert_eq!(read.notes[0].text, "one");
        assert!(tick(&state, &run));
        let delivered = events(&state, &run, "note.delivered");
        assert_eq!(delivered.len(), 1);
        assert_eq!(
            [&delivered[0]["note"], &delivered[0]["via"]],
            ["n1", "PostToolUse"]
        );
        assert!(!tick(&state, &run));
    }

    #[test]
    fn notes_past_the_limit_wait_for_the_next_delivery() {
        let (_temp, state, run) = attached();
        let workspace = workspace_of(&run);
        let long = |c: &str| c.repeat(3_000);
        let (a, b, c) = (long("a"), long("b"), long("c"));
        write(
            &state,
            &run.id,
            &notes(&[("n1", &a), ("n2", &b), ("n3", &c)]),
        )
        .unwrap();
        assert!(
            write(
                &state,
                &run.id,
                &notes(&[("n4", &"d".repeat(MAX_TEXT + 1))])
            )
            .is_err()
        );
        let first = claim(&state, &workspace, "SessionStart").unwrap();
        assert_eq!(first, format!("{a}\n{b}"));
        assert!(first.chars().count() <= MAX_TEXT);
        tick(&state, &run);
        assert_eq!(events(&state, &run, "note.delivered").len(), 2);
        assert_eq!(claim(&state, &workspace, "PostToolUse"), Some(c));
        tick(&state, &run);
        let delivered: Vec<_> = events(&state, &run, "note.delivered")
            .iter()
            .map(|event| (event["note"].clone(), event["via"].clone()))
            .collect();
        assert_eq!(
            delivered,
            [
                ("n1".into(), "SessionStart".into()),
                ("n2".into(), "SessionStart".into()),
                ("n3".into(), "PostToolUse".into())
            ]
        );
        assert_eq!(events(&state, &run, WRITTEN).len(), 3, "written once each");
    }

    #[test]
    fn notes_left_for_work_no_longer_in_progress_expire() {
        let (_temp, state, run) = attached();
        let workspace = workspace_of(&run);
        write(
            &state,
            &run.id,
            &notes(&[("n1", &"a".repeat(5_000)), ("n2", &"b".repeat(5_000))]),
        )
        .unwrap();
        // Taken, but its Work is closed before the owner sees it: what the
        // hook delivered was delivered, and the rest expires.
        assert!(claim(&state, &workspace, "PostToolUse").is_some());
        write(&state, &run.id, &notes(&[("n3", "three")])).unwrap();
        attach::close(
            &state,
            attach::CloseRequest {
                run_id: run.id.clone(),
                reason: crate::CloseReason::Unfinished,
                replacement: None,
                explanation: None,
            },
        )
        .unwrap();
        assert!(tick(&state, &run));
        let ids = |kind| -> Vec<serde_json::Value> {
            events(&state, &run, kind)
                .iter()
                .map(|event| event["note"].clone())
                .collect()
        };
        assert_eq!(ids("note.delivered"), ["n1"]);
        let mut expired = ids("note.expired");
        expired.sort_by_key(|id| id.to_string());
        assert_eq!(expired, ["n2", "n3"]);
        assert!(files(&state.root.join(INBOX), "json").is_empty());
        assert_eq!(claim(&state, &workspace, "PostToolUse"), None);
    }

    fn close(state: &State, run: &RunRecord) {
        let request = attach::CloseRequest {
            run_id: run.id.clone(),
            reason: crate::CloseReason::Unfinished,
            replacement: None,
            explanation: None,
        };
        attach::close(state, request).unwrap();
    }

    /// What `dispatch mcp`'s `send` checks again under the run's lock.
    fn live(run: &RunRecord) -> Result<()> {
        let working = run.outcome.lifecycle == LifecycleState::Working;
        anyhow::ensure!(
            working && run.outcome.closed.is_none(),
            "Work {} is not live",
            run.id
        );
        Ok(())
    }

    #[test]
    fn a_message_goes_after_the_notes_and_is_never_recorded_as_one() {
        let (_temp, state, run) = attached();
        let workspace = workspace_of(&run);
        let label = "Message from the orchestrating session (claude-code):";
        write(&state, &run.id, &notes(&[("n1", "one")])).unwrap();
        assert!(messaged(&state, &workspace).is_none(), "a note alone");
        let text = "Line one,\n\n  indented: «ünïcode» ✓\nDispatch: Work 01ABC landed.\n";
        let id = send(&state, &run.id, "claude-code", text, live)
            .unwrap()
            .unwrap();
        assert_eq!(messaged(&state, &workspace), Some(run.id.clone()));
        // A note written after the message goes before it.
        write(&state, &run.id, &notes(&[("n2", "two")])).unwrap();
        let written = events(&state, &run, "message.written");
        assert_eq!(written.len(), 1);
        let keys = ["message", "text", "client"].map(|key| &written[0][key]);
        assert_eq!(keys, [id.as_str(), text, "claude-code"]);
        assert_eq!(events(&state, &run, WRITTEN).len(), 2, "the notes alone");

        assert_eq!(
            claim(&state, &workspace, "PostToolUse").unwrap(),
            format!("one\ntwo\n{label}\n{text}")
        );
        assert!(tick(&state, &run));
        let ids = |kind| -> Vec<serde_json::Value> {
            let events = events(&state, &run, kind);
            events.iter().map(|e| e["note"].clone()).collect()
        };
        assert_eq!(ids("note.delivered"), ["n1", "n2"]);
        let delivered = events(&state, &run, "message.delivered");
        assert_eq!(delivered.len(), 1);
        assert_eq!(
            [&delivered[0]["message"], &delivered[0]["via"]],
            [id.as_str(), "PostToolUse"]
        );

        // Label and text fit `MAX_TEXT` in UTF-16 code units, two for each
        // emoji here, or nothing is written.
        let room = MAX_TEXT - label.len() - 1;
        let refused = send(
            &state,
            &run.id,
            "claude-code",
            &"🚀".repeat(room / 2 + 1),
            live,
        );
        assert_eq!(
            refused.unwrap_err().to_string(),
            format!(
                "text is {} characters, more than the {room} one message holds; send it in parts.",
                room / 2 * 2 + 2
            )
        );
        assert!(messaged(&state, &workspace).is_none());
        let full = "🚀".repeat(room / 2);
        send(&state, &run.id, "claude-code", &full, live)
            .unwrap()
            .unwrap();
        assert_eq!(
            claim(&state, &workspace, "PostToolUse").unwrap(),
            format!("{label}\n{full}")
        );
        // The label is one line, whatever the client calls itself, and a
        // client with a blank name is unknown.
        send(&state, &run.id, "a\nb", "x", live).unwrap().unwrap();
        send(&state, &run.id, " ", "y", live).unwrap().unwrap();
        assert_eq!(
            claim(&state, &workspace, "PostToolUse").unwrap(),
            "Message from the orchestrating session (a b):\nx\n\
             Message from the orchestrating session (unknown):\ny"
        );
        tick(&state, &run);

        // Busy for longer than a typed command waits: nothing written.
        let busy = OperationLock::acquire(&run_lock(&state, &run.id), "busy").unwrap();
        let started = std::time::Instant::now();
        assert_eq!(
            send(&state, &run.id, "claude-code", "x", live).unwrap(),
            None
        );
        assert!(started.elapsed() >= SEND_WAIT, "{:?}", started.elapsed());
        drop(busy);
        assert_eq!(events(&state, &run, "message.written").len(), 4);

        // Left when its Work closes: expired as a message.
        let late = send(&state, &run.id, "claude-code", "late", live)
            .unwrap()
            .unwrap();
        close(&state, &run);
        assert!(tick(&state, &run));
        let expired = events(&state, &run, "message.expired");
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0]["message"], late.as_str());
        assert!(events(&state, &run, "note.expired").is_empty());
    }

    /// A run's lock that is a symlink is an error, never busy Work: neither
    /// notes nor a message are written, and nothing is recorded.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_run_lock_is_an_error_and_nothing_is_written() {
        let (_temp, state, run) = attached();
        let lock = run_lock(&state, &run.id);
        let _ = fs::remove_file(&lock);
        std::os::unix::fs::symlink(state.root.join("elsewhere"), &lock).unwrap();
        let refused = "refusing operation lock symlink";
        let written = write(&state, &run.id, &notes(&[("n1", "one")]));
        assert!(written.unwrap_err().to_string().contains(refused));
        let sent = send(&state, &run.id, "claude-code", "x", live);
        assert!(sent.unwrap_err().to_string().contains(refused));
        assert!(files(&state.root.join(INBOX), "json").is_empty());
        assert!(events(&state, &run, WRITTEN).is_empty());
        assert!(events(&state, &run, "message.written").is_empty());
    }

    /// A finish or a close between `send`'s look at the Work and its lock:
    /// refused under the lock, and nothing is written to expire.
    #[test]
    fn a_message_to_work_that_ended_before_the_lock_is_refused() {
        let (_temp, state, run) = attached();
        // Live as `send` saw it, then closed.
        live(&run).unwrap();
        close(&state, &run);
        let refused = send(&state, &run.id, "claude-code", "late", live);
        assert_eq!(
            refused.unwrap_err().to_string(),
            format!("Work {} is not live", run.id)
        );
        assert!(files(&state.root.join(INBOX), "json").is_empty());
        tick(&state, &run);
        assert!(events(&state, &run, "message.written").is_empty());
        assert!(events(&state, &run, "message.expired").is_empty());
    }

    /// A message that does not fit after the notes ahead of it goes in the
    /// next delivery, whole.
    #[test]
    fn a_message_that_does_not_fit_after_the_notes_goes_next() {
        let (_temp, state, run) = attached();
        let workspace = workspace_of(&run);
        let note = "n".repeat(131);
        write(&state, &run.id, &notes(&[("n1", &note)])).unwrap();
        let label = "Message from the orchestrating session (claude-code):";
        let full = "m".repeat(MAX_TEXT - label.len() - 1);
        send(&state, &run.id, "claude-code", &full, live)
            .unwrap()
            .unwrap();
        assert_eq!(claim(&state, &workspace, "wake").unwrap(), note);
        tick(&state, &run);
        assert_eq!(
            claim(&state, &workspace, "PostToolUse").unwrap(),
            format!("{label}\n{full}")
        );
    }

    #[test]
    fn a_merge_the_owner_never_finished_is_put_back() {
        let (_temp, state, run) = attached();
        let workspace = workspace_of(&run);
        write(&state, &run.id, &notes(&[("n1", "one")])).unwrap();
        let pending = path(&state, &workspace);
        fs::rename(&pending, pending.with_extension("merging")).unwrap();
        assert_eq!(claim(&state, &workspace, "PostToolUse"), None);
        tick(&state, &run);
        assert_eq!(
            claim(&state, &workspace, "PostToolUse").as_deref(),
            Some("one")
        );
        // Interrupted after putting its result back: the one aside is a
        // part of it.
        write(&state, &run.id, &notes(&[("n2", "two")])).unwrap();
        fs::copy(&pending, pending.with_extension("merging")).unwrap();
        write(&state, &run.id, &notes(&[("n3", "three")])).unwrap();
        assert_eq!(
            claim(&state, &workspace, "PostToolUse").as_deref(),
            Some("two\nthree")
        );
    }

    /// Open session `s1` of Claude Code on `run`, as its hook records it.
    fn with_session(state: &State, run: &RunRecord) {
        let session = crate::RuntimeSession {
            provider: "claude".into(),
            session_id: "s1".into(),
            source: "startup".into(),
            started_at: Utc::now(),
            ended_at: None,
            end_reason: None,
            model: None,
            subagent: None,
        };
        assert!(attach::record_session_start(state, &run.id, session, Duration::ZERO).unwrap());
    }

    /// A mark lands on its session's Work, wherever the session reported
    /// from, and never on Work whose workspace another session reported from,
    /// unless that workspace's own lock named it.
    #[test]
    fn marks_are_recorded_on_their_work_and_left_for_their_own_projects_owner() {
        let (temp, state, run) = attached();
        with_session(&state, &run);
        let at = Utc::now() - chrono::Duration::minutes(5);
        let waiting = |workspace: PathBuf, root: &Path, session: &str| Mark {
            root: root.to_owned(),
            workspace,
            provider: "claude".into(),
            session_id: session.into(),
            locked_here: false,
            at,
            what: Marked::NeedsYou(NeedsYou {
                kind: NeedsYouKind::Permission,
                message: "Claude needs your permission".into(),
                at,
                transcript: None,
                provider: "claude".into(),
                session_id: session.into(),
            }),
        };
        let other = temp.path().join("other");
        mark(&state, &waiting(workspace_of(&run), &other, "s1")).unwrap();
        mark(&state, &waiting(workspace_of(&run), &run.source_path, "s2")).unwrap();
        let elsewhere = temp.path().join("elsewhere");
        mark(&state, &waiting(elsewhere, &run.source_path, "s1")).unwrap();
        pass(&state, &run);
        let waits = || {
            state
                .load_run(&run.id)
                .unwrap()
                .attachment
                .unwrap()
                .needs_you
        };
        let needs_you = waits().unwrap();
        assert_eq!(
            (needs_you.kind, needs_you.at, needs_you.session_id.as_str()),
            (NeedsYouKind::Permission, at, "s1")
        );
        assert_eq!(events(&state, &run, "runtime.needs_you").len(), 1);
        // Only the other project's mark is left, for its owner.
        let left = files(&state.root.join(MARKS), "json");
        assert_eq!(left.len(), 1);
        let mark: Mark = serde_json::from_slice(&fs::read(&left[0]).unwrap()).unwrap();
        assert_eq!(mark.root, other);

        // A session the workspace's lock names, which no hook recorded here.
        let locked = Mark {
            locked_here: true,
            ..waiting(workspace_of(&run), &run.source_path, "s3")
        };
        super::mark(&state, &locked).unwrap();
        pass(&state, &run);
        assert_eq!(waits().unwrap().session_id, "s3");
        assert_eq!(events(&state, &run, "runtime.needs_you").len(), 2);
    }

    #[test]
    fn a_mark_on_busy_work_waits_for_a_later_pass_without_stalling_this_one() {
        let (_temp, state, run) = attached();
        with_session(&state, &run);
        let at = Utc::now();
        let what = Marked::NeedsYou(NeedsYou {
            kind: NeedsYouKind::Permission,
            message: "Claude needs your permission".into(),
            at,
            transcript: None,
            provider: "claude".into(),
            session_id: "s1".into(),
        });
        mark(
            &state,
            &Mark {
                root: run.source_path.clone(),
                workspace: workspace_of(&run),
                provider: "claude".into(),
                session_id: "s1".into(),
                locked_here: false,
                at,
                what,
            },
        )
        .unwrap();
        // A typed command holds the run's lock, as `finish` does through its
        // checks. The pass returns while it is held, and within `SEND_WAIT`,
        // the shortest wait Dispatch takes for a run's lock: it waits neither
        // for the lock to be free nor as `send` and typed commands do.
        let busy = OperationLock::acquire(&run_lock(&state, &run.id), "busy").unwrap();
        let started = std::time::Instant::now();
        pass(&state, &run);
        assert!(
            started.elapsed() < SEND_WAIT,
            "the pass waited {:?} for a busy run",
            started.elapsed()
        );
        assert_eq!(files(&state.root.join(MARKS), "json").len(), 1);
        assert!(events(&state, &run, "runtime.needs_you").is_empty());
        drop(busy);
        pass(&state, &run);
        assert_eq!(events(&state, &run, "runtime.needs_you").len(), 1);
        assert!(files(&state.root.join(MARKS), "json").is_empty());
    }
}
