use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};

use crate::{EventRecord, RunRecord};

#[derive(Debug, Clone)]
pub struct State {
    pub root: PathBuf,
}

impl State {
    pub fn discover(explicit: Option<PathBuf>) -> Result<Self> {
        let root = explicit
            .or_else(|| std::env::var_os("DISPATCH_HOME").map(PathBuf::from))
            .or_else(|| dirs::home_dir().map(|p| p.join(".dispatch")))
            .context("could not determine Dispatch state directory; set DISPATCH_HOME")?;
        let root = if root.is_absolute() {
            root
        } else {
            std::env::current_dir()
                .context("failed to resolve relative Dispatch state directory")?
                .join(root)
        };
        Ok(Self { root })
    }

    pub fn initialize(&self) -> Result<()> {
        let root_is_new = !self.root.exists();
        fs::create_dir_all(&self.root)
            .with_context(|| format!("failed to create {}", self.root.display()))?;
        anyhow::ensure!(
            self.root.is_dir(),
            "Dispatch state path is not a directory: {}",
            self.root.display()
        );
        let runs_dir = self.runs_dir();
        let runs_is_new = !runs_dir.exists();
        fs::create_dir_all(&runs_dir)
            .with_context(|| format!("failed to create {}", runs_dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if root_is_new {
                fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700))?;
            }
            if runs_is_new {
                fs::set_permissions(&runs_dir, fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(())
    }

    pub fn db_path(&self) -> PathBuf {
        self.root.join("dispatch.db")
    }
    pub fn runs_dir(&self) -> PathBuf {
        self.root.join("runs")
    }
    pub fn datasets_dir(&self) -> PathBuf {
        self.root.join("datasets")
    }
    pub fn run_dir(&self, run_id: &str) -> PathBuf {
        self.runs_dir().join(run_id)
    }
    pub fn metadata_path(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("metadata.json")
    }
    pub fn events_path(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("events.jsonl")
    }

    /// Write the run's `metadata.json` projection, unless it holds a later
    /// state revision already: a reader that repairs from what it loaded
    /// before a writer committed again never puts the older one back.
    /// Unchanged content is not rewritten, so reading a run (`status`, every
    /// `serve` tick) leaves its files alone.
    pub fn save_run(&self, run: &RunRecord) -> Result<()> {
        let path = self.metadata_path(&run.id);
        let bytes = serde_json::to_vec_pretty(run)?;
        if fs::read(&path).is_ok_and(|current| current == bytes) {
            return Ok(());
        }
        let _lock = self.projection_lock(&run.id)?;
        let saved = fs::read(&path).ok().and_then(|current| {
            serde_json::from_slice::<serde_json::Value>(&current).ok()?["state_revision"].as_u64()
        });
        if saved.is_some_and(|saved| saved > run.state_revision) {
            return Ok(());
        }
        write_atomically(&path, &bytes)
    }

    /// The run's projection lock, held until the file is dropped. Every write
    /// and append to its `metadata.json` and `events.jsonl` happens under it:
    /// nothing lands between what a write checks the file holds and what it
    /// writes, and no append goes into a file a write is replacing.
    fn projection_lock(&self, run_id: &str) -> Result<fs::File> {
        let dir = self.run_dir(run_id);
        fs::create_dir_all(&dir)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(".projection.lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    pub fn append_event(&self, event: &EventRecord) -> Result<()> {
        let path = self.events_path(&event.run_id);
        let _lock = self.projection_lock(&event.run_id)?;
        // A reader's repair between the commit and this append may have
        // projected the event already.
        if projected_sequences(&path).contains(&event.sequence) {
            return Ok(());
        }
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        serde_json::to_writer(&mut file, event)?;
        writeln!(file)?;
        Ok(())
    }

    /// The run as committed, or as projected when the projection is newer
    /// and the run has no execution policy. A `metadata.json` that is missing
    /// or behind the committed run is repaired; a current one is not written.
    pub fn load_run(&self, id_or_prefix: &str) -> Result<RunRecord> {
        let id = self.resolve_run_id(id_or_prefix)?;
        let projected = fs::read(self.metadata_path(&id))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<RunRecord>(&bytes).ok());
        let database = if self.db_path().is_file() {
            Some(crate::db::Database::open(self.db_path())?)
        } else {
            None
        };
        let committed = database
            .as_ref()
            .map(|database| database.committed_run_projection(&id))
            .transpose()?
            .flatten();
        let (mut run, behind) = current(&id, projected, committed)?;
        if behind {
            self.save_run(&run)?;
        }
        if let Some(database) = database {
            self.complete(&database, &mut run)?;
            self.repair_event_projection(&id, &database.events_for_run(&id)?)?;
        }
        Ok(run)
    }

    /// Every published run whose source is `root`, newest first, each as
    /// `load_run` reads it, through one connection and one query. Other
    /// projects' runs are never read; only a projection behind its committed
    /// run is written.
    pub fn load_source_runs(&self, root: &Path) -> Result<Vec<RunRecord>> {
        let mut runs = Vec::new();
        if !self.db_path().is_file() {
            for path in self.list_metadata_paths()? {
                let run: RunRecord = serde_json::from_slice(&fs::read(&path)?)
                    .with_context(|| format!("invalid metadata at {}", path.display()))?;
                if run.source_path == root {
                    runs.push(run);
                }
            }
            return Ok(runs);
        }
        let database = crate::db::Database::open(self.db_path())?;
        let rows = database
            .connection()
            .prepare(
                "SELECT runs.id, runs.run_projection_json FROM runs \
                 JOIN sources ON sources.id = runs.source_id WHERE sources.path = ?1",
            )?
            .query_map([root.to_string_lossy()], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, committed) in rows {
            // A run is published once its metadata is in `runs/`.
            let Ok(projected) = fs::read(self.metadata_path(&id)) else {
                continue;
            };
            let projected = serde_json::from_slice::<RunRecord>(&projected).ok();
            let committed = committed
                .map(|json| serde_json::from_str(&json).context("invalid committed run projection"))
                .transpose()?;
            let (mut run, behind) = current(&id, projected, committed)?;
            if run.source_path != root {
                continue;
            }
            if behind {
                self.save_run(&run)?;
            }
            self.complete(&database, &mut run)?;
            runs.push(run);
        }
        runs.sort_by(|left, right| right.id.cmp(&left.id));
        Ok(runs)
    }

    /// What loading adds to the stored run: a native run whose supervisor is
    /// gone is interrupted, and an execution policy gets its questions.
    fn complete(&self, database: &crate::db::Database, run: &mut RunRecord) -> Result<()> {
        crate::orchestrator::native::repair_abandoned(self, database, run)?;
        if let Some(policy) = &mut run.execution {
            policy.questions = database.questions_for_run(&run.id)?;
        }
        Ok(())
    }

    /// Write `events.jsonl` as `events`, the run's committed events as loaded,
    /// unless it holds a later event already: one a writer appended after
    /// they were read.
    fn repair_event_projection(&self, run_id: &str, events: &[EventRecord]) -> Result<()> {
        let mut bytes = Vec::new();
        for event in events {
            serde_json::to_writer(&mut bytes, event)?;
            bytes.push(b'\n');
        }
        let path = self.events_path(run_id);
        if fs::read(&path).ok().as_deref() == Some(bytes.as_slice()) {
            return Ok(());
        }
        let _lock = self.projection_lock(run_id)?;
        let saved = projected_sequences(&path).into_iter().max();
        if saved > events.last().map(|event| event.sequence) {
            return Ok(());
        }
        write_atomically(&path, &bytes)
    }

    pub fn resolve_run_id(&self, id_or_prefix: &str) -> Result<String> {
        anyhow::ensure!(
            !id_or_prefix.is_empty()
                && id_or_prefix.len() <= 26
                && id_or_prefix
                    .chars()
                    .all(|value| value.is_ascii_alphanumeric()),
            "invalid run ID or prefix: {id_or_prefix:?}"
        );
        let normalized = id_or_prefix.to_ascii_uppercase();
        if self.run_dir(&normalized).is_dir() {
            return Ok(normalized);
        }
        let mut matches = Vec::new();
        if self.runs_dir().is_dir() {
            for entry in fs::read_dir(self.runs_dir())? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(&normalized) {
                    matches.push(name);
                }
            }
        }
        matches.sort();
        match matches.as_slice() {
            [only] => Ok(only.clone()),
            [] => bail!("run not found: {id_or_prefix}"),
            _ => bail!("run prefix is ambiguous: {id_or_prefix}"),
        }
    }

    pub fn list_metadata_paths(&self) -> Result<Vec<PathBuf>> {
        let mut paths = Vec::new();
        if !self.runs_dir().is_dir() {
            return Ok(paths);
        }
        for entry in fs::read_dir(self.runs_dir())? {
            let path = entry?.path().join("metadata.json");
            if path.is_file() {
                paths.push(path);
            }
        }
        paths.sort();
        paths.reverse();
        Ok(paths)
    }
}

/// Which of a run's two stored copies `load_run` believes: the committed one,
/// unless the projection is newer and the run has no execution policy. And
/// whether the projection must be written again: it is missing, or the
/// committed run is believed at another state revision.
fn current(
    id: &str,
    projected: Option<RunRecord>,
    committed: Option<RunRecord>,
) -> Result<(RunRecord, bool)> {
    let (run, behind) = match (projected, committed) {
        (Some(projected), Some(committed)) => {
            if committed.execution.is_some() || committed.state_revision >= projected.state_revision
            {
                let behind = committed.state_revision != projected.state_revision;
                (committed, behind)
            } else {
                (projected, false)
            }
        }
        (Some(projected), None) => (projected, false),
        (None, Some(committed)) => (committed, true),
        (None, None) => bail!("run {id} has no readable metadata or committed projection"),
    };
    anyhow::ensure!(
        run.id == id,
        "run metadata identity does not match directory {id}"
    );
    Ok((run, behind))
}

/// The sequences of the events the `events.jsonl` at `path` holds.
fn projected_sequences(path: &Path) -> Vec<u64> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    bytes
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            serde_json::from_slice::<serde_json::Value>(line).ok()?["sequence"].as_u64()
        })
        .collect()
}

/// Replace `path` with `bytes` through a uniquely named temporary file in the
/// same directory and an atomic rename. Several processes rewrite a run's
/// projections concurrently (an owner loop under its lock, `serve` and every
/// `load_run` reader repairing a stale copy), and a shared temporary name let
/// one rename consume the other's file. Whichever rename lands last leaves a
/// complete file, but not necessarily a current one: a writer may have read
/// the run before another committed again. So a run's projections are written
/// under its projection lock, never over a later revision (`State::save_run`).
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("projection path has no parent")?;
    fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("projection");
    let mut temporary = tempfile::Builder::new()
        .prefix(&format!(".{name}."))
        .suffix(".tmp")
        .tempfile_in(parent)
        .with_context(|| format!("failed to stage {}", path.display()))?;
    temporary.write_all(bytes)?;
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("failed to replace {}", path.display()))?;
    Ok(())
}

/// How each of `ids` is shown: its first 8 characters, or more when another
/// of `ids` shares them. Run IDs made within the same quarter second share
/// their first 8, and Work launched together is exactly what gets compared.
pub(crate) fn short_ids<'a>(ids: &[&'a str]) -> std::collections::HashMap<&'a str, &'a str> {
    ids.iter()
        .map(|&id| {
            let shared = ids
                .iter()
                .filter(|&&other| other != id)
                .map(|other| {
                    id.bytes()
                        .zip(other.bytes())
                        .take_while(|(a, b)| a == b)
                        .count()
                })
                .max()
                .unwrap_or(0);
            (id, &id[..(shared + 1).max(8).min(id.len())])
        })
        .collect()
}

/// `write_atomically`, and durable before it returns: the bytes are synced
/// before the rename and the directory after, so a crash cannot lose them.
pub(crate) fn write_durably(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("durable path has no parent")?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".durable.")
        .suffix(".tmp")
        .tempfile_in(parent)
        .with_context(|| format!("failed to stage {}", path.display()))?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("failed to replace {}", path.display()))?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub fn write_text(path: &Path, value: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, value).with_context(|| format!("failed to write {}", path.display()))
}

#[cfg(test)]
mod short_id_tests {
    use super::short_ids;

    #[test]
    fn short_ids_grow_only_as_far_as_needed_to_tell_runs_apart() {
        let ids = [
            "01M3QJF0JQ3W5G6T6KGGAG2DXT",
            "01M3QJF0JZEXYGR88J1BKR10H4",
            "01M3QJEXS32PNWDWKW006JZ6N7",
            "01M4AAAAAAAAAAAAAAAAAAAAAA",
        ];
        let short = short_ids(&ids);
        assert_eq!(short[ids[0]], "01M3QJF0JQ");
        assert_eq!(short[ids[1]], "01M3QJF0JZ");
        assert_eq!(short[ids[2]], "01M3QJEX");
        assert_eq!(short[ids[3]], "01M4AAAA");
        assert_eq!(short_ids(&[ids[0]])[ids[0]], "01M3QJF0");
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    use crate::{LifecycleState, db::Database};

    /// Work in progress, committed and projected as a writer leaves it.
    fn published() -> (tempfile::TempDir, State, Database, RunRecord) {
        let temp = tempfile::tempdir().unwrap();
        let state = State {
            root: temp.path().join("state"),
        };
        state.initialize().unwrap();
        let mut db = Database::open(state.db_path()).unwrap();
        let mut run: RunRecord = serde_json::from_value(serde_json::json!({
            "id": "01PROJECTION", "task": "t", "exact_prompt": "t",
            "source_path": temp.path(), "source_kind": "directory", "source_git_head": null,
            "source_fingerprint": "f", "baseline_path": temp.path(), "baseline_commit": "c",
            "status": "running", "created_at": "2026-11-30T00:00:00Z", "completed_at": null,
            "environment": {"dispatch_version": "test", "os": "test", "architecture": "test",
                "execution_backend": "local", "timeout_secs": 30, "cpus": 1.0, "memory": "1g",
                "max_parallel": 1},
            "applied_candidate": null,
        }))
        .unwrap();
        run.outcome.lifecycle = LifecycleState::Working;
        db.sync_run(&run).unwrap();
        publish(&state, &db, &mut run, "run.created");
        (temp, state, db, run)
    }

    /// What a writer does (`publish_event`): commit, then project.
    fn publish(state: &State, db: &Database, run: &mut RunRecord, kind: &str) {
        let event = EventRecord {
            run_id: run.id.clone(),
            event_type: kind.into(),
            ..Default::default()
        };
        let event = db.commit_transition(run, event).unwrap();
        state.save_run(run).unwrap();
        state.append_event(&event).unwrap();
    }

    fn projected(state: &State, id: &str) -> serde_json::Value {
        serde_json::from_slice(&fs::read(state.metadata_path(id)).unwrap()).unwrap()
    }

    fn events(state: &State, id: &str) -> Vec<String> {
        let events = fs::read_to_string(state.events_path(id)).unwrap();
        let event = |line| serde_json::from_str::<serde_json::Value>(line).unwrap();
        events
            .lines()
            .map(|line| event(line)["event_type"].as_str().unwrap().to_owned())
            .collect()
    }

    /// A reader loads a run, a writer commits twice and projects each, and
    /// then the reader's repair from what it loaded comes last.
    #[test]
    fn a_repair_from_a_stale_read_never_takes_metadata_json_back() {
        let (_temp, state, db, mut run) = published();
        let loaded = state.load_run(&run.id).unwrap();
        publish(&state, &db, &mut run, "first");
        publish(&state, &db, &mut run, "second");
        state.save_run(&loaded).unwrap();
        assert_eq!(
            projected(&state, &run.id)["state_revision"],
            run.state_revision
        );
    }

    /// The same for the events: the reader's were read before a writer
    /// committed and appended one.
    #[test]
    fn a_repair_from_a_stale_read_never_takes_events_jsonl_back() {
        let (_temp, state, db, mut run) = published();
        let loaded = db.events_for_run(&run.id).unwrap();
        publish(&state, &db, &mut run, "later");
        state.repair_event_projection(&run.id, &loaded).unwrap();
        assert_eq!(events(&state, &run.id), ["run.created", "later"]);
    }

    /// A reader loads between a writer's commit and its append: the reader's
    /// repair projects the committed event, and the append must not add it
    /// again.
    #[test]
    fn an_append_after_a_repair_that_projected_its_event_adds_nothing() {
        let (_temp, state, db, mut run) = published();
        let event = EventRecord {
            run_id: run.id.clone(),
            event_type: "closed".into(),
            ..Default::default()
        };
        let event = db.commit_transition(&mut run, event).unwrap();
        state.load_run(&run.id).unwrap();
        state.append_event(&event).unwrap();
        assert_eq!(events(&state, &run.id), ["run.created", "closed"]);
    }

    /// `sync_run` changes the committed run at its revision. A reader loads
    /// before it and another after it; then the first one's save of what it
    /// loaded comes last, and must not take back what the second one left.
    #[test]
    fn a_save_from_before_a_sync_never_takes_back_what_a_read_after_it_left() {
        let (_temp, state, mut db, mut run) = published();
        let loaded = state.load_run(&run.id).unwrap();
        run.outcome.lifecycle = LifecycleState::Finished;
        db.sync_run(&run).unwrap();
        state.load_source_runs(&run.source_path).unwrap();
        let left = projected(&state, &run.id);
        state.save_run(&loaded).unwrap();
        assert_eq!(projected(&state, &run.id), left);
    }
}
