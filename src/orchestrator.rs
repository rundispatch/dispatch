mod apply;
pub mod attach;
pub mod background;
mod batch;
pub(crate) mod catchup;
pub mod discovery;
pub mod inbox;
pub(crate) mod liveness;
pub mod mcp;
pub(crate) mod native;
mod notify;
pub mod registration;
pub(crate) mod s0;
pub mod serve;
pub(crate) use apply::source_lock_path;
pub use apply::{ApplyAuthority, ApplyOutcome, auto_apply};
pub use native::{QuestionCommand, answer_question, cancel_question};
use std::{
    ffi::OsString,
    fs,
    future::Future,
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use ulid::Ulid;

use crate::{
    AllocationDecision, ApplicationState, AppliedBy, AttemptRecord, CandidateRecord,
    CandidateStatus, CheckPhase, CheckStatus, CoherenceRecord, Config, Decision, DiffStats,
    EnvironmentRecord, EventRecord, LifecycleState, ReviewOutcome, ReviewState, RunMode,
    RunOutcome, RunPhase, RunRecord, RunResult, RunStatus, VERSION, VerificationState, WaitingOn,
    WorkResult,
    coherence::integration::{self, ChecksSkipped, MergedChecks, MergedRun},
    db::Database,
    executor::{
        CancellationToken, CheckLifecycleEvent, ExecutionStatus, Executor,
        run_checks_with_observer, trusted_host_executable,
    },
    harness::{HarnessRunRequest, adapter_for, build_prompt, probe_version, run_harness},
    lock::{OperationLock, SignalListener},
    source,
    state::{State, write_text},
};

static RUN_OUTPUT_MODE: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
tokio::task_local! { static CANCEL_AT_HANDOFF: u8; }

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RunOutputMode {
    #[default]
    Human,
    Json,
    Jsonl,
    /// In-process presenter owns all terminal output.
    Silent,
}

impl RunOutputMode {
    fn code(self) -> u8 {
        match self {
            Self::Human => 0,
            Self::Json => 1,
            Self::Jsonl => 2,
            Self::Silent => 3,
        }
    }
}

/// Scoped to one foreground operation; latest committed projection replaces the
/// previous one instead of growing a render queue. Policy remains in the core.
pub struct Presentation {
    pub updates: tokio::sync::watch::Sender<Option<(EventRecord, RunRecord)>>,
    pub cancellation: CancellationToken,
}
tokio::task_local! { static PRESENTATION: Presentation; }

pub async fn present<F: Future>(presentation: Presentation, work: F) -> F::Output {
    PRESENTATION.scope(presentation, work).await
}

fn operation_cancellation() -> CancellationToken {
    PRESENTATION
        .try_with(|p| p.cancellation.clone())
        .unwrap_or_default()
}

const EVALUATION_REASONS: &[&str] = &[
    "rework",
    "changed-requirements",
    "source-drift",
    "correctness",
    "completeness",
    "architecture",
    "maintainability",
    "readability",
    "tests",
    "edge-cases",
    "performance",
    "cost",
    "latency",
    "other",
];

pub struct RunRequest {
    pub source: PathBuf,
    pub task: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub config_path: Option<PathBuf>,
    pub backend: Option<String>,
    pub timeout_secs: Option<u64>,
    pub allow_unsafe_local: bool,
    pub allow_forwarded_env: bool,
    pub output: RunOutputMode,
    /// The run this one redoes on the current source (`dispatch refresh`).
    pub refreshed_from: Option<String>,
    /// The run's id when whoever launched it chose one (`dispatch mcp`).
    pub run_id: Option<String>,
    /// Who asked for the run and through which client, recorded as
    /// `launch.requested` right after `run.created`.
    pub requested_by: Option<(String, String)>,
}

pub fn init(state: &State, path: &Path, force: bool) -> Result<()> {
    let project = if path.exists() {
        path.canonicalize()
            .with_context(|| format!("failed to resolve {}", path.display()))?
    } else {
        fs::create_dir_all(path)?;
        path.canonicalize()?
    };
    let projected_state_root = canonicalize_allow_missing(&state.root)?;
    anyhow::ensure!(
        !projected_state_root.starts_with(&project),
        "Dispatch state directory must be outside the project tree: {}",
        state.root.display()
    );
    let config_path = project.join("dispatch.yml");
    write_project_config(&config_path, Config::example_yaml(), force)?;
    state.initialize()?;
    Database::open(state.db_path())?;
    println!("Created {}", config_path.display());
    println!("State directory: {}", state.root.display());
    Ok(())
}

fn write_project_config(path: &Path, contents: &str, force: bool) -> Result<()> {
    let existing = match fs::symlink_metadata(path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error).with_context(|| format!("failed to inspect {}", path.display()));
        }
    };
    if let Some(metadata) = &existing {
        anyhow::ensure!(
            !metadata.file_type().is_symlink(),
            "refusing to write configuration through symlink {}",
            path.display()
        );
        anyhow::ensure!(
            metadata.is_file(),
            "{} is not a regular file",
            path.display()
        );
        if !force {
            bail!(
                "{} already exists (use --force to replace it)",
                path.display()
            );
        }
    }

    if existing.is_none() {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .with_context(|| format!("failed to create {}", path.display()))?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        return Ok(());
    }

    let parent = path.parent().context("configuration path has no parent")?;
    let temp = parent.join(format!(".dispatch-config-{}.tmp", Ulid::new()));
    let replacement = (|| -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, path).with_context(|| format!("failed to replace {}", path.display()))?;
        Ok(())
    })();
    if replacement.is_err() {
        let _ = fs::remove_file(&temp);
    }
    replacement
}

pub async fn doctor(state: &State, source_path: &Path, config_path: Option<&Path>) -> Result<()> {
    let source = source::resolve_source(Some(source_path))?;
    let projected_state_root = canonicalize_allow_missing(&state.root)?;
    anyhow::ensure!(
        !projected_state_root.starts_with(&source),
        "Dispatch state directory must be outside the source tree: {}",
        state.root.display()
    );
    let (config, discovered) = Config::discover(&source, config_path)?;
    config.validate()?;
    state.initialize()?;
    let db = Database::open(state.db_path())?;
    db.health_check()?;

    println!("Dispatch doctor\n");
    print_detection("Git", &command_version("git", &["--version"]));
    print_detection("Docker", &command_version("docker", &["--version"]));
    println!(
        "{:<17} ✓ bundled (schema {})",
        "SQLite",
        db.schema_version()?
    );
    println!();

    let harnesses = [
        ("Claude Code", "claude"),
        ("Codex", "codex"),
        ("Cursor", "cursor"),
        ("Hermes", "hermes"),
    ];
    let mut ready = 0usize;
    for (label, harness_id) in harnesses {
        let adapter = adapter_for(harness_id, &config.harnesses)?;
        let detection = adapter.detect().await;
        let detail = if detection.available {
            ready += 1;
            let custom = match harness_id {
                "claude" => config.harnesses.claude.executable.is_some(),
                "codex" => config.harnesses.codex.executable.is_some(),
                "cursor" => config.harnesses.cursor.executable.is_some(),
                "hermes" => config.harnesses.hermes.executable.is_some(),
                _ => false,
            };
            match detection.executable {
                Some(path) if !custom && !path.starts_with(&source) => probe_version(&path)
                    .await
                    .ok()
                    .flatten()
                    .or_else(|| Some(path.display().to_string())),
                Some(path) => Some(format!(
                    "{} (version probe skipped for untrusted path)",
                    path.display()
                )),
                None => None,
            }
        } else {
            None
        };
        print_detection(label, &detail);
    }
    println!("{:<17} ✓ built in", "Fake harnesses");

    let (kind, head) = source::inspect_source(&source)?;
    println!();
    println!("{:<17} {}", "Source", source.display());
    println!("{:<17} {}", "Source type", kind.as_str());
    if let Some(head) = head {
        println!("{:<17} {}", "Git HEAD", head);
    }
    println!(
        "{:<17} {}",
        "Configuration",
        discovered
            .as_ref()
            .map_or_else(|| "defaults".into(), |p| p.display().to_string())
    );
    println!(
        "{:<17} {} baseline / {} verify",
        "Checks",
        config.checks.baseline.len(),
        config.checks.verify.len()
    );
    println!("{:<17} {}", "Backend", config.execution.backend);
    println!("{:<17} ✓ ready", "Snapshotting");
    println!(
        "{:<17} {}",
        "Verification",
        if config.checks.verify.is_empty() {
            "not configured"
        } else {
            "configured"
        }
    );
    println!();
    if config.execution.backend == "local" {
        println!(
            "Found {ready} installed real harness(es). Real harnesses and project checks need --allow-unsafe-local or terminal-granted standing consent for their exact commands."
        );
        println!("Deterministic fake harnesses are ready without that opt-in.");
    } else {
        println!(
            "Docker isolation is selected. Docker daemon access, image contents, harness versions, and authentication are not validated by doctor; run with a harness-enabled image. Deterministic fakes are ready."
        );
    }
    Ok(())
}

fn print_allocation_decision(decision: &AllocationDecision) {
    println!("Profile");
    println!(
        "  {} · {} · {} effort",
        decision.selected.harness,
        decision.selected.requested_model,
        decision.selected.effort.as_deref().unwrap_or("default")
    );
    println!("Why:\n  {}\n", decision.reason);
}

/// The one selection rule: the first configured profile, in file order, that
/// is eligible, matches the backend and any explicit model or effort, and was
/// not excluded by `select_available_resource`'s availability, preflight and
/// funding checks. The decision records every profile and why it was not
/// chosen.
fn choose_profile(
    resources: &crate::config::ResourceConfig,
    backend: &str,
    model: Option<&str>,
    effort: Option<&str>,
    exclusions: &[Option<String>],
) -> Result<crate::AllocationDecision> {
    let alternatives = resources
        .profiles
        .iter()
        .enumerate()
        .map(|(index, profile)| {
            let exclusion = if let Some(reason) = exclusions.get(index).and_then(Option::as_ref) {
                Some(reason.clone())
            } else if let Err(error) = profile.eligibility() {
                Some(error.to_string())
            } else if profile.runtime != backend {
                Some(format!(
                    "profile runtime does not match the {backend} execution backend"
                ))
            } else if model.is_some_and(|model| profile.model != model) {
                Some("model does not satisfy the explicit constraint".to_owned())
            } else if effort.is_some_and(|effort| profile.effort.as_deref() != Some(effort)) {
                Some("effort does not satisfy the explicit constraint".to_owned())
            } else {
                None
            };
            crate::AllocationAlternative {
                choice: crate::ResourceChoice {
                    provider: profile.provider.clone(),
                    funding_source: profile.funding_source.clone(),
                    harness: profile.harness.clone(),
                    requested_model: profile.model.clone(),
                    resolved_model: profile.model.clone(),
                    effort: profile.effort.clone(),
                    service_mode: profile.service_mode.clone(),
                    runtime: profile.runtime.clone(),
                    pool: profile.pool.clone(),
                    tier: profile.tier.clone(),
                    no_overage_verified: profile.no_overage_verified,
                    internal_composition: "unknown".into(),
                },
                eligible: exclusion.is_none(),
                exclusion,
            }
        })
        .collect::<Vec<_>>();
    let selected = alternatives
        .iter()
        .find(|alternative| alternative.eligible)
        .map(|alternative| alternative.choice.clone())
        .with_context(|| match (model, effort) {
            (None, None) => {
                "no included, no-overage-verified resource profile is available".to_owned()
            }
            _ => format!(
                "no included, no-overage-verified resource profile matches{}{}",
                model.map(|m| format!(" model {m:?}")).unwrap_or_default(),
                effort.map(|e| format!(" effort {e:?}")).unwrap_or_default()
            ),
        })?;
    let capability = crate::CapabilitySnapshot {
        version: 1,
        source: "user_validated_profile".into(),
        harness: selected.harness.clone(),
        observed_at: Utc::now(),
        models: resources
            .profiles
            .iter()
            .filter(|profile| profile.harness == selected.harness)
            .map(|profile| crate::ModelCapability {
                model: profile.model.clone(),
                efforts: profile.effort.iter().cloned().collect(),
                included: profile.included,
                no_overage_verified: profile.no_overage_verified,
            })
            .collect(),
    };
    let reason = if model.is_some() || effort.is_some() {
        "The explicit model or effort constraint selected this profile."
    } else {
        "The first available configured profile was selected."
    };
    Ok(crate::AllocationDecision {
        version: 1,
        policy_version: "first-available-profile-v1".into(),
        selected,
        reason: reason.into(),
        capability,
        alternatives,
    })
}

/// Why a profile whose funding was refused cannot launch until setup
/// re-authorizes it (a new `authorization_revision`).
fn funding_refused_message(profile: &crate::config::ResourceProfile, reason: &str) -> String {
    format!(
        "funding authorization revision {} of this {} profile was refused ({reason}); run `dispatch setup {}` to revalidate",
        profile.authorization_revision, profile.harness, profile.harness
    )
}

pub(crate) fn harness_name(id: &str) -> &str {
    match id {
        "claude" => "Claude Code",
        "codex" => "Codex",
        "cursor" => "Cursor",
        "hermes" => "Hermes",
        _ => id,
    }
}

/// The checks a native launch runs on the host, as consent to it lists them.
pub(crate) fn listed_checks(baseline: &[String], verify: &[String]) -> String {
    let mut listed = String::new();
    for (label, checks) in [
        ("Baseline checks", baseline),
        ("Verification checks", verify),
    ] {
        listed += &format!("{label}:\n");
        if checks.is_empty() {
            listed += "  (none)\n";
        }
        for check in checks {
            listed += &format!("  {check}\n");
        }
    }
    listed
}

/// What allows a native launch's host commands: the flag, standing consent
/// for exactly them, or an answer given once, kept for this run.
struct NativeAuthority<'a> {
    state: &'a State,
    source: &'a Path,
    output: RunOutputMode,
    allowed_by_flag: bool,
    this_run: Vec<crate::consent::NativeCommands>,
}

impl NativeAuthority<'_> {
    async fn authorize(&mut self, harness: &str, config: &Config) -> Result<Option<PathBuf>> {
        if self.allowed_by_flag {
            return Ok(None);
        }
        let Some(commands) = crate::consent::native_commands(self.source, harness, config).await?
        else {
            return Ok(None);
        };
        if self.this_run.contains(&commands)
            || crate::consent::native_consented(self.state, &commands)?
        {
            return Ok(Some(commands.executable));
        }
        anyhow::ensure!(
            self.output == RunOutputMode::Human,
            "machine output requires --allow-unsafe-local when local execution needs authorization"
        );
        println!(
            "Dispatch will run {} ({}) with your user permissions on this host. Local execution is not sandboxed.",
            harness_name(harness),
            commands.executable.display()
        );
        println!("The agent works in an isolated candidate workspace.");
        print!("{}", listed_checks(&commands.baseline, &commands.verify));
        print!("[1] This run only  [2] Allow for this project  [Enter] Cancel: ");
        io::stdout().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        let executable = commands.executable.clone();
        // A piped answer may allow this run, never the project.
        match answer.trim().to_ascii_lowercase().as_str() {
            "1" | "y" | "yes" => {}
            "2" if io::stdin().is_terminal() && io::stdout().is_terminal() => {
                crate::consent::grant_native(self.state, &commands)?;
            }
            "2" => bail!(
                "allowing for this project needs a terminal, so nothing was granted; answer 1 for this run only, or pass --allow-unsafe-local"
            ),
            _ => bail!(
                "local execution was not authorized; explicitly accept the risk with --allow-unsafe-local for non-interactive use, or use --backend docker"
            ),
        }
        self.this_run.push(commands);
        Ok(Some(executable))
    }
}

pub async fn run_dispatch(state: &State, request: RunRequest) -> Result<RunRecord> {
    RUN_OUTPUT_MODE.store(request.output.code(), Ordering::Relaxed);
    anyhow::ensure!(!request.task.trim().is_empty(), "task must not be empty");
    let source_path = source::resolve_source(Some(&request.source))?;
    let projected_state_root = canonicalize_allow_missing(&state.root)?;
    anyhow::ensure!(
        !projected_state_root.starts_with(&source_path),
        "Dispatch state directory must be outside the source tree: {}",
        state.root.display()
    );
    let (mut config, config_path) = Config::discover(&source_path, request.config_path.as_deref())?;
    if let Some(backend) = request.backend {
        config.execution.backend = backend;
    }
    if let Some(timeout) = request.timeout_secs {
        config.execution.timeout_secs = timeout;
    }
    config.validate()?;
    crate::config::validate_model(request.model.as_deref())?;
    crate::config::validate_effort(request.effort.as_deref())?;
    anyhow::ensure!(
        config.execution.forwarded_env.is_empty() || request.allow_forwarded_env,
        "configuration requests forwarding environment variables ({names}); review them and re-run with --allow-forwarded-env",
        names = config.execution.forwarded_env.join(", ")
    );

    let resources = crate::config::ResourceConfig::load(&state.root)?;
    let allocation_requested =
        resources.allocation_enabled || request.model.is_some() || request.effort.is_some();
    anyhow::ensure!(
        allocation_requested || request.agent.is_some(),
        "no coding agent is set up for Dispatch to launch: run `dispatch setup`, or pass --agent claude|codex|cursor|hermes. To protect work you run yourself, use `dispatch attach` (no setup needed)."
    );
    let fixed_harness = request.agent.clone();
    let mut authority = NativeAuthority {
        state,
        source: &source_path,
        output: request.output,
        allowed_by_flag: request.allow_unsafe_local,
        this_run: Vec::new(),
    };
    // One agent per run, chosen by a configured profile or by `--agent`.
    let (harness, allocation) = if allocation_requested {
        let decision = select_available_resource(
            state,
            &source_path,
            &resources,
            &config,
            request.agent.as_deref(),
            request.model.as_deref(),
            request.effort.as_deref(),
            &mut authority,
        )
        .await?;
        (decision.selected.harness.clone(), Some(decision))
    } else {
        (
            request
                .agent
                .clone()
                .context("no coding agent was chosen")?,
            None,
        )
    };
    let fixed_config = config.harnesses.get(&harness);
    let fixed_model = request.model.clone().or(fixed_config.model.clone());
    let fixed_effort = request.effort.clone().or(fixed_config.effort.clone());
    if let Some(decision) = &allocation {
        config.harnesses.bind(&decision.selected, &resources);
    }
    adapter_for(&harness, &config.harnesses)?;
    let executes_untrusted_host_code = !harness.starts_with("fake-")
        || !config.checks.baseline.is_empty()
        || !config.checks.verify.is_empty();
    let unsafe_local = config.execution.backend == "local" && executes_untrusted_host_code;
    // The executable consent was given for is the one launched.
    if unsafe_local
        && let Some(executable) = authority.authorize(&harness, &config).await?
        && let Some(configured) = config.harnesses.get_mut(&harness)
    {
        configured.executable = Some(executable);
    }

    if request.output == RunOutputMode::Human
        && let Some(decision) = &allocation
    {
        print_allocation_decision(decision);
    }

    state.initialize()?;
    let mut db = Database::open(state.db_path())?;
    let run_id = request.run_id.unwrap_or_else(|| Ulid::new().to_string());
    let run_dir = state.run_dir(&run_id);
    fs::create_dir(&run_dir)
        .with_context(|| format!("failed to create run directory {}", run_dir.display()))?;
    let _run_lock = OperationLock::acquire(
        &run_dir.join(".operation.lock"),
        "run is already supervised",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o700))?;
    }
    write_text(&run_dir.join("task.md"), &request.task)?;
    write_text(
        &run_dir.join("config.snapshot.yml"),
        &serde_yaml::to_string(&config).context("failed to serialize effective configuration")?,
    )?;
    let cancellation = operation_cancellation();
    let _signal_listener = SignalListener::install(cancellation.clone());

    if request.output == RunOutputMode::Human {
        println!("RUN {run_id}\n");
        println!("Creating baseline...");
    }
    let snapshot = match source::create_snapshot_with_mode(
        &source_path,
        &run_dir,
        config.coherence.accept == crate::config::AcceptMode::Strict,
    ) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let _ = fs::remove_dir_all(&run_dir);
            return Err(error.context("baseline creation failed; incomplete run state was removed"));
        }
    };
    if request.output == RunOutputMode::Human {
        println!("Creating baseline... done ({})", snapshot.baseline_commit);
    }

    let exact_prompt = build_prompt(&request.task);
    let now = Utc::now();
    let mut run = RunRecord {
        execution: None,
        id: run_id.clone(),
        task: request.task,
        exact_prompt: exact_prompt.clone(),
        source_path,
        source_kind: snapshot.kind,
        source_git_head: snapshot.git_head,
        source_fingerprint: snapshot.fingerprint,
        baseline_path: snapshot.baseline_path,
        baseline_commit: snapshot.baseline_commit,
        baseline_history: Vec::new(),
        status: RunStatus::Preparing,
        mode: RunMode::Native,
        state_revision: 0,
        outcome: RunOutcome {
            lifecycle: LifecycleState::Preparing,
            work_result: WorkResult::Pending,
            verification: if config.checks.verify.is_empty() {
                VerificationState::NotConfigured
            } else {
                VerificationState::NotRun
            },
            review: ReviewState::NotRequested,
            application: ApplicationState::NotApplied,
            phase: RunPhase::Preparing,
            waiting_on: WaitingOn::None,
            ..RunOutcome::default()
        },
        created_at: now,
        completed_at: None,
        environment: EnvironmentRecord {
            dispatch_version: VERSION.into(),
            os: std::env::consts::OS.into(),
            architecture: std::env::consts::ARCH.into(),
            execution_backend: config.execution.backend.clone(),
            timeout_secs: config.execution.timeout_secs,
            cpus: config.execution.cpus,
            memory: config.execution.memory.clone(),
            max_parallel: 1,
            docker_image: (config.execution.backend == "docker")
                .then(|| config.execution.docker_image.clone()),
            resource_limits_enforced: config.execution.backend == "docker",
            unsafe_local,
            forwarded_env: config.execution.forwarded_env.clone(),
        },
        baseline_checks: Vec::new(),
        candidates: Vec::new(),
        attempts: Vec::new(),
        allocation,
        coherence: request.refreshed_from.map(|old| CoherenceRecord {
            version: 1,
            refreshed_from: Some(old),
            validity: None,
            first_invalid_at: None,
            overridden: None,
        }),
        applied_candidate: None,
        // Native runs never carry attachment provenance; only `dispatch attach`
        // (S3) sets this field.
        attachment: None,
        historical: Default::default(),
    };
    {
        run.execution = Some(crate::GoalExecution {
            max_invocations: 2,
            deadline_at: run.created_at
                + chrono::TimeDelta::seconds(
                    i64::try_from(config.execution.timeout_secs).unwrap_or(i64::MAX),
                ),
            fixed_harness,
            fixed_model,
            fixed_effort,
            owner_uid: native::local_uid(),
            supervisor: Some(crate::process::ProcessIdentity::current()),
            final_attempt_id: None,
            contributing_attempts: Vec::new(),
            provenance: "single_attempt".into(),
            failure: None,
            questions: Vec::new(),
        });
    }
    let _deadline = native::DeadlineGuard::new(run.execution.as_ref(), cancellation.clone());
    let created_event = EventRecord {
        run_id: run.id.clone(),
        candidate_label: None,
        event_type: "run.created".into(),
        timestamp: now,
        payload: serde_json::json!({
            "source": run.source_path,
            "source_kind": run.source_kind.as_str(),
            "config": config_path,
        }),
        ..EventRecord::default()
    };
    let created = db.commit_run_transition(&mut run, created_event)?;
    publish_event(state, created, &run)?;
    if let Some((by, client)) = request.requested_by {
        transition(
            state,
            &db,
            &mut run,
            "launch.requested",
            serde_json::json!({"by": by, "client": client, "agent": harness}),
        )?;
    }

    persist_event(
        state,
        &db,
        EventRecord {
            run_id: run.id.clone(),
            candidate_label: None,
            event_type: "baseline.started".into(),
            timestamp: Utc::now(),
            payload: serde_json::json!({"commit": run.baseline_commit}),
            ..EventRecord::default()
        },
        &mut run,
    )?;

    native::resolve_check_programs(state, &mut run, &config, cancellation.clone()).await;
    let programs_resolved = run.baseline_checks.is_empty();
    // Commands the person listed in `checks.baseline` run on S0 before the
    // agent. Without them, S0 is checked only for what the candidate fails.
    let eager = programs_resolved && !config.checks.baseline.is_empty();
    if eager {
        if request.output == RunOutputMode::Human {
            println!("Running baseline checks...");
        }
        let id = run.id.clone();
        let ran = native::check_on_s0(
            state,
            &db,
            &mut run,
            &config.checks.baseline,
            &config,
            cancellation.clone(),
        )
        .await;
        native::finish_error(state, &db, &id, ran)?;
        if request.output == RunOutputMode::Human {
            let passed = run
                .baseline_checks
                .iter()
                .all(|check| check.status == CheckStatus::Passed);
            println!(
                "Running baseline checks... {}",
                if passed { "pass" } else { "FAIL" }
            );
        }
    }
    db.sync_run(&run)?;
    if cancellation.is_cancelled() {
        if run.execution.is_some() {
            let failure = native::interrupted(&run);
            native::stop(
                state,
                &mut db,
                &mut run,
                failure,
                "goal interrupted during baseline checks",
            )?;
            native::emit(state, &run, request.output)?;
            return Ok(run);
        }
        finish_interrupted(state, &mut db, &mut run)?;
        bail!(
            "run {} interrupted; the frozen baseline was preserved",
            run.id
        );
    }
    persist_event(
        state,
        &db,
        EventRecord {
            run_id: run.id.clone(),
            candidate_label: None,
            event_type: "baseline.finished".into(),
            timestamp: Utc::now(),
            payload: serde_json::json!({
                "commit": run.baseline_commit,
                "programs_resolved": programs_resolved,
                "checks_deferred": !eager,
                "checks_passed": eager.then(|| run
                    .baseline_checks
                    .iter()
                    .all(|check| check.status == CheckStatus::Passed)),
            }),
            ..EventRecord::default()
        },
        &mut run,
    )?;

    native::drive(
        state,
        &mut db,
        run,
        config,
        resources,
        cancellation,
        request.output,
    )
    .await
}

fn result_verification(candidate: &CandidateRecord) -> &'static str {
    if candidate.checks.is_empty() {
        if candidate.status == CandidateStatus::TimedOut {
            "Not run — agent timed out"
        } else if candidate.status != CandidateStatus::Completed {
            "Not run — agent failed"
        } else {
            "Not configured"
        }
    } else if candidate
        .checks
        .iter()
        .all(|check| check.status == CheckStatus::Passed)
    {
        "PASS"
    } else if candidate
        .checks
        .iter()
        .any(|check| check.status == CheckStatus::Failed)
    {
        "FAIL"
    } else if candidate
        .checks
        .iter()
        .any(|check| check.status == CheckStatus::TimedOut)
    {
        "TIMED_OUT"
    } else {
        "NOT_RUN"
    }
}

/// `run` carries the verdict to show: a `with_live_validity` copy, or a
/// `with_kept_validity` one at the end of a run.
fn print_single_result_summary(
    state: &State,
    run: &RunRecord,
    heading: &str,
    show_status: bool,
    human_outcome: Option<&ReviewOutcome>,
) {
    let candidate = run
        .candidates
        .first()
        .expect("a completed selected run has one candidate");
    println!("\n{heading}\n");
    println!("Task\n  {}\n", one_line(&run.task, 120));
    if let Some(decision) = run
        .attempts
        .last()
        .and_then(|a| a.detail.decision.as_ref())
        .or(run.allocation.as_ref())
    {
        let selected = &decision.selected;
        println!("Agent\n  {}", harness_name(&selected.harness));
        println!(
            "  Profile: {} · {} · {}\n",
            selected.harness,
            selected.requested_model,
            selected.effort.as_deref().unwrap_or("default effort")
        );
    } else if let Some(candidate) = run.candidates.first() {
        println!("Agent\n  {}", harness_name(&candidate.harness_id));
        println!("  Chosen with --agent (no profile)\n");
    }
    let validity = run.coherence.as_ref().and_then(|c| c.validity.as_ref());
    let line = work_line(run, validity);
    println!(
        "Work {}\n  {} {} · began against {} at {}\n{}\n",
        run.id,
        line.origin,
        line.agent,
        line.s0,
        run.created_at.format("%Y-%m-%d %H:%M UTC"),
        patch_line(candidate)
    );
    if let Some(attempt) = run.attempts.last()
        && (attempt.requested_model.is_some() || attempt.observed_model.is_some())
    {
        println!(
            "Model\n  requested: {}\n  observed: {}\n",
            attempt.requested_model.as_deref().unwrap_or("unknown"),
            attempt.observed_model.as_deref().unwrap_or("unknown")
        );
    }
    println!("Verification\n  {}\n", result_verification(candidate));
    if awaits_review(run) {
        print_standing(state, run, validity);
    } else if let Some(line) = coherence_line(run) {
        println!("{line}\n");
    }
    if show_status {
        println!("Status\n  {}\n", line.state);
    }
    if run.status == RunStatus::Applied {
        println!("Result\n  Applied to the source tree");
    } else if let Some(outcome) = human_outcome {
        match outcome {
            ReviewOutcome::Accepted => println!("Result\n  Accepted; not applied"),
            ReviewOutcome::Rejected => {
                println!("Result\n  Rejected; source tree unchanged")
            }
        }
    } else if let Some(closed) = &run.outcome.closed {
        println!(
            "Result\n  Closed: {}; source tree unchanged",
            closed.describe()
        );
    } else {
        print_review_commands(state, run, validity);
    }
}

/// Where the frozen patch is and how many files it changes.
fn patch_line(candidate: &CandidateRecord) -> String {
    let files = candidate.diff_stats.files_changed;
    format!(
        "  patch: {} ({files} file{})",
        candidate.diff_path.display(),
        if files == 1 { "" } else { "s" }
    )
}

/// The commands for `run`'s result, each naming it in full: with several
/// results waiting, an ID-less decision refuses. While it waits for review,
/// the next step follows its verdict (`validity`).
fn print_review_commands(state: &State, run: &RunRecord, validity: Option<&crate::Validity>) {
    println!("Review\n  dispatch diff {}\n", run.id);
    if awaits_review(run) {
        let (step, alternative) = review_step(state, run, validity);
        println!("Then\n  {step}");
        if let Some(alternative) = alternative {
            println!("  {alternative}");
        }
    }
}

/// `next_step` for a result waiting for review as it stands (`validity`;
/// `None` reads as CONTINUE), unless accept would refuse a CONTINUE before
/// landing it (`apply::refused`): for its own checks, that refusal's own
/// step; on a source strict accept no longer lands it onto, REFRESH's.
fn review_step(
    state: &State,
    run: &RunRecord,
    validity: Option<&crate::Validity>,
) -> (String, Option<String>) {
    let mut decision = validity.map_or(Decision::Continue, |validity| validity.decision);
    let world_changed = validity.map(|validity| validity.world_changed);
    if decision == Decision::Continue {
        match apply::refused(run, world_changed) {
            Some(apply::Refused::OwnChecks) => return (apply::own_checks_step(&run.id), None),
            Some(apply::Refused::Drift) => decision = Decision::Refresh,
            None => {}
        }
    }
    next_step(run, decision, newest_source(state, run).as_ref(), None)
}

/// What a person can do with a result waiting for review, given its verdict:
/// the step, and its alternative. Accept only while it holds; a STOP is
/// closed. A REFRESH is redone: a native run by `dispatch refresh`, attached
/// Work whose session can go on in its worktree by merging the newest source
/// recorded at its project (`source`) there (`resume_step`), and any other
/// attached Work by running its agent again. Work in progress whose agent
/// was `asked` to catch up waits for its S0 to move, which the project owner
/// follows and checks. Each names the Work; `watch` and accept's refusal
/// show the same step. finish and check ask `review_step`, which has no
/// accept for a CONTINUE that accept refuses for its own checks.
pub(crate) fn next_step(
    run: &RunRecord,
    decision: Decision,
    source: Option<&s0::Recorded>,
    asked: Option<&catchup::Asked>,
) -> (String, Option<String>) {
    let id = &run.id;
    let reject = Some(format!("dispatch reject {id}"));
    match decision {
        Decision::Continue => (format!("dispatch accept {id}"), reject),
        Decision::Refresh if let Some(asked) = asked => (
            format!(
                "its agent was asked to merge {}; once its S0 moves, Dispatch checks it again",
                asked.commit
            ),
            None,
        ),
        Decision::Refresh if run.mode == RunMode::Attached => match resume_step(run, source) {
            Some(step) => (step, reject),
            None => (
                format!(
                    "run your agent again on the current source and attach it; once that Work is finished: dispatch close {id} --reason superseded --replacement <new-id>"
                ),
                reject,
            ),
        },
        Decision::Refresh => (format!("dispatch refresh {id}"), reject),
        Decision::Stop => (
            format!("dispatch close {id} --reason already-present"),
            None,
        ),
    }
}

/// The REFRESH step for a result whose session can be resumed in its
/// worktree to merge `source`, the newest recorded, when that came after its
/// S0. A session starting there again goes on from its S0 as new Work and
/// closes this one as superseded (`attach::reopenable`) when its runtime
/// registered it, by hook or by discovery, every session of it ended and its
/// Git worktree is still there. The new Work keeps that S0 and its time, and
/// the merge moves it (`s0::follow`) to a source recorded after it. The
/// command names the commit: Claude Code refuses one that names
/// `refs/dispatch/source`.
fn resume_step(run: &RunRecord, source: Option<&s0::Recorded>) -> Option<String> {
    let attachment = run.attachment.as_ref()?;
    let (_, mut since) = run.s0_commit()?;
    // A time with no fraction of a second is a discovered session's start,
    // as its lock gives it (`ps -o lstart=`): whole seconds, and on Linux
    // whole seconds since boot added to the boot's whole second. The session
    // began up to two seconds after it, so a source recorded in those two
    // seconds may have come before the session: it is not one to merge.
    if since.timestamp_subsec_nanos() == 0 {
        since += chrono::TimeDelta::seconds(2);
    }
    let source = source.filter(|source| source.at > since)?;
    let resumable = awaits_review(run)
        && run.outcome.closed.is_none()
        && matches!(
            run.source_kind,
            crate::SourceKind::Git | crate::SourceKind::GitWorktree
        )
        && attach::registered_by_runtime(attachment)
        && attachment.workspace_removed.is_none()
        && attachment.workspace.is_dir()
        && !attachment.sessions.is_empty()
        && attachment
            .sessions
            .iter()
            .all(|session| session.ended_at.is_some());
    resumable.then(|| {
        format!(
            "{}, then commit there and run git merge {}; the session goes on as new Work from this Work's S0, and this Work closes as superseded; Dispatch then moves that S0 and checks it again",
            start_in(attachment).unwrap_or_else(|| format!(
                "resume its session in {}",
                attachment.workspace.display()
            )),
            source.commit
        )
    })
}

/// How a person goes on with a subagent's Work, whose session nobody can
/// resume by hand: a Claude Code session started in its worktree goes on
/// from that Work. `None` for any other Work.
fn start_in(attachment: &crate::AttachmentRecord) -> Option<String> {
    let subagent = attachment.sessions.iter().any(|s| s.subagent.is_some());
    subagent.then(|| format!("start Claude Code in {}", attachment.workspace.display()))
}

/// The newest source recorded at `run`'s project, which a REFRESH of
/// attached Work may merge; `None` when none can be read.
fn newest_source(state: &State, run: &RunRecord) -> Option<s0::Recorded> {
    if run.mode != RunMode::Attached {
        return None;
    }
    s0::recorded(state, &run.source_path).ok()?.pop()
}

/// How many of a verdict's reasons a summary shows; `check` shows them all.
const SUMMARY_REASONS: usize = 5;

/// What holds now for a result waiting for review, as finish and the result
/// summaries show it: the fresh static verdict `run` carries (`validity`)
/// with its reasons, and what accept would verify.
fn print_standing(state: &State, run: &RunRecord, validity: Option<&crate::Validity>) {
    let Some(validity) = validity else {
        println!("Coherence: not known; dispatch check {} says why\n", run.id);
        return;
    };
    if validity.decision == Decision::Continue {
        println!("{}", crate::presenter::coherence_text(validity));
    } else {
        println!(
            "Coherence: {} — {} file{} changed underneath",
            crate::coherence::verdict(validity.decision),
            validity.changed_files,
            if validity.changed_files == 1 { "" } else { "s" }
        );
        for reason in validity.reasons.iter().take(SUMMARY_REASONS) {
            println!("  {}", reason_line(reason));
        }
        if validity.reasons.len() > SUMMARY_REASONS {
            println!(
                "  and {} more: dispatch check {}",
                validity.reasons.len() - SUMMARY_REASONS,
                run.id
            );
        }
    }
    println!("\nAt accept\n  {}\n", accept_scope(state, run, validity));
}

/// What accept would verify for `run` as it stands (`validity`), in the one
/// line finish, the result summaries and `check` share. A CONTINUE says the
/// merged checks are still to run, never that they passed.
fn accept_scope(state: &State, run: &RunRecord, validity: &crate::Validity) -> String {
    if validity.decision != Decision::Continue {
        return format!(
            "accept would refuse it now ({}), before any merged checks",
            crate::coherence::verdict(validity.decision)
        );
    }
    let skipped = sole_candidate(run).and_then(|candidate| {
        crate::coherence::integration::checks_skipped(
            run,
            &candidate.label,
            &state.run_dir(&run.id),
            Some(validity.world_changed),
        )
    });
    match skipped {
        Ok(None) => "merged checks will run (checks.verify on the source as it is then, with this patch) and must pass before anything is applied".into(),
        Ok(Some(why)) => format!("merged checks would not run now — {why}"),
        Err(error) => format!("merged checks: not known — {error:#}"),
    }
}

/// The heading of a delivered result's summary: whether it holds now, not
/// only that it finished.
fn ready_heading(run: &RunRecord) -> &'static str {
    let decision = run
        .coherence
        .as_ref()
        .and_then(|record| record.validity.as_ref())
        .map(|validity| validity.decision);
    if run.outcome.closed.is_some() {
        return "Closed";
    }
    if run.outcome.verification == VerificationState::Failed {
        return "Verification failed";
    }
    match decision {
        Some(Decision::Refresh) if awaits_review(run) => "Finished, but stale (REFRESH)",
        Some(Decision::Stop) if awaits_review(run) => "Finished, already in the source (STOP)",
        _ => "Ready for review",
    }
}

/// A delivered result waiting for a person's decision: finished, ready,
/// pending review and unapplied. Closed Work is not: closing sets its review
/// to `not_requested`. Only these count for an ID-less `accept` or `reject`.
fn awaits_review(run: &RunRecord) -> bool {
    run.outcome.review == ReviewState::Pending && crate::coherence::is_ready_unapplied(run)
}

struct CandidateExecution {
    usage_categories: std::collections::BTreeMap<String, u64>,
    checkpoint: Option<std::result::Result<crate::CheckpointReport, String>>,
    cleanup_confirmed: bool,
    failure: Option<crate::FailureKind>,
    /// The adapter preflight refused the launch; nothing was spawned.
    preflight_refusal: Option<String>,
    candidate: CandidateRecord,
    requested_model: Option<String>,
    resolved_model: Option<String>,
    observed_model: Option<String>,
    requested_effort: Option<String>,
    resolved_effort: Option<String>,
    observed_effort: Option<String>,
}

/// Resolve optional resources before binding a request or reserving any slot.
/// Profile order is the explicit portfolio preference; capacity is never summed.
#[allow(clippy::too_many_arguments)]
async fn select_available_resource(
    state: &State,
    source: &Path,
    resources: &crate::config::ResourceConfig,
    config: &Config,
    agent: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
    authority: &mut NativeAuthority<'_>,
) -> Result<crate::AllocationDecision> {
    let mut exclusions = Vec::new();
    let db = Database::open(state.db_path())?;
    for profile in &resources.profiles {
        let harness = config.harnesses.get(&profile.harness);
        if profile.enabled && agent.is_none_or(|a| a == profile.harness) {
            anyhow::ensure!(
                harness.extra_args.is_empty(),
                "allocation profiles require harnesses.{}.extra_args to be empty so controlled invocation cannot be shadowed",
                profile.harness
            );
        }
        let reason = if !profile.enabled {
            Some("resource disabled".into())
        } else if agent.is_some_and(|a| a != profile.harness) {
            Some("explicit harness constraint".into())
        } else if harness.model.as_deref().is_some_and(|m| m != profile.model)
            || harness
                .effort
                .as_deref()
                .is_some_and(|e| Some(e) != profile.effort.as_deref())
        {
            Some("resource conflicts with fixed project harness configuration".into())
        } else if model.is_some_and(|m| m != profile.model)
            || effort.is_some_and(|e| Some(e) != profile.effort.as_deref())
        {
            Some("explicit model or effort constraint".into())
        } else {
            let mut harnesses = config.harnesses.clone();
            harnesses.bind_profile(profile);
            let mut candidate_config = config.clone();
            candidate_config.harnesses = harnesses;
            let adapter = adapter_for(&profile.harness, &candidate_config.harnesses)?;
            if config.execution.backend == "local" && !adapter.detect().await.available {
                Some(format!("{} executable unavailable", profile.harness))
            } else if let Err(error) = profile.eligibility() {
                Some(error.to_string())
            } else if let Some(refusal) =
                db.funding_refusal(&profile.funding_key(), profile.authorization_revision)?
            {
                Some(funding_refused_message(profile, &refusal))
            } else {
                if let Some(executable) = authority
                    .authorize(&profile.harness, &candidate_config)
                    .await?
                    && let Some(configured) = candidate_config.harnesses.get_mut(&profile.harness)
                {
                    configured.executable = Some(executable);
                }
                let adapter = adapter_for(&profile.harness, &candidate_config.harnesses)?;
                let request = HarnessRunRequest::new(source, "", source);
                match adapter
                    .preflight(&Executor::new(config.execution.clone()), &request)
                    .await
                {
                    Ok(()) => None,
                    // A check that could not observe refuses this launch only.
                    Err(error)
                        if error
                            .downcast_ref::<crate::harness::PreflightInconclusive>()
                            .is_some() =>
                    {
                        Some(error.to_string())
                    }
                    Err(error) => {
                        db.record_funding_refusal(
                            &profile.funding_key(),
                            profile.authorization_revision,
                            &format!("{error:#}"),
                        )?;
                        Some(error.to_string())
                    }
                }
            }
        };
        exclusions.push(reason);
    }
    choose_profile(
        resources,
        &config.execution.backend,
        model,
        effort,
        &exclusions,
    )
    .map_err(|e| {
        anyhow::anyhow!(
            "{e}; {}",
            exclusions
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("; ")
        )
    })
}

/// Where and for which run an attempt's launch is recorded, and the profile
/// re-checked at the launch boundary.
pub(super) struct LaunchContext {
    pub db_path: PathBuf,
    pub run_id: String,
    pub guard: Option<crate::launch::LaunchGuard>,
}

async fn execute_candidate(
    mut candidate: CandidateRecord,
    prompt: String,
    config: Config,
    baseline_path: PathBuf,
    cancellation: CancellationToken,
    verification: (
        tokio::sync::mpsc::UnboundedSender<CheckLifecycleEvent>,
        String,
    ),
    launch: Option<LaunchContext>,
) -> CandidateExecution {
    let (check_observer, attempt_id) = verification;
    let candidate_dir = candidate
        .prompt_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| candidate.workspace_path.clone());
    let timeout = Duration::from_secs(config.execution.timeout_secs);

    // The native engine records its launches and may deliver a clarification.
    let native = launch.is_some();
    let execution = async {
        let adapter = adapter_for(&candidate.harness_id, &config.harnesses)?;
        let executor = Executor::new(config.execution.clone());
        let mut request = HarnessRunRequest::new(&candidate.workspace_path, prompt, &candidate_dir)
            .with_timeout(timeout)
            .with_cancellation(cancellation.clone());
        request.read_only = config.harnesses.get(&candidate.harness_id).read_only;
        if let Some(launch) = launch {
            request = request.with_observer(Arc::new(crate::launch::LaunchObserver::new(
                &launch.db_path,
                &launch.run_id,
                &attempt_id,
                launch.guard,
                None,
            )));
        }
        run_harness(adapter.as_ref(), &executor, request).await
    }
    .await;
    // Work may be verified or delivered only once the agent is known stopped.
    let cleanup_confirmed = execution
        .as_ref()
        .is_ok_and(|result| result.execution.cleanup_confirmed)
        || execution.is_err();

    let mut checkpoint = None;
    let mut usage_categories = std::collections::BTreeMap::new();
    let mut failure;
    let mut preflight_refusal = None;
    let mut identities = (None, None, None, None, None, None);
    match execution {
        Ok(result) => {
            usage_categories = result.usage_categories;
            failure = result.failure;
            if native {
                let most = crate::FINAL_MESSAGE_CHARS;
                candidate.final_message = result.final_result.ok().map(|message| {
                    match message.char_indices().nth(most) {
                        Some(_) => message.chars().take(most - 1).chain(['…']).collect(),
                        None => message,
                    }
                });
            }
            if native && result.execution.status == ExecutionStatus::Succeeded && cleanup_confirmed
            {
                checkpoint = result.checkpoint;
            }
            let _ = write_text(
                &candidate_dir.join("harness.jsonl"),
                &result.execution.stdout,
            );
            candidate.harness_version = result.harness_version;
            candidate.model = result.observed_model.clone();
            identities = (
                result.requested_model,
                result.resolved_model,
                result.observed_model,
                result.requested_effort,
                result.resolved_effort,
                result.observed_effort,
            );
            candidate.duration_ms = result.execution.duration_ms;
            candidate.exit_code = result.execution.exit_code;
            candidate.timed_out = result.execution.timed_out;
            candidate.tokens = result.tokens;
            candidate.token_semantics = result.token_semantics;
            candidate.cost_usd = result.cost_usd;
            candidate.error = result.execution.error;
            candidate.stdout_path = result.execution.stdout_path;
            candidate.stderr_path = result.execution.stderr_path;
            candidate.status = match result.execution.status {
                ExecutionStatus::Succeeded => CandidateStatus::Verifying,
                ExecutionStatus::TimedOut => CandidateStatus::TimedOut,
                ExecutionStatus::Cancelled => CandidateStatus::Cancelled,
                ExecutionStatus::Failed | ExecutionStatus::SpawnFailed => CandidateStatus::Failed,
            };

            if candidate.status == CandidateStatus::Verifying
                && cleanup_confirmed
                && checkpoint.is_some()
            {
                candidate.status = CandidateStatus::Completed;
            } else if candidate.status == CandidateStatus::Verifying && cleanup_confirmed {
                candidate.checks = run_checks_with_observer(
                    &candidate.workspace_path,
                    &config.checks.verify,
                    CheckPhase::Verify,
                    &candidate_dir.join("checks"),
                    config.execution.clone(),
                    cancellation.clone(),
                    Some(check_observer),
                    Some(attempt_id),
                )
                .await;
                candidate.status = if cancellation.is_cancelled() {
                    CandidateStatus::Cancelled
                } else {
                    CandidateStatus::Completed
                };
            } else if candidate.status == CandidateStatus::Verifying {
                candidate.status = CandidateStatus::Failed;
                append_candidate_error(
                    &mut candidate,
                    "model process cleanup could not be confirmed; its work is not delivered"
                        .into(),
                );
            }
        }
        Err(error) => {
            preflight_refusal = error
                .downcast_ref::<crate::harness::PreflightRefused>()
                .map(|refusal| refusal.0.clone());
            failure = Some(if error.downcast_ref::<rusqlite::Error>().is_some() {
                crate::FailureKind::InternalState
            } else if preflight_refusal.is_some()
                || error
                    .downcast_ref::<crate::launch::LaunchRefused>()
                    .is_some()
                || error.to_string().contains("funding revalidation")
            {
                crate::FailureKind::Authorization
            } else {
                crate::FailureKind::HarnessProcess
            });
            let message = format!("{error:#}");
            candidate.status = if message.contains(" is unavailable:") {
                CandidateStatus::MissingHarness
            } else {
                CandidateStatus::Failed
            };
            candidate.error = Some(message.clone());
            let _ = write_text(&candidate.stdout_path, "");
            let _ = write_text(&candidate.stderr_path, &format!("{message}\n"));
            let _ = write_text(&candidate_dir.join("harness.jsonl"), "");
        }
    }

    match source::collect_diff(
        &baseline_path,
        &candidate.workspace_path,
        &candidate.diff_path,
    ) {
        Ok(stats) => candidate.diff_stats = stats,
        Err(error) => {
            failure = Some(crate::FailureKind::InternalState);
            append_candidate_error(&mut candidate, format!("diff collection failed: {error:#}"));
            if candidate.status == CandidateStatus::Completed {
                candidate.status = CandidateStatus::Failed;
            }
            let _ = write_text(&candidate.diff_path, "");
        }
    }
    CandidateExecution {
        usage_categories,
        checkpoint,
        cleanup_confirmed,
        preflight_refusal,
        failure,
        candidate,
        requested_model: identities.0,
        resolved_model: identities.1,
        observed_model: identities.2,
        requested_effort: identities.3,
        resolved_effort: identities.4,
        observed_effort: identities.5,
    }
}

fn update_attempt_started(run: &mut RunRecord, candidate_id: &str) -> String {
    let attempt = run
        .attempts
        .iter_mut()
        .find(|attempt| attempt.candidate_id == candidate_id)
        .expect("candidate attempt exists");
    attempt.started_at = Utc::now();
    attempt.outcome = "running".into();
    attempt.id.clone()
}

fn update_attempt_finished(
    run: &mut RunRecord,
    candidate: &CandidateRecord,
    execution: &CandidateExecution,
) -> String {
    let attempt = run
        .attempts
        .iter_mut()
        .find(|attempt| attempt.candidate_id == candidate.id)
        .expect("candidate attempt exists");
    attempt.detail.usage_categories = execution.usage_categories.clone();
    attempt.harness_version = candidate.harness_version.clone();
    attempt.requested_model = execution
        .requested_model
        .clone()
        .or_else(|| attempt.requested_model.clone());
    attempt.resolved_model = execution
        .resolved_model
        .clone()
        .or_else(|| attempt.resolved_model.clone());
    attempt.observed_model = execution.observed_model.clone();
    attempt.requested_effort = execution.requested_effort.clone();
    attempt.resolved_effort = execution.resolved_effort.clone();
    attempt.observed_effort = execution.observed_effort.clone();
    attempt.completed_at = Some(Utc::now());
    attempt.outcome = candidate.status.as_str().into();
    attempt.id.clone()
}

fn append_candidate_error(candidate: &mut CandidateRecord, error: String) {
    match &mut candidate.error {
        Some(existing) => {
            existing.push_str("; ");
            existing.push_str(&error);
        }
        None => candidate.error = Some(error),
    }
}

fn refresh_outcome(run: &mut RunRecord) {
    run.outcome.lifecycle = LifecycleState::Finished;
    run.outcome.work_result = if run
        .candidates
        .iter()
        .any(|candidate| candidate.status == CandidateStatus::Completed)
    {
        WorkResult::Ready
    } else {
        WorkResult::Failed
    };
    let checks = run
        .candidates
        .iter()
        .flat_map(|candidate| &candidate.checks)
        .collect::<Vec<_>>();
    run.outcome.verification = if checks.is_empty() {
        if run.outcome.work_result == WorkResult::Ready {
            VerificationState::NotConfigured
        } else {
            VerificationState::NotRun
        }
    } else if checks
        .iter()
        .all(|check| check.status == CheckStatus::Passed)
    {
        VerificationState::Passed
    } else if checks
        .iter()
        .any(|check| check.status == CheckStatus::Failed)
    {
        VerificationState::Failed
    } else {
        VerificationState::Inconclusive
    };
    run.outcome.review = if run.outcome.work_result == WorkResult::Ready {
        run.outcome.phase = RunPhase::Reviewing;
        ReviewState::Pending
    } else {
        run.outcome.phase = RunPhase::Finished;
        ReviewState::NotRequested
    };
}

fn persist_event(
    state: &State,
    db: &Database,
    event: EventRecord,
    run: &mut RunRecord,
) -> Result<()> {
    let event = db.commit_transition(run, event)?;
    publish_event(state, event, run)
}

/// Commit a semantic event for `run`, attributed to its latest attempt.
pub(super) fn transition(
    state: &State,
    db: &Database,
    run: &mut RunRecord,
    kind: &str,
    payload: serde_json::Value,
) -> Result<()> {
    persist_event(
        state,
        db,
        EventRecord {
            run_id: run.id.clone(),
            attempt_id: run.attempts.last().map(|a| a.id.clone()),
            event_type: kind.into(),
            timestamp: Utc::now(),
            payload,
            ..Default::default()
        },
        run,
    )
}

fn publish_event(state: &State, event: EventRecord, run: &RunRecord) -> Result<()> {
    state.save_run(run)?;
    state.append_event(&event)?;
    let _ = PRESENTATION.try_with(|p| {
        p.updates.send_replace(Some((event.clone(), run.clone())));
    });
    if RUN_OUTPUT_MODE.load(Ordering::Relaxed) == RunOutputMode::Jsonl.code() {
        println!("{}", serde_json::json!({"type": "event", "event": event}));
        io::stdout().flush()?;
    }
    Ok(())
}

fn persist_check_lifecycle(
    state: &State,
    db: &Database,
    run: &mut RunRecord,
    event: CheckLifecycleEvent,
) -> Result<()> {
    let (attempt_id, event_type, payload) = match event {
        CheckLifecycleEvent::Started {
            owner_id,
            ordinal,
            phase,
            name,
            command,
        } => {
            if phase == CheckPhase::Verify {
                run.outcome.phase = RunPhase::Verifying;
            }
            (
                owner_id,
                "check.started",
                serde_json::json!({
                    "ordinal": ordinal,
                    "name": name,
                    "phase": phase,
                    "command": command,
                }),
            )
        }
        CheckLifecycleEvent::Finished {
            owner_id,
            ordinal,
            result,
        } => {
            let checks = if let Some(owner_id) = &owner_id {
                let candidate_id = run
                    .attempts
                    .iter()
                    .find(|attempt| &attempt.id == owner_id)
                    .map(|attempt| attempt.candidate_id.clone());
                candidate_id.and_then(|candidate_id| {
                    run.candidates
                        .iter_mut()
                        .find(|candidate| candidate.id == candidate_id)
                        .map(|candidate| &mut candidate.checks)
                })
            } else {
                Some(&mut run.baseline_checks)
            };
            if let Some(checks) = checks {
                if let Some(existing) = checks.get_mut(ordinal.saturating_sub(1)) {
                    *existing = result.clone();
                } else {
                    checks.push(result.clone());
                }
            }
            (
                owner_id,
                "check.finished",
                serde_json::json!({
                    "ordinal": ordinal,
                    "name": result.name,
                    "phase": result.phase,
                    "status": result.status,
                    "exit_code": result.exit_code,
                    "duration_ms": result.duration_ms,
                }),
            )
        }
    };
    persist_event(
        state,
        db,
        EventRecord {
            run_id: run.id.clone(),
            attempt_id,
            event_type: event_type.into(),
            timestamp: Utc::now(),
            payload,
            generation: 1,
            ..EventRecord::default()
        },
        run,
    )
}

pub fn run_result(run: &RunRecord) -> RunResult {
    let exit_code = if run.outcome.waiting_on == WaitingOn::Human {
        4
    } else if run
        .execution
        .as_ref()
        .is_some_and(|p| p.failure == Some(crate::FailureKind::Deadline))
    {
        124
    } else {
        match (run.outcome.work_result, run.outcome.verification) {
            (WorkResult::Ready, VerificationState::Failed) => 3,
            (WorkResult::Ready, _) => 0,
            (WorkResult::Deferred, _) => 5,
            _ => 1,
        }
    };
    RunResult {
        execution: run.execution.clone(),
        elapsed_ms: (run.completed_at.unwrap_or_else(Utc::now) - run.created_at)
            .num_milliseconds()
            .max(0),
        schema_version: 1,
        run_id: run.id.clone(),
        mode: run.mode,
        state_revision: run.state_revision,
        outcome: run.outcome.clone(),
        exit_code,
        attempts: run.attempts.clone(),
        allocation: run.allocation.clone(),
        coherence: run
            .coherence
            .as_ref()
            .and_then(|record| record.validity.as_ref())
            .filter(|validity| validity.world_changed || validity.decision != Decision::Continue)
            .map(|validity| crate::CoherenceSummary {
                decision: validity.decision,
                reasons: validity.reasons.iter().take(5).cloned().collect(),
                changed_files: validity.changed_files,
                analysis: validity.analysis,
            }),
        auto_apply: None,
        workspace_removed: run
            .attachment
            .as_ref()
            .and_then(|a| a.workspace_removed.clone()),
        final_message: run
            .candidates
            .first()
            .and_then(|candidate| candidate.final_message.clone()),
    }
}

fn finish_interrupted(state: &State, db: &mut Database, run: &mut RunRecord) -> Result<()> {
    run.status = RunStatus::Interrupted;
    run.outcome.lifecycle = LifecycleState::Finished;
    run.outcome.work_result = WorkResult::Interrupted;
    run.outcome.verification = VerificationState::NotRun;
    run.outcome.review = ReviewState::NotRequested;
    run.outcome.phase = RunPhase::Finished;
    run.completed_at = Some(Utc::now());
    run.candidates
        .sort_by(|left, right| left.label.cmp(&right.label));
    db.sync_run(run)?;
    persist_event(
        state,
        db,
        EventRecord {
            run_id: run.id.clone(),
            candidate_label: None,
            event_type: "run.interrupted".into(),
            timestamp: Utc::now(),
            payload: serde_json::json!({"candidate_count": run.candidates.len()}),
            ..EventRecord::default()
        },
        run,
    )
}

pub fn status(state: &State, id: Option<&str>, source_path: &Path) -> Result<()> {
    let run = match id {
        Some(id) => state.load_run(id)?,
        None => {
            let root = source::resolve_source(Some(source_path))?;
            let Some(run) = latest_for_source(state, &root, false)? else {
                println!("No Work in {} yet.", root.display());
                println!("\nProject: {}", background::project_line(state, &root));
                print_found_not_tracked(state, &root)?;
                return Ok(());
            };
            run
        }
    };
    // Display only: the live verdict is never written back.
    let run = crate::coherence::with_live_validity(&run);
    if run.execution.is_some() {
        native::emit(state, &run, RunOutputMode::Human)?;
    } else if id.is_none() && run.allocation.is_some() && run.candidates.len() == 1 {
        let feedback = Database::open(state.db_path())?.latest_goal_feedback(&run.id)?;
        let human_outcome = feedback.as_ref().map(|feedback| &feedback.outcome);
        print_single_result_summary(state, &run, "Latest task", true, human_outcome);
    } else {
        print_run_header(&run);
        println!("\nTask\n  {}\n", one_line(&run.task, 120));
        print_candidates(&run, files_now(state, &run));
        for line in attach::checks_notes(state, &run) {
            println!("{line}");
        }
        if let Some(line) = coherence_line(&run) {
            println!("{line}");
        }
    }
    if let Some(mark) = attach::waiting_on_you(&run) {
        println!("\n{}", attach::waiting_detail(mark));
    }
    if let Some(asked) = catchup::asked(state, &run) {
        // Display only: unreadable, the landings are named among themselves.
        let runs = state.load_source_runs(&run.source_path).unwrap_or_default();
        let named: Vec<&str> = runs.iter().map(|run| run.id.as_str()).collect();
        println!("\nCatch-up\n  {}", asked.line(&named));
    }
    if let Some(attachment) = &run.attachment {
        println!("\nWorkspace");
        for line in workspace_details(&run, attachment) {
            println!("{line}");
        }
    }
    if let Some(lines) = concurrent(state, &run) {
        println!("\nConcurrent");
        for line in lines {
            println!("  {line}");
        }
    }
    println!(
        "\nProject: {}",
        background::project_line(state, &run.source_path)
    );
    print_found_not_tracked(state, &run.source_path)?;
    Ok(())
}

fn print_found_not_tracked(state: &State, root: &Path) -> Result<()> {
    let found = found_not_tracked(state, root)?;
    if !found.is_empty() {
        println!("\nFound, not tracked");
        for entry in found {
            println!("  {}", serve::attach_command(&entry.path));
        }
    }
    Ok(())
}

/// Files changed now in attached Work in progress, as the project owner last
/// counted them; `None` before it looked, or with no owner.
fn files_now(state: &State, run: &RunRecord) -> Option<usize> {
    if run.mode != RunMode::Attached || run.outcome.lifecycle == LifecycleState::Finished {
        return None;
    }
    serve::live_files(state, &run.source_path)?
        .get(&run.id)
        .copied()
}

/// The worktrees a runtime made that were there when watching began and that
/// no Work tracks (`discovery::Inventory`).
fn found_not_tracked(state: &State, root: &Path) -> Result<Vec<discovery::InventoryEntry>> {
    let inventory = discovery::Inventory::load(state, root);
    if inventory.entries.is_empty() {
        return Ok(Vec::new());
    }
    Ok(serve::untracked(
        &inventory,
        &serve::load_source_runs(state, root)?,
    ))
}

/// Where `run` touches other Work in progress, from the project owner's view:
/// advisory and separate from its verdict. Only Work that may still land has
/// a say, and without an owner nothing is known.
fn concurrent(state: &State, run: &RunRecord) -> Option<Vec<String>> {
    let unintegrated = run.outcome.lifecycle == LifecycleState::Working
        || (crate::coherence::is_ready_unapplied(run)
            && run.outcome.review == ReviewState::Pending);
    if !unintegrated {
        return None;
    }
    match background::interactions(state, &run.source_path) {
        Some(projection) => projection.details(&run.id),
        None => Some(vec![
            "not known: the project is not watched · dispatch start".into(),
        ]),
    }
}

pub fn status_json(state: &State, id: Option<&str>, source_path: &Path) -> Result<()> {
    let run = match id {
        Some(id) => state.load_run(id)?,
        None => {
            let root = source::resolve_source(Some(source_path))?;
            let Some(run) = latest_for_source(state, &root, false)? else {
                let found = found_not_tracked(state, &root)?;
                if found.is_empty() {
                    println!("null");
                } else {
                    let entries = found
                        .iter()
                        .map(|entry| {
                            serde_json::json!({
                                "path": entry.path,
                                "attach": serve::attach_command(&entry.path),
                            })
                        })
                        .collect::<Vec<_>>();
                    println!("{}", serde_json::json!({"found_not_tracked": entries}));
                }
                return Ok(());
            };
            run
        }
    };
    println!("{}", serde_json::to_string(&status_value(state, &run)?)?);
    Ok(())
}

/// What `status --json` prints for `run`: its result with the verdict as it
/// is now, the checks it reused, and how it interacts with other Work.
pub(crate) fn status_value(state: &State, run: &RunRecord) -> Result<serde_json::Value> {
    let run = crate::coherence::with_live_validity(run);
    let mut result = serde_json::to_value(run_result(&run))?;
    let reused = Database::open(state.db_path())?
        .events_for_run(&run.id)?
        .into_iter()
        .filter(|event| event.event_type == "checks.reused")
        .map(|event| event.payload)
        .collect::<Vec<_>>();
    if !reused.is_empty() {
        result["checks_reused"] = serde_json::Value::Array(reused);
    }
    // Only while an owner watches the project is anything known about how
    // this Work interacts with other Work.
    if let Some(projection) = background::interactions(state, &run.source_path)
        && projection.participants.iter().any(|p| p.run_id == run.id)
    {
        result["interactions"] = serde_json::Value::Array(projection.json(&run.id));
    }
    Ok(result)
}

pub fn status_jsonl(state: &State, id: Option<&str>, source_path: &Path) -> Result<()> {
    let run = match id {
        Some(id) => state.load_run(id)?,
        None => {
            let root = source::resolve_source(Some(source_path))?;
            // No Work here yet: no lines.
            let Some(run) = latest_for_source(state, &root, false)? else {
                return Ok(());
            };
            run
        }
    };
    let run = crate::coherence::with_live_validity(&run);
    let database = Database::open(state.db_path())?;
    for event in database.events_for_run(&run.id)? {
        println!("{}", serde_json::json!({"type": "event", "event": event}));
    }
    println!(
        "{}",
        serde_json::json!({"type": "result", "result": run_result(&run)})
    );
    Ok(())
}

pub fn history(state: &State, limit: usize) -> Result<()> {
    state.initialize()?;
    let db = Database::open(state.db_path())?;
    let rows = db.list_runs(limit)?;
    if rows.is_empty() {
        println!("No Dispatch runs yet.");
        return Ok(());
    }
    println!(
        "{:<28} {:<17} {:<20} {:<9} {:<11} TASK",
        "RUN", "CREATED", "WORK", "STATE", "VERDICT"
    );
    for row in rows {
        let task = one_line(&row.task, 52);
        let created = row
            .created_at
            .get(..16)
            .unwrap_or(&row.created_at)
            .replace('T', " ");
        // The committed projection, read as stored: listing never repairs or
        // rewrites a run.
        let (work, state, verdict) = match db.committed_run_projection(&row.id)? {
            Some(run) => {
                let validity = run.coherence.as_ref().and_then(|c| c.validity.as_ref());
                let line = work_line(&run, validity);
                (
                    format!("{} {}", line.origin, line.agent),
                    line.state.to_owned(),
                    line.verdict.to_owned(),
                )
            }
            None => ("—".into(), row.status.clone(), "—".into()),
        };
        println!(
            "{:<28} {:<17} {:<20} {:<9} {:<11} {}",
            row.id,
            created,
            one_line(&work, 20),
            state,
            verdict,
            task
        );
    }
    Ok(())
}

pub fn show(state: &State, run_id: &str) -> Result<()> {
    let resolved_run_id = state.resolve_run_id(run_id)?;
    let run = state.load_run(&resolved_run_id)?;
    print_run_header(&run);
    if let Some(decision) = &run.allocation {
        println!();
        print_allocation_details(decision);
    }
    println!("\nTask\n{}", run.task);
    println!("\nBaseline checks");
    print_checks(&run.baseline_checks);
    println!("\nCandidates");
    print_candidates(&run, files_now(state, &run));
    for candidate in &run.candidates {
        println!("Candidate {} artifacts", candidate.label);
        println!("  stdout   {}", candidate.stdout_path.display());
        println!("  stderr   {}", candidate.stderr_path.display());
        println!("  diff     {}", candidate.diff_path.display());
        println!("  checks");
        print_checks(&candidate.checks);
        println!();
    }
    if let Some(label) = &run.applied_candidate {
        println!("\nApplied candidate: {label}");
    }
    Ok(())
}

pub fn diff(
    state: &State,
    run_id: Option<&str>,
    candidate: Option<&str>,
    source_path: &Path,
    stat: bool,
    name_only: bool,
) -> Result<()> {
    let run = match run_id {
        Some(run_id) => state.load_run(run_id)?,
        None => load_latest_for_source(state, source_path, true)?,
    };
    let candidate = match candidate {
        Some(candidate) => find_candidate(&run, candidate)?,
        None => sole_candidate(&run)?,
    };
    if name_only {
        if let Some(label) = last_seen_changes(&run) {
            eprintln!("{label}");
        }
        for path in &candidate.diff_stats.changed_files {
            println!("{path}");
        }
        return Ok(());
    }
    println!("Run {}", run.id);
    if stat {
        if let Some(label) = last_seen_changes(&run) {
            println!("{label}");
        }
        print_diff_stats(candidate);
        println!("{}", digest_line(&delta_digest(&candidate.diff_path)?));
        return Ok(());
    }
    println!("Candidate {}\n", candidate.label);
    if let Some(label) = last_seen_changes(&run) {
        println!("{label}");
    }
    print_diff_stats(candidate);
    println!();
    let patch = fs::read_to_string(&candidate.diff_path)
        .with_context(|| format!("failed to read {}", candidate.diff_path.display()))?;
    print!("{patch}");
    Ok(())
}

/// Captured from the displayed delivery, never resolved through "latest".
#[derive(Debug, Clone)]
pub struct ReviewCommand {
    pub run_id: String,
    pub candidate_id: String,
    pub revision: u64,
}

pub(crate) fn review_target(
    state: &State,
    command: &ReviewCommand,
) -> Result<(RunRecord, OperationLock)> {
    let (run, lock) = locked_delivery(state, command, true, true, true)?;
    anyhow::ensure!(
        run.outcome.review == ReviewState::Pending,
        "result has already been reviewed"
    );
    Ok((run, lock))
}

/// Lock the run and confirm it is still the delivered result `command` names.
/// A review judges a delivered result: attached work that is still active has
/// no patch yet (`dispatch finish` produces it), and a native run waiting on a
/// question is answered, not reviewed.
/// The run's delivered result, under its lock. A person's command waits for
/// the lock: what holds a delivered result is the project owner recording a
/// verdict, another review, or an auto-apply running the merged checks, each
/// bounded by the run's timeout; anything else is refused, after a moment.
/// `exact_revision` is for a review of the result as it was shown: the
/// command line names a run, not a revision, and a verdict the owner records
/// meanwhile is not a change to the result. Unless `quiet`, a wait is said.
/// Without `wait`, a held lock is refused at once (`batch::BUSY`).
fn locked_delivery(
    state: &State,
    command: &ReviewCommand,
    exact_revision: bool,
    quiet: bool,
    wait: bool,
) -> Result<(RunRecord, OperationLock)> {
    let id = state.resolve_run_id(&command.run_id)?;
    anyhow::ensure!(
        id == command.run_id,
        "review requires the complete run identity"
    );
    let path = state.run_dir(&id).join(".operation.lock");
    let lock = if wait {
        let wait = state
            .load_run(&id)
            .ok()
            .filter(|run| {
                run.outcome.lifecycle == LifecycleState::Finished
                    && run.outcome.work_result == WorkResult::Ready
            })
            .map_or(5, |run| run.environment.timeout_secs);
        if !quiet && OperationLock::is_held(&path)? {
            eprintln!("Waiting for Work {id}: another process is using it.");
        }
        OperationLock::acquire_wait(
            &path,
            "run has a foreground owner",
            std::time::Duration::from_secs(wait),
        )?
    } else {
        OperationLock::acquire_within(&path, Duration::ZERO)?.context(batch::BUSY)?
    };
    let run = state.load_run(&id)?;
    anyhow::ensure!(
        !exact_revision || run.state_revision == command.revision,
        "stale review; the result changed"
    );
    anyhow::ensure!(
        sole_candidate(&run)?.id == command.candidate_id,
        "candidate does not belong to this delivery"
    );
    if let Some(closed) = &run.outcome.closed {
        bail!(
            "Work {} is closed ({}); closed Work is not reviewed",
            run.id,
            closed.describe()
        );
    }
    anyhow::ensure!(
        run.outcome.lifecycle == LifecycleState::Finished
            && run.outcome.work_result == WorkResult::Ready
            && run
                .execution
                .as_ref()
                .is_none_or(|execution| execution.final_attempt_id.is_some()),
        "run {} has no delivered result to review; finish attached work or answer the pending question first",
        run.id
    );
    Ok((run, lock))
}

/// Re-enter review after a read-only inspector without resolving a new delivery.
/// The fresh revision is returned only if the original candidate is still pending.
pub fn refresh_review_target(state: &State, command: &ReviewCommand) -> Result<RunRecord> {
    let current = state.load_run(&command.run_id)?;
    let fresh = ReviewCommand {
        revision: current.state_revision,
        ..command.clone()
    };
    let (run, _lock) = review_target(state, &fresh)?;
    Ok(run)
}

pub fn review_diff(state: &State, command: &ReviewCommand) -> Result<String> {
    let (run, _lock) = review_target(state, command)?;
    // Bound display memory; the complete patch remains an artifact.
    let mut bytes = Vec::new();
    fs::File::open(&sole_candidate(&run)?.diff_path)?
        .take(256 * 1024)
        .read_to_end(&mut bytes)?;
    let mut patch = String::from_utf8_lossy(&bytes).into_owned();
    if patch.len() >= 256 * 1024 {
        patch.push_str("\n[Preview limit reached; complete patch is in Details.]\n");
    }
    if let Some(label) = last_seen_changes(&run) {
        patch.insert_str(0, &format!("{label}\n\n"));
    }
    Ok(patch)
}

/// The review screen's accept or reject. An accept that applied returns what
/// became of the merged checks.
pub fn review_delivery(
    state: &State,
    command: &ReviewCommand,
    accept: bool,
) -> Result<Option<MergedChecks>> {
    let (run, _lock) = review_target(state, command)?;
    let decision = if accept {
        ReviewDecision::Accept {
            despite_refresh: false,
        }
    } else {
        ReviewDecision::Reject
    };
    review_locked(state, run, decision, Vec::new(), None, true)
}

/// A human's decision about a delivered result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewDecision {
    /// Apply it; `despite_refresh` overrides an analysis-only REFRESH.
    Accept {
        despite_refresh: bool,
    },
    Reject,
}

/// `dispatch accept`. With no id, when two or more results here can land
/// together, the batch is proposed (`batch::offer`), and `expect` is a hex
/// prefix of its digest. Confirming the proposal is `accept --expect <batch
/// digest>`, run from the start. Off a terminal, naming neither a result
/// nor a digest decides nothing for one result either (`preview`).
/// Otherwise, as `accept_or_reject_latest`.
#[allow(clippy::too_many_arguments)]
pub async fn accept(
    state: &State,
    run_id: Option<&str>,
    source_path: &Path,
    despite_refresh: bool,
    reasons: Vec<String>,
    explanation: Option<String>,
    expect: Option<&str>,
    options: crate::presenter::Options,
) -> Result<()> {
    let mut expect = expect.map(str::to_owned);
    if run_id.is_none() && !despite_refresh {
        if expect.is_none()
            && let Some(eligible) = batch::eligible(state, source_path)?
        {
            match batch::offer(state, &eligible, options).await? {
                Some(digest) => expect = Some(digest),
                None => return Ok(()),
            }
        }
        if let Some(expected) = &expect
            && let Some(eligible) = batch::eligible(state, source_path)?
        {
            return batch::land(state, eligible, expected, reasons, explanation).await;
        }
    }
    if run_id.is_none() && expect.is_none() && !crate::presenter::suitable() {
        return preview(state, source_path);
    }
    accept_or_reject_latest(
        state,
        run_id,
        source_path,
        ReviewDecision::Accept { despite_refresh },
        reasons,
        explanation,
        expect.as_deref(),
    )
}

/// What an accept that names no result shows off a terminal instead of
/// deciding: the one result waiting for review, judged as accept would land
/// it alone (`batch::judged_alone`), and the command that lands it when it
/// can. When its verdict, or accept's refusal of a CONTINUE before landing
/// it, is why it cannot, the next step `check` and that refusal give. A
/// process that can type a command can also read the digest it needs, so
/// this only prevents an accident. Nothing is recorded.
fn preview(state: &State, source_path: &Path) -> Result<()> {
    let run = sole_awaiting_review(state, source_path, "accept")?;
    let (validity, reasons, accept) = batch::judged_alone(&run, None);
    println!("{}  {}", run.id, one_line(&run.task, 60));
    println!(
        "  Coherence: {}",
        validity.as_ref().map_or("not known now", |validity| {
            crate::coherence::verdict(validity.decision)
        })
    );
    for reason in &reasons {
        println!("  {}", one_line(reason, 200));
    }
    if let Some(command) = accept {
        bail!("nothing was decided: to land it, run {command}");
    }
    let instead = validity.filter(|validity| {
        validity.decision != Decision::Continue
            || apply::refused(&run, Some(validity.world_changed)).is_some()
    });
    match instead.map(|validity| review_step(state, &run, Some(&validity))) {
        Some((step, alternative)) => bail!(
            "it cannot land now, so nothing was decided. Next: {step}{}",
            alternative.map_or_else(String::new, |alternative| format!(" (or {alternative})"))
        ),
        None => bail!("it cannot land now, so nothing was decided"),
    }
}

/// `expect` (`accept --expect`) is a hex prefix of the Δ the person
/// reviewed: unless the frozen Δ's digest starts with it, nothing happens.
pub fn accept_or_reject_latest(
    state: &State,
    run_id: Option<&str>,
    source_path: &Path,
    decision: ReviewDecision,
    reasons: Vec<String>,
    explanation: Option<String>,
    expect: Option<&str>,
) -> Result<()> {
    let expected_run;
    let run_id = match expect {
        Some(expected) => {
            let run = match run_id {
                Some(run_id) => state.load_run(run_id)?,
                None => sole_awaiting_review(state, source_path, "accept")?,
            };
            // A finished run's Δ is frozen and never written again, so the
            // run accepted below has exactly the Δ compared here.
            anyhow::ensure!(
                run.outcome.lifecycle == LifecycleState::Finished,
                "Work {} is not finished, so it has no frozen Δ to compare with --expect; nothing was applied",
                run.id
            );
            let actual = delta_digest(&sole_candidate(&run)?.diff_path)?;
            anyhow::ensure!(
                actual.starts_with(expected),
                "the frozen Δ of {} is {}, not the expected Δ {expected}; nothing was applied",
                run.id,
                &actual[..expected.len().max(DIGEST_SHOWN)]
            );
            expected_run = run.id;
            Some(expected_run.as_str())
        }
        None => run_id,
    };
    decide(
        state,
        run_id,
        source_path,
        decision,
        reasons,
        explanation,
        false,
    )
    .map(|_| ())
}

/// `accept` or `reject`, the same decision wherever the person makes it.
/// `quiet` prints nothing, for `watch`, which words its own notice. An
/// accept that applied returns what became of the merged checks.
pub(crate) fn decide(
    state: &State,
    run_id: Option<&str>,
    source_path: &Path,
    decision: ReviewDecision,
    reasons: Vec<String>,
    explanation: Option<String>,
    quiet: bool,
) -> Result<Option<MergedChecks>> {
    let accept = matches!(decision, ReviewDecision::Accept { .. });
    let despite_refresh = matches!(
        decision,
        ReviewDecision::Accept {
            despite_refresh: true
        }
    );
    anyhow::ensure!(
        !despite_refresh
            || explanation
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty()),
        "--despite-refresh needs --explanation or --explanation-file: say why the work still holds"
    );
    let run = match run_id {
        Some(run_id) => state.load_run(run_id)?,
        None => sole_awaiting_review(state, source_path, if accept { "accept" } else { "reject" })?,
    };
    if !accept {
        ensure_rejectable(&run)?;
    }
    let command = ReviewCommand {
        run_id: run.id.clone(),
        candidate_id: sole_candidate(&run)?.id.clone(),
        revision: run.state_revision,
    };
    // One lock covers the review and the apply. A result may be reviewed
    // again (the latest revision stands), so this does not require a
    // pending review the way the interactive delivery does.
    let (run, _lock) = locked_delivery(state, &command, false, quiet, true)?;
    if !quiet && let Some(label) = last_seen_changes(&run) {
        println!("{label}");
    }
    let already_auto_applied = run.outcome.application == ApplicationState::Applied
        && run.outcome.applied_by == Some(AppliedBy::AutoApply);
    let merged = review_locked(state, run, decision, reasons, explanation, quiet)?;
    if !quiet {
        if accept {
            if already_auto_applied {
                println!("Result was already applied by auto-apply; your review is recorded.");
            }
        } else {
            println!("Result rejected. The source tree was not changed.");
            if already_auto_applied {
                println!("Rejection does not revert the source.");
            }
        }
    }
    Ok(merged)
}

/// Reject judges a delivered result. Unfinished attached Work has none: a
/// person who will not finish it closes it, which records no judgment.
pub(crate) fn ensure_rejectable(run: &RunRecord) -> Result<()> {
    if run.mode != RunMode::Attached || run.outcome.lifecycle != LifecycleState::Working {
        return Ok(());
    }
    bail!(
        "Work {id} is unfinished, with no result to reject; to stop tracking it, close it: dispatch close {id} --reason {}",
        if attach::workspace_gone(run) {
            "workspace-removed"
        } else {
            "unfinished"
        },
        id = run.id
    )
}

/// A finished, unapplied result: the only kind `check` and `refresh` act on.
fn ensure_unapplied_ready(run: &RunRecord, action: &str) -> Result<()> {
    anyhow::ensure!(
        crate::coherence::is_ready_unapplied(run),
        "run {} is not a ready, unapplied result; nothing to {action}",
        run.id
    );
    Ok(())
}

/// `dispatch check --merged`: the person's acknowledgement for this one
/// check, never recorded on the Work.
#[derive(Debug, Clone, Copy)]
pub struct MergedCheck {
    pub allow_unsafe_local: bool,
}

/// `dispatch check`: evaluate the run's sole candidate against the source as it
/// is now. Reads only; the verdict is printed, never stored. With `merged`,
/// also run `checks.verify` on the current source with the Work's Δ as of
/// now, in its private check workspace: nothing is applied and no verdict or review
/// changes; one event records the run. Nothing runs when the memo holds a
/// pass for that tree (one event records the reuse), or, as at accept, when
/// finished Work's source has not moved.
pub async fn check(
    state: &State,
    run_id: Option<&str>,
    source_path: &Path,
    json: bool,
    merged: Option<MergedCheck>,
) -> Result<()> {
    let run = match run_id {
        Some(run_id) => state.load_run(run_id)?,
        None => load_latest_for_source(state, source_path, true)?,
    };
    let unfinished = merged.is_some()
        && run.mode == RunMode::Attached
        && run.outcome.lifecycle == LifecycleState::Working;
    if !unfinished {
        ensure_unapplied_ready(&run, "check")?;
    }
    let candidate = sole_candidate(&run)?;
    let merged = match merged {
        Some(request) => Some(prepare_merged(state, &run, unfinished, request)?),
        None => None,
    };
    let patch = merged
        .as_ref()
        .map_or(&candidate.diff_path, |(_, _, patch)| patch);
    let validity = if unfinished {
        let world = crate::coherence::world::observe(
            &run.source_path,
            &run.baseline_path,
            &run.baseline_commit,
            &run.source_kind,
        )?;
        crate::coherence::evaluate(
            &world,
            &crate::coherence::WorkView {
                source: &run.source_path,
                delta_patch: patch,
                baseline: &run.baseline_path,
                baseline_commit: &run.baseline_commit,
            },
        )?
    } else {
        crate::coherence::shown_validity(&run, &candidate.label, None)?
    };
    let digest = delta_digest(patch)?;
    let landed_by = (validity.decision == Decision::Stop)
        .then(|| apply::landed_by(state, &run))
        .flatten();
    if !json {
        print_check(
            state,
            &run,
            &validity,
            landed_by.as_deref(),
            unfinished.then_some(patch),
        );
    }
    // A pass the memo holds runs nothing. Without one, accept's rule:
    // finished Work on a source that has not moved was checked on this very
    // tree when it finished, so nothing runs either.
    let ran = match &merged {
        Some((config, logs, patch)) => {
            let run_dir = state.run_dir(&run.id);
            let unmoved = !unfinished
                && matches!(
                    integration::checks_skipped(
                        &run,
                        &candidate.label,
                        &run_dir,
                        Some(validity.world_changed),
                    )?,
                    Some(ChecksSkipped::Unmoved { .. })
                );
            let ran = if unmoved {
                integration::reused(&run, patch, config, &run_dir)
            } else {
                integration::run_or_reuse(&run, patch, config, &run_dir, logs, None)
                    .await
                    .map(Some)
            };
            let (kind, mut payload) = match &ran {
                Ok(Some(ran)) => {
                    let (kind, payload) = ran.event("check", &digest);
                    (Some(kind), payload)
                }
                Ok(None) => (
                    None,
                    serde_json::json!({
                        "by": "check",
                        "delta_digest": digest,
                        "skipped": ChecksSkipped::unmoved(&run).to_string(),
                    }),
                ),
                Err(error) => (
                    Some("coherence.merged_checks"),
                    serde_json::json!({
                        "by": "check",
                        "delta_digest": digest,
                        "error": format!("{error:#}"),
                        "logs": logs,
                    }),
                ),
            };
            payload["patch"] = serde_json::json!(patch);
            if let Some(kind) = kind {
                record_observation(state, &run, kind, payload.clone())?;
            }
            Some((ran, payload))
        }
        None => None,
    };
    if json {
        let mut shown = serde_json::json!({
            "run_id": run.id,
            "validity": validity,
            "delta_digest": digest,
        });
        if let Some(removal) = run
            .attachment
            .as_ref()
            .and_then(|a| a.workspace_removed.as_ref())
        {
            shown["workspace_removed"] = serde_json::json!(removal);
        }
        if let Some(id) = &landed_by {
            shown["landed_by"] = serde_json::json!(id);
        }
        if let Some((_, payload)) = &ran {
            shown["merged_checks"] = payload.clone();
        }
        println!("{shown}");
    } else if let Some((ran, _)) = &ran {
        match ran {
            Ok(None) => println!("Merged checks: not run — {}", ChecksSkipped::unmoved(&run)),
            Ok(Some(MergedRun {
                source,
                reused: Some(entry),
                ..
            })) => println!(
                "Merged checks on the current source ({source}) with this Δ: {}; logs: {}",
                entry.describe(),
                entry.logs.display()
            ),
            Ok(Some(ran)) => {
                println!(
                    "Merged checks on the current source ({}) with this Δ: {}",
                    ran.source,
                    if ran.passed() {
                        "passed"
                    } else {
                        "did not pass"
                    }
                );
                for result in &ran.results {
                    println!("{}", check_line(result));
                }
            }
            Err(error) => println!("Merged checks: could not run — {error:#}"),
        }
        println!(
            "Nothing was applied and no verdict changed. accept checks again only if the source moves; a tree with a recorded pass is not checked again."
        );
    }
    if !json {
        println!("{}", digest_line(&digest));
    }
    anyhow::ensure!(
        ran.is_none_or(|(ran, _)| ran.is_ok_and(|ran| ran.is_none_or(|ran| ran.passed()))),
        "the merged checks did not pass for {}",
        run.id
    );
    Ok(())
}

/// What `check --merged` needs before anything runs, refusing first: the
/// run's frozen configuration, a new logs directory, and the Δ as of now.
/// Finished Work has its frozen Δ; for unfinished attached Work, the
/// workspace's change is captured now, as `finish` captures it, into the logs
/// directory, never over the live or frozen `delta.patch`.
fn prepare_merged(
    state: &State,
    run: &RunRecord,
    unfinished: bool,
    request: MergedCheck,
) -> Result<(Config, PathBuf, PathBuf)> {
    if let Some(closed) = &run.outcome.closed {
        bail!(
            "Work {} is closed ({}); closed Work is not accepted, so there is nothing to check",
            run.id,
            closed.describe()
        );
    }
    let run_dir = state.run_dir(&run.id);
    let config = crate::coherence::run_config(&run_dir)
        .context("the run's frozen configuration cannot be read")?;
    anyhow::ensure!(
        !config.checks.verify.is_empty(),
        "no checks are configured for {} (checks.verify is empty); nothing to run",
        run.id
    );
    // Never widen authority: the Work's own acknowledgement, standing consent
    // for exactly these commands, or the person's flag for this check alone.
    if config.execution.backend == "local"
        && !request.allow_unsafe_local
        && !run.environment.unsafe_local
        && !crate::consent::consented(state, &run.source_path, &config.checks.verify)
    {
        bail!(
            "check --merged runs checks.verify on the host; pass --allow-unsafe-local, or give this project standing consent for these checks with dispatch setup --checks"
        );
    }
    let logs = crate::coherence::integration::new_logs(&run_dir);
    let patch = if unfinished {
        anyhow::ensure!(
            run.attachment
                .as_ref()
                .is_none_or(|attachment| attachment.workspace_removed.is_none()),
            "the workspace of {} was removed; finish or close it first",
            run.id
        );
        fs::create_dir_all(&logs)
            .with_context(|| format!("failed to create {}", logs.display()))?;
        let patch = logs.join("delta-now.patch");
        source::collect_diff(
            &run.baseline_path,
            &sole_candidate(run)?.workspace_path,
            &patch,
        )?;
        patch
    } else {
        sole_candidate(run)?.diff_path.clone()
    };
    anyhow::ensure!(
        fs::metadata(&patch)?.len() > 0,
        "the Δ of {} is empty; there is nothing to check",
        run.id
    );
    Ok((config, logs, patch))
}

/// Record an event that observes `run` without changing it: the run's state
/// revision and outcome stay as they are.
fn record_observation(
    state: &State,
    run: &RunRecord,
    event_type: &str,
    payload: serde_json::Value,
) -> Result<()> {
    Database::open(state.db_path())?.record_event(&EventRecord {
        run_id: run.id.clone(),
        candidate_label: run
            .candidates
            .first()
            .map(|candidate| candidate.label.clone()),
        event_type: event_type.into(),
        timestamp: Utc::now(),
        payload,
        protocol_version: 1,
        generation: 1,
        actor: "orchestrator".into(),
        ..EventRecord::default()
    })?;
    // Loading projects the committed events into events.jsonl.
    state.load_run(&run.id)?;
    Ok(())
}

/// The SHA-256 of a patch's bytes, in hex: what identifies a Δ.
pub(crate) fn delta_digest(patch: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let bytes = fs::read(patch).with_context(|| format!("failed to read {}", patch.display()))?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

/// `Δ <first 12 hex>`.
pub(crate) fn digest_line(digest: &str) -> String {
    format!("Δ {}", &digest[..DIGEST_SHOWN])
}

const DIGEST_SHOWN: usize = 12;

/// The `check` verdict for `run`, as people read it. `unfinished` is the Δ
/// captured now for attached Work that is not finished.
fn print_check(
    state: &State,
    run: &RunRecord,
    validity: &crate::Validity,
    landed_by: Option<&str>,
    unfinished: Option<&Path>,
) {
    println!("Run {}", run.id);
    println!(
        "Coherence: {}",
        crate::coherence::verdict(validity.decision)
    );
    println!("Analysis: {}", snake_case(&validity.analysis));
    if let Some(label) = last_seen_changes(run) {
        println!("{label}");
    }
    println!("World changed files: {}", validity.changed_files);
    for reason in &validity.reasons {
        println!("  {}", reason_line(reason));
    }
    if let Some(id) = landed_by {
        println!("  already landed by run {id}");
    }
    if let Some(closed) = &run.outcome.closed {
        println!("Closed: {}; nothing to do", closed.describe());
        return;
    }
    if let Some(patch) = unfinished {
        println!(
            "Unfinished: its Δ as of now is at {}; dispatch finish {} freezes it",
            patch.display(),
            run.id
        );
        if validity.decision == Decision::Refresh
            && let Some(asked) = catchup::asked(state, run)
        {
            println!(
                "Next: {}",
                next_step(run, validity.decision, None, Some(&asked)).0
            );
        }
        return;
    }
    println!("At accept: {}", accept_scope(state, run, validity));
    match review_step(state, run, Some(validity)) {
        (step, Some(alternative)) => println!("Next: {step}  (or {alternative})"),
        (step, None) => println!("Next: {step}"),
    }
}

const REFRESH_MARKER: &str = "Context: this task was previously attempted against an earlier";

/// The task sent to the agent when a run is refreshed: the original text plus a
/// fixed addendum naming the earlier run and up to ten reasons it went stale.
/// An addendum from an earlier refresh is replaced, not stacked.
pub fn refresh_task(original: &str, old_id: &str, reasons: &[crate::Reason]) -> String {
    let base = original
        .split_once(&format!("\n\n{REFRESH_MARKER}"))
        .map_or(original, |(base, _)| base)
        .trim_end();
    let mut lines = reasons
        .iter()
        .take(10)
        .map(|reason| {
            reason
                .detail
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|detail| !detail.is_empty())
        .map(|detail| format!("- {detail}"))
        .collect::<Vec<_>>();
    if lines.is_empty() {
        lines.push("- files changed underneath the work".into());
    }
    format!(
        "{base}\n\n{REFRESH_MARKER} version of the repository (run {old_id}). The repository has changed since then:\n{}\nRe-inspect the current code before making changes; do not assume the earlier attempt's assumptions still hold.",
        lines.join("\n")
    )
}

pub struct RefreshOptions {
    pub allow_unsafe_local: bool,
    pub allow_forwarded_env: bool,
    pub config_path: Option<PathBuf>,
    pub output: RunOutputMode,
}

/// `dispatch refresh`: the request for a new run of the same task on the
/// current source. It repeats the original launch choices and authorizes the
/// new commands through `run_dispatch`; it never touches the old run.
pub fn refresh_request(
    state: &State,
    run_id: Option<&str>,
    source_path: &Path,
    options: RefreshOptions,
) -> Result<RunRequest> {
    let run = match run_id {
        Some(run_id) => state.load_run(run_id)?,
        None => load_latest_for_source(state, source_path, true)?,
    };
    anyhow::ensure!(
        run.mode != RunMode::Attached,
        "attached work has no Dispatch task to refresh; finish, reject or close it"
    );
    ensure_unapplied_ready(&run, "refresh")?;
    let mut missing = Vec::new();
    if !run.environment.forwarded_env.is_empty() && !options.allow_forwarded_env {
        missing.push("--allow-forwarded-env");
    }
    anyhow::ensure!(
        missing.is_empty(),
        "refresh launches new work and never inherits authority; pass {} again, as for the original run",
        missing.join(" and ")
    );
    let reasons = crate::coherence::live_validity(&run)
        .map(|validity| validity.reasons)
        .unwrap_or_default();
    // The same agent choice again; runs made before 0.4.1 without an explicit
    // choice redo the agent that produced their result.
    let goal = run.execution.as_ref();
    let agent = goal
        .and_then(|goal| goal.fixed_harness.clone())
        .or_else(|| {
            run.allocation
                .is_none()
                .then(|| run.candidates.first().map(|c| c.harness_id.clone()))
                .flatten()
        });
    Ok(RunRequest {
        source: run.source_path.clone(),
        task: refresh_task(&run.task, &run.id, &reasons),
        agent,
        model: goal.and_then(|goal| goal.fixed_model.clone()),
        effort: goal.and_then(|goal| goal.fixed_effort.clone()),
        config_path: options.config_path,
        backend: Some(run.environment.execution_backend.clone()),
        timeout_secs: Some(run.environment.timeout_secs),
        allow_unsafe_local: options.allow_unsafe_local,
        allow_forwarded_env: options.allow_forwarded_env,
        output: options.output,
        refreshed_from: Some(run.id.clone()),
        run_id: None,
        requested_by: None,
    })
}

/// A reason on one line: Git's multi-line complaints included.
fn line_reason(detail: &str) -> String {
    detail
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(60)
        .collect()
}

/// The Coherence line for a Ready run that carries a validity, else `None`.
/// One Work item as every list shows it: where it came from and what it
/// began against, the verdict and why, and where verification, review and
/// integration stand. Built from the run and the validity given (stored or
/// live); nothing is evaluated or written here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkLine {
    pub origin: &'static str,
    pub agent: String,
    pub s0: String,
    /// `CONTINUE`, `REFRESH`, `STOP`, `unmoved`, `not checked`, or
    /// `overridden` when a human applied it over a REFRESH.
    pub verdict: &'static str,
    pub reason: Option<String>,
    /// `working`, `question`, `idle` (discovered, no live session), `removed`
    /// or `lost` (its workspace is gone, with its exact or only its last-seen
    /// changes kept), `ready`, `blocked`, `applied`, `closed` (by a person,
    /// `dispatch close`) or `finished`.
    pub state: &'static str,
    /// Who applied it: `human` or `auto_apply`; `None` when not applied.
    pub applied_by: Option<&'static str>,
    pub verification: &'static str,
    /// `pending`, `accepted` or `rejected`; `None` before a result exists.
    pub review: Option<&'static str>,
}

pub(crate) fn work_line(run: &RunRecord, validity: Option<&crate::Validity>) -> WorkLine {
    let attached = run.mode == RunMode::Attached;
    let agent = run
        .candidates
        .first()
        .map(|candidate| candidate.harness_id.clone())
        .or_else(|| run.attachment.as_ref().and_then(|a| a.agent.clone()))
        .or_else(|| run.execution.as_ref().and_then(|e| e.fixed_harness.clone()))
        .or_else(|| run.allocation.as_ref().map(|a| a.selected.harness.clone()))
        .unwrap_or_else(|| if attached { "external" } else { "unknown" }.into());
    let short = |commit: &str| commit.chars().take(8).collect::<String>();
    let s0 = match run.attachment.as_ref().map(|a| &a.provenance) {
        Some(crate::BaselineProvenance::GitMergeBase { commit }) => {
            format!("merge-base {} (full)", short(commit))
        }
        Some(crate::BaselineProvenance::SnapshotAtAttach) => "snapshot at attach (partial)".into(),
        Some(crate::BaselineProvenance::WorkspaceAtStart { commit }) => {
            format!("workspace at start {}", short(commit))
        }
        Some(crate::BaselineProvenance::Discovered { commit }) => {
            format!("merge-base {} (full; found by Dispatch)", short(commit))
        }
        // Native S0 is the project as it was, named by its commit when it has
        // one; Dispatch's own baseline commit means nothing to the reader.
        None => run.source_git_head.as_deref().map_or_else(
            || "directory snapshot".to_owned(),
            |head| format!("snapshot at {}", short(head)),
        ),
    };
    // Where S0 is now, once it moved, as `explain`'s S0 line says it.
    let s0 = match run.baseline_history.last() {
        Some(moved) => format!(
            "commit {} (moved from {})",
            short(&moved.moved_to),
            short(&moved.commit)
        ),
        None => s0,
    };
    let overridden = run
        .coherence
        .as_ref()
        .and_then(|record| record.overridden.as_ref())
        .filter(|_| run.outcome.application == ApplicationState::Applied);
    let (verdict, reason) = match validity {
        _ if overridden.is_some() => (
            "overridden",
            overridden
                .and_then(|v| v.reasons.first())
                .map(|r| line_reason(&r.detail)),
        ),
        // Applied with no stored verdict: accept found the source unmoved.
        None if run.outcome.application == ApplicationState::Applied => ("unmoved", None),
        None => ("not checked", None),
        Some(v) if v.decision == Decision::Continue && !v.world_changed => ("unmoved", None),
        Some(v) => (
            crate::coherence::verdict(v.decision),
            v.reasons.first().map(|r| line_reason(&r.detail)),
        ),
    };
    let attachment = run.attachment.as_ref();
    let removal = attachment.and_then(|attachment| attachment.workspace_removed.as_ref());
    let state = if run.outcome.waiting_on == WaitingOn::Human {
        "question"
    } else if run.outcome.lifecycle != LifecycleState::Finished {
        match removal {
            // Waiting for a person to finish or close it.
            Some(removal) if removal.exact => "removed",
            Some(_) => "lost",
            // Discovered work with no session open right now.
            None if attachment
                .and_then(|attachment| attachment.sessions.last())
                .is_some_and(|session| session.ended_at.is_some()) =>
            {
                "idle"
            }
            None => "working",
        }
    } else if run.outcome.closed.is_some() {
        "closed"
    } else {
        match run.outcome.application {
            ApplicationState::Applied => "applied",
            ApplicationState::BlockedBySourceDrift | ApplicationState::Failed => "blocked",
            ApplicationState::HeldForReview if run.outcome.review == ReviewState::Rejected => {
                "rejected"
            }
            // Automatic application held it: an edited file changed.
            ApplicationState::HeldForReview => "held",
            ApplicationState::NotApplied if run.outcome.work_result != WorkResult::Ready => {
                "finished"
            }
            ApplicationState::NotApplied if run.outcome.review == ReviewState::Rejected => {
                "rejected"
            }
            ApplicationState::NotApplied
                if validity.is_some_and(|v| v.decision != Decision::Continue) =>
            {
                "blocked"
            }
            ApplicationState::NotApplied => "ready",
        }
    };
    let verification = match run.outcome.verification {
        VerificationState::NotConfigured => "no checks",
        VerificationState::NotRun => "checks not run",
        VerificationState::Passed => "checks passed",
        VerificationState::Failed => "checks failed",
        VerificationState::Inconclusive => "checks inconclusive",
    };
    let review = match run.outcome.review {
        ReviewState::Accepted => Some("accepted"),
        ReviewState::Rejected => Some("rejected"),
        _ if run.outcome.closed.is_some() => None,
        _ if run.outcome.work_result == WorkResult::Ready => Some("pending"),
        _ => None,
    };
    let applied_by = match run.outcome.applied_by {
        _ if run.outcome.application != ApplicationState::Applied => None,
        Some(AppliedBy::AutoApply) => Some("auto_apply"),
        _ => Some("human"),
    };
    let origin = match attachment {
        None => "native",
        Some(attachment) if attachment.workspace_owner == crate::WorkspaceOwner::Dispatch => {
            "isolated"
        }
        Some(attachment)
            if !attachment.sessions.is_empty()
                || matches!(
                    attachment.provenance,
                    crate::BaselineProvenance::Discovered { .. }
                ) =>
        {
            "discovered"
        }
        Some(_) => "attached",
    };
    let reason = match (reason, last_seen_changes(run)) {
        (Some(reason), Some(label)) => Some(format!("{reason}; {label}")),
        (reason, label) => reason.or(label),
    };
    WorkLine {
        origin,
        agent,
        s0,
        verdict,
        reason,
        state,
        applied_by,
        verification,
        review,
    }
}

impl std::fmt::Display for WorkLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {} · S0 {} · {}",
            self.origin, self.agent, self.s0, self.verdict
        )?;
        if let Some(reason) = &self.reason {
            write!(f, ": {reason}")?;
        }
        match self.applied_by {
            Some("auto_apply") => write!(f, " · applied by auto-apply")?,
            _ => write!(f, " · {}", self.state)?,
        }
        write!(f, " · {}", self.verification)?;
        if let Some(review) = self.review {
            write!(f, " · review {review}")?;
        }
        Ok(())
    }
}

fn coherence_line(run: &RunRecord) -> Option<String> {
    let validity = run.coherence.as_ref()?.validity.as_ref()?;
    (run.outcome.work_result == WorkResult::Ready)
        .then(|| crate::presenter::coherence_text(validity))
}

fn snake_case<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn reason_line(reason: &crate::Reason) -> String {
    let detail = reason
        .detail
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    format!("{}: {detail}", snake_case(&reason.code))
}

/// Wall-clock seconds the candidate's attempts ran after `invalid_at`, and in
/// total, from attempt timestamps only. `None` when no attempt has a duration.
fn agent_seconds_after(run: &RunRecord, invalid_at: chrono::DateTime<Utc>) -> Option<(i64, i64)> {
    let candidate = sole_candidate(run).ok()?;
    let (mut after, mut total) = (0, 0);
    for attempt in run
        .attempts
        .iter()
        .filter(|attempt| attempt.candidate_id == candidate.id)
    {
        let end = attempt.completed_at?;
        total += (end - attempt.started_at).num_seconds().max(0);
        after += (end - attempt.started_at.max(invalid_at))
            .num_seconds()
            .max(0);
    }
    (total > 0).then_some((after, total))
}

fn minutes_seconds(seconds: i64) -> String {
    format!("{}m{}s", seconds / 60, seconds % 60)
}

/// How long Dispatch has tracked attached Work: since it was attached.
pub(crate) fn tracked_for(attachment: &crate::AttachmentRecord) -> String {
    elapsed((Utc::now() - attachment.attached_at).num_seconds())
}

/// A time span in its two largest units: `45s`, `12m`, `3h05m`, `2d4h`.
fn elapsed(seconds: i64) -> String {
    match seconds.max(0) {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86400 => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
        s => format!("{}d{}h", s / 86400, s % 86400 / 3600),
    }
}

/// `agent running (pid N)` while the agent process recorded on the Work is
/// that exact process, alive. Nothing otherwise: an ended session says so
/// through the sessions its runtime recorded.
pub(crate) fn agent_running(attachment: &crate::AttachmentRecord) -> Option<String> {
    let process = attachment.agent_process.as_ref()?;
    (crate::process::identity_state(process) == crate::process::IdentityState::ExactLive)
        .then(|| format!("agent running (pid {})", process.pid))
}

/// Print the Coherence section when the run has coherence data (a moved world
/// or a lineage); returns whether anything was printed.
fn print_coherence_details(run: &RunRecord) -> bool {
    let Some(record) = &run.coherence else {
        return false;
    };
    let moved = record
        .validity
        .as_ref()
        .filter(|v| v.world_changed || v.decision != Decision::Continue);
    if moved.is_none() && record.refreshed_from.is_none() {
        return false;
    }
    println!("\nCoherence");
    if let Some(validity) = moved {
        println!(
            "  decision: {}",
            crate::coherence::verdict(validity.decision)
        );
        println!("  analysis: {}", snake_case(&validity.analysis));
        println!(
            "  world changed: {} ({} file(s))",
            if validity.world_changed { "yes" } else { "no" },
            validity.changed_files
        );
        for reason in validity.reasons.iter().take(10) {
            println!("  reason: {}", reason_line(reason));
        }
    }
    if let Some(at) = record.first_invalid_at {
        println!("  first invalid at: {}", at.to_rfc3339());
        if let Some((after, total)) = agent_seconds_after(run, at) {
            println!(
                "  Agent time after the work became invalid: {} of {} ({}%)",
                minutes_seconds(after),
                minutes_seconds(total),
                after * 100 / total
            );
        }
    }
    if let Some(old) = &record.refreshed_from {
        println!("  refreshed from: {old}");
    }
    true
}

pub fn explain(state: &State, run_id: Option<&str>, source_path: &Path) -> Result<()> {
    let run = match run_id {
        Some(run_id) => state.load_run(run_id)?,
        None => load_latest_for_source(state, source_path, true)?,
    };
    // Display only: the live verdict is never written back.
    let run = crate::coherence::with_live_validity(&run);
    println!("Run {}\n", run.id);
    if run.mode == RunMode::Attached {
        // Attached work was neither selected nor allocated by Dispatch: there
        // is no selection to explain, only where its S0 came from and whether
        // the work still holds against the root.
        print_attachment_details(&run);
        if !print_coherence_details(&run)
            && let Some(validity) = run.coherence.as_ref().and_then(|r| r.validity.as_ref())
        {
            println!("\n{}", crate::presenter::coherence_text(validity));
        }
        return Ok(());
    }
    let selection = explain_selection(&run);
    let coherence = print_coherence_details(&run);
    match selection {
        Err(error) if coherence => {
            println!("\n{error}");
            Ok(())
        }
        other => other,
    }
}

/// The attachment record as `explain` shows it: provenance and confidence of
/// S0 (the honesty rule for work Dispatch did not launch), who owns it, and
/// what it is allowed to do.
/// Where attached Work happens and what became of the place, for `status`
/// and `explain`: the recovery facts live on the run, not in a list. While
/// the Work is unfinished, what a person can do next, naming it.
fn workspace_details(run: &RunRecord, attachment: &crate::AttachmentRecord) -> Vec<String> {
    let id = &run.id;
    let unfinished = run.outcome.lifecycle == LifecycleState::Working;
    let mut lines = vec![format!("  workspace: {}", attachment.workspace.display())];
    lines.push(format!(
        "  made by: {}",
        match attachment.workspace_owner {
            crate::WorkspaceOwner::User => "you",
            crate::WorkspaceOwner::Runtime => "the agent's runtime",
            crate::WorkspaceOwner::Dispatch => "Dispatch",
        }
    ));
    if let Some(made) = &attachment.managed {
        lines.push(match (made.removed, &made.branch) {
            (true, _) => "  released: the work was applied".to_owned(),
            (false, Some(branch)) => format!("  branch: {branch}; kept until the work is applied"),
            (false, None) => "  a private copy; kept until the work is applied".to_owned(),
        });
    }
    if let Some(last) = attachment.sessions.last() {
        lines.push(format!(
            "  sessions: {} ({} {}, {})",
            attachment.sessions.len(),
            last.provider,
            last.session_id,
            if last.ended_at.is_some() {
                "ended"
            } else {
                "open"
            }
        ));
    }
    if unfinished && let Some(running) = agent_running(attachment) {
        lines.push(format!("  {running}"));
    }
    let close = format!("dispatch close {id} --reason");
    if let Some(removal) = &attachment.workspace_removed {
        lines.push(format!(
            "  removed {}: {}",
            removal.at.format("%Y-%m-%d %H:%M UTC"),
            match (removal.exact, unfinished) {
                (true, true) => format!(
                    "its exact changes are kept; finish it (dispatch finish {id}) or close it ({close} workspace-removed)"
                ),
                (true, false) => "its exact changes were kept".into(),
                (false, true) if last_seen_patch(run).is_some() => format!(
                    "only the changes last seen were kept; finish them yourself (dispatch finish {id}) or close it ({close} workspace-removed)"
                ),
                (false, true) => format!("nothing was kept; it cannot be finished; close it: {close} workspace-removed"),
                (false, false) => "its worktree is gone".into(),
            }
        ));
        if let Some(label) = last_seen_changes(run) {
            lines.push(format!("  {label}"));
        }
    } else if unfinished
        && attachment
            .sessions
            .last()
            .is_some_and(|session| session.ended_at.is_some())
    {
        let resume = start_in(attachment).unwrap_or_else(|| "resume it".into());
        lines.push(format!(
            "  session ended — finish to freeze its changes (dispatch finish {id}), or {resume}; or close it: {close} unfinished"
        ));
    } else if unfinished && let Some(runtime) = discovery::unobserved(attachment) {
        lines.push(format!(
            "  the end of a {} session is not observable — when it is done, finish to freeze its changes (dispatch finish {id}); or close it: {close} unfinished",
            runtime.name
        ));
    }
    let mut start = source_at_start(attachment).into_iter();
    if let Some(first) = start.next() {
        lines.push(format!("  source at start: {first}"));
        lines.extend(start.map(|line| format!("    {line}")));
    }
    lines
}

/// The retained last-seen Δ, if it contains changes. Never substitute a live
/// patch or a removal timestamp for evidence the owner did not keep.
pub(crate) fn last_seen_patch(run: &RunRecord) -> Option<PathBuf> {
    let removal = run.attachment.as_ref()?.workspace_removed.as_ref()?;
    if removal.exact {
        return None;
    }
    let patch = run
        .candidates
        .first()?
        .diff_path
        .parent()?
        .join("delta-last-seen.patch");
    fs::metadata(&patch)
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
        .then_some(patch)
}

pub(crate) fn last_seen_changes(run: &RunRecord) -> Option<String> {
    let removal = run.attachment.as_ref()?.workspace_removed.as_ref()?;
    if removal.exact {
        return None;
    }
    if last_seen_patch(run).is_none() {
        return Some("The worktree is gone; nothing was kept.".into());
    }
    let when = removal.last_seen_at.map_or_else(
        || "at an unknown time (older record)".into(),
        |at| at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
    );
    Some(format!(
        "Changes last seen {when}. Changes made after that time are not included; Dispatch cannot say whether there were any."
    ))
}

/// How the integration source compared with the Work's S0 when it began, as
/// observed then: what differed, and the advice for it
/// (`runtime::start_advice`). Empty when there was nothing to observe.
pub(crate) fn source_at_start(attachment: &crate::AttachmentRecord) -> Vec<String> {
    let observation = match &attachment.source_at_start {
        None => return Vec::new(),
        Some(crate::SourceAtStart::NotObserved) => return vec!["not observed".into()],
        Some(crate::SourceAtStart::Observed(observation)) => observation,
    };
    let when = observation.at.format("%Y-%m-%d %H:%M UTC");
    let head = observation
        .source_head
        .as_deref()
        .map(|head| format!(", source HEAD {}", &head[..head.len().min(8)]))
        .unwrap_or_default();
    if observation.differing == 0 {
        return vec![format!("the same as its S0 (observed {when}{head})")];
    }
    let mut paths: Vec<String> = observation
        .paths
        .iter()
        .take(3)
        .map(|path| match &path.applied_work {
            Some(work) => format!("{} (in applied Work {work})", path.path),
            None => path.path.clone(),
        })
        .collect();
    if observation.differing > paths.len() {
        paths.push(format!("{} more", observation.differing - paths.len()));
    }
    let mut lines = vec![format!(
        "differed from its S0 at {} path{} (observed {when}{head}): {}",
        observation.differing,
        if observation.differing == 1 { "" } else { "s" },
        paths.join(", ")
    )];
    lines.extend(
        crate::runtime::start_advice(attachment)
            .iter()
            .map(|line| line.to_string()),
    );
    lines
}

/// What `explain` says of S0: where it began and each move since.
pub(crate) fn s0_lines(run: &RunRecord, attachment: &crate::AttachmentRecord) -> Vec<String> {
    let began = match &attachment.provenance {
        crate::BaselineProvenance::GitMergeBase { commit } => {
            format!("commit {commit} (merge base with the root)")
        }
        crate::BaselineProvenance::SnapshotAtAttach => {
            "snapshot of the workspace at attach; earlier edits are not attributed".into()
        }
        crate::BaselineProvenance::WorkspaceAtStart { commit } => {
            format!("the workspace as it was when the work began ({commit})")
        }
        crate::BaselineProvenance::Discovered { commit } => format!(
            "commit {commit} (merge base with the root; found by Dispatch, the worktree appeared while the project was watched)"
        ),
    };
    // The current S0 first, then each it moved from.
    let mut lines = Vec::new();
    let mut label = "S0";
    for moved in run.baseline_history.iter().rev() {
        let why = match moved.landed_run {
            _ if moved.back => "the workspace's HEAD no longer has it",
            Some(_) => "the workspace merged the recorded source",
            None => "the workspace merged the root's HEAD",
        };
        lines.push(format!(
            "{label}: commit {} (moved from {} at {}: {why})",
            moved.moved_to,
            moved.commit,
            moved.moved_at.format("%Y-%m-%d %H:%M UTC")
        ));
        label = "S0 before";
    }
    lines.push(format!("{label}: {began}"));
    lines
}

fn print_attachment_details(run: &RunRecord) {
    let Some(attachment) = &run.attachment else {
        return;
    };
    println!("Attached work");
    for line in workspace_details(run, attachment) {
        println!("{line}");
    }
    println!("  root: {}", attachment.integration_root.display());
    for line in s0_lines(run, attachment) {
        println!("  {line}");
    }
    println!("  confidence: {}", snake_case(&attachment.confidence));
    println!(
        "  agent: {}",
        attachment.agent.as_deref().unwrap_or("external")
    );
    println!("  owner: {}", snake_case(&attachment.owner_state));
    let capabilities = &attachment.capabilities;
    println!(
        "  may: observe={} signal={} control={} integrate={}",
        capabilities.observe, capabilities.signal, capabilities.control, capabilities.integrate
    );
    if let Some(reason) = &attachment.finish_reason {
        println!("  finished: {}", snake_case(reason));
    }
}

fn explain_selection(run: &RunRecord) -> Result<()> {
    if let Some(decision) = &run.allocation {
        print_allocation_details(decision);
        return Ok(());
    }
    if let Some(agent) = run
        .execution
        .as_ref()
        .and_then(|goal| goal.fixed_harness.as_deref())
    {
        println!(
            "Agent\n  {}\n\nSelection\n  Chosen explicitly with --agent",
            harness_name(agent)
        );
        return Ok(());
    }
    bail!("this run has no single-agent selection to explain")
}

fn print_allocation_details(decision: &AllocationDecision) {
    println!("Selected resource");
    println!("  provider: {}", decision.selected.provider);
    println!("  funding source: {}", decision.selected.funding_source);
    println!("  harness: {}", decision.selected.harness);
    println!("  requested model: {}", decision.selected.requested_model);
    println!("  resolved model: {}", decision.selected.resolved_model);
    println!(
        "  effort: {}",
        decision.selected.effort.as_deref().unwrap_or("default")
    );
    println!("  service mode: {}", decision.selected.service_mode);
    println!("  runtime: {}", decision.selected.runtime);
    println!(
        "  profile no-overage assertion: {}",
        decision.selected.no_overage_verified
    );
    println!("\nSelection reason\n  {}", decision.reason);
    println!("Capability provenance\n  {}", decision.capability.source);
    println!("\nConfigured profiles");
    for alternative in &decision.alternatives {
        println!(
            "  {} / {} / {}: {}",
            alternative.choice.harness,
            alternative.choice.requested_model,
            alternative.choice.effort.as_deref().unwrap_or("default"),
            alternative
                .exclusion
                .as_deref()
                .unwrap_or("eligible and selected")
        );
    }
}

/// On accept apply a delivered result, then record the human review, for
/// every kind of work; a reject only records the review. The review is a
/// revision (reasons and explanation verbatim), `outcome.review` and a
/// `review.accepted|rejected` event. The caller holds the run lock from
/// `locked_delivery`, so the apply and the review judge the same revision.
/// An accept that applied returns what became of the merged checks.
fn review_locked(
    state: &State,
    mut run: RunRecord,
    decision: ReviewDecision,
    reasons: Vec<String>,
    explanation: Option<String>,
    quiet: bool,
) -> Result<Option<MergedChecks>> {
    let (accept, despite_refresh) = match decision {
        ReviewDecision::Accept { despite_refresh } => (true, despite_refresh),
        ReviewDecision::Reject => (false, false),
    };
    // A run already applied by the auto-apply policy only has its human
    // review recorded here; applying again would be a second, redundant
    // application and rejection must never revert the source.
    let already_auto_applied = run.outcome.application == ApplicationState::Applied
        && run.outcome.applied_by == Some(AppliedBy::AutoApply);
    let reasons = normalize_reasons(reasons)?;
    let mut merged = None;
    // An accept is recorded only once the work has landed. When coherence or
    // the apply refuses it, the refusal is recorded, except one for the
    // Work's own checks, which records nothing; either way the review stays
    // pending: no human acceptance of work that never reached the source.
    if accept && !already_auto_applied {
        let id = run.id.clone();
        let (overridden, checks) =
            apply::apply_locked(state, run, quiet, ApplyAuthority::Human, despite_refresh)?;
        merged = Some(checks);
        let database = Database::open(state.db_path())?;
        run = database
            .committed_run_projection(&id)?
            .context("applied run has no committed projection")?;
        // The override is evidence in its own right: which verdict a human
        // set aside, and why.
        if let Some(overridden) = overridden {
            persist_event(
                state,
                &database,
                EventRecord {
                    run_id: run.id.clone(),
                    candidate_label: run
                        .candidates
                        .first()
                        .map(|candidate| candidate.label.clone()),
                    event_type: "coherence.overridden".into(),
                    timestamp: Utc::now(),
                    payload: serde_json::json!({
                        "coherence": overridden,
                        "explanation": explanation,
                    }),
                    ..EventRecord::default()
                },
                &mut run,
            )?;
            if !quiet {
                println!(
                    "Applied over REFRESH on your explanation; the checks passed on the merged tree."
                );
            }
        }
    }
    let revision = record_review(state, &mut run, accept, reasons, explanation, None)?;
    if !quiet {
        println!("Review recorded (revision {revision}).");
        if let Some(attachment) = run.attachment.as_ref().filter(|attachment| {
            attachment
                .managed
                .as_ref()
                .is_some_and(|made| !made.removed)
        }) && run.outcome.review == ReviewState::Rejected
        {
            println!(
                "The workspace Dispatch made for it is kept at {}.",
                attachment.workspace.display()
            );
        }
    }
    Ok(merged)
}

/// Record a person's review of `run`: a feedback revision (`reasons`, already
/// normalized, and `explanation` verbatim), `outcome.review`, and
/// `review.accepted` or `review.rejected` with the Δ digest and, for Work
/// that landed in a batch, the batch's digest. Returns the revision.
fn record_review(
    state: &State,
    run: &mut RunRecord,
    accept: bool,
    reasons: Vec<String>,
    explanation: Option<String>,
    batch: Option<&str>,
) -> Result<u32> {
    let outcome = if accept {
        ReviewOutcome::Accepted
    } else {
        ReviewOutcome::Rejected
    };
    let mut database = Database::open(state.db_path())?;
    let feedback = database.save_goal_feedback(&run.id, outcome, reasons, explanation)?;
    run.outcome.review = if accept {
        ReviewState::Accepted
    } else {
        ReviewState::Rejected
    };
    let mut payload = serde_json::json!({
        "feedback_revision": feedback.revision,
        "delta_digest": sole_candidate(run)
            .ok()
            .and_then(|candidate| delta_digest(&candidate.diff_path).ok()),
    });
    if let Some(batch) = batch {
        payload["batch"] = serde_json::json!(batch);
    }
    persist_event(
        state,
        &database,
        EventRecord {
            run_id: run.id.clone(),
            candidate_label: run
                .candidates
                .first()
                .map(|candidate| candidate.label.clone()),
            event_type: if accept {
                "review.accepted"
            } else {
                "review.rejected"
            }
            .into(),
            timestamp: feedback.created_at,
            payload,
            ..EventRecord::default()
        },
        run,
    )?;
    Ok(feedback.revision)
}

pub fn read_verbatim(path: &Path) -> Result<String> {
    if path == Path::new("-") {
        let mut value = String::new();
        io::stdin().read_to_string(&mut value)?;
        return Ok(value);
    }
    fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))
}

fn normalize_reasons(reasons: Vec<String>) -> Result<Vec<String>> {
    let mut output = Vec::new();
    for reason in reasons {
        let reason = reason.trim().to_lowercase();
        if !EVALUATION_REASONS.contains(&reason.as_str()) {
            bail!(
                "unknown structured reason: {reason:?}\nvalid reasons: {}",
                EVALUATION_REASONS.join(", ")
            );
        }
        if !output.contains(&reason) {
            output.push(reason);
        }
    }
    Ok(output)
}

fn find_candidate<'a>(run: &'a RunRecord, value: &str) -> Result<&'a CandidateRecord> {
    run.candidates
        .iter()
        .find(|candidate| {
            candidate.label.eq_ignore_ascii_case(value) || candidate.id.eq_ignore_ascii_case(value)
        })
        .with_context(|| format!("run {} has no candidate {value}", run.id))
}

fn sole_candidate(run: &RunRecord) -> Result<&CandidateRecord> {
    let [candidate] = run.candidates.as_slice() else {
        bail!("run {} does not have exactly one result", run.id);
    };
    Ok(candidate)
}

fn load_latest_for_source(state: &State, source_path: &Path, single: bool) -> Result<RunRecord> {
    let source_path = source::resolve_source(Some(source_path))?;
    latest_for_source(state, &source_path, single)?
        .with_context(|| format!("no Dispatch runs for {}", source_path.display()))
}

/// The latest run for `source_path`, already resolved; `None` without one.
fn latest_for_source(state: &State, source_path: &Path, single: bool) -> Result<Option<RunRecord>> {
    for path in state.list_metadata_paths()? {
        let projected: RunRecord = serde_json::from_slice(&fs::read(&path)?)
            .with_context(|| format!("invalid metadata at {}", path.display()))?;
        let run = state.load_run(&projected.id)?;
        if run.source_path == source_path && (!single || run.candidates.len() == 1) {
            return Ok(Some(run));
        }
    }
    Ok(None)
}

/// A finished result with one candidate, Dispatch's or attached, waiting for
/// review (`awaits_review`): what an ID-less `accept` or `reject` decides.
/// A result a session reopened waits no more, though it is not closed yet
/// (`attach::reopened`).
fn waits_for_decision(state: &State, run: &RunRecord) -> bool {
    run.outcome.lifecycle == LifecycleState::Finished
        && run.candidates.len() == 1
        && (run.allocation.is_some() || run.execution.is_some() || run.mode == RunMode::Attached)
        && awaits_review(run)
        && !attach::reopened(state, &run.id)
}

/// The result an ID-less `accept` or `reject` (`command`) decides: the only
/// one for this source waiting for review (`waits_for_decision`). With none, or
/// several, nothing is decided, and the refusal names each result with its
/// command, and the Work still in progress, which does not count.
fn sole_awaiting_review(state: &State, source_path: &Path, command: &str) -> Result<RunRecord> {
    let source_path = source::resolve_source(Some(source_path))?;
    let mut waiting = Vec::new();
    let mut working = Vec::new();
    for path in state.list_metadata_paths()? {
        let projected: RunRecord = serde_json::from_slice(&fs::read(&path)?)
            .with_context(|| format!("invalid metadata at {}", path.display()))?;
        if projected.source_path != source_path {
            continue;
        }
        let run = state.load_run(&projected.id)?;
        if run.outcome.lifecycle != LifecycleState::Finished {
            working.push(run);
        } else if waits_for_decision(state, &run) {
            waiting.push(run);
        }
    }
    if waiting.len() == 1 {
        return Ok(waiting.remove(0));
    }
    let mut message = match waiting.len() {
        0 => format!("no result waits for review for {}", source_path.display()),
        count => format!(
            "{count} results wait for review for {}; nothing was decided. Name the one you mean:",
            source_path.display()
        ),
    };
    for run in &waiting {
        message.push_str(&format!(
            "\n  dispatch {command} {}  ({})",
            run.id,
            one_line(&run.task, 60)
        ));
    }
    if !working.is_empty() {
        message.push_str("\nStill in progress, not counted:");
        for run in &working {
            message.push_str(&format!("\n  {}  ({})", run.id, one_line(&run.task, 60)));
        }
    }
    bail!(message)
}

fn print_run_header(run: &RunRecord) {
    println!("RUN {}", run.id);
    let validity = run.coherence.as_ref().and_then(|c| c.validity.as_ref());
    println!("Status           {}", work_line(run, validity).state);
    if let Some(closed) = &run.outcome.closed {
        println!("Closed           {}", closed.describe());
        if let Some(explanation) = &closed.explanation {
            println!("                 {}", one_line(explanation, 100));
        }
    }
    println!("Source           {}", run.source_path.display());
    println!("Source type      {}", run.source_kind.as_str());
    println!("Baseline         {}", run.baseline_commit);
    if let Some(decision) = &run.allocation {
        println!();
        print_allocation_decision(decision);
    }
}

/// Each candidate's record. Attached Work in progress has delivered nothing
/// yet: its runtime is unknown, and its files are the project owner's live
/// count (`files_now`) or unknown, never the unset zeros.
fn print_candidates(run: &RunRecord, files_now: Option<usize>) {
    if run.candidates.is_empty() {
        println!("No candidates recorded.");
        return;
    }
    let in_progress =
        run.mode == RunMode::Attached && run.outcome.lifecycle != LifecycleState::Finished;
    for candidate in &run.candidates {
        println!("Candidate {} ({})", candidate.label, candidate.harness_id);
        println!("  Status          {}", candidate.status.as_str());
        println!("  Verification    {}", verification_summary(candidate));
        if in_progress {
            println!("  Runtime         unknown");
            if let Some(tracked) = run.attachment.as_ref().map(tracked_for) {
                println!("  Tracked         for {tracked}");
            }
        } else {
            println!(
                "  Runtime         {}",
                format_duration(candidate.duration_ms)
            );
        }
        println!(
            "  Cost            {}",
            candidate
                .cost_usd
                .map_or_else(|| "unknown".into(), |v| format!("${v:.4}"))
        );
        println!(
            "  Task tokens     {}",
            candidate
                .tokens
                .map_or_else(|| "unknown".into(), |v| v.to_string())
        );
        println!(
            "  Token basis     {}",
            candidate.token_semantics.as_deref().unwrap_or("unknown")
        );
        if in_progress {
            println!(
                "  Files changed   {}",
                files_now.map_or_else(|| "unknown".into(), |files| format!("{files} now"))
            );
        } else {
            println!("  Files changed   {}", candidate.diff_stats.files_changed);
            println!(
                "  Diff             +{} / -{}",
                candidate.diff_stats.lines_added, candidate.diff_stats.lines_removed
            );
        }
        if let Some(error) = &candidate.error {
            println!("  Error           {}", one_line(error, 100));
        }
        println!();
    }
}

fn print_checks(checks: &[crate::CheckResult]) {
    if checks.is_empty() {
        println!("  none configured");
        return;
    }
    for check in checks {
        println!(
            "  {:<8} {:<8} {:>8}  {}",
            format!("{:?}", check.phase).to_lowercase(),
            format!("{:?}", check.status).to_uppercase(),
            format_duration(check.duration_ms),
            check.command
        );
        println!("    stdout {}", check.stdout_path.display());
        println!("    stderr {}", check.stderr_path.display());
    }
}

/// One check's result on one line: the command, whether it passed, its exit
/// code, how long it took, and its logs (`<stem>.{stdout,stderr}.log`).
/// Test-runner counts are not parsed.
pub(crate) fn check_line(check: &crate::CheckResult) -> String {
    let stdout = check.stdout_path.display().to_string();
    let logs = stdout.strip_suffix(".stdout.log").map_or_else(
        || stdout.clone(),
        |stem| format!("{stem}.{{stdout,stderr}}.log"),
    );
    format!(
        "  {:<9} exit {:<4} {:>7}  {}  logs: {logs}",
        match check.status {
            CheckStatus::Passed => "PASS",
            CheckStatus::Failed => "FAIL",
            CheckStatus::TimedOut => "TIMED OUT",
            CheckStatus::NotRun => "NOT RUN",
        },
        check
            .exit_code
            .map_or_else(|| "none".to_owned(), |code| code.to_string()),
        format_duration(check.duration_ms),
        one_line(&check.command, 120),
    )
}

fn print_diff_stats(candidate: &CandidateRecord) {
    println!("Files changed: {}", candidate.diff_stats.files_changed);
    println!(
        "+{} / -{}",
        candidate.diff_stats.lines_added, candidate.diff_stats.lines_removed
    );
}

fn verification_summary(candidate: &CandidateRecord) -> &'static str {
    if candidate.checks.is_empty() && candidate.status == CandidateStatus::TimedOut {
        return "not run — candidate timed out";
    }
    checks_summary(&candidate.checks)
}

fn checks_summary(checks: &[crate::CheckResult]) -> &'static str {
    if checks.is_empty() {
        return "not configured";
    }
    if checks.iter().all(|c| c.status == CheckStatus::Passed) {
        "PASS"
    } else {
        "FAIL"
    }
}

fn format_duration(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds < 60 {
        format!("{}.{:01}s", seconds, (ms % 1000) / 100)
    } else {
        format!("{}m{:02}s", seconds / 60, seconds % 60)
    }
}

fn command_version(program: &str, args: &[&str]) -> Option<String> {
    let executable = trusted_host_executable(program).ok()?;
    let output = crate::process::output(Command::new(executable).args(args)).ok()?;
    if !output.status.success() {
        return None;
    }
    let value = if output.stdout.is_empty() {
        &output.stderr
    } else {
        &output.stdout
    };
    Some(one_line(&String::from_utf8_lossy(value), 80))
}

fn print_detection(label: &str, version: &Option<String>) {
    match version {
        Some(version) => println!("{label:<17} ✓ {version}"),
        None => println!("{label:<17} – not found"),
    }
}

fn one_line(value: &str, max_chars: usize) -> String {
    let mut text = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > max_chars {
        text = text
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect::<String>();
        text.push('…');
    }
    text
}

fn canonicalize_allow_missing(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut cursor = absolute.as_path();
    let mut missing = Vec::<OsString>::new();
    loop {
        match fs::canonicalize(cursor) {
            Ok(mut resolved) => {
                for component in missing.iter().rev() {
                    resolved.push(component);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(
                    cursor
                        .file_name()
                        .with_context(|| format!("could not resolve {}", path.display()))?
                        .to_os_string(),
                );
                cursor = cursor
                    .parent()
                    .with_context(|| format!("could not resolve {}", path.display()))?;
            }
            Err(error) => {
                return Err(error).with_context(|| format!("failed to resolve {}", path.display()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Validity;

    #[test]
    fn tracked_time_is_given_in_its_two_largest_units() {
        for (seconds, text) in [
            (-5, "0s"),
            (45, "45s"),
            (12 * 60 + 30, "12m"),
            (3 * 3600 + 5 * 60 + 9, "3h05m"),
            (2 * 86400 + 4 * 3600 + 59, "2d4h"),
        ] {
            assert_eq!(elapsed(seconds), text);
        }
    }

    #[test]
    fn a_work_line_reason_is_one_line() {
        assert_eq!(
            line_reason("error: patch failed: a.py:3\nerror: a.py: patch does not apply"),
            "error: patch failed: a.py:3 error: a.py: patch does not appl"
        );
    }

    fn reason(detail: &str) -> crate::Reason {
        crate::Reason {
            code: crate::ReasonCode::FactBroken,
            fact_id: None,
            path: None,
            detail: detail.into(),
        }
    }

    fn validity_with(decision: Decision, reasons: usize) -> Validity {
        Validity {
            decision,
            evaluated_at: Utc::now(),
            world_digest: String::new(),
            world_changed: true,
            changed_files: 1,
            reasons: (0..reasons).map(|i| reason(&format!("fact {i}"))).collect(),
            analysis: crate::AnalysisLevel::FilesOnly,
        }
    }

    fn sample_candidate() -> CandidateRecord {
        CandidateRecord {
            id: "candidate".into(),
            label: "A".into(),
            harness_id: "fake-good".into(),
            harness_version: None,
            model: None,
            status: CandidateStatus::Completed,
            workspace_path: PathBuf::new(),
            prompt_path: PathBuf::new(),
            stdout_path: PathBuf::new(),
            stderr_path: PathBuf::new(),
            diff_path: PathBuf::new(),
            duration_ms: 1_000,
            exit_code: Some(0),
            timed_out: false,
            tokens: None,
            token_semantics: None,
            cost_usd: None,
            error: None,
            diff_stats: DiffStats::default(),
            checks: vec![],
            final_message: None,
        }
    }

    #[test]
    fn run_result_summarizes_stored_validity_only_when_the_world_moved() {
        let mut run: RunRecord = serde_json::from_value(serde_json::json!({
            "id":"01TEST", "task":"t", "exact_prompt":"t",
            "source_path":"/source", "source_kind":"directory", "source_git_head":null,
            "source_fingerprint":"b", "baseline_path":"/b", "baseline_commit":"abc",
            "status":"running", "created_at":"2026-09-17T00:00:00Z", "completed_at":null,
            "environment":{"dispatch_version":"t","os":"t","architecture":"t","execution_backend":"local","timeout_secs":30,"cpus":1.0,"memory":"1g","max_parallel":1},
            "evaluation":null,"applied_candidate":null
        }))
        .unwrap();
        assert!(run_result(&run).coherence.is_none());
        let mut validity = Validity {
            decision: Decision::Continue,
            evaluated_at: Utc::now(),
            world_digest: String::new(),
            world_changed: false,
            changed_files: 0,
            reasons: Vec::new(),
            analysis: crate::AnalysisLevel::FilesOnly,
        };
        let record = |validity: &Validity| CoherenceRecord {
            version: 1,
            refreshed_from: None,
            validity: Some(validity.clone()),
            first_invalid_at: None,
            overridden: None,
        };
        run.coherence = Some(record(&validity));
        let json = serde_json::to_value(run_result(&run)).unwrap();
        assert!(json.get("coherence").is_none(), "{json}");
        validity.decision = Decision::Refresh;
        validity.world_changed = true;
        validity.changed_files = 3;
        validity.reasons = (0..8).map(|n| reason(&format!("r{n}"))).collect();
        run.coherence = Some(record(&validity));
        let json = serde_json::to_value(run_result(&run)).unwrap();
        assert_eq!(json["coherence"]["decision"], "refresh");
        assert_eq!(json["coherence"]["changed_files"], 3);
        assert_eq!(json["coherence"]["analysis"], "files_only");
        assert_eq!(json["coherence"]["reasons"].as_array().unwrap().len(), 5);
    }

    #[test]
    fn refresh_addendum_is_deterministic_and_bounded() {
        let reasons = (0..12)
            .map(|n| reason(&format!("fact {n} changed\nacross lines")))
            .collect::<Vec<_>>();
        let task = refresh_task("Fix the cache.\n", "RUN1", &reasons);
        assert_eq!(task, refresh_task("Fix the cache.\n", "RUN1", &reasons));
        assert!(task.starts_with(
            "Fix the cache.\n\nContext: this task was previously attempted against an earlier version of the repository (run RUN1). The repository has changed since then:\n- fact 0 changed across lines\n"
        ));
        assert_eq!(task.lines().filter(|l| l.starts_with("- ")).count(), 10);
        assert!(task.contains("- fact 9 changed across lines\nRe-inspect"));
        assert!(!task.contains("fact 10"));
        assert!(task.ends_with(
            "Re-inspect the current code before making changes; do not assume the earlier attempt's assumptions still hold."
        ));
        assert_eq!(
            refresh_task("Task", "R", &[]),
            "Task\n\nContext: this task was previously attempted against an earlier version of the repository (run R). The repository has changed since then:\n- files changed underneath the work\nRe-inspect the current code before making changes; do not assume the earlier attempt's assumptions still hold."
        );
        // Refreshing a refreshed run replaces the addendum instead of stacking.
        let again = refresh_task(&task, "RUN2", &[reason("new")]);
        assert_eq!(again.matches("Context: this task").count(), 1);
        assert!(again.starts_with("Fix the cache.\n\nContext:") && again.contains("(run RUN2)"));
    }

    #[test]
    fn work_line_names_origin_agent_s0_verdict_and_review() {
        let mut run: RunRecord = serde_json::from_value(serde_json::json!({
            "id":"01WORK", "task":"t", "exact_prompt":"t",
            "source_path":"/source", "source_kind":"directory", "source_git_head":null,
            "source_fingerprint":"b", "baseline_path":"/b", "baseline_commit":"abcdef0123456789",
            "status":"running", "created_at":"2026-09-17T00:00:00Z", "completed_at":null,
            "environment":{"dispatch_version":"t","os":"t","architecture":"t","execution_backend":"local","timeout_secs":30,"cpus":1.0,"memory":"1g","max_parallel":1},
            "applied_candidate":null
        }))
        .unwrap();
        run.candidates.push(CandidateRecord {
            harness_id: "claude".into(),
            ..sample_candidate()
        });
        run.outcome.lifecycle = LifecycleState::Working;
        let working = work_line(&run, None);
        // S0 names the project, never Dispatch's own baseline commit.
        assert_eq!(
            (working.origin, working.agent.as_str(), working.s0.as_str()),
            ("native", "claude", "directory snapshot")
        );
        run.source_git_head = Some("eec41cc70c0a40aa".into());
        assert_eq!(work_line(&run, None).s0, "snapshot at eec41cc7");
        assert_eq!(
            (working.verdict, working.state, working.review),
            ("not checked", "working", None)
        );

        run.outcome.lifecycle = LifecycleState::Finished;
        run.outcome.work_result = WorkResult::Ready;
        run.outcome.verification = VerificationState::Passed;
        let mut unmoved = validity_with(Decision::Continue, 0);
        unmoved.world_changed = false;
        let ready = work_line(&run, Some(&unmoved));
        assert_eq!(
            (ready.verdict, ready.state, ready.review),
            ("unmoved", "ready", Some("pending"))
        );
        assert_eq!(
            ready.to_string(),
            "native claude · S0 snapshot at eec41cc7 · unmoved · ready · checks passed · review pending"
        );

        let stale = work_line(&run, Some(&validity_with(Decision::Refresh, 1)));
        assert_eq!((stale.verdict, stale.state), ("REFRESH", "blocked"));
        assert!(stale.reason.is_some());

        // Held for a person by automatic application, until they decide.
        run.outcome.application = ApplicationState::HeldForReview;
        let held = work_line(&run, Some(&validity_with(Decision::Continue, 1)));
        assert_eq!((held.verdict, held.state), ("CONTINUE", "held"));
        run.outcome.review = ReviewState::Rejected;
        assert_eq!(work_line(&run, None).state, "rejected");
        run.outcome.review = ReviewState::Pending;

        run.outcome.application = ApplicationState::Applied;
        run.outcome.applied_by = Some(AppliedBy::AutoApply);
        let applied = work_line(&run, None);
        assert_eq!(
            (applied.state, applied.applied_by),
            ("applied", Some("auto_apply"))
        );
        // Applied with no stored verdict means accept found the source unmoved.
        assert_eq!(applied.verdict, "unmoved");
        assert!(applied.to_string().contains("applied by auto-apply"));
    }

    /// Work 0.4.11 closed (`reject` of unfinished Work whose workspace was
    /// gone) has no `closed` on its outcome: its stored outcome round-trips
    /// byte for byte and reads as it always did. Closed by `dispatch close`,
    /// a delivered result reads as closed, with no review pending.
    #[test]
    fn closed_work_reads_as_closed_and_earlier_closures_as_before() {
        let stored = r#"{"version":1,"lifecycle":"finished","work_result":"cancelled","verification":"not_run","review":"not_requested","application":"not_applied","phase":"finished","waiting_on":"none"}"#;
        let outcome: crate::RunOutcome = serde_json::from_str(stored).unwrap();
        assert_eq!(outcome.closed, None);
        assert_eq!(serde_json::to_string(&outcome).unwrap(), stored);
        let mut run: RunRecord = serde_json::from_value(serde_json::json!({
            "id":"01WORK", "task":"t", "exact_prompt":"t",
            "source_path":"/source", "source_kind":"directory", "source_git_head":null,
            "source_fingerprint":"b", "baseline_path":"/b", "baseline_commit":"abcdef0123456789",
            "status":"interrupted", "created_at":"2026-09-17T00:00:00Z", "completed_at":null,
            "environment":{"dispatch_version":"t","os":"t","architecture":"t","execution_backend":"local","timeout_secs":30,"cpus":1.0,"memory":"1g","max_parallel":1},
            "applied_candidate":null, "outcome": serde_json::from_str::<serde_json::Value>(stored).unwrap()
        }))
        .unwrap();
        run.candidates.push(sample_candidate());
        let before = work_line(&run, None);
        assert_eq!((before.state, before.review), ("finished", None));

        run.outcome.work_result = WorkResult::Ready;
        run.outcome.closed = Some(crate::Closure {
            reason: crate::CloseReason::AlreadyPresent,
            at: Utc::now(),
            replacement: None,
            explanation: None,
        });
        let closed = work_line(&run, None);
        assert_eq!((closed.state, closed.review), ("closed", None));
        assert!(!awaits_review(&run));
        let json = serde_json::to_value(&run.outcome).unwrap();
        assert_eq!(json["closed"]["reason"], "already_present");
        assert!(json["closed"].get("replacement").is_none());
    }

    /// A result waiting for review in a Git worktree, registered by its
    /// runtime's hook when its session started, with that session ended,
    /// whose S0 moved once, to a source recorded at 10:30.
    fn resumable(workspace: &Path) -> RunRecord {
        let mut run: RunRecord = serde_json::from_value(serde_json::json!({
            "id":"01WORK", "task":"t", "exact_prompt":"t",
            "source_path":"/source", "source_kind":"git_worktree", "source_git_head":"5e3cb514",
            "source_fingerprint":"b", "baseline_path":"/b", "baseline_commit":"abc",
            "status":"ready_for_evaluation", "created_at":"2026-11-10T10:00:00Z", "completed_at":null,
            "environment":{"dispatch_version":"t","os":"t","architecture":"t","execution_backend":"local","timeout_secs":30,"cpus":1.0,"memory":"1g","max_parallel":1},
            "applied_candidate":null
        }))
        .unwrap();
        run.mode = RunMode::Attached;
        run.outcome.work_result = WorkResult::Ready;
        run.attachment = Some(crate::AttachmentRecord {
            version: 1,
            workspace: workspace.to_owned(),
            integration_root: PathBuf::from("/source"),
            repo_key: None,
            provenance: crate::BaselineProvenance::WorkspaceAtStart {
                commit: "e4a15cd9".into(),
            },
            s0_since: None,
            began_detached: false,
            confidence: crate::AttachConfidence::Full,
            agent: Some("claude".into()),
            command: None,
            owner: None,
            agent_process: None,
            owner_state: crate::OwnerState::Unknown,
            capabilities: crate::AttachCapabilities {
                observe: true,
                signal: false,
                control: false,
                integrate: true,
            },
            attached_at: Utc::now(),
            finished_at: Some(Utc::now()),
            finish_reason: None,
            workspace_owner: crate::WorkspaceOwner::Runtime,
            managed: None,
            sessions: vec![crate::RuntimeSession {
                provider: "claude".into(),
                session_id: "s1".into(),
                source: "startup".into(),
                started_at: Utc::now(),
                ended_at: Some(Utc::now()),
                end_reason: Some("prompt_input_exit".into()),
                model: None,
                subagent: None,
            }],
            workspace_removed: None,
            source_at_start: None,
            needs_you: None,
        });
        run.baseline_history.push(crate::EarlierBaseline {
            baseline_path: PathBuf::from("/b0"),
            baseline_commit: "abc0".into(),
            commit: "e4a15cd9".into(),
            moved_to: "7d1e0c2a".into(),
            moved_at: "2026-11-10T10:31:00Z".parse().unwrap(),
            recorded_at: "2026-11-10T10:30:00Z".parse().unwrap(),
            landed_run: Some("01EARLIER".into()),
            back: false,
        });
        run
    }

    /// A REFRESH's step is what the Work's record says it can do: a session
    /// that can be resumed in its worktree merges the newest recorded source
    /// there, named by its whole commit; other attached Work runs its agent
    /// again; a native run is refreshed. CONTINUE and STOP keep their steps.
    #[test]
    fn a_refresh_step_follows_what_the_work_can_do() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("worktree");
        fs::create_dir(&workspace).unwrap();
        let commit = "9f2c41d07be35a68c1d4e0f7a2b9c3d5e6f70812";
        let landed = |at: &str| s0::Recorded {
            commit: commit.into(),
            at: at.parse().unwrap(),
            landed_run: "01LANDED".into(),
        };
        let after = landed("2026-11-10T11:00:00Z");
        let between = landed("2026-11-10T10:15:00Z");
        let before = landed("2026-11-10T10:00:00Z");
        let reject = Some("dispatch reject 01WORK".to_owned());
        let rerun = "run your agent again on the current source and attach it; once that Work is finished: dispatch close 01WORK --reason superseded --replacement <new-id>";
        let resume = format!(
            "resume its session in {}, then commit there and run git merge {commit}; the session goes on as new Work from this Work's S0, and this Work closes as superseded; Dispatch then moves that S0 and checks it again",
            workspace.display()
        );
        let run = resumable(&workspace);
        let step = next_step(&run, Decision::Refresh, Some(&after), None);
        assert_eq!(step, (resume.clone(), reject.clone()));
        assert!(!step.0.contains("refs/dispatch/source"), "{}", step.0);
        // An S0 that never moved is S0 since the Work began, or since the
        // Work it reopened began.
        let refresh = |run: &RunRecord, source| next_step(run, Decision::Refresh, source, None);
        let mut unmoved = run.clone();
        unmoved.baseline_history.clear();
        assert_eq!(refresh(&unmoved, Some(&between)).0, resume);
        let mut reopened = unmoved.clone();
        reopened.attachment.as_mut().unwrap().s0_since =
            Some("2026-11-10T09:30:00Z".parse().unwrap());
        assert_eq!(refresh(&reopened, Some(&before)).0, resume);
        // A start in whole seconds is a discovered session's, from its lock,
        // which can be up to two seconds before it began: a source recorded
        // within those may have come first. A hook's start is exact.
        let within_two = landed("2026-11-10T10:00:01.900Z");
        assert_eq!(refresh(&unmoved, Some(&within_two)).0, rerun);
        let after_two = landed("2026-11-10T10:00:02.100Z");
        assert_eq!(refresh(&unmoved, Some(&after_two)).0, resume);
        let mut hooked = unmoved.clone();
        hooked.created_at = "2026-11-10T10:00:00.250Z".parse().unwrap();
        let just_after = landed("2026-11-10T10:00:00.400Z");
        assert_eq!(refresh(&hooked, Some(&just_after)).0, resume);
        // Nobody resumes a subagent's session by hand: a new one in its
        // worktree goes on from its Work.
        let mut subagent = run.clone();
        subagent.attachment.as_mut().unwrap().sessions[0].subagent = Some(crate::Subagent {
            parent_session: Some("s0".into()),
            agent_id: "a85d8d5dd371b34d4".into(),
            agent_type: None,
            locked: false,
            stopped_at: None,
            kept_on: None,
        });
        let start = resume.replace("resume its session in", "start Claude Code in");
        assert_eq!(refresh(&subagent, Some(&after)).0, start);
        // A session discovery registered goes on from its Work alike.
        let mut discovered = run.clone();
        discovered.attachment.as_mut().unwrap().provenance =
            crate::BaselineProvenance::Discovered {
                commit: "e4a15cd9".into(),
            };
        assert_eq!(refresh(&discovered, Some(&after)).0, resume);

        // Anything else it can't do takes it back to running its agent again.
        assert_eq!(refresh(&run, None), (rerun.to_owned(), reject.clone()));
        assert_eq!(
            refresh(&run, Some(&between)).0,
            rerun,
            "nothing landed since its S0 moved"
        );
        assert_eq!(
            refresh(&unmoved, Some(&before)).0,
            rerun,
            "nothing landed since its S0"
        );
        let mut live = run.clone();
        live.attachment.as_mut().unwrap().sessions[0].ended_at = None;
        assert_eq!(refresh(&live, Some(&after)).0, rerun, "its session is live");
        let mut removed = run.clone();
        removed.attachment.as_mut().unwrap().workspace_removed = Some(crate::WorkspaceRemoval {
            at: Utc::now(),
            exact: true,
            last_seen_at: None,
        });
        assert_eq!(
            refresh(&removed, Some(&after)).0,
            rerun,
            "its worktree is gone"
        );
        let gone = resumable(&temp.path().join("gone"));
        assert_eq!(
            refresh(&gone, Some(&after)).0,
            rerun,
            "its worktree is not there"
        );
        let mut wrapped = run.clone();
        wrapped.attachment.as_mut().unwrap().provenance = crate::BaselineProvenance::GitMergeBase {
            commit: "e4a15cd9".into(),
        };
        assert_eq!(
            refresh(&wrapped, Some(&after)).0,
            rerun,
            "no hook registered it"
        );
        let mut directory = run.clone();
        directory.source_kind = crate::SourceKind::Directory;
        assert_eq!(refresh(&directory, Some(&after)).0, rerun, "no S0 to move");
        let mut rejected = run.clone();
        rejected.outcome.review = ReviewState::Rejected;
        assert_eq!(
            refresh(&rejected, Some(&after)).0,
            rerun,
            "it no longer waits"
        );

        let mut native = run.clone();
        native.mode = RunMode::Native;
        native.attachment = None;
        assert_eq!(
            refresh(&native, Some(&after)),
            ("dispatch refresh 01WORK".to_owned(), reject.clone())
        );
        assert_eq!(
            next_step(&run, Decision::Continue, Some(&after), None),
            ("dispatch accept 01WORK".to_owned(), reject)
        );
        assert_eq!(
            next_step(&run, Decision::Stop, Some(&after), None),
            (
                "dispatch close 01WORK --reason already-present".to_owned(),
                None
            )
        );
    }

    /// A STOP names the Work that landed its patch even while that Work's
    /// `metadata.json` is behind: its landing is committed to SQLite, and the
    /// file is written only after.
    #[test]
    fn a_stop_names_a_landing_whose_metadata_is_not_written_yet() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let state = State::discover(Some(temp.path().join("state")))?;
        state.initialize()?;
        let mut database = Database::open(state.db_path())?;
        let mut runs = Vec::new();
        for id in ["01LANDED", "01STOPPED"] {
            let mut run: RunRecord = serde_json::from_value(serde_json::json!({
                "id":id, "task":"t", "exact_prompt":"t",
                "source_path":"/source", "source_kind":"directory", "source_git_head":null,
                "source_fingerprint":"b", "baseline_path":"/b", "baseline_commit":"abc",
                "status":"ready_for_evaluation", "created_at":"2026-11-28T10:00:00Z", "completed_at":null,
                "environment":{"dispatch_version":"t","os":"t","architecture":"t","execution_backend":"local","timeout_secs":30,"cpus":1.0,"memory":"1g","max_parallel":1},
                "applied_candidate":null
            }))?;
            let diff_path = state.run_dir(id).join("delta.patch");
            write_text(&diff_path, "diff --git a/f.txt b/f.txt\n+f\n")?;
            run.candidates.push(CandidateRecord {
                id: format!("{id}-A"),
                diff_path,
                ..sample_candidate()
            });
            database.sync_run(&run)?;
            state.save_run(&run)?;
            runs.push(run);
        }
        let (mut landed, stopped) = (runs.remove(0), runs.remove(0));
        landed.outcome.application = ApplicationState::Applied;
        landed.status = RunStatus::Applied;
        let event = EventRecord {
            run_id: landed.id.clone(),
            event_type: "result.applied".into(),
            timestamp: Utc::now(),
            payload: serde_json::json!({}),
            ..EventRecord::default()
        };
        database.commit_transition(&mut landed, event)?;
        assert_eq!(
            apply::landed_by(&state, &stopped),
            Some("01LANDED".to_owned())
        );
        Ok(())
    }

    #[test]
    fn agent_time_after_invalid_uses_only_attempt_timestamps() {
        let mut run: RunRecord = serde_json::from_value(serde_json::json!({
            "id":"01TEST", "task":"t", "exact_prompt":"t",
            "source_path":"/source", "source_kind":"directory", "source_git_head":null,
            "source_fingerprint":"b", "baseline_path":"/b", "baseline_commit":"abc",
            "status":"running", "created_at":"2026-09-17T00:00:00Z", "completed_at":null,
            "environment":{"dispatch_version":"t","os":"t","architecture":"t","execution_backend":"local","timeout_secs":30,"cpus":1.0,"memory":"1g","max_parallel":1},
            "evaluation":null,"applied_candidate":null
        }))
        .unwrap();
        let start: chrono::DateTime<Utc> = "2026-09-17T10:00:00Z".parse().unwrap();
        let attempt = |end: Option<chrono::DateTime<Utc>>| -> AttemptRecord {
            serde_json::from_value(serde_json::json!({
                "id":"a1","run_id":"01TEST","candidate_id":"c1","role":"work","ordinal":1,
                "generation":1,"harness_id":"h","harness_version":null,"requested_model":null,
                "resolved_model":null,"observed_model":null,"requested_effort":null,
                "resolved_effort":null,"observed_effort":null,"started_at":start,
                "completed_at":end,"outcome":"completed","raw_telemetry_path":""
            }))
            .unwrap()
        };
        let mut candidate: CandidateRecord = serde_json::from_value(serde_json::json!({
            "id":"c1","label":"A","harness_id":"h","harness_version":null,"model":null,
            "status":"completed","workspace_path":"","prompt_path":"","stdout_path":"",
            "stderr_path":"","diff_path":"","duration_ms":0,"exit_code":0,"timed_out":false,
            "tokens":null,"token_semantics":null,"cost_usd":null,"error":null,
            "diff_stats":{"files_changed":0,"lines_added":0,"lines_removed":0},"checks":[]
        }))
        .unwrap();
        candidate.id = "c1".into();
        run.candidates = vec![candidate];
        let end = start + chrono::TimeDelta::seconds(580);
        run.attempts = vec![attempt(Some(end))];
        let invalid = start + chrono::TimeDelta::seconds(328);
        let (after, total) = agent_seconds_after(&run, invalid).unwrap();
        assert_eq!((after, total), (252, 580));
        assert_eq!(minutes_seconds(after), "4m12s");
        assert_eq!(minutes_seconds(total), "9m40s");
        assert_eq!(after * 100 / total, 43);
        // Invalid before the attempt began: all of it; after it ended: none.
        assert_eq!(
            agent_seconds_after(&run, start - chrono::TimeDelta::seconds(5)),
            Some((580, 580))
        );
        assert_eq!(
            agent_seconds_after(&run, end + chrono::TimeDelta::seconds(5)),
            Some((0, 580))
        );
        // An unfinished attempt means the timing is not known.
        run.attempts = vec![attempt(None)];
        assert_eq!(agent_seconds_after(&run, invalid), None);
        run.attempts.clear();
        assert_eq!(agent_seconds_after(&run, invalid), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_before_handoff_spawns_nothing() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        for point in [2] {
            let temp = tempfile::tempdir()?;
            let state = State::discover(Some(temp.path().join("state")))?;
            state.initialize()?;
            let project = temp.path().join("project");
            fs::create_dir(&project)?;
            fs::write(project.join("original.txt"), "original")?;
            let agent = temp.path().join("codex");
            let marker = temp.path().join("spawned");
            // Only `cp` ever writes the agent, so no child another test's
            // thread is forking holds it open for writing (ETXTBSY).
            let staged = agent.with_extension("script");
            fs::write(
                &staged,
                format!(
                    "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo fixture; exit 0; fi\nif [ \"$1\" = 'app-server' ]; then\nwhile IFS= read -r line; do\ncase \"$line\" in\n*'\"id\":0'*) printf '%s\\n' '{{\"id\":0,\"result\":{{\"userAgent\":\"fixture\"}}}}' ;;\n*'\"id\":1'*) printf '%s\\n' '{{\"id\":1,\"result\":{{\"account\":{{\"type\":\"chatgpt\",\"planType\":\"plus\",\"email\":\"fixture@example.invalid\"}}}}}}' ;;\n*'\"id\":2'*) printf '%s\\n' '{{\"id\":2,\"result\":{{\"rateLimitsByLimitId\":{{}}}}}}'; exit 0 ;;\nesac\ndone\nexit 0\nfi\ntouch '{}'\n",
                    marker.display()
                ),
            )?;
            let copied = std::process::Command::new("cp")
                .arg(&staged)
                .arg(&agent)
                .status()?;
            assert!(copied.success());
            fs::set_permissions(&agent, fs::Permissions::from_mode(0o755))?;
            fs::write(
                project.join("dispatch.yml"),
                format!(
                    "execution:\n  timeout_secs: 60\nchecks:\n  baseline: ['true']\n  verify: ['true']\nharnesses:\n  codex:\n    executable: '{}'\n",
                    agent.display()
                ),
            )?;
            fs::write(
                state.root.join("resources.yml"),
                "version: 1\nallocation_enabled: true\nprofiles:\n  - provider: openai\n    funding_source: chatgpt-plus\n    harness: codex\n    model: fixture\n    effort: medium\n    runtime: local\n    service_mode: standard\n    pool: pool\n    provider_buckets: [codex]\n    tier: standard\n    included: true\n    no_overage_verified: true\n    authorization_revision: 1\n    codex_account: {\"account_sha256\":\"cc6d96611cffa9f02c3626f0b9ee897dc171e2d540a5cae349d4ec316104997b\",\"checked_at\":\"2026-01-01T00:00:00Z\"}\n",
            )?;
            let db = Database::open(state.db_path())?;
            let result = CANCEL_AT_HANDOFF
                .scope(
                    point,
                    run_dispatch(
                        &state,
                        RunRequest {
                            source: project,
                            task: "Deterministic handoff fixture".into(),
                            agent: Some("codex".into()),
                            model: Some("fixture".into()),
                            effort: Some("medium".into()),
                            config_path: None,
                            backend: None,
                            timeout_secs: None,
                            allow_unsafe_local: true,
                            allow_forwarded_env: false,
                            output: RunOutputMode::Json,
                            refreshed_from: None,
                            run_id: None,
                            requested_by: None,
                        },
                    ),
                )
                .await;
            // The run is stopped and its result delivered, never launched.
            let run = result?;
            assert_eq!(run.outcome.lifecycle, LifecycleState::Finished);
            assert!(
                run.execution.as_ref().unwrap().failure.is_some(),
                "fault point {point} must stop the run"
            );
            assert!(run.attempts.iter().all(|a| a.completed_at.is_some()));
            assert!(!marker.exists(), "fault point {point} spawned a model");
            let launches: i64 =
                db.connection()
                    .query_row("SELECT COUNT(*) FROM attempt_launches", [], |r| r.get(0))?;
            assert_eq!(launches, 0, "fault point {point} recorded a launch");
        }
        Ok(())
    }

    #[test]
    fn duration_format_is_compact() {
        assert_eq!(format_duration(1_234), "1.2s");
        assert_eq!(format_duration(125_000), "2m05s");
    }

    #[test]
    fn timed_out_candidate_reports_verification_not_run() {
        let candidate = CandidateRecord {
            id: "candidate".into(),
            label: "A".into(),
            harness_id: "fake-timeout".into(),
            harness_version: None,
            model: None,
            status: CandidateStatus::TimedOut,
            workspace_path: PathBuf::new(),
            prompt_path: PathBuf::new(),
            stdout_path: PathBuf::new(),
            stderr_path: PathBuf::new(),
            diff_path: PathBuf::new(),
            duration_ms: 1_000,
            exit_code: None,
            timed_out: true,
            tokens: None,
            token_semantics: None,
            cost_usd: None,
            error: None,
            diff_stats: DiffStats::default(),
            checks: vec![],
            final_message: None,
        };

        assert_eq!(
            verification_summary(&candidate),
            "not run — candidate timed out"
        );
    }

    #[test]
    fn validates_structured_reasons_and_deduplicates() {
        let reasons = normalize_reasons(vec![
            " Correctness ".into(),
            "correctness".into(),
            "tests".into(),
        ])
        .unwrap();
        assert_eq!(reasons, vec!["correctness", "tests"]);
        let error = normalize_reasons(vec!["vibes".into()])
            .unwrap_err()
            .to_string();
        assert!(error.contains("valid reasons:"));
        assert!(error.contains("edge-cases, performance"));
        assert!(normalize_reasons(vec!["cleaner-change".into()]).is_err());
    }

    #[test]
    fn init_generates_valid_config_with_verification_prompt() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let state = State {
            root: temp.path().join("state"),
        };

        init(&state, &project, false).unwrap();
        let contents = fs::read_to_string(project.join("dispatch.yml")).unwrap();
        assert!(contents.contains("Replace [] with your project's verification commands"));
        let config: Config = serde_yaml::from_str(&contents).unwrap();
        config.validate().unwrap();
        assert!(config.checks.verify.is_empty());
    }

    #[test]
    fn init_rejects_state_nested_in_project_before_writing() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        fs::create_dir(&project).unwrap();
        let state = State {
            root: project.join(".dispatch"),
        };

        let error = init(&state, &project, false).unwrap_err().to_string();
        assert!(error.contains("outside the project tree"));
        assert!(!project.join("dispatch.yml").exists());
        assert!(!state.root.exists());
    }

    #[cfg(unix)]
    #[test]
    fn init_refuses_configuration_symlinks() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let outside = temp.path().join("outside.yml");
        fs::create_dir(&project).unwrap();
        symlink(&outside, project.join("dispatch.yml")).unwrap();
        let state = State {
            root: temp.path().join("state"),
        };

        let error = init(&state, &project, true).unwrap_err().to_string();
        assert!(error.contains("through symlink"));
        assert!(!outside.exists());
        assert!(!state.root.exists());
    }
}
