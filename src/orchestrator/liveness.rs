//! Whether the agent of attached Work still runs, from what its runtime
//! records (`docs/plan-0.4.13.md` §3 C). A Claude worktree's session lock names
//! its process; Dispatch records that process once it sees it running, and
//! when it is gone, or its lock released, records the end of the sessions it
//! ran, through the same path a hook's `SessionEnd` takes. The Work then reads
//! `idle`. Nothing here finishes, applies, closes or signals anything.
//!
//! A Hermes worktree's lock, `hermes pid=<pid>`, or Hermes 0.23.2's `hermes
//! pid=<pid> db=<path>`, names its process without a start time: it is
//! followed the same way, the process told apart from a recycled pid by
//! having started no later than the worktree was made. A worktree Hermes
//! 0.23.2 keeps at exit keeps that lock, naming the exited pid, so its end is
//! seen through the lock.
//!
//! Removal does not stop this. Hermes 0.18.2 removes its worktree as its
//! process exits, and Dispatch notes the removal, by its hook or by seeing the
//! worktree gone, usually before it sees the process gone. The lock went with
//! the worktree, so the recorded process is followed by its exact identity
//! alone: once it is gone, its sessions end as for any other gone process.
//! Hermes's hook records the removal before Hermes releases the lock, so a
//! released lock is judged on the Work's record as read after the lock.
//!
//! Codex's and Cursor Agent's worktrees name no process (`discovery::
//! UNOBSERVED`): their liveness is `Unknown` for good, so their Work never
//! reads "agent running" and no end of their sessions is ever recorded. No
//! process is guessed at: Cursor's lingering `worker-server` is not the agent.
//!
//! A Claude Code subagent's run that stops while a shell it started still
//! runs keeps its worktree's agent lock for good (2.1.335): its session also
//! ends once Claude Code itself lists it as no longer running, as each
//! `Stop` and `SubagentStop` of its parent session lists the session's
//! running tasks. The hooks leave those lists here (`mark_tasks`).

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Result, bail};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{attach::end_session, persist_event};
use crate::{
    EventRecord, LifecycleState, RunMode, RunRecord, RuntimeSession, WorkspaceOwner,
    db::Database,
    lock::OperationLock,
    process::{self, IdentityState, ProcessIdentity},
    runtime::{
        claude::{self, Liveness, Lock},
        hermes,
    },
    state::{State, write_atomically},
};

/// One owner tick for `root`, with the runs the owner loaded: reads each
/// followed Claude worktree's lock, and at most one `ps` per lock. A run whose
/// lock is busy is left for the next tick.
pub(crate) fn observe(state: &State, root: &Path, runs: &[RunRecord]) -> Result<()> {
    let mut failed = Ok(());
    for run in runs {
        if let Err(error) = observe_run(state, root, run) {
            failed = Err(error);
        }
    }
    failed
}

fn observe_run(state: &State, root: &Path, run: &RunRecord) -> Result<()> {
    let Some(attachment) = run.attachment.as_ref() else {
        return Ok(());
    };
    // Only a workspace the runtime made: a person's attach, with or without
    // `--pid`, is theirs. Finished Work is followed while it still records its
    // agent, or a subagent's session is open: a session that outlives
    // `finish`, even by a moment, still has its end recorded.
    if run.mode != RunMode::Attached || attachment.workspace_owner != WorkspaceOwner::Runtime {
        return Ok(());
    }
    // A subagent's Work, unless a session of the person's, started there
    // since, is open: that one's own lock is followed as any session's.
    let open = |s: &&RuntimeSession| s.ended_at.is_none();
    let sessions = || attachment.sessions.iter();
    if sessions().filter(open).any(|s| s.subagent.is_some())
        && sessions().filter(open).all(|s| s.subagent.is_some())
    {
        let lock = claude::worktree_signals(&attachment.workspace).lock;
        if matches!(lock, None | Some(Lock::Agent { .. })) {
            return observe_subagent(state, run, lock);
        }
    }
    if run.outcome.lifecycle == LifecycleState::Finished && attachment.agent_process.is_none() {
        return Ok(());
    }
    if attachment.workspace_removed.is_some() {
        return follow_removed(state, run);
    }
    let workspace = attachment.workspace.as_path();
    let signals = claude::worktree_signals(workspace);
    // The lock's process, with its start when the lock records one.
    let session = if claude::made_by_claude(root, workspace, &signals) {
        match signals.lock {
            Some(Lock::Session { pid, start, .. }) => Some((pid, Some(start))),
            _ => None,
        }
    } else if hermes::made(root, workspace) {
        hermes::locked_pid(workspace).map(|pid| (pid, None))
    } else {
        return Ok(());
    };
    let recorded = attachment.agent_process.as_ref();
    // `run` was loaded before the lock was read, and Hermes's hook records
    // the worktree's removal before Hermes releases the lock: a lock that no
    // longer names the recorded process is judged on the record as it is now.
    let released =
        recorded.is_some_and(|old| session.as_ref().is_none_or(|(pid, _)| *pid != old.pid));
    if released {
        let now = state.load_run(&run.id)?;
        if now
            .attachment
            .as_ref()
            .is_some_and(|attachment| attachment.workspace_removed.is_some())
        {
            return follow_removed(state, &now);
        }
        // A worktree being deleted reads as unlocked. Git deletes the
        // worktree before its metadata, so only one still there was released;
        // a removal is noted when the worktree is gone.
        if !workspace.join(".git").exists() {
            return Ok(());
        }
    }
    match (recorded, session) {
        (None, None) => Ok(()),
        // Running: record it. Gone or Unknown, never seen running: nothing.
        (None, Some((pid, start))) => match running(workspace, pid, start.as_deref()) {
            Some(identity) => set_agent_process(state, &run.id, None, Some(identity)),
            None => Ok(()),
        },
        // The lock still names the recorded process: it ended if that exact
        // process is gone, as `claude -p` leaves it. Unknown proves nothing.
        (Some(old), Some((pid, start))) if pid == old.pid => {
            match lock_liveness(workspace, pid, start.as_deref()) {
                Liveness::Gone => {
                    end_sessions(state, run, |_| true, "process_gone")?;
                    set_agent_process(state, &run.id, Some(old), None)
                }
                Liveness::Running | Liveness::Unknown => Ok(()),
            }
        }
        // Another session locked the worktree: the recorded process's lock was
        // released. Sessions that began before the new process stay its own.
        (Some(old), Some((pid, start))) => {
            if let Some(since) = start.as_deref().and_then(lock_start) {
                end_sessions(state, run, |s| s.started_at < since, "lock_released")?;
            }
            let new = running(workspace, pid, start.as_deref());
            set_agent_process(state, &run.id, Some(old), new)
        }
        (Some(old), None) => {
            end_sessions(state, run, |_| true, "lock_released")?;
            set_agent_process(state, &run.id, Some(old), None)
        }
    }
}

/// A Claude Code subagent's Work, with no other session open in it, its
/// worktree's `lock` an agent lock or none. That lock names the process of
/// its parent session, which every subagent of that session shares, so no
/// process is ever recorded for it. A session whose run started under the
/// lock ends once the lock goes, or once its process is gone (the parent
/// exited), whether or not its stop came, or once it stopped and Claude Code
/// lists it as no longer running (`not_running`). A run that started without
/// it, as a resumed run does, ends at its stop (`freeze_at_stop`), or here
/// when no lock is held and that stop could not end it; a lock left behind by
/// a parent gone is not its own.
fn observe_subagent(state: &State, run: &RunRecord, lock: Option<Lock>) -> Result<()> {
    let locked = |s: &RuntimeSession| s.subagent.as_ref().is_some_and(|s| s.locked);
    let stopped = |s: &RuntimeSession| s.subagent.as_ref().is_some_and(|s| s.stopped_at.is_some());
    match lock {
        Some(lock) => match claude::liveness(&lock) {
            Liveness::Gone => end_sessions(state, run, locked, "process_gone"),
            Liveness::Running | Liveness::Unknown => {
                end_not_running(state, run, |s| locked(s) && stopped(s))
            }
        },
        None => end_sessions(state, run, |s| locked(s) || stopped(s), "lock_released"),
    }
}

/// Under the state root: the running tasks (`background_tasks`) that the
/// `Stop` and `SubagentStop` payloads of a Claude Code session list, left by
/// its hooks. `<session>.<agent id>.json` is the list that subagent's own
/// latest stop gave, and `<session>.json` the newest any payload of that
/// session gave since one of its subagents stopped.
const TASKS: &str = "tasks";

/// Why a subagent's session ended once Claude Code listed it as no longer
/// running.
const NOT_RUNNING: &str = "not_running";

/// A task a payload lists as running: a subagent, by its agent id, a shell,
/// or another kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Task {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
}

/// The running tasks of one payload, as its hook read them: its event, its
/// `agent_id`, if any, and when the hook started.
#[derive(Serialize, Deserialize)]
pub(crate) struct Listed {
    pub at: DateTime<Utc>,
    pub event: String,
    pub agent: Option<String>,
    pub tasks: Vec<Task>,
}

/// Where the newest list of `session` is kept, or, for `agent`, the list
/// its own latest stop gave. Neither ID can hold a `.`.
fn listed_at(state: &State, session: &str, agent: Option<&str>) -> PathBuf {
    let name = match agent {
        Some(agent) => format!("{session}.{agent}.json"),
        None => format!("{session}.json"),
    };
    state.root.join(TASKS).join(name)
}

/// The hook's side, for a payload of `session`, a Claude Code session ID,
/// that lists running tasks (`listed`: `None` without a list, as 2.1.296
/// sends it, or with one past what Dispatch reads). The own stop of
/// `subagent`, in its own worktree, keeps its list for it, and it is the
/// session's newest; one without a list keeps nothing for it. Any other
/// payload's list is the newest of a session one of whose subagents
/// stopped, and is not read otherwise.
pub(crate) fn mark_tasks(
    state: &State,
    session: &str,
    subagent: Option<&str>,
    listed: impl FnOnce() -> Option<Listed>,
) -> Result<()> {
    let newest = listed_at(state, session, None);
    let Some(agent) = subagent else {
        return match newest.exists().then(listed).flatten() {
            Some(listed) => write_atomically(&newest, &serde_json::to_vec(&listed)?),
            None => Ok(()),
        };
    };
    let own = listed_at(state, session, Some(agent));
    let Some(listed) = listed() else {
        return match fs::remove_file(&own) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    };
    // Lists no stop has written for a day are of sessions long over.
    for entry in fs::read_dir(state.root.join(TASKS))
        .into_iter()
        .flatten()
        .flatten()
    {
        let age = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|t| t.elapsed());
        if age.is_ok_and(|age| age.is_ok_and(|age| age > Duration::from_secs(24 * 60 * 60))) {
            let _ = fs::remove_file(entry.path());
        }
    }
    let bytes = serde_json::to_vec(&listed)?;
    write_atomically(&own, &bytes)?;
    write_atomically(&newest, &bytes)
}

/// Whether Claude Code lists `agent`, a subagent of `session`, as no longer
/// running: a payload of that session later than the agent's own latest
/// stop lists neither the agent nor any task that stop listed, but another
/// subagent. What that stop listed and that payload, if so.
fn not_running(state: &State, session: &str, agent: &str) -> Option<(Listed, Listed)> {
    let read =
        |path: PathBuf| -> Option<Listed> { serde_json::from_slice(&fs::read(path).ok()?).ok() };
    let stop = read(listed_at(state, session, Some(agent)))?;
    let later = read(listed_at(state, session, None))?;
    let runs =
        |task: &Task| task.id == agent || (task.kind != "subagent" && stop.tasks.contains(task));
    (later.at > stop.at && !later.tasks.iter().any(runs)).then_some((stop, later))
}

/// `not_running` for the subagent of `session`, one of `sessions`, with
/// where its stop's list is kept. Its parent session is the one a session
/// of that subagent recorded: discovery's records none.
fn reported(
    state: &State,
    session: &RuntimeSession,
    sessions: &[RuntimeSession],
) -> Option<(PathBuf, Listed, Listed)> {
    let agent = &session.subagent.as_ref()?.agent_id;
    let parent = sessions
        .iter()
        .filter_map(|s| s.subagent.as_ref().filter(|s| &s.agent_id == agent))
        .find_map(|s| s.parent_session.as_deref())?;
    let (stop, later) = not_running(state, parent, agent)?;
    Some((listed_at(state, parent, Some(agent)), stop, later))
}

/// End each open session of `run` that `waits` once Claude Code lists its
/// subagent as no longer running (`reported`), judged again under the run's
/// lock, with what its stop and that later payload listed; that stop's list
/// is then let go. A run busy now is left for the next tick.
fn end_not_running(
    state: &State,
    run: &RunRecord,
    waits: impl Fn(&RuntimeSession) -> bool,
) -> Result<()> {
    let ends = |session: &RuntimeSession, sessions: &[RuntimeSession]| {
        (session.ended_at.is_none() && waits(session))
            .then(|| reported(state, session, sessions))
            .flatten()
    };
    let sessions = run.attachment.as_ref().map_or(&[][..], |a| &a.sessions[..]);
    if !sessions
        .iter()
        .any(|session| ends(session, sessions).is_some())
    {
        return Ok(());
    }
    let Ok(_lock) = OperationLock::acquire(
        &state.run_dir(&run.id).join(".operation.lock"),
        "attached work is busy",
    ) else {
        return Ok(());
    };
    let mut run = state.load_run(&run.id)?;
    let Some(attachment) = run.attachment.as_mut() else {
        return Ok(());
    };
    let sessions = attachment.sessions.clone();
    let mut ended = Vec::new();
    for session in &mut attachment.sessions {
        let Some((kept, stop, later)) = ends(session, &sessions) else {
            continue;
        };
        session.ended_at = Some(Utc::now());
        session.end_reason = Some(NOT_RUNNING.into());
        let payload = serde_json::json!({
            "provider": session.provider, "session_id": session.session_id,
            "reason": NOT_RUNNING, "stop": stop, "later": later,
        });
        ended.push((kept, payload));
    }
    if ended.is_empty() {
        return Ok(());
    }
    let mut db = Database::open(state.db_path())?;
    db.sync_run(&run)?;
    for (kept, payload) in ended {
        let event = EventRecord {
            run_id: run.id.clone(),
            candidate_label: None,
            event_type: "runtime.session_ended".into(),
            timestamp: Utc::now(),
            payload,
            ..EventRecord::default()
        };
        persist_event(state, &db, event, &mut run)?;
        let _ = fs::remove_file(kept);
    }
    Ok(())
}

/// A removed workspace has no lock left: only the recorded process is
/// followed, until that exact process is gone.
fn follow_removed(state: &State, run: &RunRecord) -> Result<()> {
    let Some(old) = run
        .attachment
        .as_ref()
        .and_then(|a| a.agent_process.as_ref())
    else {
        return Ok(());
    };
    match process::identity_state(old) {
        IdentityState::Gone | IdentityState::Reused => {
            end_sessions(state, run, |_| true, "process_gone")?;
            set_agent_process(state, &run.id, Some(old), None)
        }
        IdentityState::ExactLive | IdentityState::Unknown => Ok(()),
    }
}

/// Whether the process that ran `run`'s sessions is gone, by its worktree's
/// lock, for a worktree Claude Code or Hermes made in the project at `root`:
/// the lock names a process that no longer runs (a closed terminal leaves
/// the lock behind), or there is no lock, as the runtime releases it when it
/// exits. A subagent's agent lock also stops counting once its latest
/// session ended as Claude Code listed it no longer running: Claude Code
/// kept that lock. Either way, the process Dispatch recorded as the agent
/// must not run either. Anything that cannot be told, including a worktree
/// no runtime made, which has no lock to judge by, is not gone.
pub(crate) fn session_process_gone(root: &Path, run: &RunRecord) -> bool {
    let Some(attachment) = run.attachment.as_ref() else {
        return false;
    };
    let recorded_runs = attachment
        .agent_process
        .as_ref()
        .is_some_and(|agent| process::identity_state(agent) == IdentityState::ExactLive);
    let workspace = attachment.workspace.as_path();
    let signals = claude::worktree_signals(workspace);
    let lock_gone = if claude::made_by_claude(root, workspace, &signals) {
        let done = || {
            let last = attachment.sessions.last();
            last.and_then(|s| s.end_reason.as_deref()) == Some(NOT_RUNNING)
        };
        match &signals.lock {
            None => true,
            Some(lock @ Lock::Session { .. }) => claude::liveness(lock) == Liveness::Gone,
            Some(lock @ Lock::Agent { .. }) => claude::liveness(lock) == Liveness::Gone || done(),
            Some(Lock::Other(_)) => false,
        }
    } else if hermes::made(root, workspace) {
        match hermes::locked_pid(workspace) {
            Some(pid) => hermes::liveness(pid, workspace) == Liveness::Gone,
            None => signals.lock.is_none(),
        }
    } else {
        false
    };
    lock_gone && !recorded_runs
}

/// The exact identity of the process a session lock names, if it runs.
fn running(workspace: &Path, pid: u32, start: Option<&str>) -> Option<ProcessIdentity> {
    if lock_liveness(workspace, pid, start) != Liveness::Running {
        return None;
    }
    let identity = process::process_identity(pid);
    (identity.start.is_some() && identity.boot.is_some()).then_some(identity)
}

/// Whether the process a lock in `workspace` names runs: Claude's by the
/// start its lock records, Hermes's by when it made the worktree.
fn lock_liveness(workspace: &Path, pid: u32, start: Option<&str>) -> Liveness {
    match start {
        Some(start) => claude::liveness(&session_lock(pid, start)),
        None => hermes::liveness(pid, workspace),
    }
}

/// What `liveness` compares: the lock's pid and start.
fn session_lock(pid: u32, start: &str) -> Lock {
    Lock::Session {
        name: String::new(),
        pid,
        start: start.to_owned(),
    }
}

/// A lock's start, `ps -o lstart=` in UTC with single spaces.
fn lock_start(start: &str) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(start, "%a %b %e %H:%M:%S %Y")
        .ok()
        .map(|start| start.and_utc())
}

/// End every open session that `ends`, as a hook's end would. A session a
/// hook ended already stays as it was.
fn end_sessions(
    state: &State,
    run: &RunRecord,
    ends: impl Fn(&RuntimeSession) -> bool,
    reason: &str,
) -> Result<()> {
    let sessions = run.attachment.iter().flat_map(|a| &a.sessions);
    for session in sessions.filter(|session| session.ended_at.is_none() && ends(session)) {
        // Judged again under the run's lock: a session may have started
        // again since this tick read the Work.
        let same = |known: &RuntimeSession| {
            known.provider == session.provider
                && known.session_id == session.session_id
                && ends(known)
        };
        let wait = Duration::from_secs(3);
        let recorded = end_session(state, &run.id, same, reason, Utc::now(), wait)?;
        if !recorded {
            bail!("attached work has a foreground owner: still busy after waiting 3s");
        }
    }
    Ok(())
}

/// Replace the recorded agent process `old` with `new`, under the run's lock,
/// only if the record still holds `old`, with an event that keeps both.
fn set_agent_process(
    state: &State,
    run_id: &str,
    old: Option<&ProcessIdentity>,
    new: Option<ProcessIdentity>,
) -> Result<()> {
    let Ok(_lock) = OperationLock::acquire(
        &state.run_dir(run_id).join(".operation.lock"),
        "attached work is busy",
    ) else {
        return Ok(()); // busy: the next tick sees it again
    };
    let mut run = state.load_run(run_id)?;
    let Some(attachment) = run.attachment.as_mut() else {
        return Ok(());
    };
    // Finished Work takes on no new agent; it only lets go of the one it had.
    let new = new.filter(|_| run.outcome.lifecycle != LifecycleState::Finished);
    if attachment.agent_process.as_ref() != old || attachment.agent_process == new {
        return Ok(());
    }
    let event_type = if new.is_some() {
        "runtime.agent_running"
    } else {
        "runtime.agent_gone"
    };
    let payload = serde_json::json!({"agent_process": new, "previous": old});
    attachment.agent_process = new;
    let mut db = Database::open(state.db_path())?;
    db.sync_run(&run)?;
    persist_event(
        state,
        &db,
        EventRecord {
            run_id: run.id.clone(),
            candidate_label: None,
            event_type: event_type.into(),
            timestamp: Utc::now(),
            payload,
            ..EventRecord::default()
        },
        &mut run,
    )
}

#[cfg(all(test, unix))]
mod tests {
    use std::process::{Child, Command};

    use chrono::Duration;

    use super::*;
    use crate::{
        RuntimeSession,
        orchestrator::{
            attach::{self, AttachRequest, record_session_end, record_session_start},
            serve::load_source_runs,
            work_line,
        },
    };

    struct Project {
        _temp: tempfile::TempDir,
        state: State,
        root: std::path::PathBuf,
        locked: std::path::PathBuf,
        run_id: String,
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// Attached Work in a worktree laid out as `claude --worktree` makes it,
    /// with one open session; its `locked` file is the test's to write.
    fn project() -> Project {
        let project = attached(".claude/worktrees/w", "w", "claude", |gitdir| {
            std::fs::write(gitdir.join("CLAUDE_BASE"), "base\n").unwrap();
        });
        project.start_session("s1", Utc::now() - Duration::minutes(1));
        project
    }

    /// Attached Work for `agent` in a new worktree at `path` on `branch`,
    /// as a hook or discovery registers it, its Git metadata made by `made`.
    fn attached(path: &str, branch: &str, agent: &str, made: impl FnOnce(&Path)) -> Project {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        git(&root, &["worktree", "add", "--quiet", "-b", branch, path]);
        let root = std::fs::canonicalize(&root).unwrap();
        let name = Path::new(path).file_name().unwrap();
        let gitdir = root.join(".git/worktrees").join(name);
        made(&gitdir);
        let state = State::discover(Some(temp.path().join("state"))).unwrap();
        state.initialize().unwrap();
        let run = attach::create(
            &state,
            AttachRequest {
                workspace: root.join(path),
                root: None,
                task: Some("t".into()),
                agent: Some(agent.into()),
                pid: None,
                command: None,
                allow_unsafe_local: false,
                auto_apply: false,
                runtime: None,
            },
        )
        .unwrap();
        let project = Project {
            _temp: temp,
            state,
            root,
            locked: gitdir.join("locked"),
            run_id: run.id,
        };
        // As a hook or discovery registers it: the runtime made the workspace.
        project.edit(|attachment| attachment.workspace_owner = WorkspaceOwner::Runtime);
        project
    }

    impl Project {
        fn start_session(&self, id: &str, started_at: DateTime<Utc>) {
            let session = RuntimeSession {
                provider: "claude".into(),
                session_id: id.into(),
                source: "startup".into(),
                started_at,
                ended_at: None,
                end_reason: None,
                model: None,
                subagent: None,
            };
            record_session_start(
                &self.state,
                &self.run_id,
                session,
                std::time::Duration::from_secs(5),
            )
            .unwrap();
        }

        fn lock(&self, pid: u32, start: &str) {
            std::fs::write(
                &self.locked,
                format!("claude session w (pid {pid} start {start})"),
            )
            .unwrap();
        }

        fn lock_child(&self, child: &Child) {
            self.lock(child.id(), &utc_start(child.id()));
        }

        fn tick(&self) {
            let runs = load_source_runs(&self.state, &self.root).unwrap();
            observe(&self.state, &self.root, &runs).unwrap();
        }

        fn run(&self) -> RunRecord {
            self.state.load_run(&self.run_id).unwrap()
        }

        fn agent(&self) -> Option<ProcessIdentity> {
            self.run().attachment.unwrap().agent_process
        }

        /// As `finish` leaves it: finished, its recorded agent kept.
        fn finish(&self) {
            let mut run = self.run();
            run.outcome.lifecycle = LifecycleState::Finished;
            let mut db = Database::open(self.state.db_path()).unwrap();
            db.sync_run(&run).unwrap();
            self.state.save_run(&run).unwrap();
        }

        fn edit(&self, change: impl FnOnce(&mut crate::AttachmentRecord)) {
            let mut run = self.run();
            change(run.attachment.as_mut().unwrap());
            let mut db = Database::open(self.state.db_path()).unwrap();
            db.sync_run(&run).unwrap();
            self.state.save_run(&run).unwrap();
        }

        /// Each session's id and end reason, oldest first.
        fn sessions(&self) -> Vec<(String, Option<String>)> {
            let run = self.run();
            run.attachment
                .unwrap()
                .sessions
                .into_iter()
                .map(|s| {
                    assert_eq!(s.ended_at.is_some(), s.end_reason.is_some());
                    (s.session_id, s.end_reason)
                })
                .collect()
        }

        fn events(&self, kind: &str) -> usize {
            Database::open_read_only(self.state.db_path())
                .unwrap()
                .events_for_run(&self.run_id)
                .unwrap()
                .iter()
                .filter(|event| event.event_type == kind)
                .count()
        }
    }

    fn sleeper() -> Child {
        Command::new("sleep").arg("600").spawn().unwrap()
    }

    /// Kill and reap: a zombie still answers signal zero.
    fn stop(mut child: Child) {
        child.kill().unwrap();
        child.wait().unwrap();
    }

    fn utc_start(pid: u32) -> String {
        let output = Command::new("ps")
            .env("TZ", "UTC0")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn ended(reason: &str) -> Option<String> {
        Some(reason.into())
    }

    #[test]
    fn a_running_lock_records_the_agent_once() {
        let p = project();
        let child = sleeper();
        p.lock_child(&child);
        p.tick();
        p.tick();
        let agent = p.agent().expect("the running agent is recorded");
        assert_eq!(agent.pid, child.id());
        assert_eq!(
            process::identity_state(&agent),
            process::IdentityState::ExactLive
        );
        assert_eq!(p.events("runtime.agent_running"), 1);
        assert_eq!(p.sessions(), [("s1".into(), None)]);
        stop(child);
    }

    #[test]
    fn a_lock_left_with_a_dead_pid_ends_the_session_and_the_work_is_idle() {
        let p = project();
        let child = sleeper();
        p.lock_child(&child);
        p.tick();
        stop(child);
        p.tick();
        assert_eq!(p.sessions(), [("s1".into(), ended("process_gone"))]);
        assert_eq!(p.agent(), None);
        let run = p.run();
        assert_ne!(run.outcome.lifecycle, LifecycleState::Finished);
        assert_eq!(work_line(&run, None).state, "idle");
        assert_eq!(p.events("runtime.session_ended"), 1);
        // A session that starts later, without a lock, is not ended by the
        // process that went before it.
        p.start_session("s2", Utc::now());
        p.tick();
        assert_eq!(p.sessions()[1], ("s2".into(), None));
    }

    #[test]
    fn a_released_lock_after_an_exact_identity_ends_the_session() {
        let p = project();
        let child = sleeper();
        p.lock_child(&child);
        p.tick();
        stop(child);
        std::fs::remove_file(&p.locked).unwrap();
        p.tick();
        assert_eq!(p.sessions(), [("s1".into(), ended("lock_released"))]);
        assert_eq!(work_line(&p.run(), None).state, "idle");
    }

    #[test]
    fn never_seen_running_changes_nothing() {
        let p = project();
        // The lock names a process that already ended.
        let child = sleeper();
        let (pid, start) = (child.id(), utc_start(child.id()));
        stop(child);
        p.lock(pid, &start);
        p.tick();
        assert_eq!(p.agent(), None);
        assert_eq!(p.sessions(), [("s1".into(), None)]);
        std::fs::remove_file(&p.locked).unwrap();
        p.tick();
        assert_eq!(p.sessions(), [("s1".into(), None)]);
        assert_eq!(p.events("runtime.session_ended"), 0);
    }

    #[test]
    fn a_persons_attach_with_a_pid_is_never_touched() {
        let p = project();
        let child = sleeper();
        let identity = process::process_identity(child.id());
        p.edit(|attachment| {
            attachment.workspace_owner = WorkspaceOwner::User;
            attachment.agent_process = Some(identity.clone());
        });
        p.tick(); // no lock
        p.lock_child(&child);
        stop(child);
        p.tick(); // a lock naming it, gone
        assert_eq!(p.agent(), Some(identity));
        assert_eq!(p.sessions(), [("s1".into(), None)]);
    }

    #[test]
    fn a_pid_another_process_now_has_counts_as_gone() {
        let p = project();
        let child = sleeper();
        let Some(identity) = running(&p.locked, child.id(), Some(&utc_start(child.id()))) else {
            stop(child);
            return; // no exact identity on this platform
        };
        p.edit(|attachment| attachment.agent_process = Some(identity));
        // The lock's process had this pid, but started at another time.
        p.lock(child.id(), "Thu Jan 1 00:00:00 1970");
        p.tick();
        assert_eq!(p.sessions(), [("s1".into(), ended("process_gone"))]);
        assert_eq!(p.agent(), None);
        stop(child);
    }

    #[test]
    fn a_hook_end_before_or_after_gives_one_end() {
        // Before: the hook's end stands.
        let p = project();
        let child = sleeper();
        p.lock_child(&child);
        p.tick();
        record_session_end(
            &p.state,
            &p.run_id,
            "claude",
            "s1",
            "prompt_input_exit",
            Utc::now(),
            std::time::Duration::ZERO,
        )
        .unwrap();
        stop(child);
        p.tick();
        assert_eq!(p.sessions(), [("s1".into(), ended("prompt_input_exit"))]);
        assert_eq!(p.events("runtime.session_ended"), 1);

        // After: the observed end stands.
        let p = project();
        let child = sleeper();
        p.lock_child(&child);
        p.tick();
        stop(child);
        p.tick();
        record_session_end(
            &p.state,
            &p.run_id,
            "claude",
            "s1",
            "other",
            Utc::now(),
            std::time::Duration::ZERO,
        )
        .unwrap();
        assert_eq!(p.sessions(), [("s1".into(), ended("process_gone"))]);
        assert_eq!(p.events("runtime.session_ended"), 1);
    }

    #[test]
    fn a_resumed_sessions_new_lock_keeps_the_new_session_open() {
        let p = project();
        let first = sleeper();
        p.lock_child(&first);
        p.tick();
        stop(first);
        // The resume starts a new process, which locks the worktree again,
        // before the owner's next tick.
        let second = sleeper();
        p.lock_child(&second);
        p.start_session("s2", Utc::now());
        p.tick();
        assert_eq!(
            p.sessions(),
            [("s1".into(), ended("lock_released")), ("s2".into(), None)]
        );
        assert_eq!(p.agent().map(|agent| agent.pid), Some(second.id()));
        assert_eq!(work_line(&p.run(), None).state, "working");
        stop(second);
        p.tick();
        assert_eq!(p.sessions()[1], ("s2".into(), ended("process_gone")));
    }

    /// Found in the 0.4.14 trials: `dispatch finish` run moments after a
    /// discovered `claude -p` session exited, before liveness looked again,
    /// left that session open for good. Its end is recorded whichever comes
    /// first, the finish or the process's end.
    #[test]
    fn a_session_that_ends_after_or_just_before_finish_still_ends() {
        // Finished while the agent runs; it ends later.
        let p = project();
        let child = sleeper();
        p.lock_child(&child);
        p.tick();
        p.finish();
        p.tick();
        assert_eq!(p.sessions(), [("s1".into(), None)]);
        assert_eq!(p.agent().map(|agent| agent.pid), Some(child.id()));
        stop(child);
        p.tick();
        assert_eq!(p.sessions(), [("s1".into(), ended("process_gone"))]);
        assert_eq!(p.agent(), None);
        assert_eq!(p.events("runtime.session_ended"), 1);
        p.tick();
        assert_eq!(p.events("runtime.session_ended"), 1);

        // It ended, then was finished before liveness looked again.
        let p = project();
        let child = sleeper();
        p.lock_child(&child);
        p.tick();
        stop(child);
        p.finish();
        p.tick();
        assert_eq!(p.sessions(), [("s1".into(), ended("process_gone"))]);
        assert_eq!(p.agent(), None);
        assert_eq!(p.run().outcome.lifecycle, LifecycleState::Finished);
    }

    /// Finished Work never takes on a new agent: a later session's lock only
    /// ends the sessions that began before it.
    #[test]
    fn finished_work_takes_on_no_new_agent() {
        let p = project();
        let first = sleeper();
        p.lock_child(&first);
        p.tick();
        p.finish();
        let second = sleeper();
        p.lock_child(&second);
        p.tick();
        assert_eq!(p.sessions(), [("s1".into(), ended("lock_released"))]);
        assert_eq!(p.agent(), None);
        assert_eq!(p.events("runtime.agent_running"), 1);
        stop(first);
        stop(second);
    }

    /// Found in review: a subagent's run starts again after a tick read its
    /// Work as stopped, and before that tick ends the stopped session. The
    /// session runs on.
    #[test]
    fn a_subagent_that_starts_again_while_a_tick_looks_runs_on() {
        let path = ".claude/worktrees/agent-a1";
        let p = attached(path, "worktree-agent-a1", "claude", |gitdir| {
            std::fs::write(gitdir.join("CLAUDE_BASE"), "base\n").unwrap();
        });
        let subagent = serde_json::json!({"parent_session": "p", "agent_id": "a1"});
        let session = RuntimeSession {
            provider: "claude".into(),
            session_id: "p_agent-a1".into(),
            source: "subagent".into(),
            started_at: Utc::now() - Duration::minutes(1),
            ended_at: None,
            end_reason: None,
            model: None,
            subagent: Some(serde_json::from_value(subagent).unwrap()),
        };
        let wait = std::time::Duration::from_secs(5);
        record_session_start(&p.state, &p.run_id, session.clone(), wait).unwrap();
        p.edit(|attachment| {
            attachment.sessions[0].subagent.as_mut().unwrap().stopped_at = Some(Utc::now());
        });
        let runs = load_source_runs(&p.state, &p.root).unwrap();
        record_session_start(&p.state, &p.run_id, session, wait).unwrap();
        observe(&p.state, &p.root, &runs).unwrap();
        assert_eq!(p.sessions(), [("p_agent-a1".into(), None)]);
    }

    /// Claude Code lists a stopped subagent as no longer running only in a
    /// list of its parent session later than its own stop's, holding neither
    /// it nor any task its stop listed but another subagent. A list of a
    /// session none of whose subagents stopped is not kept, and a stop
    /// without a list keeps nothing.
    #[test]
    fn a_later_list_without_the_subagent_or_its_stops_tasks_says_it_is_done() {
        let temp = tempfile::tempdir().unwrap();
        let state = State::discover(Some(temp.path().join("state"))).unwrap();
        let task = |id: &str, kind: &str| Task {
            id: id.into(),
            kind: kind.into(),
        };
        let at = Utc::now();
        let listed = |seconds: i64, tasks: Vec<Task>| {
            let at = at + Duration::seconds(seconds);
            move || {
                let event = "Stop".into();
                Some(Listed {
                    at,
                    event,
                    agent: None,
                    tasks,
                })
            }
        };
        mark_tasks(&state, "p", None, listed(0, vec![])).unwrap();
        assert!(!listed_at(&state, "p", None).exists());

        let others = [
            task("b", "subagent"),
            task("x", "shell"),
            task("m", "monitor"),
        ];
        let stop = [vec![task("a", "subagent")], others.to_vec()].concat();
        mark_tasks(&state, "p", Some("a"), listed(1, stop)).unwrap();
        assert!(not_running(&state, "p", "a").is_none(), "its own stop");
        for (tasks, done) in [
            (vec![task("a", "subagent")], false),
            (vec![task("x", "shell")], false),
            (vec![task("m", "monitor")], false),
            (vec![task("b", "subagent"), task("y", "shell")], true),
            (vec![], true),
        ] {
            mark_tasks(&state, "p", None, listed(2, tasks.clone())).unwrap();
            assert_eq!(not_running(&state, "p", "a").is_some(), done, "{tasks:?}");
        }
        // A hook that started before the stop's.
        mark_tasks(&state, "p", None, listed(0, vec![])).unwrap();
        assert!(not_running(&state, "p", "a").is_none());
        mark_tasks(&state, "q", None, listed(2, vec![])).unwrap();
        assert!(not_running(&state, "p", "a").is_none(), "another session");

        mark_tasks(&state, "p", None, listed(2, vec![])).unwrap();
        mark_tasks(&state, "p", Some("a"), || None).unwrap();
        assert!(
            not_running(&state, "p", "a").is_none(),
            "a stop without a list"
        );
    }

    const HERMES: &str = ".worktrees/hermes-0a1b2c3d";

    /// Work in a worktree laid out as `hermes chat --worktree` makes it, with
    /// its open session, locked by `agent`, which discovery recorded as the
    /// Work's process when it registered it, and with a change in it. `None`
    /// where a process has no exact identity.
    fn hermes_project(agent: &Child) -> Option<Project> {
        let name = HERMES.rsplit('/').next().unwrap();
        // Hermes runs before it makes its worktree, and locks it at once.
        let p = attached(HERMES, &format!("hermes/{name}"), "hermes", |gitdir| {
            let lock = format!("hermes pid={}", agent.id());
            std::fs::write(gitdir.join("locked"), lock).unwrap();
        });
        let session = RuntimeSession {
            provider: "hermes".into(),
            session_id: name.into(),
            source: "discovered".into(),
            started_at: Utc::now() - Duration::minutes(1),
            ended_at: None,
            end_reason: None,
            model: None,
            subagent: None,
        };
        record_session_start(
            &p.state,
            &p.run_id,
            session,
            std::time::Duration::from_secs(5),
        )
        .unwrap();
        let identity = process::process_identity(agent.id());
        if identity.start.is_none() || identity.boot.is_none() {
            return None;
        }
        p.edit(|attachment| attachment.agent_process = Some(identity));
        std::fs::write(p.root.join(HERMES).join("notes.txt"), "two\n").unwrap();
        Some(p)
    }

    fn hermes_session(ended: Option<&str>) -> [(String, Option<String>); 1] {
        [("hermes-0a1b2c3d".into(), ended.map(str::to_owned))]
    }

    /// Found under load in CI: Hermes's hook records its worktree's removal,
    /// then Hermes releases the lock and removes the worktree. A tick that
    /// loaded the Work before the hook and read the lock after the release
    /// ended the session as `lock_released` while Hermes still ran, and let
    /// its process go. That process is followed instead, until it is gone.
    #[test]
    fn a_removal_recorded_before_the_unlock_follows_the_process_to_its_end() {
        let agent = sleeper();
        let Some(p) = hermes_project(&agent) else {
            return stop(agent);
        };
        // The tick loads the Work; the hook keeps the exact Δ and Hermes
        // releases its lock before the tick reads it.
        let runs = load_source_runs(&p.state, &p.root).unwrap();
        attach::freeze_removed_workspace(&p.state, &p.run_id).unwrap();
        std::fs::remove_file(&p.locked).unwrap();
        observe(&p.state, &p.root, &runs).unwrap();
        assert_eq!(p.sessions(), hermes_session(None));
        assert_eq!(p.agent().map(|agent| agent.pid), Some(agent.id()));

        // Hermes removes the worktree and exits.
        git(&p.root, &["worktree", "remove", "--force", HERMES]);
        stop(agent);
        p.tick();
        assert_eq!(p.sessions(), hermes_session(Some("process_gone")));
        assert_eq!(p.agent(), None);
        assert_eq!(p.events("runtime.session_ended"), 1);
    }

    /// Found under load in CI: Hermes's worktree removed while still locked,
    /// between liveness reading that Hermes made it and reading its lock,
    /// read as a released lock, and the session ended while Hermes ran.
    #[test]
    fn a_worktree_deleted_while_its_lock_is_read_is_not_a_release() {
        use std::{
            ffi::CString,
            io::Write,
            os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
        };

        let agent = sleeper();
        let Some(p) = hermes_project(&agent) else {
            return stop(agent);
        };
        let worktree = p.root.join(HERMES);
        // HEAD as a FIFO: reading whether Hermes made the worktree waits for
        // the test, which deletes the worktree, as Git does first, before it
        // answers. The lock is read after that.
        let head = p.locked.with_file_name("HEAD");
        let text = std::fs::read(&head).unwrap();
        std::fs::remove_file(&head).unwrap();
        let fifo = CString::new(head.as_os_str().as_bytes()).unwrap();
        // SAFETY: a valid C path; mkfifo only creates the node.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let gate = std::thread::spawn({
            let (head, worktree) = (head.clone(), worktree.clone());
            move || {
                let mut writer = std::fs::OpenOptions::new().write(true).open(head).unwrap();
                std::fs::remove_dir_all(worktree).unwrap();
                writer.write_all(&text).unwrap();
            }
        });
        p.tick();
        // A tick that never read HEAD lets the gate through.
        drop(
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&head),
        );
        gate.join().unwrap();
        assert!(!worktree.exists());
        assert_eq!(p.sessions(), hermes_session(None));
        assert_eq!(p.agent().map(|agent| agent.pid), Some(agent.id()));

        // The removal noted, the process is followed to its end.
        attach::note_workspace_gone(&p.state, &p.run_id, None).unwrap();
        stop(agent);
        p.tick();
        assert_eq!(p.sessions(), hermes_session(Some("process_gone")));
    }

    #[test]
    fn a_lock_start_reads_as_utc() {
        assert_eq!(
            lock_start("Sat Oct 3 09:00:00 2026").unwrap().to_rfc3339(),
            "2026-10-03T09:00:00+00:00"
        );
        assert_eq!(
            lock_start("Tue Oct 13 14:08:28 2026").unwrap().to_rfc3339(),
            "2026-10-13T14:08:28+00:00"
        );
        assert_eq!(lock_start("not a time"), None);
    }
}
