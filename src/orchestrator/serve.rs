//! The project owner and its view (`docs/attach.md`, "The project owner").
//! One owner per integration root, `dispatch start` in the background or
//! `dispatch serve` in the foreground: every tick it observes the root's
//! world, adopts attached Work whose owner has gone, follows unowned attached
//! Work, keeps Ready results' verdicts what `check` would show, and
//! auto-applies attached Work whose `capabilities.integrate` is true. It
//! finishes Work only by the person's consent to the project's checks, once
//! its session is over or its workspace removed, each finish a task of its
//! own, and closes Work a resumed session went on from. It clears "waiting
//! on you" once a waiting session moves again. It never launches,
//! kills or refreshes an agent. `dispatch watch` renders the same view from
//! canonical state and owns nothing.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use chrono::Utc;
use sha2::{Digest, Sha256};

use super::{
    ApplyOutcome, WorkLine, apply, auto_apply, awaits_review,
    discovery::{Inventory, InventoryEntry},
    persist_event, work_line,
};
use crate::{
    ApplicationState, BaselineProvenance, Config, Decision, EventRecord, LifecycleState,
    OwnerState, Reason, ReviewState, RunMode, RunRecord, SourceAtStart, SourceKind, Validity,
    WorkResult, WorkspaceOwner,
    coherence::{
        self, WorkView, facts,
        interactions::{self, Analysis, Edge, Footprint, Participant, Projection},
        measure::{self, Counterpart, Evaluation, Landing, Outcome},
        world,
    },
    db::Database,
    executor::CancellationToken,
    lock::{OperationLock, shutdown_signal},
    process::{IdentityState, ProcessIdentity, identity_state},
    source,
    state::State,
};

/// `dispatch serve [--root <path>] [--json]`. Loops until Ctrl+C, SIGTERM or
/// SIGHUP, or until the root or the state directory no longer exists; a
/// second `serve` on the same root refuses to start. The owner
/// decides and records; this loop only renders what it did. `background`
/// is `dispatch start`'s owner: it renders nothing, and its stderr is a log
/// that names each distinct error once.
pub async fn serve(
    state: &State,
    root: Option<PathBuf>,
    json: bool,
    background: bool,
) -> Result<()> {
    state.initialize()?;
    let root = source::resolve_source(root.as_deref())?;
    let _serve_lock = super::background::acquire(state, &root)?;
    let (kind, _head) = source::inspect_source(&root)?;
    let (config, _config_path) = Config::discover(&root, None)?;
    let poll = Duration::from_secs(config.coherence.poll_secs.max(1));
    let mut owner = Owner::new(root.clone(), kind)?;
    super::registration::fault("owner_ready");
    super::background::write_record(state, &root, background)?;
    if background {
        eprintln!(
            "{} watching {} (pid {})",
            Utc::now().to_rfc3339(),
            root.display(),
            std::process::id()
        );
    }
    let result = run(state, &mut owner, poll, json, background).await;
    super::registration::fault("owner_stopping");
    super::background::remove_record(state, &root);
    let _ = fs::remove_file(live_path(state, &root));
    if background {
        eprintln!("{} stopped", Utc::now().to_rfc3339());
    }
    result
}

async fn run(
    state: &State,
    owner: &mut Owner,
    poll: Duration,
    json: bool,
    background: bool,
) -> Result<()> {
    let mut ticker = tokio::time::interval(poll);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Listening for the whole loop, so a signal that arrives mid-tick is
    // still seen at the next select.
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let mut view = View::default();
    let errors = Arc::new(Mutex::new(HashSet::new()));
    let _fast = FastLoop::start(state, &owner.root, background, Arc::clone(&errors))?;
    let places = [
        ("project", owner.root.clone(), identity(&owner.root)),
        ("state directory", state.root.clone(), identity(&state.root)),
    ];
    let mut finishes = Finishes::default();

    let result = 'run: loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = &mut shutdown => break Ok(()),
        }
        // Nothing is left to watch, or to record it in: `serve` removes the
        // record on its way out.
        for (what, path, at_start) in &places {
            if identity(path) != *at_start {
                log_error(
                    background,
                    &errors,
                    &format!("stopping: the {what} {} no longer exists", path.display()),
                );
                break 'run Ok(());
            }
        }
        for error in finishes.reap().await {
            log_error(background, &errors, &error);
        }
        let (reopened, failed) = finishes.reopen(state, &owner.root).await;
        let mut tick = owner.tick(state);
        if let Some(error) = &failed {
            tick.report(error);
        }
        if let Err(error) = finishes.start(state, &tick.runs, &reopened) {
            tick.report(&error);
        }
        if tick.cost.idle() && !tick.moved {
            tracing::debug!("tick: {}", tick.cost);
        } else {
            tracing::info!("tick: {}", tick.cost);
        }
        if background {
            if let Some(error) = &tick.error {
                log_error(background, &errors, error);
            }
            continue;
        }
        if let Some(error) = &tick.error {
            log_error(background, &errors, error);
        }
        if json
            && tick.moved
            && let Some(digest) = &tick.digest
        {
            println!("{}", serde_json::json!({"type": "world", "digest": digest}));
        }
        // Render every tick: a run attached, finished or applied by another
        // process changes the view without any verdict or apply of our own.
        // `render` prints only what differs from what is already shown.
        view.render(state, None, &tick.runs, json, owner.projection(), &[]);
        let _ = io::stdout().flush();
    };
    // A finish under way is stopped, its checks with it, and its Work stays
    // as it was for the next owner.
    finishes.stop().await;
    result
}

/// The owner's finishes by consent (`attach::finish_by_consent`), one task
/// per Work, so that no tick waits for a finish's checks.
#[derive(Default)]
struct Finishes {
    running: HashMap<String, (CancellationToken, tokio::task::JoinHandle<Result<bool>>)>,
    /// Work whose finish failed: left to a person rather than finished, and
    /// its checks run, again every tick.
    failed: HashSet<String>,
}

impl Finishes {
    /// Start a finish for each of `runs` that the consent finishes now and
    /// that has none, unless a session reopened it. The first error is
    /// returned; the other runs are still looked at.
    fn start(
        &mut self,
        state: &State,
        runs: &[RunRecord],
        reopened: &HashSet<String>,
    ) -> Result<()> {
        let mut failed = Ok(());
        for run in runs {
            if self.running.contains_key(&run.id)
                || self.failed.contains(&run.id)
                || reopened.contains(&run.id)
            {
                continue;
            }
            match super::attach::finishes_by_consent(state, run) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    failed = failed.and(Err(error));
                    continue;
                }
            }
            let cancel = CancellationToken::new();
            let (state, id, token) = (state.clone(), run.id.clone(), cancel.clone());
            let task =
                tokio::spawn(
                    async move { super::attach::finish_by_consent(&state, &id, token).await },
                );
            self.running.insert(run.id.clone(), (cancel, task));
        }
        failed
    }

    /// Collect the finishes that ended, and what went wrong in them.
    async fn reap(&mut self) -> Vec<String> {
        let ended: Vec<String> = self
            .running
            .iter()
            .filter(|(_, (_, task))| task.is_finished())
            .map(|(id, _)| id.clone())
            .collect();
        let mut errors = Vec::new();
        for id in ended {
            let Some((_, task)) = self.running.remove(&id) else {
                continue;
            };
            let error = match task.await {
                Ok(Ok(_)) => continue,
                Ok(Err(error)) => format!("{error:#}"),
                Err(error) => error.to_string(),
            };
            self.failed.insert(id.clone());
            errors.push(format!("could not finish {id}: {error}"));
        }
        errors
    }

    /// Close the Work that sessions reopened (`attach::reopen_noted`) in the
    /// project at `root`, each once its finish, if one runs, was cancelled
    /// and has ended. Returns the Work still waiting to close, and the first
    /// error.
    async fn reopen(
        &mut self,
        state: &State,
        root: &Path,
    ) -> (HashSet<String>, Option<anyhow::Error>) {
        let mut waiting = HashSet::new();
        let noted = match super::attach::reopen_noted(state, root) {
            Ok(noted) => noted,
            Err(error) => return (waiting, Some(error)),
        };
        let mut failed = None;
        for (old, new) in noted {
            self.stop_one(&old).await;
            match super::attach::supersede_reopened(state, &old, &new) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    failed.get_or_insert(error);
                }
            }
            waiting.insert(old);
        }
        (waiting, failed)
    }

    async fn stop_one(&mut self, id: &str) {
        if let Some((cancel, task)) = self.running.remove(id) {
            cancel.cancel();
            let _ = task.await;
        }
    }

    async fn stop(&mut self) {
        let ids: Vec<String> = self.running.keys().cloned().collect();
        for id in ids {
            self.stop_one(&id).await;
        }
    }
}

/// Which directory is at `path`, by one `stat`: its device and inode, so one
/// made again in its place is another. The owner's own writes make the state
/// directory again after it was removed.
fn identity(path: &Path) -> Option<(u64, u64)> {
    let metadata = fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        Some((0, 0))
    }
}

/// The short loop owns its scratch and stops before `serve` releases the
/// project. A thread lets it scan while the async owner awaits project checks.
struct FastLoop {
    stop: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
}

impl FastLoop {
    fn start(
        state: &State,
        root: &Path,
        background: bool,
        errors: Arc<Mutex<HashSet<String>>>,
    ) -> Result<Self> {
        let scratch = tempfile::Builder::new()
            .prefix("dispatch-fast-owner-")
            .tempdir()
            .context("failed to create the fast owner's scratch directory")?;
        let state = state.clone();
        let root = root.to_owned();
        let (stop, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("dispatch-fast-owner".into())
            .spawn(move || {
                let mut ready = false;
                loop {
                    for error in fast_pass(&state, &root, scratch.path(), &mut ready) {
                        log_error(background, &errors, &format!("{error:#}"));
                    }
                    if !matches!(
                        receiver.recv_timeout(Duration::from_secs(1)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                }
            })
            .context("failed to start the fast owner loop")?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for FastLoop {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn log_error(background: bool, seen: &Mutex<HashSet<String>>, error: &str) {
    if background {
        let mut seen = seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !seen.insert(error.to_owned()) {
            return;
        }
        eprintln!("{} {error}", Utc::now().to_rfc3339());
    } else {
        eprintln!("serve: {error}");
    }
}

/// Dispatch-made candidates are kept by Dispatch; a runtime cannot remove
/// those workspaces as it can remove one of its own.
fn needs_fast_follow(attachment: &crate::AttachmentRecord) -> bool {
    super::discovery::can_vanish(attachment.agent.as_deref())
        && attachment.workspace_owner != WorkspaceOwner::Dispatch
}

/// The fast scratch may not exist yet. Keep the last completed capture.
fn freshest_patch<'a>(scratch: &'a Path, live: &'a Path) -> Option<&'a Path> {
    [scratch, live]
        .into_iter()
        .filter_map(|path| {
            let written = fs::metadata(path)
                .ok()
                .filter(|metadata| metadata.is_file())?
                .modified()
                .ok()?;
            Some((written, path))
        })
        .max_by_key(|(written, _)| *written)
        .map(|(_, path)| path)
}

/// Capture `workspace`'s Δ into `scratch` when the worktree changed since the
/// index kept beside it, as the fast loop does: whether it was captured.
fn follow(baseline: &Path, workspace: &Path, scratch: &Path) -> Result<bool> {
    source::snapshot_delta_if_changed_indexed(
        baseline,
        workspace,
        scratch,
        &scratch.with_extension("index"),
        scratch,
    )
}

/// `each` of `items`, side by side, as many at once as there are cores, the
/// results in the items' order. A panic is an error for its item alone.
fn side_by_side<T: Sync, R: Send>(
    items: &[T],
    each: impl Fn(&T) -> Result<R> + Sync,
) -> Vec<Result<R>> {
    let width = thread::available_parallelism().map_or(1, |n| n.get());
    let mut results = Vec::with_capacity(items.len());
    for chunk in items.chunks(width) {
        thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|item| scope.spawn(|| each(item)))
                .collect();
            for handle in handles {
                results.push(
                    handle
                        .join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("a worker thread panicked"))),
                );
            }
        });
    }
    results
}

/// List and register through discovery's one path, record the marks hooks
/// left (`inbox::marks`; nothing else does), then follow only Work whose
/// runtime may delete its worktree. No verdict or interaction runs here.
fn fast_pass(state: &State, root: &Path, scratch: &Path, ready: &mut bool) -> Vec<anyhow::Error> {
    let mut errors = Vec::new();
    let runs = match load_source_runs(state, root) {
        Ok(runs) => runs,
        Err(error) => return vec![error],
    };
    match super::discovery::scan(state, root, &runs) {
        Ok(()) if !*ready => match super::background::mark_discovery_ready(state, root) {
            Ok(()) => *ready = true,
            Err(error) => errors.push(error),
        },
        Ok(()) => {}
        Err(error) => errors.push(error),
    }
    super::inbox::marks(state, root, &mut errors);
    let runs = match load_source_runs(state, root) {
        Ok(runs) => runs,
        Err(error) => {
            errors.push(error);
            return errors;
        }
    };
    for run in &runs {
        if run.mode != RunMode::Attached || run.outcome.lifecycle != LifecycleState::Working {
            continue;
        }
        let Some(attachment) = run.attachment.as_ref() else {
            continue;
        };
        // A live wrapper owns its own Work until it exits.
        if !needs_fast_follow(attachment)
            || attachment.workspace_removed.is_some()
            || live_owner_state(attachment.owner.as_ref()) == OwnerState::Live
        {
            continue;
        }
        let patch = scratch.join(format!("{}.patch", run.id));
        let next = patch.with_extension("next.patch");
        let run_dir = state.run_dir(&run.id);
        let previous = run_dir.join("delta-live.patch");
        if !attachment.workspace.exists() {
            if let Err(error) = super::attach::note_workspace_gone(
                state,
                &run.id,
                freshest_patch(&patch, &previous),
            ) {
                errors.push(error);
            }
            continue;
        }
        let index = patch.with_extension("index");
        let result = source::snapshot_delta_if_changed_indexed(
            &run.baseline_path,
            &attachment.workspace,
            &next,
            &index,
            &patch,
        )
        .and_then(|changed| {
            if changed {
                // A worktree removed during the capture must leave the last
                // complete patch in place for `note_workspace_gone`.
                if !attachment.workspace.exists() {
                    let _ = fs::remove_file(&next);
                    return Ok(());
                }
                fs::rename(&next, &patch)?;
            }
            let live = state.run_dir(&run.id).join("delta-live.patch");
            if !changed && live.exists() {
                return Ok(());
            }
            let bytes = fs::read(&patch)?;
            if !attachment.workspace.exists() {
                return Ok(());
            }
            if fs::read(&live).ok().as_deref() != Some(bytes.as_slice()) {
                crate::state::write_atomically(&live, &bytes)?;
            }
            Ok(())
        });
        if let Err(error) = result {
            // A failed live publication must be retried even if Git staged
            // the edit successfully in the temporary index.
            let _ = fs::remove_file(&index);
            let _ = fs::remove_file(&next);
            if attachment.workspace.exists() {
                errors.push(error);
            }
        }
        if !attachment.workspace.exists()
            && let Err(error) = super::attach::note_workspace_gone(
                state,
                &run.id,
                freshest_patch(&patch, &previous),
            )
        {
            errors.push(error);
        }
    }
    errors
}

/// `dispatch watch [--root <path>] [--json]`: the project view, live, read
/// from canonical state. It takes no lock and records nothing, so leaving it
/// never stops project watching. It redraws when an event is committed, when
/// who watches changes, and every 30 s so finished Work ages out.
pub async fn watch(state: &State, root: Option<PathBuf>, json: bool) -> Result<()> {
    let root = source::resolve_source(root.as_deref())?;
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let mut view = View::default();
    type Shown = (
        Option<i64>,
        String,
        Option<chrono::DateTime<Utc>>,
        Inventory,
    );
    let mut shown: Option<Shown> = None;
    let mut rendered_at = Instant::now();
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = &mut shutdown => return Ok(()),
        }
        let header = format!(
            "{} · {}",
            root.display(),
            super::background::project_line(state, &root)
        );
        let journal = Database::open_read_only(state.db_path())
            .and_then(|db| db.latest_event_id())
            .ok()
            .flatten();
        let interactions = super::background::interactions(state, &root);
        let computed = interactions.as_ref().map(|p| p.computed_at);
        let inventory = Inventory::load(state, &root);
        let now = (journal, header, computed, inventory);
        if shown.as_ref() == Some(&now) && rendered_at.elapsed() < Duration::from_secs(30) {
            continue;
        }
        match load_source_runs(state, &root) {
            Ok(runs) => {
                let found = untracked(&now.3, &runs);
                view.render(
                    state,
                    Some(&now.1),
                    &runs,
                    json,
                    interactions.as_ref(),
                    &found,
                );
            }
            Err(error) => eprintln!("watch: {error:#}"),
        }
        let _ = io::stdout().flush();
        shown = Some(now);
        rendered_at = Instant::now();
    }
}

/// The project owner for one integration root: everything `serve` decides
/// and records, and nothing it prints. One `tick` observes the world, adopts
/// orphaned attached Work, re-evaluates unowned Work and auto-applies what
/// policy allows, all under the same locks as before.
pub(crate) struct Owner {
    root: PathBuf,
    kind: SourceKind,
    last_signal: Option<world::Signal>,
    /// Each followed run's S0 and work signal when it was last evaluated:
    /// Δ against the S0 it moved to may be the same bytes as before.
    work: HashMap<String, (String, String)>,
    /// Each Work's workspace HEAD when its S0 was last looked at, and
    /// whether it could move S0 forward (`s0::follow`).
    heads: HashMap<String, (String, bool)>,
    /// Each Ready result's world signal when it was last checked.
    checked: HashMap<String, world::Signal>,
    /// Each unintegrated Work's footprint, with the digest of the Δ it was
    /// derived from, whether that Δ was frozen, and how far it can be trusted.
    footprints: HashMap<String, ((String, bool), Footprint, Analysis)>,
    /// Each live Work's last cleanly parsed footprint.
    clean: HashMap<String, Footprint>,
    /// What the interaction view says now; `None` until it is first written.
    shown: Option<Projection>,
    /// Work whose reopen was noted before the runs were last loaded
    /// (`attach::reopening`).
    reopened: HashSet<String>,
    /// Landed runs whose every counterpart has its outcome recorded, or that
    /// are too old to measure: never looked at again by this owner.
    measured: HashSet<String>,
    /// When this owner started: Work published earlier is not its to observe.
    started: chrono::DateTime<Utc>,
    /// Work whose source at start this owner observed or left alone.
    starts: HashSet<String>,
    /// The live counts as this owner last wrote them; `None` until then.
    live: Option<BTreeMap<String, usize>>,
    /// The root as last observed, shared by every Work until the signal
    /// moves, and the facts each Work's (S0, Δ) was found to assume.
    worlds: world::Worlds,
    memo: facts::Memo,
    /// What the notes step remembers between ticks.
    told: super::notify::Told,
    /// What the catch-up step remembers between ticks.
    landed: super::catchup::Landings,
    scratch: tempfile::TempDir,
}

/// What the project owner saw of Work in progress, beside its record
/// (`watchers/<key>.live.json`): how many files each Work it followed on its
/// last tick had changed. Disposable, like the interaction view, and
/// believed only while the owner that wrote it holds the project.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct Live {
    version: u32,
    owner_pid: u32,
    files: BTreeMap<String, usize>,
}

fn live_path(state: &State, root: &Path) -> PathBuf {
    super::background::watcher_file(state, root, "live.json")
}

/// Files changed now in each Work the owner of `root` follows, by run ID.
/// `None` while no owner holds the project, or the file is not its own: a
/// count left by an owner that is gone says nothing about Work now. Work
/// missing from the map has not been looked at.
pub(crate) fn live_files(state: &State, root: &Path) -> Option<BTreeMap<String, usize>> {
    let Ok(super::background::Watcher::Watched(Some(record))) =
        super::background::watcher(state, root)
    else {
        return None;
    };
    let live: Live = serde_json::from_slice(&fs::read(live_path(state, root)).ok()?).ok()?;
    (live.owner_pid == record.identity.pid).then_some(live.files)
}

/// What one tick did, and the root's runs as they stand after it.
#[derive(Default)]
pub(crate) struct Tick {
    pub moved: bool,
    pub adopted: bool,
    pub persisted: bool,
    pub applied: bool,
    pub digest: Option<String>,
    pub runs: Vec<RunRecord>,
    /// Runs whose patch so far was snapshotted into the scratch this tick.
    pub followed: HashSet<String>,
    /// Runs whose workspace was integrating this tick (`s0::integrating`):
    /// none of their patch was taken.
    pub integrating: HashSet<String>,
    /// The interaction view changed.
    pub interactions: bool,
    /// The first error of the tick. SQLite busy and other transient
    /// failures are retried on the next tick rather than ending the loop.
    pub error: Option<String>,
    pub cost: Cost,
}

/// Where one tick's time went, for `-v` diagnostics: the world signal,
/// loading the root's runs, following unowned attached work (snapshotting
/// its patch), evaluating it, re-checking Ready results, and auto-apply.
#[derive(Default)]
pub(crate) struct Cost {
    pub total: Duration,
    pub signal: Duration,
    pub load: Duration,
    pub follow: Duration,
    pub evaluate: Duration,
    pub recheck: Duration,
    pub apply: Duration,
    pub footprint: Duration,
    pub pairs: Duration,
    pub notes: Duration,
    pub runs: usize,
    pub followed: usize,
    pub evaluated: usize,
    pub rechecked: usize,
    pub footprinted: usize,
}

impl Cost {
    fn idle(&self) -> bool {
        self.evaluated == 0 && self.rechecked == 0 && self.footprinted == 0
    }
}

impl std::fmt::Display for Cost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ms = |d: Duration| d.as_millis();
        write!(
            f,
            "signal {} ms · {} runs loaded in {} ms · {} followed in {} ms · {} evaluated in {} ms · {} rechecked in {} ms · auto-apply {} ms · {} footprinted in {} ms · pairs in {} ms · notes {} ms · total {} ms",
            ms(self.signal),
            self.runs,
            ms(self.load),
            self.followed,
            ms(self.follow),
            self.evaluated,
            ms(self.evaluate),
            self.rechecked,
            ms(self.recheck),
            ms(self.apply),
            self.footprinted,
            ms(self.footprint),
            ms(self.pairs),
            ms(self.notes),
            ms(self.total)
        )
    }
}

impl Tick {
    fn report(&mut self, error: &anyhow::Error) {
        self.error.get_or_insert_with(|| format!("{error:#}"));
    }
}

impl Owner {
    pub(crate) fn new(root: PathBuf, kind: SourceKind) -> Result<Self> {
        Ok(Self {
            root,
            kind,
            last_signal: None,
            work: HashMap::new(),
            heads: HashMap::new(),
            checked: HashMap::new(),
            footprints: HashMap::new(),
            clean: HashMap::new(),
            shown: None,
            reopened: HashSet::new(),
            measured: HashSet::new(),
            started: Utc::now(),
            starts: HashSet::new(),
            live: None,
            worlds: world::Worlds::default(),
            memo: facts::Memo::default(),
            told: super::notify::Told::default(),
            landed: super::catchup::Landings::default(),
            scratch: tempfile::Builder::new()
                .prefix("dispatch-owner-")
                .tempdir()
                .context("failed to create the owner's scratch directory")?,
        })
    }

    pub(crate) fn tick(&mut self, state: &State) -> Tick {
        let mut tick = Tick::default();
        let began = Instant::now();
        let started = Instant::now();
        let signal_now = match world::signal(&self.root, &self.kind) {
            Ok(signal) => Some(signal),
            Err(error) => {
                tick.report(&error);
                None
            }
        };
        tick.moved = match (&signal_now, &self.last_signal) {
            (Some(now), Some(previous)) => now != previous,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if let Some(signal_now) = &signal_now {
            self.last_signal = Some(signal_now.clone());
        }
        // The world is looked at again once per signal; a signal that
        // could not be read says nothing, so it is looked at again too.
        if tick.moved || signal_now.is_none() {
            self.worlds.moved();
        }
        tick.cost.signal = started.elapsed();

        let started = Instant::now();
        let mut runs = self.load(state, &mut tick);
        tick.cost.load = started.elapsed();
        tick.cost.runs = runs.len();
        hook_files(state, &runs, &mut tick);
        tick.adopted = adopt_orphans(state, &runs, &mut tick);
        self.observe_starts(state, &runs, &mut tick);
        // Agent liveness remains at the coherence cadence; the separate fast
        // loop now lists and registers worktrees without waiting for checks.
        if let Err(error) = super::liveness::observe(state, &self.root, &runs) {
            tick.report(&error);
        }
        clear_needs_you(state, &runs, &mut tick);
        self.follow_integration(state, &mut runs, &mut tick);
        let moved = tick.moved || tick.adopted;
        self.reevaluate(state, &runs, &mut tick, moved);
        let started = Instant::now();
        self.recheck_ready(state, &runs, &mut tick);
        tick.cost.recheck = started.elapsed();
        // The view must be current before anything lands: an application
        // records what it showed (`measure::landing`).
        self.interact(state, &runs, &mut tick);
        let started = Instant::now();
        for run in ready_for_auto_apply(&runs) {
            match auto_apply(state, &run.id) {
                Ok(ApplyOutcome::Applied { .. }) => {
                    tick.applied = true;
                    // The apply is the doorbell: re-observe immediately
                    // rather than waiting for the next tick's signal.
                    self.worlds.moved();
                    self.reevaluate(state, &runs, &mut tick, true);
                }
                Ok(_) => {}
                Err(error) => tick.report(&error),
            }
        }
        tick.cost.apply = started.elapsed();
        if tick.digest.is_none() {
            tick.digest = signal_now.map(|signal| signal.0);
        }
        tick.runs = if tick.adopted || tick.persisted || tick.applied {
            self.load(state, &mut tick)
        } else {
            runs
        };
        let runs = std::mem::take(&mut tick.runs);
        if tick.adopted || tick.persisted || tick.applied {
            self.interact(state, &runs, &mut tick);
        }
        self.tell(state, &runs, &mut tick);
        self.catch_up(state, &runs, &mut tick);
        self.measure(state, &runs, &mut tick);
        // Facts are kept only for each Work's (S0, Δ) as its footprint
        // stands now.
        let keep: HashSet<(String, String)> = runs
            .iter()
            .filter_map(|run| {
                let ((digest, _), _, _) = self.footprints.get(&run.id)?;
                Some((run.baseline_commit.clone(), digest.clone()))
            })
            .collect();
        self.memo.retain(&keep);
        self.publish_live(state, &mut tick);
        // Registrations whose S0 is durable become Work; failed ones go.
        if let Err(error) = super::registration::reconcile(state, &self.root) {
            tick.report(&error);
        }
        tick.runs = runs;
        tick.cost.total = began.elapsed();
        tick
    }

    /// Observe the source at start of Work a runtime registered, on the
    /// first tick that sees it published (`attach::observe_start`). Work
    /// published before this owner started stays not observed: the source
    /// may have moved since, and cannot say what it held then.
    fn observe_starts(&mut self, state: &State, runs: &[RunRecord], tick: &mut Tick) {
        for run in runs {
            let registered = run.attachment.as_ref().is_some_and(|attachment| {
                attachment.source_at_start == Some(SourceAtStart::NotObserved)
                    && matches!(
                        attachment.provenance,
                        BaselineProvenance::WorkspaceAtStart { .. }
                            | BaselineProvenance::Discovered { .. }
                    )
            });
            if !registered || !self.starts.insert(run.id.clone()) {
                continue;
            }
            let published = Database::open_read_only(state.db_path())
                .and_then(|db| db.events_for_run(&run.id))
                .map(|events| {
                    events
                        .into_iter()
                        .find(|event| event.event_type == "attach.created")
                        .map(|event| event.timestamp)
                });
            match published {
                Ok(Some(at)) if at >= self.started => {}
                Ok(_) => continue,
                Err(error) => {
                    tick.report(&error);
                    continue;
                }
            }
            match super::attach::observe_start(state, &run.id, runs) {
                Ok(_) => tick.persisted = true,
                Err(error) => tick.report(&error),
            }
        }
    }

    /// Move the S0 of Work whose workspace integrated a newer source
    /// (`s0::follow`), before anything evaluates it against the old one.
    fn follow_integration(&mut self, state: &State, runs: &mut [RunRecord], tick: &mut Tick) {
        let (moved, errors) = super::s0::follow(state, &self.root, runs, &mut self.heads);
        tick.persisted |= moved;
        for error in errors {
            tick.report(&error);
        }
    }

    /// Leave live agents their notes (`notify::tell`), from the interaction
    /// view as it stands after this tick's landings.
    fn tell(&mut self, state: &State, runs: &[RunRecord], tick: &mut Tick) {
        let started = Instant::now();
        if let Some(projection) = &self.shown {
            let errors = super::notify::tell(
                state,
                &self.root,
                runs,
                projection,
                &tick.integrating,
                &mut self.told,
                Utc::now(),
            );
            for error in errors {
                tick.report(&error);
            }
        }
        tick.cost.notes = started.elapsed();
    }

    /// Ask live agents to catch up with landings that broke what their Work
    /// relies on (`catchup::step`), and record the asks hooks delivered.
    fn catch_up(&mut self, state: &State, runs: &[RunRecord], tick: &mut Tick) {
        for error in super::catchup::step(state, &self.root, runs, &mut self.landed) {
            tick.report(&error);
        }
    }

    /// Count the files changed in each patch followed this tick, the one
    /// kept as last-seen evidence, and write the counts when they changed.
    fn publish_live(&mut self, state: &State, tick: &mut Tick) {
        let files: BTreeMap<String, usize> = tick
            .followed
            .iter()
            .filter_map(|id| {
                let patch = fs::read(self.scratch.path().join(format!("{id}.patch"))).ok()?;
                Some((id.clone(), coherence::facts::changed_paths(&patch).len()))
            })
            .collect();
        if self.live.as_ref() == Some(&files) {
            return;
        }
        let live = Live {
            version: 1,
            owner_pid: std::process::id(),
            files,
        };
        let written = serde_json::to_vec_pretty(&live)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| {
                crate::state::write_atomically(&live_path(state, &self.root), &bytes)
            });
        match written {
            Ok(()) => self.live = Some(live.files),
            Err(error) => tick.report(&error),
        }
    }

    /// The root's runs, and the Work noted as reopened, read just before
    /// them: a reopen that closes its old Work while they load leaves that
    /// Work open in them, and still noted here.
    fn load(&mut self, state: &State, tick: &mut Tick) -> Vec<RunRecord> {
        match super::attach::reopening(state) {
            Ok(reopened) => self.reopened = reopened,
            Err(error) => tick.report(&error),
        }
        load_source_runs(state, &self.root).unwrap_or_else(|error| {
            tick.report(&error);
            Vec::new()
        })
    }
}

/// The notes hooks delivered or that expired (`inbox::settle`). Anything
/// recorded is in this tick's runs once they are reloaded. The marks hooks
/// leave are the fast pass's.
fn hook_files(state: &State, runs: &[RunRecord], tick: &mut Tick) {
    let mut errors = Vec::new();
    tick.persisted |= super::inbox::settle(state, runs, &mut errors);
    for error in errors {
        tick.report(&error);
    }
}

/// Clear "waiting on you" on Work whose session moved again
/// (`attach::needs_you_cleared`): one `stat` per waiting Work.
fn clear_needs_you(state: &State, runs: &[RunRecord], tick: &mut Tick) {
    for run in runs {
        let Some(by) = super::attach::needs_you_cleared(run) else {
            continue;
        };
        let at = run
            .attachment
            .as_ref()
            .and_then(|a| a.needs_you.as_ref())
            .map(|m| m.at);
        match at.map(|at| super::attach::clear_needs_you(state, &run.id, at, by)) {
            Some(Ok(true)) => tick.persisted = true,
            Some(Err(error)) => tick.report(&error),
            _ => {}
        }
    }
}

fn run_lock_path(state: &State, run_id: &str) -> PathBuf {
    state.run_dir(run_id).join(".operation.lock")
}

/// Every run (any mode) whose `source_path` is `root`, loaded fresh from
/// disk/DB (`State::load_source_runs`); other projects' runs are never loaded.
pub(crate) fn load_source_runs(state: &State, root: &Path) -> Result<Vec<RunRecord>> {
    state.load_source_runs(root)
}

/// `ExactLive` maps to `Live`, `Gone`/`Reused` to `Gone`; no owner, or a
/// liveness check that could not tell, is `Unknown` (part 14.4's step (b)).
fn live_owner_state(owner: Option<&ProcessIdentity>) -> OwnerState {
    match owner {
        None => OwnerState::Unknown,
        Some(identity) => match identity_state(identity) {
            IdentityState::ExactLive => OwnerState::Live,
            IdentityState::Gone | IdentityState::Reused => OwnerState::Gone,
            IdentityState::Unknown => OwnerState::Unknown,
        },
    }
}

/// Adopt every active attached run whose stored owner state is `Live` but
/// whose owner process is now gone: commit `attach.adopted` once and mark
/// `owner_state: Adopted`. A run whose lock is held elsewhere is skipped,
/// not forced. Returns whether anything was adopted this tick.
fn adopt_orphans(state: &State, runs: &[RunRecord], errors: &mut Tick) -> bool {
    let mut adopted = false;
    for candidate in runs {
        if candidate.mode != RunMode::Attached
            || candidate.outcome.lifecycle == LifecycleState::Finished
        {
            continue;
        }
        let is_orphaned = candidate.attachment.as_ref().is_some_and(|attachment| {
            attachment.owner_state == OwnerState::Live
                && live_owner_state(attachment.owner.as_ref()) == OwnerState::Gone
        });
        if !is_orphaned {
            continue;
        }
        let Ok(_lock) = OperationLock::acquire(
            &run_lock_path(state, &candidate.id),
            "run has a foreground owner",
        ) else {
            continue; // busy: another owner is active; skip, don't force it
        };
        let mut run = match state.load_run(&candidate.id) {
            Ok(run) => run,
            Err(error) => {
                errors.report(&error);
                continue;
            }
        };
        // Re-check under the lock: the state may have changed since the
        // unlocked scan above (finished, or already adopted).
        let still_orphaned = run.attachment.as_ref().is_some_and(|attachment| {
            attachment.owner_state == OwnerState::Live
                && live_owner_state(attachment.owner.as_ref()) == OwnerState::Gone
        });
        if run.outcome.lifecycle == LifecycleState::Finished || !still_orphaned {
            continue;
        }
        if let Some(attachment) = run.attachment.as_mut() {
            attachment.owner_state = OwnerState::Adopted;
        }
        let database = match Database::open(state.db_path()) {
            Ok(database) => database,
            Err(error) => {
                errors.report(&error);
                continue;
            }
        };
        let event = EventRecord {
            run_id: run.id.clone(),
            candidate_label: run.candidates.first().map(|c| c.label.clone()),
            event_type: "attach.adopted".into(),
            timestamp: Utc::now(),
            payload: serde_json::json!({"owner_state": "adopted"}),
            ..EventRecord::default()
        };
        if let Err(error) = persist_event(state, &database, event, &mut run) {
            errors.report(&error);
            continue;
        }
        adopted = true;
    }
    adopted
}

impl Owner {
    /// Re-evaluate every active attached run whose live owner state is not
    /// `Live` (a live wrapper owns those; part 14.4 step (b)/(c)) when the
    /// world moved or the work did, and its workspace is not integrating:
    /// observe the world against that run's own baseline, evaluate, drop
    /// `analysis_uncertain`-only reasons, and persist through
    /// `apply::persist_verdict` what is worth storing. The first
    /// world digest observed is the tick's: `observe` hashes the current tree
    /// whichever baseline it is given.
    fn reevaluate(
        &mut self,
        state: &State,
        runs: &[RunRecord],
        tick: &mut Tick,
        world_moved: bool,
    ) {
        let (root, kind) = (self.root.clone(), self.kind.clone());
        let mut followed = HashSet::new();
        let mut pending = Vec::new();
        for candidate in runs {
            if candidate.mode != RunMode::Attached
                || candidate.outcome.lifecycle == LifecycleState::Finished
            {
                continue;
            }
            let Some(attachment) = candidate.attachment.as_ref() else {
                continue;
            };
            if live_owner_state(attachment.owner.as_ref()) == OwnerState::Live {
                continue; // the wrapper's own business
            }
            if attachment.workspace_removed.is_some() {
                continue; // nothing left to follow
            }
            // The work's signal is its patch so far, taken without the run's
            // lock into a scratch file: `finish` takes that lock without
            // waiting, so the owner holds it only when something moved.
            let scratch = self.scratch.path().join(format!("{}.patch", candidate.id));
            if !attachment.workspace.exists() {
                // The fast loop owns last-seen capture for vanishing trees.
                if !needs_fast_follow(attachment) {
                    // `delta-live.patch` is newer when the edit landed between
                    // this pass's two captures.
                    let live = state.run_dir(&candidate.id).join("delta-live.patch");
                    if let Err(error) = super::attach::note_workspace_gone(
                        state,
                        &candidate.id,
                        freshest_patch(&scratch, &live),
                    ) {
                        tick.report(&error);
                    }
                    tick.persisted = true;
                }
                continue;
            }
            pending.push((candidate, attachment, scratch));
        }
        // Each Work is its own Git status against its own index, so they
        // are followed side by side; one whose workspace is integrating is
        // not followed at all.
        let started = Instant::now();
        let captured = side_by_side(&pending, |(candidate, attachment, scratch)| {
            if super::s0::integrating(attachment)? {
                return Ok(None);
            }
            follow(&candidate.baseline_path, &attachment.workspace, scratch).and_then(|_| {
                let delta = hex::encode(Sha256::digest(fs::read(scratch)?));
                Ok(Some((candidate.baseline_commit.clone(), delta)))
            })
        });
        tick.cost.follow += started.elapsed();
        tick.cost.followed += pending.len();
        let mut moved = Vec::new();
        for ((candidate, _, scratch), work) in pending.into_iter().zip(captured) {
            let work = match work {
                Ok(Some(work)) => {
                    tick.followed.insert(candidate.id.clone());
                    work
                }
                // Nothing is evaluated or stored, and what was last followed
                // is forgotten: the first pass once it is done evaluates it,
                // whether or not the world moved meanwhile.
                Ok(None) => {
                    tick.integrating.insert(candidate.id.clone());
                    continue;
                }
                Err(error) => {
                    tick.report(&error);
                    continue;
                }
            };
            followed.insert(candidate.id.clone());
            if !world_moved && self.work.get(&candidate.id) == Some(&work) {
                continue;
            }
            let started = Instant::now();
            let world = self.worlds.observe(
                &root,
                &candidate.baseline_path,
                &candidate.baseline_commit,
                &kind,
            );
            tick.cost.evaluate += started.elapsed();
            match world {
                Ok(world) => {
                    tick.digest.get_or_insert_with(|| world.digest.clone());
                    moved.push((candidate, scratch, work, world));
                }
                Err(error) => tick.report(&error),
            }
        }
        // Evaluated side by side, without the runs' locks: `finish` takes a
        // run's lock without waiting, so it is held only to record.
        let started = Instant::now();
        let memo = &self.memo;
        let verdicts = side_by_side(&moved, |(candidate, scratch, _, world)| {
            coherence::evaluate_with(
                world,
                &WorkView {
                    source: &root,
                    delta_patch: scratch,
                    baseline: &candidate.baseline_path,
                    baseline_commit: &candidate.baseline_commit,
                },
                memo,
            )
        });
        tick.cost.evaluate += started.elapsed();
        tick.cost.evaluated += moved.len();
        let mut database: Option<Database> = None;
        for ((candidate, scratch, work, _), validity) in moved.into_iter().zip(verdicts) {
            let validity = match validity {
                Ok(validity) => validity,
                Err(error) => {
                    tick.report(&error);
                    continue;
                }
            };
            let Ok(_lock) = OperationLock::acquire(
                &run_lock_path(state, &candidate.id),
                "run has a foreground owner",
            ) else {
                continue; // busy: skip this tick, don't force it
            };
            let mut run = match state.load_run(&candidate.id) {
                Ok(run) => run,
                Err(error) => {
                    tick.report(&error);
                    continue;
                }
            };
            if run.outcome.lifecycle == LifecycleState::Finished {
                continue; // finished meanwhile (e.g. `dispatch finish` raced us)
            }
            let Some(attachment) = run.attachment.clone() else {
                continue;
            };
            if live_owner_state(attachment.owner.as_ref()) == OwnerState::Live
                || attachment.workspace_removed.is_some()
            {
                continue;
            }
            // The Δ followed and evaluated is kept as the run's evidence: it
            // is captured once per tick. Runtime-made worktrees have theirs
            // published by the fast loop.
            if !needs_fast_follow(&attachment)
                && let Err(error) =
                    fs::read(&scratch)
                        .map_err(anyhow::Error::from)
                        .and_then(|bytes| {
                            let live = state.run_dir(&run.id).join("delta-live.patch");
                            crate::state::write_atomically(&live, &bytes)
                        })
            {
                tick.report(&error);
                continue;
            }
            // Compared with the verdict stored on the run, not with anything
            // this process remembers: a restarted owner still records a change.
            let validity = coherence::watch::settle(validity);
            let stored = run.coherence.as_ref().and_then(|c| c.validity.as_ref());
            let moved = run.baseline_history.last().map(|moved| moved.moved_at);
            if !worth_storing(stored, &validity, moved) {
                self.work.insert(run.id.clone(), work);
                continue;
            }
            // One connection for every verdict this pass records.
            if database.is_none() {
                match Database::open(state.db_path()) {
                    Ok(opened) => database = Some(opened),
                    Err(error) => {
                        tick.report(&error);
                        continue;
                    }
                }
            }
            let Some(database) = database.as_ref() else {
                continue;
            };
            if let Err(error) = apply::persist_verdict(state, database, &mut run, &validity) {
                tick.report(&error);
                continue;
            }
            self.work.insert(run.id.clone(), work);
            tick.persisted = true;
        }
        self.work.retain(|id, _| followed.contains(id));
    }
}

/// What stands for one Work's Δ among Work not yet integrated
/// (`Owner::delta_of`).
enum Delta {
    /// A patch that will not change again.
    Frozen(PathBuf),
    /// The workspace as it is now, in the owner's scratch.
    Live(PathBuf),
    /// The workspace is mid-merge, mid-rebase or mid-cherry-pick
    /// (`s0::integrating`): Δ against S0 holds what it brings in, so none
    /// was taken.
    Integrating,
}

impl Owner {
    /// Derive each unintegrated Work's footprint from its own (S0, Δ), compare
    /// every pair, and publish where they interact for `watch` and `status`.
    /// Advisory only: nothing here changes a verdict, a lock or a decision. A
    /// footprint is derived again only when its Δ changed. Work noted as
    /// reopened is left out as if closed: with the Work that reopened it, it
    /// is one piece of work, and notes name only the Work shown here.
    fn interact(&mut self, state: &State, runs: &[RunRecord], tick: &mut Tick) {
        let mut works = Vec::new();
        let mut participants = Vec::new();
        for run in runs {
            if self.reopened.contains(&run.id) {
                continue;
            }
            let (patch, frozen) = match self.delta_of(run, tick) {
                None => continue,
                Some(Delta::Frozen(patch)) => (patch, true),
                Some(Delta::Live(patch)) => (patch, false),
                // What its workspace brings in is not its agent's own: the
                // footprint last derived stands, with the Δ it came from;
                // with none, nothing is claimed and no Δ is named.
                Some(Delta::Integrating) => {
                    let (digest, footprint, analysis) = match self.footprints.get(&run.id) {
                        Some(((digest, _), footprint, analysis)) => {
                            (digest.clone(), footprint.clone(), *analysis)
                        }
                        None => (String::new(), Footprint::default(), Analysis::Pending),
                    };
                    participants.push(Participant {
                        run_id: run.id.clone(),
                        delta_sha256: digest,
                        analysis,
                        names: Some(footprint.names),
                        unresolved: footprint.unresolved,
                    });
                    works.push((run.id.clone(), footprint));
                    continue;
                }
            };
            let digest = match fs::read(&patch) {
                Ok(bytes) => hex::encode(Sha256::digest(&bytes)),
                Err(error) => {
                    tick.report(&error.into());
                    continue;
                }
            };
            let known = self
                .footprints
                .get(&run.id)
                .filter(|(derived_from, _, _)| *derived_from == (digest.clone(), frozen))
                .map(|(_, footprint, analysis)| (footprint.clone(), *analysis));
            let (footprint, analysis) = match known {
                Some(known) => known,
                None => {
                    let started = Instant::now();
                    let fresh = match interactions::footprint(
                        &WorkView {
                            source: &self.root,
                            delta_patch: &patch,
                            baseline: &run.baseline_path,
                            baseline_commit: &run.baseline_commit,
                        },
                        &self.memo,
                    ) {
                        Ok(fresh) => fresh,
                        Err(error) => {
                            tick.report(&error);
                            continue;
                        }
                    };
                    if fresh.unparsed.is_empty() {
                        self.clean.insert(run.id.clone(), fresh.clone());
                    }
                    let (footprint, analysis) =
                        interactions::settle(fresh, frozen, self.clean.get(&run.id));
                    tracing::trace!(
                        "footprint {}: {:?}, writes {:?}, reads {:?}, text {:?}, {} unresolved",
                        run.id,
                        analysis,
                        footprint.writes,
                        footprint.reads,
                        footprint.text.keys().collect::<Vec<_>>(),
                        footprint.unresolved
                    );
                    self.footprints.insert(
                        run.id.clone(),
                        ((digest.clone(), frozen), footprint.clone(), analysis),
                    );
                    tick.cost.footprinted += 1;
                    tick.cost.footprint += started.elapsed();
                    (footprint, analysis)
                }
            };
            participants.push(Participant {
                run_id: run.id.clone(),
                delta_sha256: digest,
                analysis,
                names: Some(footprint.names),
                unresolved: footprint.unresolved,
            });
            works.push((run.id.clone(), footprint));
        }
        let ids: HashSet<String> = participants.iter().map(|p| p.run_id.clone()).collect();
        self.footprints.retain(|id, _| ids.contains(id));
        self.clean.retain(|id, _| ids.contains(id));
        let started = Instant::now();
        let edges: Vec<Edge> = interactions::edges(&works)
            .into_iter()
            .map(|(a, b, interactions)| Edge {
                a: a.to_owned(),
                b: b.to_owned(),
                interactions,
            })
            .collect();
        tick.cost.pairs = started.elapsed();
        if self
            .shown
            .as_ref()
            .is_some_and(|shown| shown.participants == participants && shown.edges == edges)
        {
            return;
        }
        let projection = Projection {
            version: 1,
            computed_at: Utc::now(),
            participants,
            edges,
        };
        match super::background::write_interactions(state, &self.root, &projection) {
            Ok(()) => {
                self.shown = Some(projection);
                tick.interactions = true;
            }
            Err(error) => tick.report(&error),
        }
    }

    /// The interaction view as this owner last published it.
    pub(crate) fn projection(&self) -> Option<&Projection> {
        self.shown.as_ref()
    }

    /// For each recent landing in this project, record Dispatch's first
    /// evaluation of every counterpart the landing listed, once
    /// (`interaction.outcome`, `docs/plan-0.4.9.md` §3.3). The evaluation is the
    /// one `check` makes, against the source now, and never stored as the
    /// counterpart's verdict. Whatever it finds is recorded, CONTINUE or an
    /// unscorable class alike; nothing waits for a better moment. Outcomes are
    /// written on the landed run alone, under its lock, so live runs keep a
    /// single writer. A busy lock is tried again on the next tick.
    fn measure(&mut self, state: &State, runs: &[RunRecord], tick: &mut Tick) {
        let landed: Vec<&RunRecord> = runs
            .iter()
            .filter(|run| {
                run.outcome.application == ApplicationState::Applied
                    && !self.measured.contains(&run.id)
            })
            .collect();
        if landed.is_empty() {
            return;
        }
        let database = match Database::open(state.db_path()) {
            Ok(database) => database,
            Err(error) => return tick.report(&error),
        };
        for run in landed {
            match self.measure_landing(state, &database, run, runs, tick) {
                Ok(true) => {
                    self.measured.insert(run.id.clone());
                }
                Ok(false) => {}
                Err(error) => tick.report(&error),
            }
        }
    }

    /// Record the missing outcomes of `landed`'s landing; `true` once none is
    /// missing, or the landing is older than a day, or there is none and
    /// none is being recorded.
    fn measure_landing(
        &mut self,
        state: &State,
        database: &Database,
        landed: &RunRecord,
        runs: &[RunRecord],
        tick: &mut Tick,
    ) -> Result<bool> {
        let events = database.events_for_run(&landed.id)?;
        let Some(event) = events.iter().find(|e| e.event_type == measure::LANDED) else {
            // A landing saves its run Applied before it records what it saw,
            // all under the run's lock: there is none only if, the lock
            // free, there is still none.
            let Ok(_lock) = OperationLock::acquire(
                &run_lock_path(state, &landed.id),
                "run has a foreground owner",
            ) else {
                return Ok(false); // busy: try again on the next tick
            };
            let events = database.events_for_run(&landed.id)?;
            return Ok(!events.iter().any(|e| e.event_type == measure::LANDED));
        };
        if Utc::now() - event.timestamp > chrono::Duration::hours(24) {
            return Ok(true);
        }
        let landing: Landing = serde_json::from_value(event.payload.clone())?;
        let recorded = recorded_outcomes(&events);
        let missing: Vec<&Counterpart> = landing
            .counterparts
            .iter()
            .filter(|c| !recorded.contains(&c.identity.run_id))
            .collect();
        if missing.is_empty() {
            return Ok(true);
        }
        // An outcome is recorded once, so it is measured against the source
        // as it is now, not as the tick's signal last saw it: the landing
        // may have come since.
        self.worlds.moved();
        let mut outcomes: Vec<Outcome> = Vec::new();
        for counterpart in missing {
            let current = runs.iter().find(|r| r.id == counterpart.identity.run_id);
            let evaluation = match current.and_then(|run| Some((run, self.delta_of(run, tick)?))) {
                None => Evaluation::Gone,
                // An outcome is recorded once: unscorable now, rather than
                // scored later against what its workspace brought in, or Gone.
                Some((_, Delta::Integrating)) => Evaluation::Failed {
                    error: "its workspace was mid-merge, mid-rebase or mid-cherry-pick".into(),
                    world_digest: None,
                    delta_sha256: None,
                },
                Some((run, Delta::Frozen(patch) | Delta::Live(patch))) => {
                    self.evaluate_counterpart(run, &patch)
                }
            };
            outcomes.push(measure::outcome::outcome(
                &landing,
                counterpart,
                evaluation,
                Utc::now(),
            ));
        }
        let Ok(_lock) = OperationLock::acquire(
            &run_lock_path(state, &landed.id),
            "run has a foreground owner",
        ) else {
            return Ok(false); // busy: try again on the next tick
        };
        let mut run = state.load_run(&landed.id)?;
        // Read again under the lock: another writer may have recorded some.
        let recorded = recorded_outcomes(&database.events_for_run(&landed.id)?);
        for outcome in outcomes {
            if recorded.contains(&outcome.counterpart_run_id) {
                continue;
            }
            persist_event(
                state,
                database,
                EventRecord {
                    run_id: run.id.clone(),
                    candidate_label: run.applied_candidate.clone(),
                    event_type: measure::OUTCOME.into(),
                    timestamp: Utc::now(),
                    payload: serde_json::to_value(&outcome)?,
                    ..EventRecord::default()
                },
                &mut run,
            )?;
            tick.persisted = true;
        }
        Ok(true)
    }

    /// The coherence verdict on a counterpart's Δ against the source now.
    fn evaluate_counterpart(&mut self, run: &RunRecord, patch: &Path) -> Evaluation {
        let delta_sha256 = fs::read(patch)
            .ok()
            .map(|bytes| hex::encode(Sha256::digest(&bytes)));
        let world = self.worlds.observe(
            &self.root,
            &run.baseline_path,
            &run.baseline_commit,
            &self.kind,
        );
        let evaluated = world
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e:#}"))
            .and_then(|world| {
                coherence::evaluate_with(
                    world,
                    &WorkView {
                        source: &self.root,
                        delta_patch: patch,
                        baseline: &run.baseline_path,
                        baseline_commit: &run.baseline_commit,
                    },
                    &self.memo,
                )
            });
        match (evaluated, delta_sha256) {
            (Ok(validity), Some(delta_sha256)) => Evaluation::Evaluated {
                world_digest: validity.world_digest,
                delta_sha256,
                decision: validity.decision,
                reasons: validity.reasons.iter().map(|reason| reason.code).collect(),
            },
            (evaluated, delta_sha256) => Evaluation::Failed {
                error: evaluated.err().map_or_else(
                    || "its patch could not be read".into(),
                    |e| format!("{e:#}"),
                ),
                world_digest: world.ok().map(|world| world.digest),
                delta_sha256,
            },
        }
    }

    /// The Δ that stands for `run` among Work not yet integrated: the kept
    /// patch of a delivered result or of a workspace removed with its exact
    /// changes; the workspace as it is now for live Work, snapshotted into
    /// the owner's scratch unless this tick already did, or none while that
    /// workspace is integrating. Applied, closed and lost Work never lands,
    /// so it has none.
    fn delta_of(&self, run: &RunRecord, tick: &mut Tick) -> Option<Delta> {
        let [candidate] = run.candidates.as_slice() else {
            return None;
        };
        if coherence::is_ready_unapplied(run) && run.outcome.review == ReviewState::Pending {
            return Some(Delta::Frozen(candidate.diff_path.clone()));
        }
        if run.outcome.lifecycle != LifecycleState::Working {
            return None;
        }
        let (workspace, attachment) = match (&run.mode, &run.attachment) {
            (RunMode::Attached, Some(attachment)) => match &attachment.workspace_removed {
                Some(removal) if removal.exact => {
                    return Some(Delta::Frozen(candidate.diff_path.clone()));
                }
                Some(_) => return None,
                None => (attachment.workspace.clone(), Some(attachment)),
            },
            (RunMode::Attached, None) => return None,
            (RunMode::Native, _) => (candidate.workspace_path.clone(), None),
        };
        if tick.integrating.contains(&run.id) {
            return Some(Delta::Integrating);
        }
        let scratch = self.scratch.path().join(format!("{}.patch", run.id));
        if !tick.followed.contains(&run.id) {
            if !workspace.exists() {
                return None;
            }
            match attachment.map_or(Ok(false), super::s0::integrating) {
                Ok(false) => {}
                Ok(true) => {
                    tick.integrating.insert(run.id.clone());
                    return Some(Delta::Integrating);
                }
                Err(error) => {
                    tick.report(&error);
                    return None;
                }
            }
            let started = Instant::now();
            if let Err(error) = follow(&run.baseline_path, &workspace, &scratch) {
                tick.report(&error);
                return None;
            }
            tick.cost.follow += started.elapsed();
            tick.cost.followed += 1;
            tick.followed.insert(run.id.clone());
        }
        Some(Delta::Live(scratch))
    }

    /// Keep the stored verdict of every Ready result awaiting review, native
    /// or attached, what `check` would show: `coherence::live_validity`, which
    /// keeps a refusal by the merged-tree checks for as long as the world has
    /// not moved. A result is checked when it becomes Ready and again whenever
    /// the world signal moves. The evaluation takes no lock; the run's lock is
    /// held only to record a verdict that is worth storing, and only if the
    /// run has not changed since it was read.
    fn recheck_ready(&mut self, state: &State, runs: &[RunRecord], tick: &mut Tick) {
        let Some(signal) = self.last_signal.clone() else {
            return;
        };
        let mut waiting = HashSet::new();
        for candidate in runs {
            if !awaits_review(candidate) {
                continue;
            }
            waiting.insert(candidate.id.clone());
            if self.checked.get(&candidate.id) == Some(&signal) {
                continue;
            }
            // An evaluation that fails is logged by `live_validity` and
            // tried again when the world next moves.
            tick.cost.rechecked += 1;
            let Some(validity) =
                coherence::live_validity_in(candidate, &mut self.worlds, &self.memo)
            else {
                self.checked.insert(candidate.id.clone(), signal.clone());
                continue;
            };
            let stored = candidate
                .coherence
                .as_ref()
                .and_then(|c| c.validity.as_ref());
            if !worth_storing(stored, &validity, None) {
                self.checked.insert(candidate.id.clone(), signal.clone());
                continue;
            }
            let Ok(_lock) = OperationLock::acquire(
                &run_lock_path(state, &candidate.id),
                "run has a foreground owner",
            ) else {
                continue; // busy: a review or apply is under way; try next tick
            };
            let recorded = state.load_run(&candidate.id).and_then(|mut run| {
                if run.state_revision != candidate.state_revision {
                    return Ok(false); // changed since it was read; next tick
                }
                let database = Database::open(state.db_path())?;
                apply::persist_verdict(state, &database, &mut run, &validity)?;
                Ok(true)
            });
            match recorded {
                Ok(true) => {
                    self.checked.insert(candidate.id.clone(), signal.clone());
                    tick.persisted = true;
                }
                Ok(false) => {}
                Err(error) => tick.report(&error),
            }
        }
        self.checked.retain(|id, _| waiting.contains(id));
    }
}

/// The counterparts whose outcome a landed run already records.
fn recorded_outcomes(events: &[EventRecord]) -> HashSet<String> {
    events
        .iter()
        .filter(|event| event.event_type == measure::OUTCOME)
        .filter_map(|event| {
            event.payload["counterpart_run_id"]
                .as_str()
                .map(str::to_owned)
        })
        .collect()
}

/// Whether the owner stores `validity` over `stored`: when it says something
/// new (`worth_recording`), the first time the Work is checked at all, when
/// the world first moves under it, so the view never says "not checked" or
/// "unmoved" about something it has seen move, when its reasons are others,
/// and when it is the first since S0 last moved, at `moved`: a verdict on
/// the source the Work integrated, though it may read as the last one.
fn worth_storing(
    stored: Option<&Validity>,
    validity: &Validity,
    moved: Option<chrono::DateTime<Utc>>,
) -> bool {
    let Some(stored) = stored else {
        return true;
    };
    stored.world_changed != validity.world_changed
        || !same_reasons(&stored.reasons, &validity.reasons)
        || moved.is_some_and(|moved| stored.evaluated_at < moved)
        || coherence::watch::worth_recording(Some(stored), validity)
}

/// Whether `a` and `b` give the same reasons: each code about the same path
/// and fact, however it is worded and in whatever order.
fn same_reasons(a: &[Reason], b: &[Reason]) -> bool {
    let same =
        |x: &Reason, y: &Reason| x.code == y.code && x.path == y.path && x.fact_id == y.fact_id;
    let covers = |a: &[Reason], b: &[Reason]| a.iter().all(|x| b.iter().any(|y| same(x, y)));
    covers(a, b) && covers(b, a)
}

/// Every attached run ready to auto-apply: finished, `Ready`, unreviewed,
/// unapplied, and `capabilities.integrate`.
fn ready_for_auto_apply(runs: &[RunRecord]) -> impl Iterator<Item = &RunRecord> {
    runs.iter().filter(|run| {
        run.mode == RunMode::Attached
            && run.outcome.lifecycle == LifecycleState::Finished
            && run.outcome.work_result == WorkResult::Ready
            && run.outcome.review == ReviewState::Pending
            && run.outcome.application == ApplicationState::NotApplied
            && run
                .attachment
                .as_ref()
                .is_some_and(|attachment| attachment.capabilities.integrate)
    })
}

/// The view's line for one run: the shared Work line from its stored
/// validity. Native runs' verdicts are never recomputed here.
fn describe(run: &RunRecord) -> (WorkLine, Option<Decision>) {
    let validity = run.coherence.as_ref().and_then(|c| c.validity.as_ref());
    (work_line(run, validity), validity.map(|v| v.decision))
}

/// Runs whose `source_path` is `root` and that are still active, still wait
/// for your review, or finished within the last hour (part 4/14.11 of the
/// view), sorted for a stable redraw.
pub(crate) fn view_rows(runs: &[RunRecord]) -> Vec<&RunRecord> {
    let now = Utc::now();
    let mut rows: Vec<&RunRecord> = runs
        .iter()
        .filter(|run| {
            run.outcome.lifecycle != LifecycleState::Finished
                || awaits_review(run)
                || run
                    .completed_at
                    .is_some_and(|at| now - at < chrono::Duration::hours(1))
        })
        .collect();
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    rows
}

/// What `watch`'s interactive form shows: the runs in the project view,
/// the ID of every Work of the project, among which a catch-up names Work
/// (`catchup::Asked::line`), and, while an owner watches the project, how
/// they interact.
pub(crate) fn watch_view(
    state: &State,
    root: &Path,
) -> Result<(Vec<RunRecord>, Vec<String>, Option<Projection>)> {
    let interactions = super::background::interactions(state, root);
    let runs = load_source_runs(state, root)?;
    Ok((
        view_rows(&runs).into_iter().cloned().collect(),
        runs.iter().map(|run| run.id.clone()).collect(),
        interactions,
    ))
}

/// The inventory's worktrees that are still there and that no unfinished
/// Work tracks: "found, not tracked", for `watch` and `status`.
pub(crate) fn untracked(inventory: &Inventory, runs: &[RunRecord]) -> Vec<InventoryEntry> {
    let tracked: HashSet<&Path> = runs
        .iter()
        .filter(|run| run.outcome.lifecycle != LifecycleState::Finished)
        .filter_map(|run| run.attachment.as_ref())
        .map(|attachment| attachment.workspace.as_path())
        .collect();
    inventory
        .entries
        .iter()
        .filter(|entry| !tracked.contains(entry.path.as_path()) && entry.path.exists())
        .cloned()
        .collect()
}

/// The command that makes a found worktree Work, its path quoted for a
/// POSIX shell when it has to be.
pub(crate) fn attach_command(path: &Path) -> String {
    let path = path.display().to_string();
    let plain = path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+@%:,=_".contains(c));
    if plain {
        format!("dispatch attach --workspace {path}")
    } else {
        format!(
            "dispatch attach --workspace '{}'",
            path.replace('\'', r"'\''")
        )
    }
}

fn short_ids<'a>(rows: &[&'a RunRecord]) -> HashMap<&'a str, &'a str> {
    let ids: Vec<&str> = rows.iter().map(|run| run.id.as_str()).collect();
    crate::state::short_ids(&ids)
}

/// One row of the project view: the Work line, then whom it interacts with,
/// kept apart from the verdict.
fn row(run: &RunRecord, id: &str, interactions: Option<&Projection>) -> String {
    let mut line = format!("{id} · {}", describe(run).0);
    if let Some(mark) = super::attach::waiting_on_you(run) {
        line.push_str(" · ");
        line.push_str(&super::attach::waiting_line(mark));
    }
    if let Some(summary) = interactions.and_then(|p| p.summary(&run.id)) {
        line.push_str(" · ");
        line.push_str(&summary);
    }
    line
}

/// One row of the project view as data, for `watch --json` and `dispatch
/// mcp`: the Work line's fields, what it was asked to do and where, and
/// whom it interacts with, `null` while nothing watches the project.
pub(crate) fn work_row(
    state: &State,
    run: &RunRecord,
    interactions: Option<&Projection>,
) -> serde_json::Value {
    let (line, decision) = describe(run);
    let needs_you = super::attach::waiting_on_you(run).map(|mark| {
        serde_json::json!({
            "kind": mark.kind,
            "message": mark.message,
            "since": mark.at,
        })
    });
    let attachment = run.attachment.as_ref();
    let subagent = attachment
        .and_then(|attachment| attachment.sessions.iter().find_map(|s| s.subagent.as_ref()))
        .map(|subagent| {
            serde_json::json!({
                "agent_id": subagent.agent_id,
                "agent_type": subagent.agent_type,
            })
        });
    let workspace = attachment
        .map(|attachment| &attachment.workspace)
        .or_else(|| run.candidates.first().map(|c| &c.workspace_path));
    // Unknown until the Work finished with a Δ: a candidate counts nothing
    // before then.
    let files_changed = run
        .candidates
        .first()
        .filter(|c| run.outcome.lifecycle == LifecycleState::Finished && c.diff_path.is_file())
        .map(|c| c.diff_stats.files_changed);
    // A session went on from it as new Work, and it closes as superseded:
    // until then, no result to review.
    let reopening = awaits_review(run) && super::attach::reopened(state, &run.id);
    serde_json::json!({
        "type": "work",
        "run_id": run.id,
        "task": run.task,
        "agent": line.agent,
        "verdict": decision,
        "state": if reopening { "reopening" } else { line.state },
        "reason": line.reason.as_deref().unwrap_or("—"),
        "origin": line.origin,
        "subagent": subagent,
        "workspace": workspace,
        "s0": line.s0,
        "files_changed": files_changed,
        "verification": line.verification,
        "ready_for_review": awaits_review(run) && !reopening,
        "review": line.review,
        "applied_by": line.applied_by,
        "overridden": line.verdict == "overridden",
        "interactions": interactions.map(|p| p.json(&run.id)),
        "needs_you": needs_you,
        "asked_to_catch_up": super::catchup::asked(state, run).is_some(),
    })
}

/// The project view: what is shown, so each tick prints only what changed.
/// Shared by `serve` in the foreground and `watch`.
#[derive(Default)]
pub(crate) struct View {
    shown: HashMap<String, String>,
    last_block: Vec<String>,
    last_header: Option<String>,
    last_found: Vec<InventoryEntry>,
}

impl View {
    /// Print the project view under an optional header line. `--json`
    /// emits one `{"type":"work",...}` object per run whose displayed fields
    /// changed since the last tick, and a `{"type":"watcher",...}` object
    /// when the header or the worktrees found, not tracked, changed;
    /// otherwise the whole block is printed, those worktrees last, redrawn
    /// in place on a TTY and appended as lines otherwise.
    pub(crate) fn render(
        &mut self,
        state: &State,
        header: Option<&str>,
        runs: &[RunRecord],
        json: bool,
        interactions: Option<&Projection>,
        found: &[InventoryEntry],
    ) {
        if json
            && header.is_some()
            && (self.last_header.as_deref() != header || self.last_found != found)
        {
            let mut watcher = serde_json::json!({"type": "watcher", "watcher": header});
            if !found.is_empty() {
                watcher["inventory"] = found
                    .iter()
                    .map(|entry| {
                        let mut value = serde_json::json!(entry);
                        value["attach"] = attach_command(&entry.path).into();
                        value
                    })
                    .collect();
            }
            println!("{watcher}");
        }
        self.last_header = header.map(str::to_owned);
        self.last_found = found.to_vec();
        let (shown, last_block) = (&mut self.shown, &mut self.last_block);
        let rows = view_rows(runs);

        if json {
            for run in rows {
                let row = work_row(state, run, interactions);
                // The Work line stays in the key: it tells an unmoved result
                // from CONTINUE, which the row's `verdict` cannot.
                let key = format!("{} {row}", describe(run).0);
                if shown.get(&run.id) != Some(&key) {
                    println!("{row}");
                    shown.insert(run.id.clone(), key);
                }
            }
            return;
        }

        let empty = header.is_some() && rows.is_empty();
        let lines: Vec<String> = header
            .map(str::to_owned)
            .into_iter()
            .chain({
                let ids = short_ids(&rows);
                rows.iter()
                    .map(move |run| row(run, ids[run.id.as_str()], interactions))
                    .collect::<Vec<_>>()
            })
            .chain(empty.then(|| "no Work in the last hour".to_owned()))
            .chain(
                found
                    .iter()
                    .map(|entry| format!("found, not tracked · {}", attach_command(&entry.path))),
            )
            .collect();

        // Rendered every tick, so redraw only when the block would differ.
        if *last_block == lines {
            return;
        }
        let tty = std::io::stdout().is_terminal();
        if tty && !last_block.is_empty() {
            print!("\x1b[{}A\x1b[0J", last_block.len());
        }
        for line in &lines {
            println!("{line}");
        }
        *last_block = lines;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_owner_state_maps_identity_outcomes() {
        assert_eq!(live_owner_state(None), OwnerState::Unknown);
    }

    /// The owner's counts are believed only while the owner that wrote them
    /// holds the project: with no owner, or a file another owner left, or
    /// none at all, files are unknown.
    #[test]
    fn live_counts_are_believed_only_from_the_owner_holding_the_project() {
        let temp = tempfile::tempdir().unwrap();
        let state = State::discover(Some(temp.path().join("state"))).unwrap();
        state.initialize().unwrap();
        let root = temp.path().join("root");
        let counted = BTreeMap::from([("w".to_owned(), 2)]);
        let write = |owner_pid| {
            fs::create_dir_all(state.root.join("watchers")).unwrap();
            let live = Live {
                version: 1,
                owner_pid,
                files: counted.clone(),
            };
            fs::write(live_path(&state, &root), serde_json::to_vec(&live).unwrap()).unwrap();
        };
        write(std::process::id());
        assert_eq!(live_files(&state, &root), None, "no owner holds it");
        let _held = super::super::background::acquire(&state, &root).unwrap();
        super::super::background::write_record(&state, &root, true).unwrap();
        assert_eq!(live_files(&state, &root), Some(counted.clone()));
        write(std::process::id() + 1);
        assert_eq!(live_files(&state, &root), None, "another owner's file");
        fs::remove_file(live_path(&state, &root)).unwrap();
        assert_eq!(live_files(&state, &root), None, "nothing written yet");
    }

    /// Found worktrees that still exist and that no unfinished Work tracks;
    /// Work that finished leaves its worktree attachable again.
    #[test]
    fn found_not_tracked_leaves_out_tracked_and_vanished_worktrees() {
        let temp = tempfile::tempdir().unwrap();
        let [found, tracked, finished] = ["found", "tracked", "finished"].map(|name| {
            let path = temp.path().join(name);
            fs::create_dir(&path).unwrap();
            path
        });
        let entry = |path: &Path| InventoryEntry {
            path: path.to_owned(),
            first_seen: Utc::now(),
            base: None,
            lock: None,
        };
        // From JSON, as the owner writes it: fields other packets add to the
        // inventory take their defaults.
        let inventory: Inventory = serde_json::from_value(serde_json::json!({
            "version": 1,
            "entries": [
                entry(&found),
                entry(&tracked),
                entry(&finished),
                entry(&temp.path().join("gone")),
            ],
        }))
        .unwrap();
        let work = |workspace: &Path, lifecycle| {
            let mut run: RunRecord = serde_json::from_value(serde_json::json!({
                "id": workspace.file_name().unwrap().to_string_lossy(), "task": "t",
                "exact_prompt": "t", "source_path": "/source", "source_kind": "git_worktree",
                "source_git_head": null, "source_fingerprint": "f", "baseline_path": "/b",
                "baseline_commit": "abc", "status": "running",
                "created_at": "2026-10-13T00:00:00Z", "completed_at": null,
                "environment": {"dispatch_version":"test","os":"test","architecture":"test","execution_backend":"local","timeout_secs":30,"cpus":1.0,"memory":"1g","max_parallel":1},
                "evaluation": null, "applied_candidate": null,
                "attachment": {
                    "version": 1, "workspace": workspace, "integration_root": "/source",
                    "repo_key": null, "provenance": {"git_merge_base": {"commit": "abc"}},
                    "confidence": "full", "agent": null, "command": null, "owner": null,
                    "agent_process": null, "owner_state": "unknown",
                    "capabilities": {"observe": true, "signal": false, "control": false, "integrate": false},
                    "attached_at": "2026-10-13T00:00:00Z", "finished_at": null, "finish_reason": null
                }
            }))
            .unwrap();
            run.outcome.lifecycle = lifecycle;
            run
        };
        let runs = [
            work(&tracked, LifecycleState::Working),
            work(&finished, LifecycleState::Finished),
        ];
        let listed: Vec<PathBuf> = untracked(&inventory, &runs)
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        assert_eq!(listed, [found, finished]);
    }

    #[test]
    fn the_attach_command_quotes_a_path_only_when_it_must() {
        assert_eq!(
            attach_command(Path::new("/var/folders/x8_3l/T/.claude/worktrees/trial-b")),
            "dispatch attach --workspace /var/folders/x8_3l/T/.claude/worktrees/trial-b"
        );
        assert_eq!(
            attach_command(Path::new("/my work/it's")),
            r"dispatch attach --workspace '/my work/it'\''s'"
        );
    }

    #[test]
    fn the_first_move_of_the_world_is_stored_even_when_the_verdict_holds() {
        let validity = |world_changed| Validity {
            decision: Decision::Continue,
            evaluated_at: Utc::now(),
            world_digest: format!("{world_changed}"),
            world_changed,
            changed_files: u32::from(world_changed),
            reasons: Vec::new(),
            analysis: crate::AnalysisLevel::FilesOnly,
        };
        assert!(worth_storing(None, &validity(false), None));
        assert!(worth_storing(Some(&validity(false)), &validity(true), None));
        assert!(!worth_storing(Some(&validity(true)), &validity(true), None));
        assert!(!worth_storing(
            Some(&validity(false)),
            &validity(false),
            None
        ));
    }

    /// At one world, a REFRESH for other reasons than the stored one is
    /// stored: another code, another declaration in the same file, one
    /// reason more. Wording, order and time are not reasons. Nor is S0 that
    /// moved before the stored verdict, only one that moved since.
    #[test]
    fn other_reasons_and_the_first_verdict_since_s0_moved_are_stored() {
        use crate::ReasonCode::{FactBroken, PatchConflict};
        let at = Utc::now();
        let reason = |code, fact: Option<&str>, detail: &str| Reason {
            code,
            fact_id: fact.map(str::to_owned),
            path: Some("lib.rs".into()),
            detail: detail.into(),
        };
        let refresh = |reasons: &[&Reason], at| Validity {
            decision: Decision::Refresh,
            evaluated_at: at,
            world_digest: "w".into(),
            world_changed: true,
            changed_files: 1,
            reasons: reasons.iter().map(|&reason| reason.clone()).collect(),
            analysis: crate::AnalysisLevel::Symbols,
        };
        let conflict = reason(PatchConflict, None, "does not apply");
        let scale = reason(FactBroken, Some("scale"), "scale changed");
        let shift = reason(FactBroken, Some("shift"), "shift changed");
        let later = at + chrono::Duration::seconds(5);
        let worth = |stored: &[&Reason], now: &[&Reason]| {
            worth_storing(Some(&refresh(stored, at)), &refresh(now, later), None)
        };
        assert!(worth(&[&conflict], &[&scale]), "ot-09b");
        assert!(worth(&[&scale], &[&shift]), "another declaration");
        assert!(worth(&[&scale], &[&scale, &shift]), "one reason more");
        assert!(worth(&[&scale, &shift], &[&scale]), "one reason less");
        let reworded = reason(FactBroken, Some("scale"), "worded otherwise");
        assert!(!worth(&[&scale, &shift], &[&shift, &reworded]));

        let stored = refresh(&[&scale], at);
        let moved = |by: i64| Some(at + chrono::Duration::seconds(by));
        assert!(worth_storing(
            Some(&stored),
            &refresh(&[&scale], later),
            moved(1)
        ));
        assert!(!worth_storing(
            Some(&stored),
            &refresh(&[&scale], later),
            moved(-1)
        ));
        assert!(!worth_storing(
            Some(&stored),
            &refresh(&[&scale], later),
            None
        ));
    }

    /// Hooks' marks are the fast pass's alone: each recorded once, in the
    /// order made, whether one or more wait; never by a tick. A mark on Work
    /// the owner holds meanwhile waits for a later pass.
    #[test]
    fn the_fast_pass_alone_records_each_mark_once_in_order() {
        use super::super::{inbox, registration};

        let git = |dir: &Path, args: &[&str]| {
            let mut git = source::git_command(dir);
            git.args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"]);
            assert!(git.args(args).status().unwrap().success(), "git {args:?}");
        };
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap().join("project");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.txt"), "a\n").unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let state = State::discover(Some(temp.path().join("state"))).unwrap();
        state.initialize().unwrap();
        let workspace = root.with_file_name("x");
        git(
            &root,
            &["worktree", "add", "--quiet", workspace.to_str().unwrap()],
        );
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
        let work = registration::discovered(&state, &root, &workspace, session, None);
        let work = work.unwrap().unwrap();
        let mark = |what| {
            // A mark's name is its time to the millisecond.
            thread::sleep(Duration::from_millis(2));
            let mark = inbox::Mark {
                root: root.clone(),
                workspace: workspace.clone(),
                provider: "claude".into(),
                session_id: "s1".into(),
                locked_here: false,
                at: Utc::now(),
                what,
            };
            inbox::mark(&state, &mark).unwrap();
        };
        let waiting = |message: &str| {
            inbox::Marked::NeedsYou(crate::NeedsYou {
                kind: crate::NeedsYouKind::Permission,
                message: message.into(),
                at: Utc::now(),
                transcript: None,
                provider: "claude".into(),
                session_id: "s1".into(),
            })
        };
        let scratch = tempfile::tempdir().unwrap();
        let pass = || {
            let errors = fast_pass(&state, &root, scratch.path(), &mut true);
            assert!(errors.is_empty(), "{errors:?}");
        };
        let heard = || -> Vec<String> {
            let db = Database::open_read_only(state.db_path()).unwrap();
            let events = db.events_for_run(&work).unwrap().into_iter();
            events
                .filter(|event| event.event_type == "runtime.needs_you")
                .map(|event| event.payload["message"].as_str().unwrap().to_owned())
                .collect()
        };
        let left = || inbox::files(&state.root.join("marks"), "json").len();

        mark(waiting("one"));
        let mut owner = Owner::new(root.clone(), SourceKind::Git).unwrap();
        assert_eq!(owner.tick(&state).error, None);
        assert_eq!((heard().len(), left()), (0, 1), "a tick takes no mark");
        pass();
        assert_eq!(heard(), ["one"]);

        mark(waiting("two"));
        mark(waiting("three"));
        pass();
        assert_eq!(heard(), ["one", "two", "three"]);

        // The owner holds the Work, as a tick does to record a verdict.
        let held = OperationLock::acquire(&run_lock_path(&state, &work), "a tick").unwrap();
        mark(waiting("four"));
        pass();
        assert_eq!((heard().len(), left()), (3, 1));
        drop(held);
        assert_eq!(owner.tick(&state).error, None);
        assert_eq!((heard().len(), left()), (3, 1));
        pass();
        pass();
        assert_eq!(heard(), ["one", "two", "three", "four"]);

        // The end after a wait, in one pass: the wait is its session's.
        mark(waiting("five"));
        mark(inbox::Marked::SessionEnd {
            reason: "exit".into(),
        });
        pass();
        assert_eq!(heard(), ["one", "two", "three", "four", "five"]);
        let run = state.load_run(&work).unwrap();
        let attachment = run.attachment.unwrap();
        assert_eq!(attachment.needs_you.unwrap().message, "five");
        assert_eq!(attachment.sessions[0].end_reason.as_deref(), Some("exit"));
        assert_eq!(left(), 0);
    }

    #[test]
    fn a_result_awaiting_review_stays_in_the_view() {
        let mut waiting: RunRecord = serde_json::from_value(serde_json::json!({
            "id":"waiting", "task":"t", "exact_prompt":"t",
            "source_path":"/source", "source_kind":"directory", "source_git_head":null,
            "source_fingerprint":"f", "baseline_path":"/baseline", "baseline_commit":"abc",
            "status":"ready_for_evaluation", "created_at":"2026-09-17T00:00:00Z",
            "completed_at":"2026-09-17T00:10:00Z",
            "environment":{"dispatch_version":"test","os":"test","architecture":"test","execution_backend":"local","timeout_secs":30,"cpus":1.0,"memory":"1g","max_parallel":1},
            "evaluation":null,"applied_candidate":null
        }))
        .unwrap();
        waiting.outcome.lifecycle = LifecycleState::Finished;
        waiting.outcome.work_result = WorkResult::Ready;
        waiting.outcome.review = ReviewState::Pending;
        let mut reviewed = waiting.clone();
        reviewed.id = "reviewed".into();
        reviewed.outcome.review = ReviewState::Rejected;
        let runs = [waiting, reviewed];
        let rows: Vec<&str> = view_rows(&runs).iter().map(|run| run.id.as_str()).collect();
        assert_eq!(rows, ["waiting"]);
    }

    /// A landing saves its run Applied, then records `interaction.landed`,
    /// all under the run's lock. The owner measuring in between finds the
    /// lock busy and looks again on its next tick, which records each
    /// counterpart's outcome once the landing is recorded. With the lock free
    /// and still no landing, there is none to measure.
    #[test]
    fn a_landing_still_being_recorded_is_measured_once_it_is() {
        let temp = tempfile::tempdir().unwrap();
        let state = State::discover(Some(temp.path().join("state"))).unwrap();
        state.initialize().unwrap();
        let applied = |id: &str| {
            let mut run: RunRecord = serde_json::from_value(serde_json::json!({
                "id": id, "task": "t", "exact_prompt": "t",
                "source_path": "/source", "source_kind": "directory", "source_git_head": null,
                "source_fingerprint": "f", "baseline_path": "/baseline", "baseline_commit": "abc",
                "status": "ready_for_evaluation", "created_at": "2026-12-14T00:00:00Z",
                "completed_at": "2026-12-14T00:10:00Z",
                "environment": {"dispatch_version":"test","os":"test","architecture":"test","execution_backend":"local","timeout_secs":30,"cpus":1.0,"memory":"1g","max_parallel":1},
                "evaluation": null, "applied_candidate": null
            }))
            .unwrap();
            run.outcome.lifecycle = LifecycleState::Finished;
            run.outcome.application = ApplicationState::Applied;
            fs::create_dir_all(state.run_dir(id)).unwrap();
            state.save_run(&run).unwrap();
            Database::open(state.db_path())
                .unwrap()
                .sync_run(&run)
                .unwrap();
            run
        };
        let runs = [applied("LANDING"), applied("UNRECORDED")];
        let mut owner = Owner::new(PathBuf::from("/source"), SourceKind::Directory).unwrap();
        let mut tick = Tick::default();
        let held = OperationLock::acquire(&run_lock_path(&state, "LANDING"), "a landing").unwrap();

        owner.measure(&state, &runs, &mut tick);
        assert!(!owner.measured.contains("LANDING"), "still being recorded");
        assert!(
            owner.measured.contains("UNRECORDED"),
            "none, and none being recorded"
        );

        let counterpart = |id: &str| {
            serde_json::json!({"run_id": id, "s0": null, "delta_sha256": "",
                "analysis": "analyzed", "unresolved": 0, "prior": null, "interactions": []})
        };
        let landing = serde_json::json!({
            "version": 1, "status": "observed", "detail": null,
            "landed": {"run_id": "LANDING", "s0": "abc", "delta_sha256": "", "applied_by": "human"},
            "world_before": null, "world_after": null, "projection_computed_at": null,
            "counterparts": [counterpart("C1"), counterpart("C2")],
        });
        let db = Database::open(state.db_path()).unwrap();
        let event = EventRecord {
            run_id: "LANDING".into(),
            event_type: measure::LANDED.into(),
            timestamp: Utc::now(),
            payload: landing,
            ..EventRecord::default()
        };
        persist_event(&state, &db, event, &mut state.load_run("LANDING").unwrap()).unwrap();
        drop(held);
        owner.measure(&state, &runs, &mut tick);
        owner.measure(&state, &runs, &mut tick);

        assert_eq!(tick.error, None);
        assert!(owner.measured.contains("LANDING"));
        let outcomes = |id: &str| -> Vec<String> {
            let events = db.events_for_run(id).unwrap().into_iter();
            events
                .filter(|event| event.event_type == measure::OUTCOME)
                .map(|event| event.payload["counterpart_run_id"].as_str().unwrap().into())
                .collect()
        };
        assert_eq!(outcomes("LANDING"), ["C1", "C2"]);
        assert_eq!(outcomes("UNRECORDED"), Vec::<String>::new());
    }

    /// From the moment a session's reopen is noted, the Work it reopened is
    /// out of the owner's view, as if closed: a tick before it closes, while
    /// a finish or a tick holds it, pairs it with nothing and tells neither
    /// Work of the other. Whether it was a result awaiting review or Work
    /// being finished by consent.
    #[tokio::test]
    async fn work_noted_as_reopened_never_interacts_with_the_work_that_reopened_it() {
        use super::super::{attach, inbox, registration};

        let git = |dir: &Path, args: &[&str]| {
            let mut git = source::git_command(dir);
            git.args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"]);
            assert!(git.args(args).status().unwrap().success(), "git {args:?}");
        };
        let session = |id: &str| crate::RuntimeSession {
            provider: "claude".into(),
            session_id: id.into(),
            source: "startup".into(),
            started_at: Utc::now(),
            ended_at: None,
            end_reason: None,
            model: None,
            subagent: None,
        };
        for finishing in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(temp.path()).unwrap().join("project");
            fs::create_dir_all(root.join("src")).unwrap();
            fs::write(root.join("src/lib.rs"), "pub fn f() -> i32 {\n    1\n}\n").unwrap();
            git(&root, &["init", "--quiet"]);
            git(&root, &["add", "."]);
            git(&root, &["commit", "--quiet", "-m", "initial"]);
            let state = State::discover(Some(temp.path().join("state"))).unwrap();
            state.initialize().unwrap();
            let workspace = root.with_file_name("x");
            git(
                &root,
                &["worktree", "add", "--quiet", workspace.to_str().unwrap()],
            );
            let discovered = |id: &str| {
                registration::discovered(&state, &root, &workspace, session(id), None)
                    .unwrap()
                    .unwrap()
            };
            let old = discovered("s1");
            fs::write(
                workspace.join("src/lib.rs"),
                "pub fn f() -> i32 {\n    2\n}\n",
            )
            .unwrap();
            if finishing {
                let ended = attach::record_session_end(
                    &state,
                    &old,
                    "claude",
                    "s1",
                    "exit",
                    Utc::now(),
                    Duration::ZERO,
                );
                assert!(ended.unwrap());
                fs::write(
                    state.run_dir(&old).join("finishing-by-consent"),
                    std::process::id().to_string(),
                )
                .unwrap();
            } else {
                attach::finish(&state, &old, true).await.unwrap();
            }
            let held = OperationLock::acquire(
                &state.run_dir(&old).join(".operation.lock"),
                "test holds the run",
            )
            .unwrap();
            let new = discovered("s2");
            drop(held);
            assert_eq!(
                attach::reopen_noted(&state, &root).unwrap(),
                [(old.clone(), new.clone())],
                "finishing: {finishing}"
            );

            let mut owner = Owner::new(root.clone(), SourceKind::Git).unwrap();
            let tick = owner.tick(&state);

            let heard = inbox::claim(&state, &workspace, "SessionStart");
            assert_eq!(heard, None, "finishing: {finishing}");
            let db = Database::open_read_only(state.db_path()).unwrap();
            for id in [&old, &new] {
                let events = db.events_for_run(id).unwrap();
                assert!(
                    events.iter().all(|e| e.event_type != inbox::WRITTEN),
                    "finishing: {finishing}"
                );
            }
            let shown = owner.projection().unwrap();
            let shown: Vec<&str> = shown.participants.iter().map(|p| &*p.run_id).collect();
            assert_eq!(shown, [new.as_str()], "finishing: {finishing}");
            assert_eq!(tick.error, None, "finishing: {finishing}");
            let old = state.load_run(&old).unwrap();
            assert_eq!(old.outcome.closed, None, "not closed yet");
        }
    }

    /// An edit that lands between a pass's scratch capture and its
    /// `delta-live.patch` is in the newer live patch only. When the worktree
    /// is then gone, that newer patch is the one kept as last seen.
    #[test]
    fn a_vanished_worktree_keeps_the_fresher_of_scratch_and_live_patch() {
        let temp = tempfile::tempdir().unwrap();
        let state = State::discover(Some(temp.path().join("state"))).unwrap();
        state.initialize().unwrap();
        let mut run: RunRecord = serde_json::from_value(serde_json::json!({
            "id": "W", "task": "t", "exact_prompt": "t", "source_path": "/source",
            "source_kind": "git_worktree", "source_git_head": null, "source_fingerprint": "f",
            "baseline_path": "/b", "baseline_commit": "abc", "status": "running",
            "created_at": "2026-10-15T00:00:00Z", "completed_at": null,
            "environment": {"dispatch_version":"test","os":"test","architecture":"test","execution_backend":"local","timeout_secs":30,"cpus":1.0,"memory":"1g","max_parallel":1},
            "evaluation": null, "applied_candidate": null,
            "attachment": {
                "version": 1, "workspace": temp.path().join("gone"), "integration_root": "/source",
                "repo_key": null, "provenance": {"git_merge_base": {"commit": "abc"}},
                "confidence": "full", "agent": null, "command": null, "owner": null,
                "agent_process": null, "owner_state": "unknown",
                "capabilities": {"observe": true, "signal": false, "control": false, "integrate": false},
                "attached_at": "2026-10-15T00:00:00Z", "finished_at": null, "finish_reason": null
            }
        }))
        .unwrap();
        run.mode = RunMode::Attached;
        run.outcome.lifecycle = LifecycleState::Working;
        fs::create_dir_all(state.run_dir("W")).unwrap();
        state.save_run(&run).unwrap();
        let mut owner = Owner::new(temp.path().join("source"), SourceKind::GitWorktree).unwrap();
        let scratch = owner.scratch.path().join("W.patch");
        fs::write(&scratch, b"").unwrap();
        let older = std::time::SystemTime::now() - Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&scratch)
            .unwrap()
            .set_modified(older)
            .unwrap();
        let edit = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n";
        fs::write(state.run_dir("W").join("delta-live.patch"), edit).unwrap();

        let mut tick = Tick::default();
        owner.reevaluate(&state, &[run], &mut tick, false);

        assert_eq!(tick.error, None);
        let kept = fs::read(state.run_dir("W").join("delta-last-seen.patch")).unwrap();
        assert_eq!(kept, edit);
        let run = state.load_run("W").unwrap();
        assert_eq!(
            run.outcome.lifecycle,
            LifecycleState::Working,
            "not cancelled"
        );
        assert!(run.attachment.unwrap().workspace_removed.is_some());
    }
}
