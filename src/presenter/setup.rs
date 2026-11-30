//! CLI and in-session setup use this same prompt/controller and shared service.
use super::*;
use crate::setup::{self, Proposal};

/// `verify`: exact check commands the person gave (`--verify`). Without a
/// terminal they are saved as given; on one they pre-fill the checks menu.
pub async fn standalone(
    state: &State,
    provider: Option<String>,
    project_checks: bool,
    verify: Vec<String>,
    mut options: Options,
) -> Result<()> {
    if project_checks && !suitable() {
        anyhow::ensure!(
            !verify.is_empty(),
            "choosing checks needs a terminal; without one, save exact commands with \
             dispatch setup --checks --verify '<command>'"
        );
        return save_given_checks(state, &std::env::current_dir()?, &verify);
    }
    anyhow::ensure!(
        suitable(),
        if provider.is_some() {
            "setup requires a terminal for explicit funding confirmation; use dispatch resources for noninteractive status"
        } else {
            "setup needs a terminal to choose project checks, allow them, and install hooks; use dispatch setup --checks --verify '<command>' to save exact checks without one"
        }
    );
    options.plain |= std::env::var("TERM").is_ok_and(|v| v == "dumb");
    let mut ui = Ui::new(options)?;
    if project_checks {
        project_checks_menu(&mut ui, state, &std::env::current_dir()?, &verify).await
    } else if provider.is_some() {
        accounts(&mut ui, state, provider).await
    } else {
        project_setup(&mut ui, state, &std::env::current_dir()?, options).await
    }
}

/// One explicit pass for a project: save checks, authorize those exact
/// checks and offer observation hooks, then a last screen. Done there starts
/// watching; its other rows connect agents, allow launches or set up
/// accounts, and each comes back to it.
async fn project_setup(
    ui: &mut Ui,
    state: &State,
    source: &std::path::Path,
    options: Options,
) -> Result<()> {
    let mut carry_on =
        choose_project_checks(ui, source).await? && allow_project_checks(ui, state, source).await?;
    for runtime in [Runtime::Claude, Runtime::Hermes] {
        if carry_on && which::which(runtime.program()).is_err() {
            let program = runtime.program();
            ui.commit(&format!("{}: {program} not found on PATH.", runtime.name()))?;
        } else if carry_on {
            carry_on = hook_step(ui, state, runtime, false).await?;
        }
    }
    if !carry_on {
        return ui.commit(SETUP_STOPPED);
    }
    let rows = [
        Choice::new("Done"),
        Choice::new("Connect your agents to Dispatch…"),
        Choice::new("Let an orchestrator start agents here…"),
        Choice::new("Agents Dispatch launches…"),
    ];
    // Only someone who orchestrates or launches agents needs the other rows;
    // Enter alone finishes setup.
    let body = "This project is set up. Dispatch watches it in the background.";
    loop {
        match ui.select(body, &rows, 0).await? {
            Some(0) => break,
            Some(1) => connect_step(ui, state).await?,
            Some(2) => launch_step(ui, state, source).await?,
            Some(_) => accounts(ui, state, None).await?,
            None => {
                use crate::orchestrator::background::{Watcher, watcher};
                let found = crate::source::resolve_source(Some(source))
                    .and_then(|root| watcher(state, &root));
                let how = match found {
                    Ok(Watcher::Watched(_)) => "still",
                    Ok(Watcher::NotWatched) => "not",
                    // A probe that fails says neither.
                    Err(_) => return ui.commit(SETUP_STOPPED),
                };
                return ui.commit(&format!(
                    "Setup stopped; Dispatch is {how} watching this project."
                ));
            }
        }
    }
    // `start` prints the watching lines. Close the screen first, so a live
    // viewport has restored the terminal before they are printed.
    drop(ui.screen.take());
    crate::orchestrator::background::start_after_setup(state, Some(source.into()), 0, options).await
}

/// What setup says when the person backs out of a step.
const SETUP_STOPPED: &str = "Setup stopped; later steps were left unchanged.";

/// A selection is toggled in place; Save is the only choice that writes.
/// Existing commands stay selected until changed, including commands that
/// are no longer detected from filenames.
async fn choose_project_checks(ui: &mut Ui, source: &std::path::Path) -> Result<bool> {
    let expected = setup::project_config_bytes(source)?;
    let existing = crate::consent::effective_checks(source)?;
    let detected = setup::check_choices(source);
    let mut commands: Vec<String> = detected.iter().map(ToString::to_string).collect();
    for command in &existing {
        if !commands.contains(command) {
            commands.push(command.clone());
        }
    }
    let mut selected: Vec<bool> = commands.iter().map(|c| existing.contains(c)).collect();
    // The row last toggled or typed keeps the focus.
    let mut focus = None;
    loop {
        let mut rows = commands
            .iter()
            .zip(&selected)
            .map(|(command, selected)| Choice::new(ticked(*selected, command, None)))
            .collect::<Vec<_>>();
        let other = rows.len();
        rows.push(Choice::new("Other command…"));
        rows.push(Choice::new("Save selected checks"));
        rows.push(Choice::new(if existing.is_empty() {
            "Continue without checks"
        } else {
            "Keep current checks"
        }));
        rows.push(Choice::new("Cancel setup"));
        let current = if existing.is_empty() {
            "Current checks: none".to_owned()
        } else {
            format!("Current checks:\n  {}", existing.join("\n  "))
        };
        let body = format!(
            "Project checks\n{current}\nSelect each command, then Save selected checks. Checks run project code with your permissions."
        );
        match ui.select(&body, &rows, focus.unwrap_or(other + 2)).await? {
            Some(i) if i < commands.len() => {
                selected[i] = !selected[i];
                focus = Some(i);
            }
            Some(i) if i == other => {
                if let Input::Submit(typed) = ui
                    .command_prompt("Other check command (one line, run on this host)")
                    .await?
                {
                    let typed = typed.trim();
                    anyhow::ensure!(
                        !typed.is_empty() && !typed.contains(['\n', '\r']),
                        "a check is one non-empty command line"
                    );
                    let i = commands.iter().position(|command| command == typed);
                    let i = i.unwrap_or_else(|| {
                        commands.push(typed.to_owned());
                        selected.push(false);
                        commands.len() - 1
                    });
                    selected[i] = true;
                    focus = Some(i);
                }
            }
            Some(i) if i == other + 1 => {
                let chosen = commands
                    .iter()
                    .zip(&selected)
                    .filter_map(|(command, selected)| selected.then_some(command.clone()))
                    .collect::<Vec<_>>();
                if chosen
                    .iter()
                    .all(|command| detected.contains(&command.as_str()))
                {
                    let chosen = chosen.iter().map(String::as_str).collect::<Vec<_>>();
                    setup::save_checks(source, &chosen, expected)?;
                } else {
                    // A typed or existing command is approved by its exact text.
                    setup::save_typed_checks(source, &chosen, expected)?;
                }
                ui.commit(&format!(
                    "Checks saved to dispatch.yml: {}",
                    if chosen.is_empty() {
                        "none".to_owned()
                    } else {
                        chosen.join(", ")
                    }
                ))?;
                return Ok(true);
            }
            Some(i) if i == other + 2 => {
                ui.commit(if existing.is_empty() {
                    "Skipped: no checks saved."
                } else {
                    "Kept the current checks."
                })?;
                return Ok(true);
            }
            _ => return Ok(false),
        }
    }
}

async fn allow_project_checks(
    ui: &mut Ui,
    state: &State,
    source: &std::path::Path,
) -> Result<bool> {
    use crate::consent::{self, CheckConsent};
    let root = consent::project_root(source)?;
    let commands = consent::effective_checks(&root)?;
    if commands.is_empty() {
        ui.commit("No checks are configured; check consent was not granted.")?;
        return Ok(true);
    }
    // Why consent is asked again, which stays on the screen.
    let again = match consent::consent(state, &root)? {
        CheckConsent::Valid(_) => {
            ui.commit("Check consent already holds for these exact commands.")?;
            return Ok(true);
        }
        CheckConsent::NotGranted => None,
        CheckConsent::Changed { .. } => {
            Some("The checks changed; the earlier consent no longer holds.")
        }
        CheckConsent::OutdatedScope => Some(
            "The earlier consent no longer holds: Dispatch now also runs these checks when you attach or finish Work yourself, and when a session ends.",
        ),
        CheckConsent::UnsupportedVersion(_) => Some(
            "This consent record uses a version Dispatch cannot read; please allow these checks again.",
        ),
    };
    let standing = again.unwrap_or("No standing check consent has been given.");
    let again = again.map_or(String::new(), |again| format!("{again}\n"));
    let listed = format!("  {}", commands.join("\n  "));
    let covers = format!(
        "Allow checks for this project?\nExact commands:\n{listed}\n{standing}\n{}",
        consent::SCOPE
    );
    let body = format!(
        "Allow checks for this project?\n{listed}\n{again}They run project code with your \
         permissions, not in a sandbox."
    );
    let rows = vec![Choice::new("Allow"), Choice::new("Cancel")];
    let show = Some(("Show what this covers", covers.as_str()));
    if select_or_show(ui, &body, rows, 1, show).await? != Some(0) {
        return Ok(false);
    }
    consent::grant_exact(state, &root, &commands)?;
    ui.commit("Check consent saved in Dispatch's state for these exact commands.")?;
    Ok(true)
}

/// The agents an orchestrator may be allowed to launch, as setup lists them.
const AGENTS: [&str; 4] = ["claude", "codex", "cursor", "hermes"];

/// The launch consent screen's own lines: the acknowledgement keeps its
/// meaning there, not only a row away.
pub(super) const LAUNCHES: &str = "Let an orchestrator start agents here?\nWith your \
     permissions, not in a sandbox, the same as --allow-unsafe-local.\nNothing lands until you \
     run dispatch accept.";

/// Launch consent for this project (`consent::LaunchConsent`), from setup's
/// last screen: which agents found here an orchestrator may launch through
/// `dispatch mcp`, none chosen at first, each with the model it pins, and
/// how many of the project's native runs may run at once. The executables
/// and checks it pins are a row away. A consent already given opens chosen,
/// saying which agents changed since, with a Remove row. Focus starts on
/// Back and stays on a row toggled or changed.
async fn launch_step(ui: &mut Ui, state: &State, source: &std::path::Path) -> Result<()> {
    use crate::consent::{self, LaunchConsent};
    let root = consent::project_root(source)?;
    let current = consent::launch_consent(state, &root)?;
    let (config, _) = Config::discover(&root, None)?;
    // What each agent's launch would run now, none for one not found, and
    // each executable as Show lists it.
    let mut found = Vec::new();
    let mut executables = String::new();
    for agent in AGENTS {
        let now = consent::native_commands(&root, agent, &config).await.ok();
        if let Some(Some(commands)) = &now {
            let name = orchestrator::harness_name(agent);
            executables += &format!("{name}: {}\n", commands.executable.display());
        }
        found.push(now);
    }
    if current.is_none() && found.iter().all(Option::is_none) {
        return ui.commit("Launches: no agent found on PATH.");
    }
    let allowed = |agent: &str| current.as_ref().and_then(|c| c.agents.get(agent));
    let names = |agents: Vec<&str>| {
        let names: Vec<&str> = agents.into_iter().map(orchestrator::harness_name).collect();
        names.join(", ")
    };
    let changed = names(
        AGENTS
            .into_iter()
            .zip(&found)
            .filter(|(agent, now)| {
                allowed(agent).is_some_and(|pinned| now.as_ref() != Some(pinned))
            })
            .map(|(agent, _)| agent)
            .collect(),
    );
    let mut chosen: Vec<bool> = AGENTS
        .iter()
        .zip(&found)
        .map(|(agent, now)| now.is_some() && allowed(agent).is_some())
        .collect();
    let mut max_running = current.as_ref().map_or(3, |current| current.max_running);
    let checks = orchestrator::listed_checks(&config.checks.baseline, &config.checks.verify);
    let mut focus = None;
    loop {
        let mut rows: Vec<Choice> = AGENTS
            .iter()
            .zip(&found)
            .zip(&chosen)
            .map(|((agent, now), chosen)| {
                let model = now.as_ref().and_then(|now| now.as_ref()?.model.as_deref());
                let row = ticked(*chosen, orchestrator::harness_name(agent), model);
                match now {
                    Some(_) => Choice::new(row),
                    None => Choice::disabled(row, "not found on PATH"),
                }
            })
            .collect();
        rows.push(Choice::new(format!(
            "At most {max_running} running at once"
        )));
        rows.push(Choice::new("Allow"));
        if current.is_some() {
            rows.push(Choice::new("Remove"));
        }
        rows.push(Choice::new("Back"));
        let mut body = LAUNCHES.to_owned();
        if !changed.is_empty() {
            body.push_str(&format!(
                "\nChanged since you allowed launches, so not launched until you allow them \
                 again: {changed}."
            ));
        }
        let runs = format!(
            "Agents an orchestrator may launch\nAn orchestrating agent connected through dispatch \
             mcp may start the agents you allow here, each on a task it gives, with at most \
             {max_running} of this project's native runs running at once, counting runs you \
             start yourself. Each runs on this machine with your permissions, not in a sandbox, \
             in its own snapshot of the project, and this project's checks run there too. \
             Allowing this is the same acknowledgement as --allow-unsafe-local, given once for \
             these agents. Dispatch lands nothing they make in this project until you run \
             dispatch accept; unsandboxed, they can still change any file you can.\n\
             {executables}{checks}"
        );
        let back = rows.len() - 1;
        let show = Some(("Show exactly what runs", runs.trim_end()));
        match select_or_show(ui, &body, rows, focus.unwrap_or(back), show).await? {
            Some(i) if i < AGENTS.len() => {
                chosen[i] = !chosen[i];
                focus = Some(i);
            }
            Some(i) if i == AGENTS.len() => {
                let counts: Vec<Choice> = (1..=9).map(|n| Choice::new(n.to_string())).collect();
                let asked = "How many of this project's native runs may run at once?";
                let at = max_running.clamp(1, 9) - 1;
                if let Some(count) = ui.select(asked, &counts, at).await? {
                    max_running = count + 1;
                }
                focus = Some(i);
            }
            Some(i) if i == AGENTS.len() + 1 => {
                let agents: std::collections::BTreeMap<_, _> = AGENTS
                    .into_iter()
                    .zip(&found)
                    .zip(&chosen)
                    .filter_map(|((agent, now), chosen)| {
                        Some((agent.to_owned(), now.clone().filter(|_| *chosen)?))
                    })
                    .collect();
                if agents.is_empty() {
                    ui.commit("Choose at least one agent to allow, or Back.")?;
                    focus = Some(i);
                    continue;
                }
                let allowed = names(agents.keys().map(String::as_str).collect());
                let consent = LaunchConsent {
                    agents,
                    max_running,
                };
                consent::grant_launch(state, &root, &consent)?;
                return ui.commit(&format!(
                    "Launch consent saved in Dispatch's state: an orchestrator may start \
                     {allowed} here, with at most {max_running} native runs running at once."
                ));
            }
            Some(i) if i == AGENTS.len() + 2 && current.is_some() => {
                consent::revoke_launch(state, &root)?;
                return ui
                    .commit("Launch consent removed: no orchestrator may launch agents here.");
            }
            _ => return ui.commit("Skipped: launch consent unchanged."),
        }
    }
}

/// `dispatch setup --checks --verify …` without a terminal: save exactly
/// these commands. Consent is never granted here; one given for other
/// commands no longer holds.
fn save_given_checks(state: &State, source: &std::path::Path, verify: &[String]) -> Result<()> {
    use crate::consent;
    let path = setup::save_typed_checks(source, verify, setup::project_config_bytes(source)?)?;
    let listed: Vec<String> = verify.iter().map(|c| format!("  {}", c.trim())).collect();
    let standing = match consent::consent(state, &consent::project_root(source)?)? {
        consent::CheckConsent::Valid(_) => {
            "Work here already runs exactly these checks by themselves."
        }
        consent::CheckConsent::OutdatedScope => {
            "Earlier consent no longer holds: it did not cover typed attach, finish, or session-end checks. Reapprove with dispatch setup --checks in a terminal. A single finish can run them with --allow-unsafe-local."
        }
        consent::CheckConsent::UnsupportedVersion(_) => {
            "The check consent version is unsupported. Reapprove with dispatch setup --checks in a terminal. A single finish can run them with --allow-unsafe-local."
        }
        _ => {
            "They do not run by themselves: allowing that needs dispatch setup --checks in a \
             terminal. A single finish can run them with --allow-unsafe-local."
        }
    };
    println!(
        "{}",
        sanitize(&format!(
            "✓ Checks saved to {}:\n{}\n{standing}",
            path.display(),
            listed.join("\n")
        ))
    );
    Ok(())
}

/// `dispatch start` on a terminal, in a project without checks: offer the
/// detected ones, listed exactly. `Some(saved)` goes on to watch; `None`
/// means the person backed out and nothing starts. Granting consent stays
/// `dispatch setup --checks`.
pub async fn start_checks(source: &std::path::Path, mut options: Options) -> Result<Option<bool>> {
    let commands = setup::check_choices(source);
    if commands.is_empty() {
        return Ok(Some(false));
    }
    let expected = setup::project_config_bytes(source)?;
    options.plain |= std::env::var("TERM").is_ok_and(|v| v == "dumb");
    let mut ui = Ui::new(options)?;
    ui.auto_apply_mode = false;
    let listed = commands
        .iter()
        .map(|command| format!("  {command}"))
        .collect::<Vec<_>>()
        .join("\n");
    let body = format!(
        "This project has no checks. Dispatch found:\n{listed}\nSaving them writes \
         checks.verify in dispatch.yml; it does not let Work run them by themselves."
    );
    let rows = [
        Choice::new("Save these checks"),
        Choice::new("Continue without checks"),
    ];
    // Focus starts on Continue: `start` watches, and Enter alone never
    // writes to the project.
    match ui.select(&body, &rows, 1).await? {
        Some(0) => {
            setup::save_checks(source, &commands, expected)?;
            ui.commit(&format!("Checks saved to dispatch.yml:\n{listed}"))?;
            Ok(Some(true))
        }
        Some(_) => Ok(Some(false)),
        None => Ok(None),
    }
}

pub(super) async fn accounts(
    ui: &mut Ui,
    state: &State,
    mut selected: Option<String>,
) -> Result<()> {
    const PROVIDERS: [(&str, &str); 2] = [("claude", "Claude Code"), ("codex", "Codex")];
    loop {
        if let Some(provider) = selected.take() {
            if let Err(e) = configure(ui, state, &provider, None).await {
                report(ui, &e)?;
            }
            continue;
        }
        let resources = crate::config::ResourceConfig::load(&state.root)?;
        let installed = |provider: &str| which::which(provider).is_ok();
        let mut choices = PROVIDERS
            .iter()
            .map(|(provider, name)| {
                if installed(provider) {
                    Choice::new(format!("Add {name}"))
                } else {
                    Choice::disabled(format!("Add {name}"), "not found on PATH")
                }
            })
            .collect::<Vec<_>>();
        choices.extend(resources.profiles.iter().map(profile_choice));
        let login_row = choices.len();
        choices.push(Choice::new("Provider login…"));
        choices.push(Choice::new("Runtime integrations…"));
        choices.push(Choice::new("Back"));
        let body = "Accounts / Resources\nLocal operation · no Dispatch login required\nA resource is needed only for Dispatch to launch an agent; attach, check, serve and review work without one.";
        let Some(choice) = ui.select(body, &choices, 0).await? else {
            return Ok(());
        };
        let result = if choice < PROVIDERS.len() {
            configure(ui, state, PROVIDERS[choice].0, None).await
        } else if choice < login_row {
            let index = choice - PROVIDERS.len();
            let provider = resources.profiles[index].harness.clone();
            configure(ui, state, &provider, Some(index)).await
        } else if choice == login_row {
            let providers = PROVIDERS
                .iter()
                .filter(|(provider, _)| installed(provider))
                .collect::<Vec<_>>();
            let mut rows = providers
                .iter()
                .map(|(_, name)| Choice::new(*name))
                .collect::<Vec<_>>();
            rows.push(Choice::new("Back"));
            match ui
                .select(
                    "Provider login changes the provider's saved account.",
                    &rows,
                    0,
                )
                .await?
            {
                Some(i) if i < providers.len() => login(ui, providers[i].0).await,
                _ => Ok(()),
            }
        } else if choice == login_row + 1 {
            // Hooks are not a resource, so no provider advice follows.
            if let Err(e) = integrations(ui, state).await {
                ui.commit(&format!(
                    "Nothing changed: {}",
                    clip(&format!("{e:#}"), 500)
                ))?;
            }
            Ok(())
        } else {
            return Ok(());
        };
        if let Err(e) = result {
            report(ui, &e)?;
        }
    }
}

/// Claude Code's session hooks and Hermes's session-end hook, which let Work
/// appear by itself in watched projects and keep a worktree's changes before
/// its runtime removes it. They are observation hooks, not a resource: no
/// account, model or funding is involved. Dispatch's MCP server, which setup
/// connects to each agent, is removed here too.
async fn integrations(ui: &mut Ui, state: &State) -> Result<()> {
    use crate::runtime::mcp::{Agent, Server};
    let found = |runtime: Runtime| -> Result<(std::path::PathBuf, Result<Change>)> {
        let path = runtime.path()?;
        let command = runtime.command(state)?;
        let change = runtime
            .found(&path)
            .map(|found| Change::of(&found, &command));
        Ok((path, change))
    };
    let (path, claude) = found(Runtime::Claude)?;
    let claude = claude?;
    let (hermes_path, hermes) = found(Runtime::Hermes)?;
    let installed = |change: &Change| match change {
        Change::Install => "not installed",
        _ => "installed",
    };
    // Dispatch's MCP server, which only the menu removes, and only where
    // Dispatch can change it.
    let mut servers = String::new();
    let mut connected = Vec::new();
    for agent in Agent::ALL {
        let now = match agent.path() {
            Ok(path) => {
                let now = match agent.server(&path) {
                    Ok(Server::Ours(_)) if agent.as_written(&path).unwrap_or(false) => {
                        connected.push(agent);
                        "connected"
                    }
                    Ok(Server::Ours(_)) => {
                        "connected, but not as Dispatch added it (hermes config set rewrites \
                         the whole file), so remove dispatch: under mcp_servers: there by hand"
                    }
                    Ok(Server::Absent) => "not connected",
                    Ok(Server::Changed) => "a dispatch server of your own",
                    Err(_) => "unknown, its configuration is unreadable",
                };
                format!("{now} ({})", path.display())
            }
            Err(error) => format!("unknown: {error:#}"),
        };
        servers.push_str(&format!(
            "\nDispatch's MCP server in {}: {now}",
            agent.name()
        ));
    }
    let body = format!(
        "Runtime integrations\nClaude Code hooks: {} ({})\nHermes hook: {} ({}){servers}\nWith the hooks, a Claude Code session in its own worktree of a project you watch \
         (dispatch start) appears as Work by itself; a session in the checkout itself is told Dispatch cannot follow it. \
         Hermes's hooks keep a hermes --worktree session's exact changes before Hermes removes its worktree. \
         Both deliver Dispatch's notes on other Work to the agent, and ask it to catch up, \
         once per landing, when other Work lands a change its Work relies on. \
         With Dispatch's MCP server, an agent sees the Work of the project it works in and waits on it.",
        installed(&claude),
        path.display(),
        match &hermes {
            Ok(change) => installed(change),
            Err(_) => "unknown, its config.yaml is unreadable",
        },
        hermes_path.display()
    );
    let mut rows = vec![
        Choice::new(format!("{} Claude Code hooks", claude.verb())),
        Choice::new(format!(
            "{} the Hermes hook",
            hermes.unwrap_or(Change::Install).verb()
        )),
    ];
    rows.extend(connected.iter().map(|agent| {
        Choice::new(format!(
            "Remove Dispatch's MCP server from {}",
            agent.name()
        ))
    }));
    rows.push(Choice::new("Back"));
    let runtime = match ui.select(&body, &rows, 0).await? {
        Some(0) => Runtime::Claude,
        Some(1) => Runtime::Hermes,
        Some(i) if i - 2 < connected.len() => return disconnect_step(ui, connected[i - 2]).await,
        _ => return Ok(()),
    };
    hook_step(ui, state, runtime, true).await.map(drop)
}

/// A runtime whose own configuration takes Dispatch's hook.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Runtime {
    Claude,
    Hermes,
}

impl Runtime {
    fn program(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Hermes => "hermes",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code hooks",
            Self::Hermes => "Hermes hook",
        }
    }

    fn path(self) -> Result<std::path::PathBuf> {
        match self {
            Self::Claude => crate::runtime::claude::settings_path(),
            Self::Hermes => crate::runtime::hermes::config_path(),
        }
    }

    fn command(self, state: &State) -> Result<String> {
        match self {
            Self::Claude => crate::runtime::claude::hook_command(state),
            Self::Hermes => crate::runtime::hermes::hook_command(state),
        }
    }

    fn found(self, path: &std::path::Path) -> Result<crate::runtime::Hook> {
        match self {
            Self::Claude => crate::runtime::claude::hook(path),
            Self::Hermes => crate::runtime::hermes::hook(path),
        }
    }
}

/// What a hook step changes in a runtime's configuration.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Install,
    Update,
    Remove,
}

impl Change {
    /// Install when there is no hook of Dispatch's, Update when Dispatch's
    /// runs another command or is an earlier Dispatch's, and Remove otherwise.
    fn of(found: &crate::runtime::Hook, command: &str) -> Self {
        use crate::runtime::Hook;
        match found {
            Hook::Absent => Self::Install,
            Hook::Exact(other) if other != command => Self::Update,
            Hook::Earlier(_) => Self::Update,
            _ => Self::Remove,
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Self::Install => "Install",
            Self::Update => "Update",
            Self::Remove => "Remove",
        }
    }
}

/// Hermes's consent stays Hermes's: Dispatch never writes its allowlist,
/// whose approvals are per hook (event and command).
const HERMES_CONSENT: &str = "Hermes asks you once for each of these hooks, at its next start \
     in a terminal, and they don't run until you allow them (hermes hooks list shows which are \
     allowed); a run without a terminal needs hermes --accept-hooks.";

/// What updating an earlier Dispatch's Hermes hooks adds, which Hermes's
/// allowlist has not seen.
const HERMES_PRE_VERIFY: &str = "The pre_verify hook is new: at the end of a turn that edited \
     files, it gives the agent an ask to catch up if one waits, so Hermes asks you about it once \
     more, the first time Hermes starts. ";

/// What the second Claude Code `Stop` hook in the preview does.
const CLAUDE_WAITER: &str = "The second Stop hook waits in the background after each turn, \
     for at most 8 hours, to wake the session when its Work is asked to catch up with a landing. \
     With SubagentStart and SubagentStop, each subagent in its own worktree is Work of its own.";

/// One runtime's hook, the step both setup's pass and Runtime integrations
/// take. The screen says in a few lines what changes and where; exactly what
/// changes, with the existing and new command on an Update, is a row away. A
/// file Dispatch leaves alone gets a screen saying so, with the lines to
/// change there by hand a row away. It needs a deliberate choice: focus
/// starts on Skip, or on Cancel in the menu, and either says nothing
/// changed. Only the menu (`menu`) removes; setup leaves a hook that already
/// runs this Dispatch, or that was changed by hand, as it is. Returns false
/// when the person backed out.
async fn hook_step(ui: &mut Ui, state: &State, runtime: Runtime, menu: bool) -> Result<bool> {
    use crate::runtime::{Hook, claude, hermes};
    let name = runtime.name();
    let path = runtime.path()?;
    let command = runtime.command(state)?;
    let found = runtime.found(&path)?;
    let change = Change::of(&found, &command);
    let shown = path.display();
    let short = tilde(&path);
    if change == Change::Remove && !menu {
        ui.commit(&if found == Hook::Changed {
            format!("{name}: changed by hand in {short}; setup leaves that file as it is.")
        } else {
            format!("{name}: already running this Dispatch ({short}).")
        })?;
        return Ok(true);
    }
    // An earlier Dispatch's hooks may already run this one, upgraded in place.
    let commands = match &found {
        Hook::Exact(previous) | Hook::Earlier(previous) if *previous != command => {
            format!("Existing hook command: {previous}\nNew hook command: {command}")
        }
        _ => format!("Hook command, unchanged: {command}"),
    };
    let pre_verify = match &found {
        Hook::Earlier(_) => HERMES_PRE_VERIFY,
        _ => "",
    };
    // The screen; exactly what it changes, if it sums anything up; and
    // whether only the person can make the change.
    let (ask, what, by_hand) = match (runtime, change) {
        (Runtime::Claude, Change::Install) => (
            format!(
                "Claude Code: track its sessions as Work?\nAdds Dispatch's hooks to {short}.\nYour other settings stay; a backup is kept."
            ),
            Some(format!(
                "Add these hooks to {shown}?\n{}\n{CLAUDE_WAITER}\nOther settings and hooks are kept (key order may change); a backup is kept beside the file.",
                claude::hooks_preview(&command)
            )),
            false,
        ),
        (Runtime::Claude, Change::Update) => (
            format!(
                "Claude Code: update Dispatch's hooks?\nReplaces Dispatch's hooks in {short} with this Dispatch's.\nYour other settings stay; a backup is kept."
            ),
            Some(format!(
                "Update Dispatch's hooks in {shown}?\n{commands}\nDispatch's hooks there are replaced by exactly these:\n{}\n{CLAUDE_WAITER}\nOther settings and hooks are kept; a backup is kept beside the file.",
                claude::hooks_preview(&command)
            )),
            false,
        ),
        (Runtime::Claude, Change::Remove) => (
            format!(
                "Claude Code: remove Dispatch's hooks?\nOnly Dispatch's own hooks are removed from {short}, hook by hook; a backup is kept."
            ),
            None,
            false,
        ),
        (Runtime::Hermes, Change::Install) => match hermes::addition(&path, &command)? {
            hermes::Addition::Append(block) => (
                format!(
                    "Hermes: keep its sessions' changes and deliver Dispatch's notes?\nAdds Dispatch's hooks to the end of {short}; a backup is kept.\nHermes asks you to allow them at its next start."
                ),
                Some(format!(
                    "Add this to the end of {shown}?\n{}\nEvery other byte of the file is kept; a backup is kept beside the file. {HERMES_CONSENT}",
                    block.trim_start_matches('\n')
                )),
                false,
            ),
            hermes::Addition::ByHand(lines) => (
                format!(
                    "Hermes: {short} has a hooks: key of its own.\nDispatch leaves the file alone; add its hooks there by hand."
                ),
                Some(format!(
                    "{shown} has a hooks: key of its own, so Dispatch leaves the file alone. Add these lines under it by hand:\n{lines}{HERMES_CONSENT}"
                )),
                true,
            ),
        },
        (Runtime::Hermes, Change::Update | Change::Remove) if !hermes::as_written(&path)? => {
            let (verb, change) = match change {
                Change::Update => (
                    "change",
                    format!(
                        "Under hooks:, make Dispatch's entries exactly these:\n{}{pre_verify}{HERMES_CONSENT}",
                        hermes::wanted(&command)?
                    ),
                ),
                _ => (
                    "remove",
                    "Remove the entries under hooks: that run hook hermes.".into(),
                ),
            };
            (
                format!(
                    "Hermes: {short} was edited since Dispatch added its hooks.\nDispatch leaves the file alone; {verb} its hooks there by hand."
                ),
                Some(format!(
                    "{shown} was rewritten or edited since Dispatch added its hooks (hermes config set rewrites it), so Dispatch leaves the file alone. {change}"
                )),
                true,
            )
        }
        (Runtime::Hermes, Change::Update) => (
            format!(
                "Hermes: update Dispatch's hooks?\nReplaces Dispatch's block at the end of {short}; a backup is kept.\nHermes may ask you to allow them again at its next start."
            ),
            Some(format!(
                "Update Dispatch's hooks in {shown}?\n{commands}\nDispatch's block is replaced by exactly these:\n{}Nothing else in the file changes; a backup is kept beside the file. {pre_verify}{HERMES_CONSENT}",
                hermes::wanted(&command)?
            )),
            false,
        ),
        (Runtime::Hermes, Change::Remove) => (
            format!(
                "Hermes: remove Dispatch's hooks?\nOnly the block Dispatch added to {short} is removed; a backup is kept."
            ),
            None,
            false,
        ),
    };
    let mut rows = vec![Choice::new(if menu { "Cancel" } else { "Skip" })];
    if !by_hand {
        rows.insert(0, Choice::new(change.verb()));
    }
    let show = if by_hand {
        "Show exactly what to change"
    } else {
        "Show exactly what changes"
    };
    let what = what.map(|what| format!("{name} · {}\n{what}", change.verb()));
    let show = what.as_deref().map(|what| (show, what));
    let focus = rows.len() - 1;
    let chosen = select_or_show(ui, &ask, rows, focus, show).await?;
    if by_hand || chosen != Some(0) {
        if chosen.is_some() {
            let done = if menu { "Cancelled" } else { "Skipped" };
            ui.commit(&format!("{done}: nothing changed in {short}."))?;
        }
        return Ok(chosen.is_some());
    }
    let backup = match (runtime, change) {
        (Runtime::Claude, Change::Remove) => claude::uninstall_hooks(&path)?,
        (Runtime::Claude, _) => claude::install_hooks(&path, &command)?,
        (Runtime::Hermes, Change::Install) => hermes::install(&path, &command)?,
        (Runtime::Hermes, Change::Update) => hermes::update(&path, &command)?,
        (Runtime::Hermes, Change::Remove) => hermes::uninstall(&path)?,
    };
    let kept = previous(backup);
    ui.commit(&format!(
        "{name} {} in {short}.{kept}{}",
        match change {
            Change::Install => "installed",
            Change::Update => "updated",
            Change::Remove => "removed",
        },
        if (runtime, change) == (Runtime::Hermes, Change::Install) {
            format!(" {HERMES_CONSENT}")
        } else {
            String::new()
        }
    ))?;
    Ok(true)
}

/// What connecting Dispatch's MCP server gives the person's agents, in full.
const CONNECT: &str = "Connect Dispatch to your agents\nEach agent below can then start \
     Dispatch's MCP server, dispatch mcp, in the project it works in, to see that project's \
     Work, wait on it, and get what dispatch accept would land. Dispatch's tools only read, \
     launch what your launch consent allows, or relay messages; none of them lands Work. This \
     is for your user, in every project; Runtime integrations… removes it.";

/// Why Codex's entry carries one more line than the others.
const CODEX_APPROVE: &str = "default_tools_approval_mode = \"approve\" lets Codex call \
     Dispatch's tools without asking you each time: codex exec refuses every call to them \
     otherwise.";

/// Setup's screen, from its last one, that registers Dispatch's MCP server
/// with the agents found on PATH. Registration is the user's, not the
/// project's. It is one checklist, each agent with the file it changes,
/// chosen at first while it lacks the server; one that runs another
/// Dispatch's, such as a release, is an Update and starts unchosen. Exactly
/// what is run or written for each is a row away, and focus starts on Back.
/// An agent already connected is removed from its row. A server the person
/// wrote, and a file Dispatch cannot read or leaves alone, stay as they are,
/// with the reason in the agent's row.
async fn connect_step(ui: &mut Ui, state: &State) -> Result<()> {
    use crate::runtime::mcp::{self, Agent, Server};
    let agents: Vec<Agent> = Agent::ALL
        .into_iter()
        .filter(|agent| which::which(agent.program()).is_ok())
        .collect();
    if agents.is_empty() {
        return ui.commit("Connect: no agent found on PATH.");
    }
    let argv = match mcp::command(state) {
        Ok(argv) => argv,
        Err(error) => {
            return ui.commit(&format!(
                "Dispatch's MCP server was not connected to your agents: {error:#}"
            ));
        }
    };
    // Whether each agent is chosen, from when its row is first offered.
    let mut chosen: Vec<Option<bool>> = vec![None; agents.len()];
    let mut focus = None;
    loop {
        // Read again each time: a removal changes what an agent's row offers.
        let mut rows = Vec::new();
        let mut shown = vec![CONNECT.to_owned()];
        // Rows Connect changes, with the agent, its file and whether it is
        // an Update; and rows that remove the agent's server.
        let mut offered = Vec::new();
        let mut connected = Vec::new();
        for (i, agent) in agents.iter().copied().enumerate() {
            let name = agent.name();
            let read = agent.path().and_then(|path| {
                let found = agent.server(&path)?;
                Ok((agent.by_hand(&path, &argv)?, found, path))
            });
            // Why the agent's row cannot be chosen, if it cannot.
            let found = match read {
                Ok((_, Server::Ours(current), path)) if current == argv => {
                    if agent.as_written(&path).unwrap_or(false) {
                        connected.push((rows.len(), i));
                        let at = tilde(&path);
                        rows.push(Choice::new(format!(
                            "    {name:<11}   connected in {at} · Remove…"
                        )));
                        continue;
                    }
                    Err(format!(
                        "connected in {}, but not as Dispatch added it",
                        tilde(&path)
                    ))
                }
                Ok((_, Server::Changed, path)) => Err(format!(
                    "{} has a dispatch MCP server that setup did not write; setup leaves it as it is",
                    tilde(&path)
                )),
                Ok((Some(lines), _, path)) => {
                    shown.push(format!(
                        "{name}: {} has an mcp_servers: key of its own, so Dispatch leaves the file alone. Add these lines under it by hand:\n{lines}",
                        path.display()
                    ));
                    Err(format!(
                        "{} has an mcp_servers: key of its own; add it there by hand",
                        tilde(&path)
                    ))
                }
                Ok((None, found, path)) => Ok((found, path)),
                Err(error) => Err(format!("{error:#}")),
            };
            let (found, path) = match found {
                Ok(found) => found,
                Err(reason) => {
                    rows.push(Choice::disabled(format!("    {name}"), reason));
                    continue;
                }
            };
            let at = tilde(&path);
            let update = matches!(found, Server::Ours(_));
            let existing = match &found {
                Server::Ours(old) => {
                    format!("Existing server command: {}\n", shell_words::join(old))
                }
                _ => String::new(),
            };
            let full = path.display();
            let how = match agent {
                Agent::Claude => format!(
                    "Claude Code's own CLI writes it into {full}; Claude Code keeps its own backup:"
                ),
                Agent::Cursor => format!(
                    "Under mcpServers in {full}; its other settings are kept (key order may change), and a backup is kept beside the file:"
                ),
                _ if update => format!(
                    "Dispatch's block in {full} becomes this; every other byte of the file is kept, and a backup is kept beside it:"
                ),
                _ => format!(
                    "At the end of {full}; every other byte of the file is kept, and a backup is kept beside it:"
                ),
            };
            let approve = match agent {
                Agent::Codex => format!("\n{CODEX_APPROVE}"),
                _ => String::new(),
            };
            shown.push(format!(
                "{name} · {}\n{existing}{how}\n{}{approve}",
                if update { "Update" } else { "Connect" },
                agent.lines(&found, &argv)
            ));
            let file = format!("{at}{}", if update { " (update)" } else { "" });
            offered.push((rows.len(), i, path, update));
            let on = *chosen[i].get_or_insert(!update);
            rows.push(Choice::new(ticked(on, name, Some(&file))));
        }
        let connect = rows.len();
        rows.push(if offered.is_empty() {
            Choice::disabled("Connect", "no agent here to connect")
        } else {
            Choice::new("Connect")
        });
        rows.push(Choice::new("Back"));
        let back = rows.len() - 1;
        let body = "Connect your agents to Dispatch?\nA connected agent can see this project's \
                    Work and wait on it; its tools land nothing.\nThis is for your user, in \
                    every project; each file changed keeps a backup.";
        let shown = shown.join("\n\n");
        let show = Some(("Show exactly what changes", shown.as_str()));
        let row = match select_or_show(ui, body, rows, focus.unwrap_or(back), show).await? {
            Some(row) if row != back => row,
            _ => return ui.commit("Skipped: no agent was connected."),
        };
        focus = Some(row);
        if let Some(&(_, i)) = connected.iter().find(|(at, _)| *at == row) {
            let agent = agents[i];
            if let Err(error) = disconnect_step(ui, agent).await {
                let error = clip(&format!("{error:#}"), 500);
                ui.commit(&format!("{}: not removed: {error}", agent.name()))?;
            }
            chosen[i] = Some(false);
        } else if let Some(&(_, i, ..)) = offered.iter().find(|(at, ..)| *at == row) {
            chosen[i] = chosen[i].map(|on| !on);
        } else if row == connect {
            let picked: Vec<_> = offered
                .into_iter()
                .filter(|(_, i, ..)| chosen[*i] == Some(true))
                .collect();
            if picked.is_empty() {
                ui.commit("Choose at least one agent to connect, or Back.")?;
                continue;
            }
            for (_, i, path, update) in picked {
                let name = agents[i].name();
                ui.commit(&match agents[i].change(&path, Some(&argv)) {
                    Ok(backup) => format!(
                        "{name}: Dispatch's MCP server {} in {}.{}",
                        if update { "updated" } else { "connected" },
                        tilde(&path),
                        previous(backup)
                    ),
                    Err(error) => format!(
                        "{name}: not connected: {}",
                        clip(&format!("{error:#}"), 500)
                    ),
                })?;
            }
            return Ok(());
        }
    }
}

/// The removal of Dispatch's MCP server from one agent's configuration,
/// from its row on the connect screen or from Runtime integrations: only
/// Dispatch's own entry, on a deliberate choice (focus starts on Cancel).
async fn disconnect_step(ui: &mut Ui, agent: crate::runtime::mcp::Agent) -> Result<()> {
    use crate::runtime::mcp::{Agent, REMOVE};
    let name = agent.name();
    let path = agent.path()?;
    let at = path.display();
    let what = match agent {
        Agent::Claude => format!(
            "Claude Code's own CLI removes it from {at}:\nclaude {}",
            REMOVE.join(" ")
        ),
        Agent::Cursor => format!(
            "Only mcpServers.dispatch is removed from {at}; its other settings are kept (key order may change), and a backup is kept beside the file."
        ),
        Agent::Codex | Agent::Hermes => format!(
            "Only the block Dispatch added to {at} is removed, and only as Dispatch added it; a backup is kept beside the file."
        ),
    };
    let body = format!("{name} · Remove Dispatch's MCP server\n{what}");
    let rows = [Choice::new("Remove"), Choice::new("Cancel")];
    if ui.select(&body, &rows, 1).await? != Some(0) {
        return ui.commit(&format!("Cancelled: nothing changed in {}.", tilde(&path)));
    }
    let backup = agent.change(&path, None)?;
    ui.commit(&format!(
        "{name}: Dispatch's MCP server removed from {}.{}",
        tilde(&path),
        previous(backup)
    ))
}

/// Where the configuration a step changed was kept, if it was.
fn previous(backup: Option<std::path::PathBuf>) -> String {
    backup.map_or_else(String::new, |backup| {
        format!(" Previous configuration: {}.", tilde(&backup))
    })
}

/// A checklist row: its box, its name, and what it pins or changes, if
/// anything.
fn ticked(chosen: bool, name: &str, detail: Option<&str>) -> String {
    let row = format!("[{}] {name}", if chosen { "x" } else { " " });
    match detail {
        Some(detail) => format!("{row:<15}   {detail}"),
        None => row,
    }
}

/// `path` with the home directory as `~`, as setup's short lines show it.
fn tilde(path: &std::path::Path) -> String {
    let home = dirs::home_dir();
    match home
        .as_deref()
        .and_then(|home| path.strip_prefix(home).ok())
    {
        Some(inside) => format!("~/{}", inside.display()),
        None => path.display().to_string(),
    }
}

/// `ui.select` with, given `show`, one more row before the last (the safe
/// choice) that puts `details`, exactly what the screen sums up, in the
/// scrollback and comes back to the same screen with focus on that row.
/// Returns the index of a row of `rows`.
async fn select_or_show(
    ui: &mut Ui,
    body: &str,
    mut rows: Vec<Choice>,
    focus: usize,
    show: Option<(&str, &str)>,
) -> Result<Option<usize>> {
    let Some((show, details)) = show else {
        return ui.select(body, &rows, focus).await;
    };
    let at = rows.len() - 1;
    rows.insert(at, Choice::new(show));
    let mut focus = focus + usize::from(focus >= at);
    loop {
        match ui.select(body, &rows, focus).await? {
            Some(i) if i == at => {
                ui.commit(details)?;
                focus = at;
            }
            chosen => return Ok(chosen.map(|i| i - usize::from(i > at))),
        }
    }
}

/// A profile as a menu row: selecting it revalidates. A disabled profile
/// stays disabled until it is enabled in `resources.yml`.
fn profile_choice(profile: &crate::config::ResourceProfile) -> Choice {
    let name = format!(
        "Revalidate {} · {} · {}",
        profile.harness,
        profile.model,
        profile.effort.as_deref().unwrap_or("default effort")
    );
    if !profile.enabled {
        return Choice::disabled(name, "disabled in resources.yml");
    }
    let status = match profile.eligibility() {
        Ok(()) => match &profile.claude_subscription {
            Some(evidence) => format!("ready, expires in {}", remaining(evidence.valid_until)),
            None => "ready".to_owned(),
        },
        Err(e) => format!("needs revalidation: {e}"),
    };
    Choice::new(format!("{name} · {status}"))
}

fn remaining(until: chrono::DateTime<chrono::Utc>) -> String {
    let left = until - chrono::Utc::now();
    if left.num_hours() >= 1 {
        format!("{} h", left.num_hours())
    } else {
        format!("{} min", left.num_minutes().max(1))
    }
}

fn report(ui: &mut Ui, error: &anyhow::Error) -> Result<()> {
    ui.commit(&format!(
        "Resource unchanged: {}\nChoose Provider login for missing authentication, or revalidate after correcting provider settings.",
        clip(&format!("{error:#}"), 500)
    ))
}

async fn configure(ui: &mut Ui, state: &State, provider: &str, index: Option<usize>) -> Result<()> {
    let executable = setup::executable(provider)?;
    let discovery = ui.discover(provider, executable).await?;
    let Some(discovery) = discovery else {
        return Ok(());
    };
    ui.commit(&discovery.summary())?;
    // Revalidation keeps the profile's model and effort; only a new resource
    // chooses them.
    let (model, effort) = if index.is_some() {
        (String::new(), String::new())
    } else {
        let resources = crate::config::ResourceConfig::load(&state.root)?;
        let Some((model, efforts, default_effort)) =
            choose_model(ui, provider, &resources, &discovery.models).await?
        else {
            return Ok(());
        };
        let rows = efforts.iter().map(Choice::new).collect::<Vec<_>>();
        let initial = default_effort
            .and_then(|d| efforts.iter().position(|e| *e == d))
            .or_else(|| efforts.iter().position(|e| e == "medium"))
            .unwrap_or(0);
        let Some(effort) = ui
            .select(&format!("Effort for {model}"), &rows, initial)
            .await?
        else {
            return Ok(());
        };
        (model, efforts[effort].clone())
    };
    let proposal = Proposal::prepare(state, discovery, provider, index, model, effort)?;
    // The full assertion goes to scrollback so a short terminal never clips
    // the choice. Focus starts on Cancel: Enter alone never authorizes.
    ui.commit(&proposal.summary())?;
    let consent = [Choice::new("Authorize and save"), Choice::new("Cancel")];
    if ui.select("Authorize this resource?", &consent, 1).await? == Some(0) {
        proposal.confirm(state)?;
        ui.commit(
            "Resource saved. The current account and funding are checked again before launch.",
        )?;
    } else {
        ui.commit("Not authorized. Configuration unchanged.")?;
    }
    Ok(())
}

/// Choose a model: models already configured for this provider first, then
/// what the provider listed (or the adapter suggests), then typing another
/// ID. Returns the model, the efforts to offer and the one to focus.
async fn choose_model(
    ui: &mut Ui,
    provider: &str,
    resources: &crate::config::ResourceConfig,
    listed: &[crate::harness::ModelOption],
) -> Result<Option<(String, Vec<String>, Option<String>)>> {
    let fallback: Vec<String> = if provider == "claude" {
        crate::harness::claude::EFFORTS
            .iter()
            .map(|e| (*e).to_owned())
            .collect()
    } else {
        ["minimal", "low", "medium", "high", "xhigh"]
            .map(str::to_owned)
            .to_vec()
    };
    let mut options: Vec<crate::harness::ModelOption> = Vec::new();
    for profile in resources.profiles.iter().filter(|p| p.harness == provider) {
        if !options.iter().any(|o| o.id == profile.model) {
            options.push(
                listed
                    .iter()
                    .find(|o| o.id == profile.model)
                    .cloned()
                    .unwrap_or(crate::harness::ModelOption {
                        id: profile.model.clone(),
                        efforts: fallback.clone(),
                        default_effort: profile.effort.clone(),
                    }),
            );
        }
    }
    for option in listed {
        if !options.iter().any(|o| o.id == option.id) {
            options.push(option.clone());
        }
    }
    let mut rows = options
        .iter()
        .map(|o| Choice::new(&o.id))
        .collect::<Vec<_>>();
    rows.push(Choice::new("Other model ID…"));
    let body = "Model\nChoose a model included in your subscription; a listed model is not evidence of inclusion.";
    let Some(choice) = ui.select(body, &rows, 0).await? else {
        return Ok(None);
    };
    if let Some(option) = options.get(choice) {
        let efforts = if option.efforts.is_empty() {
            fallback
        } else {
            option.efforts.clone()
        };
        return Ok(Some((
            option.id.clone(),
            efforts,
            option.default_effort.clone(),
        )));
    }
    let Input::Submit(typed) = ui
        .command_prompt("Model ID (exact, as your provider names it)")
        .await?
    else {
        return Ok(None);
    };
    let model = typed.trim().to_owned();
    crate::config::validate_model(Some(&model))?;
    Ok(Some((model, fallback, None)))
}

impl Ui {
    async fn discover(
        &mut self,
        provider: &str,
        path: std::path::PathBuf,
    ) -> Result<Option<setup::Discovery>> {
        let future = setup::discover(provider, path);
        tokio::pin!(future);
        self.commit("Checking installed CLI and supported authentication · no model call")?;
        loop {
            self.draw(
                "Accounts / Resources\nChecking authentication…",
                None,
                "Ctrl+C cancel · no model call",
            )?;
            tokio::select! {
                result=&mut future=>return result.map(Some),
                event=self.next()=>match event? {
                    None=>{self.closed=true;return Ok(None)},
                    Some(Event::Key(k)) if k.code==KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL)=>return Ok(None),
                    _=>{}
                }
            }
        }
    }
}

async fn login(ui: &mut Ui, provider: &str) -> Result<()> {
    let executable = setup::executable(provider)?;
    let body = format!(
        "Open {provider}'s supported login? This may open a browser and change its saved account.\nNo funding is authorized by login."
    );
    let rows = [
        Choice::new(format!("Open {provider} login")),
        Choice::new("Cancel"),
    ];
    if ui.select(&body, &rows, 0).await? != Some(0) {
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let mut command = std::process::Command::new(executable);
    command.current_dir(temp.path()).env_clear();
    for key in ["HOME", "USER", "PATH", "TERM", "TMPDIR"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    if provider == "codex" {
        command.args(["login", "--device-auth"]);
    } else {
        command.args(["auth", "login"]);
    }
    let status = handoff::run_named(
        ui,
        crate::reviewer::ReviewLaunch {
            command,
            wait: crate::reviewer::WaitMode::Process,
            terminal: true,
            warning: None,
        },
        "Provider login · return here to explicitly validate funding.",
    )
    .await?;
    anyhow::ensure!(status.success(), "provider login did not complete");
    ui.commit("Login returned. Choose a resource to revalidate its funding.")
}

/// `dispatch setup --checks`. With checks chosen, also where the person lets
/// Work in this project run them by themselves, or stops it: consent for
/// exactly these commands, kept in Dispatch's state, never in the project.
/// Commands given with `--verify` are offered first, exactly as given.
async fn project_checks_menu(
    ui: &mut Ui,
    state: &State,
    source: &std::path::Path,
    given: &[String],
) -> Result<()> {
    use crate::consent;
    if !given.is_empty() {
        let expected = setup::project_config_bytes(source)?;
        let listed: Vec<String> = given.iter().map(|c| format!("  {}", c.trim())).collect();
        let body = format!("Save these checks?\n{}", listed.join("\n"));
        let rows = [Choice::new("Save these checks"), Choice::new("Cancel")];
        if ui.select(&body, &rows, 0).await? != Some(0) {
            return ui.commit("Nothing changed.");
        }
        setup::save_typed_checks(source, given, expected)?;
        ui.commit(&format!("Approved checks saved:\n{}", listed.join("\n")))?;
    }
    let root = consent::project_root(source)?;
    let commands = consent::effective_checks(&root)?;
    if commands.is_empty() {
        return checks(ui, source).await;
    }
    let current = consent::consent(state, &root)?;
    let listed = commands
        .iter()
        .map(|command| format!("  {command}"))
        .collect::<Vec<_>>()
        .join("\n");
    let standing = match &current {
        consent::CheckConsent::Valid(_) => "Work here runs them by themselves.",
        consent::CheckConsent::Changed { .. } => {
            "Work here asks first: you allowed other commands, and the checks changed since."
        }
        consent::CheckConsent::OutdatedScope => {
            "Work here asks first: the earlier consent did not cover typed attach, finish, or session-end checks."
        }
        consent::CheckConsent::UnsupportedVersion(_) => {
            "Work here asks first: this consent record uses an unsupported version."
        }
        consent::CheckConsent::NotGranted => "Work here asks you before running them.",
    };
    let body = format!("Project checks\n{listed}\n{standing}");
    let toggle = if current.is_valid() {
        "Stop letting Work run these checks by themselves"
    } else {
        "Let Work run these checks by themselves…"
    };
    let rows = [
        Choice::new("Change checks…"),
        Choice::new(toggle),
        Choice::new("Back"),
    ];
    // Focus starts on what the person most likely came for: letting Work run
    // the checks (Allow is still a choice of its own), or, once Work may,
    // changing them. Stopping takes effect at once, so it is never focused.
    let focus = if current.is_valid() { 0 } else { 1 };
    match ui.select(&body, &rows, focus).await? {
        Some(0) => checks(ui, source).await,
        Some(1) if current.is_valid() => {
            consent::revoke(state, &root)?;
            ui.commit("Work in this project now asks you before running its checks.")
        }
        Some(1) => {
            let body = format!(
                "Let Work in this project run these checks by themselves?\n{listed}\n{}",
                consent::SCOPE
            );
            let rows = [Choice::new("Allow"), Choice::new("Cancel")];
            if ui.select(&body, &rows, 1).await? != Some(0) {
                return ui.commit("Nothing changed.");
            }
            consent::grant_exact(state, &root, &commands)?;
            ui.commit("Work in this project will run these checks by themselves.")
        }
        _ => Ok(()),
    }
}

pub(super) async fn checks(ui: &mut Ui, source: &std::path::Path) -> Result<()> {
    // With checks configured, a suggestion chosen joins them: they stay
    // selected until the person clears them, and only Save writes.
    if !crate::consent::effective_checks(source)?.is_empty() {
        anyhow::ensure!(
            choose_project_checks(ui, source).await?,
            "check selection cancelled"
        );
        return Ok(());
    }
    let expected = setup::project_config_bytes(source)?;
    let commands = setup::check_choices(source);
    let mut choices = commands.iter().map(|c| Choice::new(*c)).collect::<Vec<_>>();
    choices.push(Choice::new("Other command…"));
    choices.push(Choice::new("Continue without checks"));
    choices.push(Choice::new("Back"));
    let body = "Choose checks\nA check runs project code with your permissions. Choosing a command approves it for this project; it does not prove task-specific correctness.";
    match ui.select(body, &choices, 0).await? {
        Some(i) if i < commands.len() => {
            setup::save_checks(source, &[commands[i]], expected)?;
            ui.commit(&format!("Approved check saved: {}", commands[i]))
        }
        Some(i) if i == commands.len() => {
            let Input::Submit(typed) = ui
                .command_prompt("Check command (runs in the project with your permissions)")
                .await?
            else {
                anyhow::bail!("check selection cancelled")
            };
            setup::save_typed_checks(source, std::slice::from_ref(&typed), expected)?;
            ui.commit(&format!("Approved check saved: {}", typed.trim()))
        }
        Some(i) if i == commands.len() + 1 => Ok(()),
        _ => anyhow::bail!("check selection cancelled"),
    }
}
