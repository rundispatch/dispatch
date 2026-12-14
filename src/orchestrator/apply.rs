//! Applying a finished candidate to the source: the human path (`accept`,
//! the review view, `dispatch apply`) and the policy path (`auto_apply`).
//!
//! Both go through `apply_locked`, which holds the per-source lock, asks
//! `coherence::gate` whether the work is still valid against the source as it
//! is now, and applies through the digest or fingerprint fence. What differs
//! is the authority: a human decision records acceptance, a policy never does.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use chrono::Utc;
use sha2::{Digest, Sha256};

use super::{
    background::{self, Watcher},
    newest_source, next_step, persist_event, sole_candidate, transition,
};
use crate::{
    AnalysisLevel, ApplicationState, AppliedBy, CoherenceRecord, Decision, EventRecord,
    LifecycleState, ReasonCode, ReviewState, RunMode, RunPhase, RunRecord, RunStatus, Validity,
    VerificationState, WorkResult,
    coherence::{
        AcceptGate, CoherenceBlocked,
        integration::{self, ChecksSkipped, MergedChecks},
        measure::{self, Landing, OwnerView, landing},
        run_config, world,
    },
    db::Database,
    lock::OperationLock,
    source::{self, ApplyReport, ExpectedWorld},
    state::State,
};

/// Who is applying. This is threaded into the persisted outcome and events so
/// that an application by policy is never recorded as human acceptance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyAuthority {
    /// A person accepted the result (or typed `dispatch apply`).
    Human,
    /// The auto-apply policy of the owning session or invocation.
    AutoApply,
}

impl ApplyAuthority {
    pub fn applied_by(self) -> AppliedBy {
        match self {
            Self::Human => AppliedBy::Human,
            Self::AutoApply => AppliedBy::AutoApply,
        }
    }
}

/// What an automatic application attempt did. Every variant has already been
/// persisted (events and outcome) by the time it is returned; the caller only
/// presents it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// The source was patched; `validity` is present when the world had moved.
    Applied {
        report: ApplyReport,
        validity: Option<Validity>,
    },
    /// The gate, or the authorization predicate on top of it, refused. The
    /// source is unchanged and the run remains reviewable.
    Blocked {
        reason: String,
        validity: Option<Validity>,
    },
    /// The run was not eligible; nothing external ran.
    Skipped { reason: String },
    /// The apply itself failed after authorization (for example Git).
    Failed { error: String },
}

impl ApplyOutcome {
    /// Project this outcome into `RunResult.auto_apply` (part 5.4 and 5.6 of
    /// the plan): the CLI's JSON/JSONL surface. Every variant already
    /// persisted what happened; this only reshapes it for presentation.
    pub fn summary(&self) -> crate::AutoApplySummary {
        let coherence = |validity: &Validity| crate::CoherenceSummary {
            decision: validity.decision,
            reasons: validity.reasons.iter().take(5).cloned().collect(),
            changed_files: validity.changed_files,
            analysis: validity.analysis,
        };
        match self {
            Self::Applied { report, validity } => crate::AutoApplySummary {
                outcome: "applied".into(),
                reason: None,
                coherence: validity.as_ref().map(coherence),
                files_changed: report.files_changed,
            },
            Self::Blocked { reason, validity } => crate::AutoApplySummary {
                outcome: "blocked".into(),
                reason: Some(reason.clone()),
                coherence: validity.as_ref().map(coherence),
                files_changed: 0,
            },
            Self::Skipped { reason } => crate::AutoApplySummary {
                outcome: "skipped".into(),
                reason: Some(reason.clone()),
                coherence: None,
                files_changed: 0,
            },
            Self::Failed { error } => crate::AutoApplySummary {
                outcome: "failed".into(),
                reason: Some(error.clone()),
                coherence: None,
                files_changed: 0,
            },
        }
    }
}

/// Store the latest validity on the run, remembering when work first became
/// invalid so that later evidence can show how long it ran on a false premise.
pub(super) fn remember_validity(run: &mut RunRecord, validity: &Validity) {
    let mut record = run.coherence.take().unwrap_or(CoherenceRecord {
        version: 1,
        refreshed_from: None,
        validity: None,
        first_invalid_at: None,
        overridden: None,
    });
    if validity.decision != Decision::Continue && record.first_invalid_at.is_none() {
        record.first_invalid_at = Some(validity.evaluated_at);
    }
    record.validity = Some(validity.clone());
    run.coherence = Some(record);
}

/// Remember a watcher's verdict and commit it as `coherence.checked` (a
/// `Continue` decision) or `coherence.invalidated` (anything else), returning
/// which kind was committed. Shared by the allocation-run watcher
/// (`native::apply_watch`) and the attach owner loop / `serve` (part 14.5);
/// none of them implement `mid_run: stop` themselves.
pub(super) fn persist_verdict(
    state: &State,
    db: &Database,
    run: &mut RunRecord,
    validity: &Validity,
) -> Result<&'static str> {
    remember_validity(run, validity);
    let kind = if validity.decision == Decision::Continue {
        "coherence.checked"
    } else {
        "coherence.invalidated"
    };
    transition(
        state,
        db,
        run,
        kind,
        serde_json::json!({"coherence": validity}),
    )?;
    Ok(kind)
}

/// The per-source lock path, keyed by the run's source path. Shared by checks
/// and application so they never use the private check workspace concurrently
/// or apply a source change while its checks run.
pub(crate) fn source_lock_path(state: &State, run: &RunRecord) -> PathBuf {
    let source_key = hex::encode(Sha256::digest(run.source_path.to_string_lossy().as_bytes()));
    state
        .root
        .join("locks")
        .join(format!("source-{source_key}.lock"))
}

/// Apply `patch` to `run`'s source through `fence`, under the caller's source
/// lock. When `validity` merged `patch`, `run`'s Δ, 3-way from S0, what lands
/// is that merge onto the world as it is now, and only if it is the tree the
/// merged checks passed on (`verified`): the patch from the world to it,
/// written beside the run (`source::LANDED_PATCH`) and applied through the
/// same fence. Δ itself stays as frozen. Once applied it has landed, so paths
/// that do not hold the merge right after are reported, not refused. The
/// digests of Δ and of what lands instead are read before anything is
/// applied, and the source's tree is observed right before and after
/// (`source::Trees`).
pub(super) fn land(
    state: &State,
    run: &RunRecord,
    validity: Option<&Validity>,
    patch: &Path,
    fence: ExpectedWorld,
    verified: Option<&str>,
) -> Result<ApplyReport> {
    let candidate = sole_candidate(run)?;
    let delta_digest = super::delta_digest(&candidate.diff_path)?;
    let merged = validity.is_some_and(|validity| {
        validity
            .reasons
            .iter()
            .any(|reason| reason.code == ReasonCode::MergedThreeWay)
    });
    let (applied, tree) = if merged {
        let verified = verified.context(
            "a 3-way merge lands only as the tree its merged checks verified, and none was; \
             the source was left unchanged",
        )?;
        let landed = state.run_dir(&run.id).join(source::LANDED_PATCH);
        let tree = source::write_landed_patch(run, patch, &landed, verified)?;
        (landed, Some(tree))
    } else {
        (patch.to_owned(), None)
    };
    let landed_digest = tree
        .is_some()
        .then(|| super::delta_digest(&applied))
        .transpose()?;
    let mut trees = source::Trees::before(run, &applied);
    let paths = source::apply_checked(run, &applied, fence)?;
    trees.after = source::observed_tree(run);
    Ok(ApplyReport {
        candidate_label: candidate.label.clone(),
        files_changed: paths.len() as u64,
        delta_digest,
        unconfirmed: tree.map_or_else(Vec::new, |tree| source::unlanded(run, &paths, &tree)),
        landed_digest,
        landed_patch: merged.then_some(applied),
        trees,
    })
}

/// What a landing is fenced by: the moved world the gate validated, or with
/// none, the source unchanged since snapshotting.
fn fence(validity: Option<&Validity>) -> ExpectedWorld<'_> {
    match validity {
        Some(validity) => ExpectedWorld::Digest(&validity.world_digest),
        None => ExpectedWorld::Fingerprint,
    }
}

/// What became of the merged checks at `gate`, when it got to them.
fn gate_checks(gate: &AcceptGate) -> Option<&MergedChecks> {
    match gate {
        AcceptGate::Legacy(_) => None,
        AcceptGate::Compatible { checks, .. } | AcceptGate::Overridden { checks, .. } => {
            Some(checks)
        }
        AcceptGate::Blocked { checks, .. } => checks.as_ref(),
    }
}

/// How the gate let `run` land, for its `result.applied`: its `path`
/// (`legacy`, the fingerprint rules alone, with no verdict; `compatible`; or
/// `overridden`), the verdict it landed on when the source had not moved (a
/// moved one's is the event's `coherence`), the REFRESH a person overrode,
/// and the merged checks (`checks_evidence`).
pub(super) fn gate_evidence(
    run: &RunRecord,
    validity: Option<&Validity>,
    overridden: Option<&Validity>,
    checks: &MergedChecks,
) -> serde_json::Value {
    let path = match (validity, overridden) {
        (None, _) => "legacy",
        (Some(_), None) => "compatible",
        (Some(_), Some(_)) => "overridden",
    };
    let mut gate = serde_json::json!({"path": path, "checks": checks_evidence(run, checks)});
    if let Some(validity) = validity.filter(|validity| !validity.world_changed) {
        gate["validity"] = serde_json::json!(validity);
    }
    if let Some(overridden) = overridden {
        gate["overridden"] = serde_json::json!(overridden);
    }
    gate
}

/// What became of the merged checks, linked to their evidence: the tree they
/// ran on, whether they passed, and their logs, as the `coherence.merged_checks`
/// or `checks.reused` beside it records them, with the run a reused pass came
/// from; checks that could not run have none, and the verdict's reasons say
/// why. Or why they did not run, and when that is because what lands is
/// taken as the Work's own tree, its own checks' outcome and whether that is
/// shown (`own_tree`): a launched run's fingerprint, or an evaluation, shows
/// its source is its S0, while attached Work's fingerprint is its root's at
/// attach, which need not be.
pub(super) fn checks_evidence(run: &RunRecord, checks: &MergedChecks) -> serde_json::Value {
    match checks {
        MergedChecks::Skipped(skipped) => {
            let mut evidence = serde_json::json!({"skipped": skipped.to_string()});
            let own_tree = match skipped {
                ChecksSkipped::Unmoved { .. } => Some(true),
                ChecksSkipped::Strict | ChecksSkipped::ConfigUnreadable => {
                    Some(run.mode != RunMode::Attached)
                }
                _ => None,
            };
            if let Some(own_tree) = own_tree {
                evidence["own_checks"] = serde_json::json!(run.outcome.verification);
                evidence["own_tree"] = serde_json::json!(own_tree);
            }
            evidence
        }
        MergedChecks::Passed(ran) | MergedChecks::Failed(Some(ran)) => serde_json::json!({
            "passed": ran.passed(),
            "tree": ran.tree_id,
            "logs": ran.logs,
            "reused_run": ran.reused.as_ref().map(|entry| &entry.run_id),
        }),
        MergedChecks::Failed(None) => serde_json::json!({"passed": false}),
    }
}

/// Set the shared "applied" outcome fields and commit them with
/// `result.applied`, in one transaction. Shared by the human path
/// (`apply_locked`), the policy path (`auto_apply`) and each member of a
/// batch; the authority, the verdict and how it was decided (`gate`, from
/// `gate_evidence` or the batch) differ. The event keeps what it always
/// carried: `files_changed`, `coherence` only when the world had moved (its
/// `decision` is what the documented queries read as a verdict), `applied_by`
/// only for a policy application, and `batch`. It adds Δ's digest; `gate`;
/// `trees`, the source's tree before and after, the tree expected and
/// whether they `matches`; and for a 3-way or batch landing, what landed
/// instead of Δ, its digest and whether its paths were confirmed. Once the
/// source has changed a failure here says so: the Work must never be applied
/// again. After it, still under the source lock: `interaction.landed`,
/// `refs/dispatch/source` and the workspace release. Work that landed in the
/// batch `batch` names it, and the batch records `refs/dispatch/source` once
/// for all of its Work.
#[allow(clippy::too_many_arguments)]
pub(super) fn persist_applied(
    state: &State,
    mut run: RunRecord,
    report: &ApplyReport,
    validity: Option<&Validity>,
    authority: ApplyAuthority,
    landing: Option<Landing>,
    batch: Option<&str>,
    gate: serde_json::Value,
) -> Result<RunRecord> {
    if let Some(validity) = validity {
        remember_validity(&mut run, validity);
    }
    run.applied_candidate = Some(report.candidate_label.clone());
    run.status = RunStatus::Applied;
    if authority == ApplyAuthority::Human {
        run.outcome.review = ReviewState::Accepted;
    }
    run.outcome.application = ApplicationState::Applied;
    run.outcome.applied_by = Some(authority.applied_by());
    run.outcome.phase = RunPhase::Finished;
    let mut trees = serde_json::json!(report.trees);
    trees["matches"] = serde_json::json!(report.trees.matches());
    let mut payload = serde_json::json!({
        "files_changed": report.files_changed,
        "coherence": validity.filter(|validity| validity.world_changed),
        "delta_digest": report.delta_digest,
        "gate": gate,
        "trees": trees,
    });
    if authority == ApplyAuthority::AutoApply {
        payload["applied_by"] = serde_json::json!("auto_apply");
    }
    if let Some(patch) = &report.landed_patch {
        payload["landed_patch"] = serde_json::json!(patch);
        payload["landed_digest"] = serde_json::json!(report.landed_digest);
        payload["confirmed"] = serde_json::json!(report.unconfirmed.is_empty());
        payload["unconfirmed"] = serde_json::json!(report.unconfirmed);
    }
    if let Some(batch) = batch {
        payload["batch"] = serde_json::json!(batch);
    }
    let applied = EventRecord {
        run_id: run.id.clone(),
        candidate_label: Some(report.candidate_label.clone()),
        event_type: "result.applied".into(),
        timestamp: Utc::now(),
        payload,
        ..EventRecord::default()
    };
    let unrecorded = format!(
        "Work {} was applied to {}, but recording that failed; look at the source before anything else, and do not accept it again",
        run.id,
        run.source_path.display()
    );
    let mut db = Database::open(state.db_path()).context(unrecorded.clone())?;
    let committed = db
        .commit_run_transition(&mut run, applied)
        .context(unrecorded)?;
    super::publish_event(state, committed, &run)?;
    if let Some(landing) = landing
        && let Err(error) = record_landing(state, &db, &mut run, landing)
    {
        eprintln!("Could not record how this Work landed: {error:#}");
    }
    // The source with this change, for Work that merges it (`s0`). Still
    // under the source lock; like the measurement, it never fails the landing.
    if batch.is_none()
        && let Err(error) = super::s0::record(state, &run)
    {
        eprintln!("Could not record the source after this landing: {error:#}");
    }
    // Applied, so a workspace Dispatch made for this Work holds nothing the
    // checkout lacks. Keeping it when removal fails loses nothing.
    if let Err(error) = super::attach::release_workspace(state, &mut run, "applied") {
        eprintln!("Kept the workspace Dispatch made for this work: {error:#}");
    }
    Ok(run)
}

/// The landing observation for `run`, about to apply its sole candidate
/// (`docs/plan-0.4.9.md` §3.2). Gathered under the apply locks, before the
/// patch is applied; `gated` is the validity the gate produced, if any, whose
/// digest is the world before. Measurement never changes the apply, so a
/// failure is printed and nothing is recorded.
fn observe_landing(
    state: &State,
    run: &RunRecord,
    authority: ApplyAuthority,
    gated: Option<&Validity>,
) -> Option<Landing> {
    let gathered = || -> Result<Landing> {
        let (view, counterparts) = owner_view(state, &run.source_path, &[run.id.as_str()])?;
        let patch = fs::read(&sole_candidate(run)?.diff_path)?;
        Ok(landing::capture(
            run,
            authority.applied_by(),
            &patch,
            gated.map(|validity| validity.world_digest.as_str()),
            view,
            &counterparts,
        ))
    };
    gathered()
        .inspect_err(|error| eprintln!("Could not observe how this Work landed: {error:#}"))
        .ok()
}

/// The owner's view of the Work in progress at `root`, and the runs it lists
/// other than `landed`, as far as they could be read.
pub(super) fn owner_view(
    state: &State,
    root: &Path,
    landed: &[&str],
) -> Result<(OwnerView, Vec<RunRecord>)> {
    let view = match background::watcher(state, root)? {
        Watcher::NotWatched => OwnerView::Unwatched,
        Watcher::Watched(_) => match background::interactions(state, root) {
            Some(projection) => OwnerView::Watched(projection),
            None => OwnerView::Unavailable("the owner's interaction view could not be read".into()),
        },
    };
    let counterparts = match &view {
        OwnerView::Watched(projection) => projection
            .participants
            .iter()
            .filter(|participant| !landed.contains(&participant.run_id.as_str()))
            .filter_map(|participant| state.load_run(&participant.run_id).ok())
            .collect(),
        _ => Vec::new(),
    };
    Ok((view, counterparts))
}

/// Commit `interaction.landed` on the applied `run`, with the world as it is
/// right after applying (`None` when it cannot be observed), unless the
/// landing already carries it.
fn record_landing(
    state: &State,
    db: &Database,
    run: &mut RunRecord,
    mut landing: Landing,
) -> Result<()> {
    if landing.world_after.is_none() {
        landing.world_after = world::observe(
            &run.source_path,
            &run.baseline_path,
            &run.baseline_commit,
            &run.source_kind,
        )
        .ok()
        .map(|world| world.digest);
    }
    persist_event(
        state,
        db,
        EventRecord {
            run_id: run.id.clone(),
            candidate_label: run.applied_candidate.clone(),
            event_type: measure::LANDED.into(),
            timestamp: Utc::now(),
            payload: serde_json::to_value(&landing)?,
            ..EventRecord::default()
        },
        run,
    )
}

/// Set `application` and commit `application.failed` with `payload`. Shared
/// mechanics only: the payload shape differs between the human path (always
/// carries a `coherence` key, `null` when there is none) and the policy path
/// (carries `applied_by` instead), so each caller builds its own payload.
fn persist_application_failed(
    state: &State,
    mut run: RunRecord,
    candidate_label: &str,
    application: ApplicationState,
    payload: serde_json::Value,
) -> Result<RunRecord> {
    run.outcome.application = application;
    run.outcome.phase = RunPhase::Finished;
    let database = Database::open(state.db_path())?;
    persist_event(
        state,
        &database,
        EventRecord {
            run_id: run.id.clone(),
            candidate_label: Some(candidate_label.to_owned()),
            event_type: "application.failed".into(),
            timestamp: Utc::now(),
            payload,
            ..EventRecord::default()
        },
        &mut run,
    )?;
    Ok(run)
}

/// The applied run on the same source whose patch is `run`'s patch, when a
/// STOP finds the work already present: which Work landed it. Reads the other
/// runs as `load_source_runs` does, as committed, so a landing whose
/// `metadata.json` is not written yet still counts; `index` lines are ignored
/// because they name blobs, not changes.
pub(super) fn landed_by(state: &State, run: &RunRecord) -> Option<String> {
    let patch = |run: &RunRecord| -> Option<String> {
        let bytes = std::fs::read(&sole_candidate(run).ok()?.diff_path).ok()?;
        Some(
            String::from_utf8_lossy(&bytes)
                .lines()
                .filter(|line| !line.starts_with("index "))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    };
    let mine = patch(run)?;
    state
        .load_source_runs(&run.source_path)
        .ok()?
        .into_iter()
        .find(|other| {
            other.id != run.id
                && other.outcome.application == ApplicationState::Applied
                && patch(other).as_ref() == Some(&mine)
        })
        .map(|other| other.id)
}

/// Apply the run's result onto the source under the per-source lock.
/// The caller holds the run's operation lock. `authority` names who is
/// applying: only a human decision marks the review as accepted; a policy
/// application leaves the review exactly as it was. Returns the verdict a
/// human overrode, if any, and what became of the merged checks.
pub(super) fn apply_locked(
    state: &State,
    mut run: RunRecord,
    quiet: bool,
    authority: ApplyAuthority,
    despite_refresh: bool,
) -> Result<(Option<Validity>, MergedChecks)> {
    anyhow::ensure!(
        matches!(
            run.status,
            RunStatus::ReadyForEvaluation | RunStatus::Evaluated
        ),
        "run {} is {}; apply requires a completed, unapplied run",
        run.id,
        run.status.as_str()
    );
    anyhow::ensure!(
        !was_planned(&run),
        "run {} is a planned goal from an earlier Dispatch whose delivery can no longer be verified; refresh it instead",
        run.id
    );
    let normalized_label = sole_candidate(&run)?.label.clone();
    // Held from evaluation to apply, so no other accept writes the source
    // while this one evaluates it; the merged checks run under it.
    let source_lock_path = source_lock_path(state, &run);
    if OperationLock::is_held(&source_lock_path)? {
        eprintln!(
            "Apply: waiting for the source lock on {}",
            run.source_path.display()
        );
    }
    let source_lock = OperationLock::acquire_wait(
        &source_lock_path,
        "another operation is using this source",
        Duration::from_secs(run.environment.timeout_secs),
    )?;
    let gate = crate::coherence::gate(
        &run,
        &normalized_label,
        &state.run_dir(&run.id),
        despite_refresh,
        &source_lock,
    );
    // Each merged-check run is recorded with its per-command durations, or
    // as the reuse of an earlier pass, before anything lands, whatever
    // becomes of the accept.
    if let Some(ran) = gate
        .as_ref()
        .ok()
        .and_then(gate_checks)
        .and_then(MergedChecks::ran)
    {
        let digest = super::delta_digest(&sole_candidate(&run)?.diff_path)?;
        let database = Database::open(state.db_path())?;
        let (kind, payload) = ran.event("accept", &digest);
        transition(state, &database, &mut run, kind, payload)?;
    }
    let applied = gate.and_then(|gate| {
        let (validity, overridden, checks) = match gate {
            AcceptGate::Legacy(skipped) => (None, None, MergedChecks::Skipped(skipped)),
            AcceptGate::Compatible { validity, checks } => (Some(validity), None, checks),
            AcceptGate::Overridden {
                overridden,
                verified,
                checks,
            } => (Some(verified), Some(overridden), checks),
            AcceptGate::Blocked { validity, checks } => {
                if !quiet && let Some(ran @ MergedChecks::Failed(Some(_))) = &checks {
                    println!("Merged checks: {ran}");
                    print_check_lines(ran);
                }
                return Err(CoherenceBlocked {
                    run_id: run.id.clone(),
                    landed_by: (validity.decision == Decision::Stop)
                        .then(|| landed_by(state, &run))
                        .flatten(),
                    next: next_step(
                        &run,
                        validity.decision,
                        newest_source(state, &run).as_ref(),
                        None,
                    )
                    .0,
                    validity,
                    despite_refresh,
                    checks,
                }
                .into());
            }
        };
        if !quiet {
            println!("Merged checks: {checks}");
            print_check_lines(&checks);
        }
        // Nothing but its own checks checks what would land, and no
        // override sets them aside.
        if let MergedChecks::Skipped(skipped) = &checks
            && let Some(why) = refused_for_own_checks(&run, skipped)
        {
            let instead = match skipped {
                ChecksSkipped::Unmoved { .. } => {
                    "the merged result is the Work's own tree, so they are its checks"
                }
                _ => "strict accept runs no merged checks in their place",
            };
            return Err(OwnChecksRefused(format!(
                "{id} was not applied: {why}, and {instead}. Nothing was applied and no review was recorded. Next: {}.",
                own_checks_step(&run.id),
                id = run.id
            ))
            .into());
        }
        let landing = observe_landing(state, &run, authority, validity.as_ref());
        let report = land(
            state,
            &run,
            validity.as_ref(),
            &sole_candidate(&run)?.diff_path,
            fence(validity.as_ref()),
            checks.ran().map(|ran| ran.tree_id.as_str()),
        )
        .map_err(|error| {
            if validity.is_some() && is_fence_failure(&format!("{error:#}")) {
                error.context("the source changed after accept checked it, so nothing was applied; accept again to check it as it is now")
            } else {
                error
            }
        })?;
        Ok((report, validity, overridden, landing, checks))
    });
    let (report, validity, overridden, landing, checks) = match applied {
        Ok(applied) => applied,
        Err(error) if error.is::<OwnChecksRefused>() => return Err(error),
        Err(error) => {
            let message = format!("{error:#}");
            let blocked = error.downcast_ref::<CoherenceBlocked>();
            let application = if blocked.is_some()
                || message.contains("source changed")
                || message.contains("source has changed")
                || message.contains("source drift")
            {
                ApplicationState::BlockedBySourceDrift
            } else {
                ApplicationState::Failed
            };
            if let Some(blocked) = blocked {
                remember_validity(&mut run, &blocked.validity);
            }
            let payload = serde_json::json!({
                "application": application,
                "error": message,
                "coherence": blocked.map(|blocked| &blocked.validity),
            });
            persist_application_failed(state, run, &normalized_label, application, payload)?;
            return Err(error);
        }
    };
    if let Some(overridden) = &overridden {
        run.coherence
            .get_or_insert(CoherenceRecord {
                version: 1,
                refreshed_from: None,
                validity: None,
                first_invalid_at: None,
                overridden: None,
            })
            .overridden = Some(overridden.clone());
    }
    let gate = gate_evidence(&run, validity.as_ref(), overridden.as_ref(), &checks);
    let run = persist_applied(
        state,
        run,
        &report,
        validity.as_ref(),
        authority,
        landing,
        None,
        gate,
    )?;
    if !quiet {
        println!(
            "Applied Candidate {} to {} ({} file(s) changed).",
            normalized_label,
            run.source_path.display(),
            report.files_changed
        );
        if let Some(landed) = &report.landed_patch {
            println!("Merged 3-way from S0; what landed: {}", landed.display());
        }
        if !report.unconfirmed.is_empty() {
            let paths = report
                .unconfirmed
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>();
            eprintln!(
                "Warning: not confirmed at {}: it changed as the patch landed; look at it in the source",
                paths.join(", ")
            );
        }
    }
    Ok((overridden, checks))
}

/// What `run`'s own checks did when accept refuses it for them: failed, or
/// were inconclusive.
pub(super) fn own_checks_failed(run: &RunRecord) -> Option<&'static str> {
    match run.outcome.verification {
        VerificationState::Failed => Some("its own checks failed"),
        VerificationState::Inconclusive => Some("its own checks were inconclusive"),
        _ => None,
    }
}

/// Why accept refuses `run` for its own checks when the merged checks do not
/// run because of `skipped`: its own checks did not pass, and nothing else
/// checks what would land. On a source that has not moved the merged result
/// is the Work's own tree. Strict accept, or a frozen configuration that
/// cannot be read, runs no merged checks and lands only onto the source as
/// it was fingerprinted when the Work began, which for attached Work need not
/// be its S0; on any other source the refusal is that it changed
/// (`strict_drift`), not the Work's checks.
pub(super) fn refused_for_own_checks(
    run: &RunRecord,
    skipped: &ChecksSkipped,
) -> Option<&'static str> {
    match skipped {
        ChecksSkipped::Unmoved { .. } => own_checks_failed(run),
        ChecksSkipped::Strict | ChecksSkipped::ConfigUnreadable => {
            own_checks_failed(run).filter(|_| !strict_drift(run, skipped))
        }
        _ => None,
    }
}

/// Whether strict accept, or a frozen configuration that cannot be read
/// (`skipped`), refuses `run` because the source is not as it was
/// fingerprinted when the Work began.
pub(super) fn strict_drift(run: &RunRecord, skipped: &ChecksSkipped) -> bool {
    matches!(
        skipped,
        ChecksSkipped::Strict | ChecksSkipped::ConfigUnreadable
    ) && source::fingerprint_for_run(run).ok().as_ref() != Some(&run.source_fingerprint)
}

/// What accept refuses a CONTINUE for before landing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refused {
    /// The source changed, and accept is strict for it (`strict_drift`).
    Drift,
    /// Its own checks (`refused_for_own_checks`).
    OwnChecks,
}

/// What accept would refuse `run` for as it stands, before landing it, with
/// `world_changed` as `integration::checks_skipped` takes it.
pub(super) fn refused(run: &RunRecord, world_changed: Option<bool>) -> Option<Refused> {
    let skipped = crate::coherence::run_directory(run).and_then(|run_dir| {
        let label = &sole_candidate(run).ok()?.label;
        integration::checks_skipped(run, label, run_dir, world_changed).ok()?
    })?;
    if refused_for_own_checks(run, &skipped).is_some() {
        Some(Refused::OwnChecks)
    } else {
        strict_drift(run, &skipped).then_some(Refused::Drift)
    }
}

/// The next step for a result accept refuses for its own checks.
pub(super) fn own_checks_step(id: &str) -> String {
    format!("dispatch show {id} for its checks' output, then dispatch reject {id}")
}

/// accept's refusal of a result whose merged tree is its own and whose own
/// checks did not pass: nothing is written for it.
#[derive(Debug)]
struct OwnChecksRefused(String);

impl std::fmt::Display for OwnChecksRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OwnChecksRefused {}

/// One line per merged-check command, when they ran.
fn print_check_lines(checks: &MergedChecks) {
    for result in checks.ran().map_or(&[][..], |ran| &ran.results) {
        println!("{}", super::check_line(result));
    }
}

/// Commit `auto_apply.skipped {reason}`. Nothing about the outcome changes:
/// the run stays exactly as ready and unapplied as it was.
fn persist_skip(state: &State, mut run: RunRecord, reason: &str) -> Result<ApplyOutcome> {
    let database = Database::open(state.db_path())?;
    persist_event(
        state,
        &database,
        EventRecord {
            run_id: run.id.clone(),
            candidate_label: run
                .candidates
                .first()
                .map(|candidate| candidate.label.clone()),
            event_type: "auto_apply.skipped".into(),
            timestamp: Utc::now(),
            payload: serde_json::json!({"reason": reason}),
            ..EventRecord::default()
        },
        &mut run,
    )?;
    Ok(ApplyOutcome::Skipped {
        reason: reason.into(),
    })
}

/// Why automatic application leaves a result the gate passed for a person:
/// an edited file changed underneath it (`file_changed`).
const HELD_FOR_REVIEW: &str = "file_changed_requires_review";

/// Commit `auto_apply.blocked {reason, coherence, checks}`: the gate, or the
/// authorization predicate on top of it, refused, with what became of the
/// merged checks when it got to them (`checks_evidence`). The source stays
/// untouched and the run remains reviewable. A result held for review is no
/// drift: it is left `HeldForReview`, which no policy retries.
fn persist_blocked(
    state: &State,
    mut run: RunRecord,
    reason: String,
    validity: Option<Validity>,
    checks: Option<&MergedChecks>,
) -> Result<ApplyOutcome> {
    let checks = checks.map(|checks| checks_evidence(&run, checks));
    if let Some(validity) = &validity {
        remember_validity(&mut run, validity);
    }
    run.outcome.application = if reason == HELD_FOR_REVIEW {
        ApplicationState::HeldForReview
    } else {
        ApplicationState::BlockedBySourceDrift
    };
    run.outcome.phase = RunPhase::Finished;
    let database = Database::open(state.db_path())?;
    persist_event(
        state,
        &database,
        EventRecord {
            run_id: run.id.clone(),
            candidate_label: run
                .candidates
                .first()
                .map(|candidate| candidate.label.clone()),
            event_type: "auto_apply.blocked".into(),
            timestamp: Utc::now(),
            payload: serde_json::json!({
                "reason": reason.clone(),
                "coherence": validity.clone(),
                "checks": checks,
            }),
            ..EventRecord::default()
        },
        &mut run,
    )?;
    Ok(ApplyOutcome::Blocked { reason, validity })
}

/// Commit `application.failed {application, error, applied_by}` for the
/// policy path: an apply that was authorized still failed (for example Git).
fn persist_apply_failed(
    state: &State,
    run: RunRecord,
    candidate_label: &str,
    error: String,
) -> Result<ApplyOutcome> {
    let payload = serde_json::json!({
        "application": ApplicationState::Failed,
        "error": error.clone(),
        "applied_by": "auto_apply",
    });
    persist_application_failed(
        state,
        run,
        candidate_label,
        ApplicationState::Failed,
        payload,
    )?;
    Ok(ApplyOutcome::Failed { error })
}

/// What the gate and the authorization predicate decide, ahead of the actual
/// `git apply`. Kept separate from the apply call itself so a fence failure
/// during the apply can be re-decided against a fresh gate rather than
/// reusing a stale digest.
enum Decided {
    /// Fenced by the moved world `validity` judged, whose evidence is
    /// complete for this run's exact digest, or with none, by the
    /// fingerprint of a byte-identical world.
    Authorized {
        validity: Option<Validity>,
        checks: MergedChecks,
    },
    /// Why automatic application refuses, with the verdict, and the merged
    /// checks when the gate got to them.
    Refused {
        reason: &'static str,
        validity: Option<Validity>,
        checks: Option<MergedChecks>,
    },
}

impl Decided {
    fn checks(&self) -> Option<&MergedChecks> {
        match self {
            Self::Authorized { checks, .. } => Some(checks),
            Self::Refused { checks, .. } => checks.as_ref(),
        }
    }
}

/// Stage 2: `coherence::gate` plus the stricter authorization predicate for
/// automatic application (part 5.2 of the plan). Runs no external work beyond
/// what `gate` itself does (L2 only when the world moved and L0/L1 pass).
fn decide(
    run: &RunRecord,
    candidate_label: &str,
    run_dir: &Path,
    source_lock: &OperationLock,
) -> Result<Decided> {
    let refused = |reason, validity, checks| Decided::Refused {
        reason,
        validity,
        checks,
    };
    Ok(
        // A policy never overrides a verdict.
        match crate::coherence::gate(run, candidate_label, run_dir, false, source_lock)? {
            // `config_unreadable` was already ruled out in stage 1: a config
            // that was readable there and is unreadable here would be an
            // extraordinary race, not a case this predicate distinguishes.
            AcceptGate::Legacy(skipped) => {
                let checks = MergedChecks::Skipped(skipped);
                if source::fingerprint_for_run(run)? == run.source_fingerprint {
                    Decided::Authorized {
                        validity: None,
                        checks,
                    }
                } else {
                    refused("strict_mode_drift", None, Some(checks))
                }
            }
            AcceptGate::Compatible { validity, checks } => {
                // An edited file changed underneath: even with the merged
                // checks passed, only a person lands it.
                if validity
                    .reasons
                    .iter()
                    .any(|reason| reason.code == ReasonCode::FileChanged)
                {
                    refused(HELD_FOR_REVIEW, Some(validity), Some(checks))
                } else if !validity.world_changed || validity.analysis == AnalysisLevel::Integration
                {
                    Decided::Authorized {
                        validity: Some(validity),
                        checks,
                    }
                } else {
                    refused("integration_evidence_missing", Some(validity), Some(checks))
                }
            }
            AcceptGate::Blocked { validity, checks } => {
                refused(verdict_refusal(&validity), Some(validity), checks)
            }
            AcceptGate::Overridden {
                overridden, checks, ..
            } => refused(verdict_refusal(&overridden), Some(overridden), Some(checks)),
        },
    )
}

/// Why automatic application refuses a verdict that is not CONTINUE.
fn verdict_refusal(validity: &Validity) -> &'static str {
    if validity.decision == Decision::Stop {
        "verdict_stop"
    } else {
        "verdict_refresh"
    }
}

/// The typed fence texts `source::apply_checked` raises when the world moves
/// between authorization and the real `git apply`. Matched by text because
/// the fence is inside `anyhow::ensure!`, same as `apply_locked` already does
/// for the human path.
/// Planned goals (removed in 0.4.1) delivered through an integrity chain this
/// version no longer verifies, so their results are never applied.
pub(super) fn was_planned(run: &RunRecord) -> bool {
    run.execution
        .as_ref()
        .is_some_and(|goal| goal.provenance == "planned_policy_chain")
}

pub(super) fn is_fence_failure(message: &str) -> bool {
    message.contains("source changed during apply validation")
        || message.contains("source has changed since this run was created")
}

/// Apply `run_id`'s sole candidate under the auto-apply policy, if and only if
/// the evidence is complete for the exact world being modified (see
/// `docs/plan-0.3-auto-apply-and-attach.md`, part 5.2). Every returned
/// variant has already been persisted; the caller only presents it.
pub fn auto_apply(state: &State, run_id: &str) -> Result<ApplyOutcome> {
    let resolved_run_id = state.resolve_run_id(run_id)?;
    let run_lock = OperationLock::acquire_wait(
        &state.run_dir(&resolved_run_id).join(".operation.lock"),
        "run has a foreground owner",
        Duration::from_secs(5),
    );
    // A human review may hold this lock; writing anything here would bump
    // the run's revision under them, so a busy run lock persists nothing.
    let Ok(_run_lock) = run_lock else {
        return Ok(ApplyOutcome::Skipped {
            reason: "run_busy".into(),
        });
    };

    let mut run = state.load_run(&resolved_run_id)?;
    let run_dir = state.run_dir(&run.id);

    // A run that is not a pending, unapplied delivery may still be owned by a
    // live loop that holds no operation lock (comparison and planned runs),
    // or may already be applied. Writing an event would bump its revision
    // under that owner, so this case persists nothing, like `run_busy`.
    if !(run.outcome.lifecycle == LifecycleState::Finished
        && run.outcome.work_result == WorkResult::Ready
        && run.status == RunStatus::ReadyForEvaluation
        && run.outcome.review == ReviewState::Pending
        && run.outcome.application == ApplicationState::NotApplied)
    {
        return Ok(ApplyOutcome::Skipped {
            reason: "not_ready".into(),
        });
    }
    if run.candidates.len() != 1 {
        return persist_skip(state, run, "not_sole_candidate");
    }
    if was_planned(&run) {
        return persist_skip(state, run, "delivery_unverifiable");
    }
    let Some(config) = run_config(&run_dir) else {
        return persist_skip(state, run, "config_unreadable");
    };
    if config.checks.verify.is_empty() {
        return persist_skip(state, run, "verification_not_configured");
    }
    match run.outcome.verification {
        VerificationState::Passed => {}
        VerificationState::Failed => return persist_skip(state, run, "verification_failed"),
        VerificationState::Inconclusive => {
            return persist_skip(state, run, "verification_inconclusive");
        }
        VerificationState::NotRun => return persist_skip(state, run, "verification_not_run"),
        VerificationState::NotConfigured => {
            return persist_skip(state, run, "verification_not_configured");
        }
    }
    if config.execution.backend == "local" && !run.environment.unsafe_local {
        return persist_skip(state, run, "integration_checks_unavailable");
    }
    // Nothing to apply is not an application: an agent that produced no
    // change (or an attached workspace with no edits) stays reviewable
    // instead of being recorded as applied with zero files.
    let (candidate_label, empty_delta) = {
        let candidate = sole_candidate(&run)?;
        (
            candidate.label.clone(),
            fs::metadata(&candidate.diff_path).is_ok_and(|metadata| metadata.len() == 0),
        )
    };
    if empty_delta {
        return persist_skip(state, run, "empty_delta");
    }
    // Held from evaluation to apply, so no other application writes the
    // source while this one evaluates it; the merged checks run under it.
    let source_lock_path = source_lock_path(state, &run);
    if OperationLock::is_held(&source_lock_path)? {
        eprintln!(
            "Auto-apply: waiting for the source lock on {}",
            run.source_path.display()
        );
    }
    let source_lock = OperationLock::acquire_wait(
        &source_lock_path,
        "another apply operation is already modifying this source",
        Duration::from_secs(run.environment.timeout_secs),
    );
    let Ok(source_lock) = source_lock else {
        return persist_skip(state, run, "source_busy");
    };
    let delta = super::delta_digest(&sole_candidate(&run)?.diff_path)?;
    let mut retried = false;
    loop {
        let decided = decide(&run, &candidate_label, &run_dir, &source_lock)?;
        // Each attempt's merged checks are recorded once, as accept records
        // its own, also those of an attempt the fence below discards.
        if let Some(ran) = decided.checks().and_then(MergedChecks::ran) {
            let database = Database::open(state.db_path())?;
            let (kind, payload) = ran.event("auto_apply", &delta);
            transition(state, &database, &mut run, kind, payload)?;
        }
        let (validity, checks) = match decided {
            Decided::Authorized { validity, checks } => (validity, checks),
            Decided::Refused {
                reason,
                validity,
                checks,
            } => return persist_blocked(state, run, reason.into(), validity, checks.as_ref()),
        };
        let landing = observe_landing(state, &run, ApplyAuthority::AutoApply, validity.as_ref());
        let applied = land(
            state,
            &run,
            validity.as_ref(),
            &sole_candidate(&run)?.diff_path,
            fence(validity.as_ref()),
            checks.ran().map(|ran| ran.tree_id.as_str()),
        );
        match applied {
            Ok(report) => {
                let gate = gate_evidence(&run, validity.as_ref(), None, &checks);
                persist_applied(
                    state,
                    run,
                    &report,
                    validity.as_ref(),
                    ApplyAuthority::AutoApply,
                    landing,
                    None,
                    gate,
                )?;
                return Ok(ApplyOutcome::Applied { report, validity });
            }
            Err(error) => {
                let message = format!("{error:#}");
                if is_fence_failure(&message) {
                    if !retried {
                        retried = true;
                        continue;
                    }
                    return persist_blocked(
                        state,
                        run,
                        "world_moved_during_validation".into(),
                        validity,
                        Some(&checks),
                    );
                }
                return persist_apply_failed(state, run, &candidate_label, message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The applied state and `result.applied` are one transaction: when it
    /// cannot be committed, here because another writer committed a newer
    /// revision, neither is recorded, and the error says the source changed
    /// and must not be accepted again.
    #[test]
    fn a_landing_that_cannot_be_recorded_says_so_and_records_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let state = State {
            root: temp.path().to_owned(),
        };
        let run: RunRecord = serde_json::from_value(serde_json::json!({
            "id": "R", "task": "t", "exact_prompt": "t", "source_path": "/s",
            "source_kind": "git", "source_git_head": null, "source_fingerprint": "f",
            "baseline_path": "/b", "baseline_commit": "c", "status": "ready_for_evaluation",
            "created_at": "2026-12-13T00:00:00Z", "completed_at": "2026-12-13T00:01:00Z",
            "environment": {"dispatch_version": "test", "os": "test", "architecture": "test",
                "execution_backend": "local", "timeout_secs": 30, "cpus": 1.0,
                "memory": "1g", "max_parallel": 1},
            "evaluation": null, "applied_candidate": null,
        }))
        .unwrap();
        let mut db = Database::open(state.db_path()).unwrap();
        db.sync_run(&run).unwrap();
        let checked = EventRecord {
            run_id: run.id.clone(),
            event_type: "coherence.checked".into(),
            timestamp: Utc::now(),
            ..EventRecord::default()
        };
        db.commit_transition(&mut run.clone(), checked).unwrap();
        let report = ApplyReport {
            candidate_label: "A".into(),
            files_changed: 1,
            delta_digest: "d".into(),
            landed_patch: None,
            landed_digest: None,
            unconfirmed: Vec::new(),
            trees: source::Trees::default(),
        };

        let error = persist_applied(
            &state,
            run,
            &report,
            None,
            ApplyAuthority::Human,
            None,
            None,
            serde_json::json!({"path": "legacy"}),
        )
        .unwrap_err();

        let error = format!("{error:#}");
        assert!(
            error.starts_with(
                "Work R was applied to /s, but recording that failed; look at the source before anything else, and do not accept it again: "
            ) && error.ends_with("refusing to overwrite a newer committed run projection"),
            "{error}"
        );
        let committed = db.committed_run_projection("R").unwrap().unwrap();
        assert_eq!(committed.status, RunStatus::ReadyForEvaluation);
        assert_eq!(committed.outcome.application, ApplicationState::NotApplied);
        let events = db.events_for_run("R").unwrap();
        assert_eq!(
            events
                .iter()
                .map(|event| event.event_type.as_str())
                .collect::<Vec<_>>(),
            ["coherence.checked"]
        );
    }
}
