//! Agent runtimes that report their sessions to Dispatch (`dispatch hook
//! <provider>`), so Work appears without anyone typing `attach`. A provider
//! adapter turns its runtime's own hook input into a `RuntimeEvent`; `ingest`
//! is the same for every provider and knows nothing of Claude sessions or
//! Codex threads. The Work is the workspace, never a session: sessions come
//! and go in it and are recorded as its actors. Nothing here decides a
//! verdict, verifies, applies or deletes; the project owner follows the Work
//! like any other.
//!
//! Hook input is untrusted. It never chooses the integration root (Dispatch
//! derives it from the workspace's own repository), and acts only in a
//! project someone chose to watch with `dispatch start`.
//!
//! A hook never waits on Dispatch: a session's end or a wait on the person
//! is left as a mark for the project owner, and notes and asks to catch up
//! are delivered to the agent from the files alone (`deliver`, `catch_up`):
//! to a session of the Work they are for, wherever its shell is.

pub mod claude;
pub mod codex;
pub mod cursor;
pub mod hermes;
pub mod mcp;

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

use crate::{
    AttachmentRecord, NeedsYou, NeedsYouKind, RuntimeSession, Subagent, WorkspaceOwner,
    orchestrator::{
        attach,
        background::{self, Watcher},
        catchup,
        inbox::{self, Mark, Marked},
        registration::{self, Outcome, Registration},
    },
    source,
    state::State,
};

/// The most hook input Dispatch reads.
pub const MAX_INPUT_BYTES: usize = 64 * 1024;

/// One runtime lifecycle event, in Dispatch's words.
pub struct RuntimeEvent {
    pub provider: &'static str,
    pub session_id: String,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub kind: EventKind,
    /// Whether the workspace's own lock names the session, as its runtime
    /// reads it: the session works there, though no hook may have recorded
    /// it on the Work there.
    pub locked_here: bool,
}

pub enum EventKind {
    /// `source` is the runtime's own word for how the session began.
    Start {
        source: String,
        resumed: bool,
        subagent: Option<Subagent>,
    },
    End {
        reason: String,
    },
    /// The runtime is about to delete the workspace at `cwd`.
    WorkspaceRemoved,
    /// The session waits on a person (`NeedsYou`). Never replied to.
    NeedsYou {
        kind: NeedsYouKind,
        message: String,
        transcript: Option<PathBuf>,
    },
}

/// Dispatch's hook in a runtime's own configuration, as that runtime's
/// module recognises it.
#[derive(Debug, PartialEq, Eq)]
pub enum Hook {
    Absent,
    /// Exactly as Dispatch writes it, running this command.
    Exact(String),
    /// Exactly as an earlier Dispatch wrote it, running this command: hooks
    /// this Dispatch updates.
    Earlier(String),
    /// A `… hook <provider>` hook not as any Dispatch wrote it: edited, or
    /// added by hand.
    Changed,
}

/// What the runtime should be told.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    Silent,
    /// Shown to the person in the agent's session.
    Notice(String),
}

const SHARED_CHECKOUT: &str = "Dispatch: this session works directly in your checkout, so \
     Dispatch cannot tell its edits from yours and does not track them. For tracked work, \
     start the agent in its own worktree (claude --worktree) or with dispatch attach -- claude.";

/// Validate an event's fields; anything malformed is refused whole.
pub fn validate(event: &RuntimeEvent) -> Result<()> {
    anyhow::ensure!(session_id(&event.session_id), "invalid session id");
    anyhow::ensure!(
        event.cwd.is_absolute() && event.cwd.as_os_str().len() <= 4096,
        "the working directory must be an absolute path"
    );
    let word = match &event.kind {
        EventKind::Start {
            source, subagent, ..
        } => {
            let kind = subagent.as_ref().and_then(|s| s.agent_type.as_ref());
            anyhow::ensure!(
                kind.is_none_or(
                    |kind| kind.len() <= 128 && kind.bytes().all(|b| b.is_ascii_graphic())
                ),
                "invalid agent type"
            );
            source.as_str()
        }
        EventKind::End { reason } => reason.as_str(),
        EventKind::WorkspaceRemoved => "removed",
        EventKind::NeedsYou {
            message,
            transcript,
            ..
        } => {
            anyhow::ensure!(
                message.len() <= 512 && !message.chars().any(char::is_control),
                "invalid message"
            );
            anyhow::ensure!(
                transcript
                    .as_ref()
                    .is_none_or(|path| path.is_absolute() && path.as_os_str().len() <= 4096),
                "the transcript must be an absolute path"
            );
            "needs_you"
        }
    };
    anyhow::ensure!(
        word.len() <= 32
            && word
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'_'),
        "invalid event detail"
    );
    anyhow::ensure!(
        event
            .model
            .as_ref()
            .is_none_or(|model| model.len() <= 128 && model.bytes().all(|b| b.is_ascii_graphic())),
        "invalid model"
    );
    Ok(())
}

/// Whether `id` is a session id Dispatch takes: short, and safe as a file
/// name.
pub(crate) fn session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Apply one event. Sessions are followed only in a watched project; a
/// workspace about to be deleted keeps its Work's Δ either way.
pub fn ingest(state: &State, event: RuntimeEvent) -> Result<Reply> {
    let began = process_started();
    validate(&event)?;
    if !matches!(event.kind, EventKind::WorkspaceRemoved) && unwatched(state, &event.cwd) {
        return Ok(Reply::Silent);
    }
    let cwd = source::resolve_source(Some(&event.cwd)).context("the working directory")?;
    let Some(workspace) = source::checkout_top(&cwd)? else {
        // A plain directory has no separate workspace to follow.
        return Ok(Reply::Silent);
    };
    if let EventKind::WorkspaceRemoved = event.kind {
        return removed(state, &workspace);
    }
    let root = source::repo_identity(&workspace)?
        .context("the checkout lost its repository")?
        .main_worktree;
    // A project whose owner stopped without `dispatch stop` is still watched:
    // its owner comes back while this session is registered.
    if !matches!(background::watcher(state, &root)?, Watcher::Watched(_))
        && !background::revive_in_background(state, &root)
    {
        return Ok(Reply::Silent);
    }
    match event.kind {
        EventKind::Start {
            source,
            resumed,
            subagent,
        } if workspace != root => {
            let session = RuntimeSession {
                provider: event.provider.into(),
                session_id: event.session_id,
                source,
                started_at: Utc::now(),
                ended_at: None,
                end_reason: None,
                model: event.model,
                subagent,
            };
            start(state, &root, &workspace, session, resumed, began)
        }
        // Only a fresh start is known to stay in the checkout: a resumed
        // session reports it before re-entering its worktree.
        EventKind::Start { source, .. } if source == "startup" => {
            Ok(Reply::Notice(SHARED_CHECKOUT.into()))
        }
        EventKind::Start { .. } => Ok(Reply::Silent),
        // The owner records these on the session's Work (`inbox::settle`).
        EventKind::End { reason } => {
            let what = Marked::SessionEnd { reason };
            leave_mark(
                state,
                root,
                workspace,
                event.provider,
                event.session_id,
                event.locked_here,
                what,
            )
        }
        EventKind::NeedsYou {
            kind,
            message,
            transcript,
        } => {
            let what = Marked::NeedsYou(NeedsYou {
                kind,
                message,
                at: Utc::now(),
                transcript,
                provider: event.provider.into(),
                session_id: event.session_id.clone(),
            });
            leave_mark(
                state,
                root,
                workspace,
                event.provider,
                event.session_id,
                event.locked_here,
                what,
            )
        }
        EventKind::WorkspaceRemoved => Ok(Reply::Silent),
    }
}

fn leave_mark(
    state: &State,
    root: PathBuf,
    workspace: PathBuf,
    provider: &str,
    session_id: String,
    locked_here: bool,
    what: Marked,
) -> Result<Reply> {
    let mark = Mark {
        root,
        workspace,
        provider: provider.into(),
        session_id,
        locked_here,
        at: Utc::now(),
        what,
    };
    inbox::mark(state, &mark)?;
    Ok(Reply::Silent)
}

/// Whether a hook's session takes what waits for the Work whose ID it is
/// given (`holds`, say); `None` takes it by directory alone.
pub(crate) type Takes<'a> = Option<&'a dyn Fn(&str) -> bool>;

/// The notes pending for the workspace that holds `cwd`, claimed for
/// delivery through `via`, the runtime's event, when `takes` accepts the
/// Work they are for. Found from the files alone (`workspace`): no Git
/// command, database, lock or network is involved.
pub(crate) fn deliver(state: &State, cwd: &Path, via: &str, takes: Takes) -> Option<String> {
    let workspace = accepted(cwd, takes, |w| inbox::recipient(state, w))?;
    inbox::claim(state, &workspace, via)
}

/// The ask to catch up pending for the workspace that holds `cwd`, claimed
/// for delivery through `via` (`stop`, `wake`, `verify` or `turn`), found as
/// notes are.
pub(crate) fn catch_up(state: &State, cwd: &Path, via: &str, takes: Takes) -> Option<String> {
    let workspace = accepted(cwd, takes, |w| catchup::recipient(state, w))?;
    catchup::claim(state, &workspace, via)
}

/// The workspace that holds `cwd`, when `takes` accepts the Work that what
/// waits there is for (`recipient`).
fn accepted(
    cwd: &Path,
    takes: Takes,
    recipient: impl FnOnce(&Path) -> Option<String>,
) -> Option<PathBuf> {
    let workspace = workspace(cwd)?;
    match takes {
        Some(takes) => takes(&recipient(&workspace)?).then_some(workspace),
        None => Some(workspace),
    }
}

/// Whether Work `run_id`'s record, its `metadata.json` alone, has the
/// session `provider` names `id` open: a session takes only its own Work's
/// notes and asks, though its shell may have gone into another Work's
/// worktree.
pub(crate) fn holds(state: &State, run_id: &str, (provider, id): (&str, &str)) -> bool {
    let run = std::fs::read(state.metadata_path(run_id))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<crate::RunRecord>(&bytes).ok());
    run.and_then(|run| run.attachment)
        .is_some_and(|attachment| {
            attachment.sessions.iter().any(|session| {
                session.provider == provider
                    && session.session_id == id
                    && session.ended_at.is_none()
            })
        })
}

/// The workspace that holds `cwd`, from the files alone: the nearest
/// directory above it with a `.git`, as a canonical path.
pub(crate) fn workspace(cwd: &Path) -> Option<PathBuf> {
    if !cwd.is_absolute() {
        return None;
    }
    let cwd = std::fs::canonicalize(cwd).ok()?;
    cwd.ancestors()
        .find(|directory| std::fs::symlink_metadata(directory.join(".git")).is_ok())
        .map(Path::to_owned)
}

/// The top-level string and boolean fields of the JSON object `input`
/// begins with, read until `input` ends or stops being one: a payload's head
/// says what the event is however large the rest, a tool's output or a whole
/// conversation, may be.
pub(crate) fn head(input: &[u8]) -> std::collections::HashMap<String, serde_json::Value> {
    struct Fields<'a>(&'a mut std::collections::HashMap<String, serde_json::Value>);
    impl<'de> serde::de::Visitor<'de> for Fields<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a JSON object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<String>()? {
                let value = map.next_value()?;
                if let serde_json::Value::String(_) | serde_json::Value::Bool(_) = value {
                    self.0.insert(key, value);
                }
            }
            Ok(())
        }
    }
    let mut fields = std::collections::HashMap::new();
    let mut input = serde_json::Deserializer::from_slice(input);
    let _ = serde::Deserializer::deserialize_map(&mut input, Fields(&mut fields));
    fields
}

/// Whether a session in `cwd` is outside every watched project, decided from
/// the files alone, without Git or the database: there is no repository
/// there, or the serve lock of the one there is free and no owner stopped
/// without `dispatch stop`. Anything it cannot read for certain is left to
/// Git.
fn unwatched(state: &State, cwd: &Path) -> bool {
    let Ok(cwd) = std::fs::canonicalize(cwd) else {
        return false;
    };
    match main_worktree(&cwd) {
        Some(None) => true,
        Some(Some(root)) => {
            matches!(background::watcher(state, &root), Ok(Watcher::NotWatched))
                && !background::stopped_owner(state, &root)
        }
        None => false,
    }
}

/// The main worktree of the repository Git would find from `cwd`, read from
/// the nearest `.git`: `Some(None)` when there is none. `None` when it is a
/// shape this does not read: a `.git` that is not a repository, a separate
/// Git directory or submodule, or a configuration that may move the work
/// tree.
pub(crate) fn main_worktree(cwd: &Path) -> Option<Option<PathBuf>> {
    for directory in cwd.ancestors() {
        let dot_git = directory.join(".git");
        let Ok(metadata) = std::fs::symlink_metadata(&dot_git) else {
            continue;
        };
        let (gitdir, common) = if metadata.is_dir() {
            (dot_git.clone(), dot_git)
        } else if metadata.file_type().is_symlink() {
            return None;
        } else {
            let gitdir = claude::linked_gitdir(directory)?;
            let common = PathBuf::from(
                std::fs::read_to_string(gitdir.join("commondir"))
                    .ok()?
                    .trim(),
            );
            let common = std::fs::canonicalize(gitdir.join(common)).ok()?;
            (gitdir, common)
        };
        let config = std::fs::read_to_string(common.join("config")).ok()?;
        let moves = config.lines().any(|line| {
            let line: String = line
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
                .to_ascii_lowercase();
            line.starts_with("worktree") || line == "bare=true" || line.starts_with("[include")
        });
        if moves
            || !gitdir.join("HEAD").is_file()
            || common.file_name() != Some(std::ffi::OsStr::new(".git"))
        {
            return None;
        }
        return Some(Some(common.parent()?.to_owned()));
    }
    Some(None)
}

/// The runtime is about to delete `workspace`: the last chance to keep its
/// Work's Δ, whether or not the project is still watched. An error here must
/// stop the deletion (the adapter's job).
fn removed(state: &State, workspace: &Path) -> Result<Reply> {
    registration::publish_first(state, workspace, Duration::from_secs(60))?;
    let Some(run_id) = attach::find_active_attachment(state, workspace)? else {
        return Ok(Reply::Silent);
    };
    let files_changed = attach::freeze_removed_workspace(state, &run_id)?;
    let id = &run_id;
    // With the person's consent the owner runs the checks next; say so. The
    // changes are already kept, so nothing here may fail the hook.
    let consented = state
        .load_run(&run_id)
        .is_ok_and(|run| attach::finishes_by_consent(state, &run).unwrap_or(false));
    Ok(Reply::Notice(if files_changed == 0 {
        format!("Dispatch closed Work {id}: the worktree held no changes.")
    } else if consented {
        format!(
            "Dispatch kept this worktree's changes as Work {id} and will run the project's \
             checks on them, as you allowed; then it waits for your review."
        )
    } else {
        format!(
            "Dispatch kept this worktree's changes as Work {id}; finish it, or close it: \
             dispatch finish {id} or dispatch close {id} --reason workspace-removed."
        )
    }))
}

/// A subagent's run in `workspace`, a canonical path, stopped: keep the exact
/// Δ of its Work, if it has any, and record the stop on its open sessions.
/// It decides within registration's budget from this process's start, as
/// `SubagentStop` has the minute `SessionStart` has.
pub(crate) fn stopped(state: &State, workspace: &Path, agent_id: &str) -> Result<Reply> {
    let deadline = process_started().0 + registration::budget();
    let left = deadline.saturating_duration_since(Instant::now());
    registration::publish_first(state, workspace, left)?;
    if let Some(run_id) = attach::find_active_attachment(state, workspace)? {
        attach::freeze_at_stop(state, &run_id, agent_id, deadline)?;
    }
    Ok(Reply::Silent)
}

/// A session starting in a separate workspace: new Work the first time, with
/// S0 taken now, before the session's first turn; another session on the same
/// Work afterwards. Registration decides within its budget from `began`.
fn start(
    state: &State,
    root: &Path,
    workspace: &Path,
    session: RuntimeSession,
    resumed: bool,
    began: (Instant, DateTime<Utc>),
) -> Result<Reply> {
    let registration = Registration {
        version: 1,
        run_id: ulid::Ulid::new().to_string(),
        workspace: workspace.to_owned(),
        root: root.to_owned(),
        s0_commit: String::new(),
        session,
        resumed,
        consented: false,
        started_at: began.1,
        reopens: None,
        not_reopened: None,
    };
    // The full id: sessions started together share their first characters.
    Ok(
        match registration::register(state, registration, began.0)? {
            None => Reply::Silent,
            Some(Outcome::Registered { run_id }) => Reply::Notice(format!(
                "Dispatch is tracking this worktree as Work {}; see it with dispatch watch.",
                run_id
            )),
            Some(Outcome::Pending { run_id }) => {
                Reply::Notice(registration::notice_pending(&run_id))
            }
            Some(Outcome::Untracked) => Reply::Notice(registration::NOTICE_UNTRACKED.into()),
        },
    )
}

/// When this process started: `main` records it before anything else, and a
/// hook's deadline counts from it. Exec and runtime start-up before `main` are
/// not counted; the budget's margin under the runtime's timeout covers them.
static STARTED: std::sync::OnceLock<(Instant, DateTime<Utc>)> = std::sync::OnceLock::new();

/// Record this process's start; called first thing in `main`.
pub fn mark_process_start() {
    let _ = STARTED.set((Instant::now(), Utc::now()));
}

fn process_started() -> (Instant, DateTime<Utc>) {
    *STARTED.get_or_init(|| (Instant::now(), Utc::now()))
}

/// The managed launch, which avoids beginning from other source.
const ATTACH_ADVICE: &str = "Work started with dispatch attach -- <agent> begins from the \
     current source, including uncommitted changes.";

/// The advice for Work that began from source other than the project's: the
/// managed launch, then the runtime's own for a workspace it made. A
/// subagent's parent starts it, so its Work has only Claude Code's.
pub fn start_advice(attachment: &AttachmentRecord) -> &'static [&'static str] {
    if attachment.workspace_owner != WorkspaceOwner::Runtime {
        return &[ATTACH_ADVICE];
    }
    match attachment.sessions.first() {
        Some(session) if session.subagent.is_some() => &[claude::SUBAGENT_START_ADVICE],
        Some(session) if session.provider == "claude" => &[ATTACH_ADVICE, claude::START_ADVICE],
        _ => &[ATTACH_ADVICE],
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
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
    }

    /// A repository at `<temp>/repo` with a linked worktree at `<temp>/wt`.
    fn project() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = fs::canonicalize(temp.path()).unwrap().join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
        git(&repo, &["init", "--quiet"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "--quiet", "-m", "initial"]);
        git(&repo, &["worktree", "add", "--quiet", "-b", "wt", "../wt"]);
        let worktree = repo.with_file_name("wt");
        (temp, repo, worktree)
    }

    #[test]
    fn the_main_worktree_is_read_as_git_would_find_it_or_left_to_git() {
        let (temp, repo, worktree) = project();
        for path in [
            repo.clone(),
            repo.join("src"),
            worktree.clone(),
            worktree.join("src"),
        ] {
            let main = source::repo_identity(&path).unwrap().unwrap().main_worktree;
            assert_eq!(main_worktree(&path), Some(Some(main)), "{}", path.display());
        }
        let plain = fs::canonicalize(temp.path()).unwrap().join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert_eq!(main_worktree(&plain), Some(None));

        // Shapes this does not read are Git's to answer.
        fs::create_dir_all(plain.join("fake/.git")).unwrap();
        assert_eq!(main_worktree(&plain.join("fake")), None, "not a repository");
        let separate = plain.join("separate");
        fs::create_dir_all(&separate).unwrap();
        git(
            &separate,
            &["init", "--quiet", "--separate-git-dir", "../separate.git"],
        );
        assert_eq!(main_worktree(&separate), None);
        git(&repo, &["config", "core.worktree", "/elsewhere"]);
        assert_eq!(main_worktree(&worktree), None);
    }

    #[test]
    fn a_session_outside_every_watched_project_is_decided_without_git() {
        let (temp, repo, worktree) = project();
        let state = State {
            root: temp.path().join("state"),
        };
        assert!(unwatched(&state, &worktree));
        let serving = background::acquire(&state, &repo).unwrap();
        assert!(!unwatched(&state, &worktree));
        assert!(!unwatched(&state, &repo.join("src")));
        let plain = temp.path().join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert!(unwatched(&state, &plain));
        drop(serving);

        // A configuration Git cannot read: Git fails, the files still say
        // nobody watches this project, and the session is left alone.
        fs::write(repo.join(".git/config"), "this is [not a config\n").unwrap();
        assert!(source::inspect_source(&worktree).is_err());
        assert!(unwatched(&state, &worktree));
        let event = RuntimeEvent {
            provider: "claude",
            session_id: "s1".into(),
            cwd: worktree.clone(),
            model: None,
            kind: EventKind::Start {
                source: "startup".into(),
                resumed: false,
                subagent: None,
            },
            locked_here: false,
        };
        assert_eq!(ingest(&state, event).unwrap(), Reply::Silent);
        let waiting = RuntimeEvent {
            provider: "claude",
            session_id: "s1".into(),
            cwd: worktree.clone(),
            model: None,
            kind: EventKind::NeedsYou {
                kind: NeedsYouKind::Permission,
                message: "Claude needs your permission".into(),
                transcript: Some(temp.path().join("s1.jsonl")),
            },
            locked_here: false,
        };
        assert_eq!(ingest(&state, waiting).unwrap(), Reply::Silent);
        assert!(!state.db_path().exists(), "nothing opened the database");
    }

    #[test]
    fn a_payloads_head_is_read_however_the_rest_ends() {
        let whole = br#"{"session_id": "s1", "effort": {"level": "high"}, "n": 3,
            "hook_event_name": "PostToolUse", "stop_hook_active": true,
            "tool_response": {"stdout": "a very long"}}"#;
        let fields = head(whole);
        assert_eq!(fields["hook_event_name"], "PostToolUse");
        assert_eq!(fields["session_id"], "s1");
        assert_eq!(fields["stop_hook_active"], true);
        assert_eq!(fields.len(), 3, "only strings and booleans: {fields:?}");
        // Cut inside the tool's output, as a bounded read cuts it.
        let cut = &whole[..whole.len() - 12];
        assert_eq!(head(cut)["hook_event_name"], "PostToolUse");
        for other in [&b""[..], b"[1, 2]", b"not json", b"\"text\""] {
            assert!(head(other).is_empty());
        }
    }
}
