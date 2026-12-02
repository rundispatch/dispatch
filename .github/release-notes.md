## Dispatch 0.6.0: Your orchestrator, connected

Many people now tell one coding agent to split a task and hand the parts to others. In
0.5.1 Dispatch kept each worker's Work coherent, but the orchestrating happened around
it: you launched the workers, read their screens, typed their follow-ups and asked what
was ready.

In 0.6.0 your orchestrating agent does that through Dispatch's MCP server, `dispatch
mcp`, from Claude Code, Codex, Cursor or Hermes [[C2: keep Hermes here only if its MCP
cells pass on the release build; otherwise say it is registered but not yet tried as an
orchestrator]]:

- it sees every Work in the project, with its verdict, what waits on you and what is ready
  for review (`work`, `status`);
- it waits for the moment a Work finishes, needs you or changes verdict, instead of
  polling (`wait`);
- it launches the agents you allowed, each on a task it gives, as native runs in their own
  snapshots of the project (`start`);
- it tells a live Claude Code or Hermes worker something, relayed verbatim through the
  hooks that already carry Dispatch's notes (`send`);
- it gets what can land, in order and why, with the exact `dispatch accept` command for
  you to type (`propose_landing`).

No tool lands anything: landing stays yours. In `dispatch setup` you can connect the
server to your agents and allow, per project, which agents an orchestrator may launch,
from two rows of its last screen that someone who orchestrates nothing can pass by.
Setup's own screens are shorter too, each a question with its full text one row away. The
new guide is `docs/orchestrating.md`.

### `dispatch mcp`

- **A local server for one project.** JSON-RPC 2.0 on stdin and stdout, one message per
  line. Your agent's runtime starts it in the project it works in, and it serves that
  project: from a subdirectory or a linked worktree, the main worktree. Stdout carries the
  protocol only. It is not a daemon, a socket or a network listener, and it uploads
  nothing. `dispatch mcp --help` says what its tools do: "Its tools read the project's
  Work, wait on it, launch what your launch consent allows and relay messages; only you
  land Work, with dispatch accept".
- **`work`** gives one row per Work in progress, result waiting for review, and Work that
  finished in the last hour: the rows `watch --json` prints, with what each was asked to
  do, where it works, whether it is a Claude Code subagent, its verdict and reason, whether
  it waits on you, whether it was asked to catch up, whom it touches, how many files it
  changes and whether it is ready for review. While nothing watches the project it says
  so: verdicts, needs-you and interactions are kept only while `dispatch start` watches.
- **`status`** gives one Work in full, as `dispatch status <id> --json` prints it. For a
  native run that includes `final_message`, the agent's final message as its adapter parsed
  it, at most 4,000 characters and ending in `…` when cut, so an orchestrator can read what
  a launched agent said.
- **`wait`** answers as soon as a Work changes from the row the server last gave: it needs
  you, its verdict changed, or it finished. It waits on the Work it is given, or on every
  Work, Work that appears meanwhile included. Without ids it also wakes when Work this
  server gave before, by `work` or `wait`, lands, is rejected, closed or superseded, even
  after that Work has left `work`'s listing. Otherwise it answers `timeout` after
  `timeout_s`, 50 s by default, below the shortest limit measured on 2026-11-18: Cursor
  Agent 2026.11.13 returned a 50 s call and timed out a 130 s one (about 60 s), Codex
  0.170.0 timed out at 300 s, and Claude Code 2.1.296 let 200 s and 650 s calls finish (at
  least 650 s). Hermes was not measured. A client may ask for up to 900. While nothing
  changes it only checks files, at most every 500 ms, and reads no database.
- **`propose_landing`** gives what `dispatch accept` without an ID would land now: the
  members in order with why, the digest, and `dispatch accept --expect <digest>`; and each
  result left out, with its verdict and reasons, which say why it cannot simply land: its
  own checks failed, were inconclusive or did not run, it cannot be applied, or its
  worktree is gone and Dispatch kept only the changes it last saw, or none. A result left
  out after being judged with the members has no command. One not judged with them carries
  its own `dispatch accept <id>` only when that would land it as it is. When the only
  result waiting for review can land, it is the member, with its reasons. It records
  nothing and waits for no lock: while checks or a landing hold the source, it says `The
  source is busy with checks or a landing; call again shortly.`
- **No tool can land.** No tool lands, accepts, rejects, closes, refreshes or retries
  anything. `tests/mcp.rs` calls every tool with valid, missing, wrong and unknown
  arguments over Work in every state, and checks that nothing a landing, a review or a
  close would change has changed, and that stdout held only protocol lines.

### Launches, under your consent

- **Allow it once per project,** from *Let an orchestrator start agents here…* on `dispatch
  setup`'s last screen:

  ```text
  Let an orchestrator start agents here?
  With your permissions, not in a sandbox, the same as --allow-unsafe-local.
  Nothing lands until you run dispatch accept.
  ```

  Tick the agents found on PATH an orchestrator may start, each shown with the model the
  project sets for it; set how many of the project's native runs may run at once (3 unless
  you change it); then *Allow*. Nothing is ticked at first, and focus starts on *Back*. On
  a short pane the warning stays whole and the rows scroll. *Show exactly what runs* prints
  the whole acknowledgement: each agent runs on this machine with your permissions, not in
  a sandbox, in its own snapshot of the project, and the project's checks run there too;
  allowing it is the same acknowledgement as `--allow-unsafe-local`, given once for these
  agents; and each agent's executable and the checks. Only setup at a terminal gives the
  consent, and it is kept in Dispatch's state, never in the repository.
- **`start {agent, task}`** launches that agent as `dispatch run --agent <agent>` does,
  detached, with the task verbatim, and answers with the run's id once the run is created,
  or within 5 s while it is still being prepared.
- **What it refuses,** each in one sentence that says what to do:
  - any launch before you gave a consent: ``Nothing may be launched here until the person
    allows it, with `dispatch setup` in a terminal.``;
  - an agent the consent does not name, which the refusal lists;
  - an agent whose command, or the project's checks, changed since you allowed it: ``This
    project's command or checks for Claude Code changed since the person allowed
    launches; ask them to allow it again with `dispatch setup`.``;
  - a launch above the cap: `2 of this project's native runs are running, and its launch
    consent allows 2 at once; wait for one to finish, then start again.` The cap counts
    what is running, your own native runs included. A run waiting on you, for an answer or
    for your review, holds no place;
  - a project whose `dispatch.yml` forwards environment variables: only you launch those,
    at a terminal, with `--allow-forwarded-env`.
- **Recorded.** Each launch is `launch.requested {by: "mcp", client, agent}` on its run,
  right after `run.created`, with the name the MCP client gave itself. The task and the
  run's own output are kept in `<state>/started/`, readable by you alone.
- **Never again by itself.** A launch that exits before its run is created is reported
  once, by `start`, `work` or `wait`, with the end of its log, and never launched again.
- **A limit.** `start` checks the consent, and the run it starts trusts that check. The run
  reads `dispatch.yml` again milliseconds later, and looks up the agent's executable on PATH
  again only when the agent starts, after the snapshot and any baseline checks. A change to
  either in between is not caught.

### Messages to live workers

- **What arrives.** `send {id, text}` relays your orchestrator's words to the live session
  of a Work, exactly as written, under one label line:

  ```text
  Message from the orchestrating session (claude-code):
  <the message>
  ```

  The name is the one the orchestrator's runtime gave when it connected (Codex gives
  `codex-mcp-client`, Cursor `Cursor`). Nothing is trimmed, wrapped or cut: a message
  that does not fit in one delivery of 8,000 characters, as Claude Code counts them, with
  its label, is refused.
- **Where.** A Claude Code session or subagent, or a Hermes session, whose Work is in
  progress and whose session is open. It comes through the inbox and hooks that carry
  Dispatch's notes, after any notes waiting there, once, and only to a session of that
  Work: one the Work records or, in the interactive Claude Code CLI, one its worktree's
  own Claude Code lock names. It comes with the result of the session's next tool call,
  from its waiter within about a second when an idle Claude Code session has one, or
  before Hermes's next turn. `send` answers which: `next_tool_call`, `waiter` or
  `next_turn`. For Work whose one open session is discovery's, found by its lock, `send`
  answers `next_tool_call`; an idle session's waiter can still bring it sooner.
- **Refused** for Codex, Cursor and native runs (`No hook carries messages to Codex.`), for
  Work that is finished or closed, whose session ended or whose workspace was removed, and
  for a subagent that stopped, which is not woken; and, after waiting up to 5 s as typed
  commands do, for Work that stays busy (`Work <id> is busy; call again shortly.`), with
  nothing sent. Each refusal is judged again once `send` has the Work's lock.
- **Recorded as messages, never as notes:** `message.written {message, text, client}`,
  `message.delivered {message, via}` and `message.expired {message, lifecycle}`. The note
  queries count none of them, and nothing is claimed about whether an agent acts on a
  message. Dispatch's own notes and asks stay its own fixed text.

### Connect your agents

- **From *Connect your agents to Dispatch…*** on `dispatch setup`'s last screen, for each
  of Claude Code, Codex, Cursor and Hermes found on PATH, for your user, in every project:

  ```text
  Connect your agents to Dispatch?
  A connected agent can see this project's Work and wait on it; its tools land nothing.
  This is for your user, in every project; each file changed keeps a backup.
  ```

  Each agent's row names the file it changes and starts ticked while the agent lacks the
  server; focus starts on *Back*, and *Show exactly what changes* prints exactly what is
  run or written for each. What it writes:
  - Claude Code: through its own CLI, `claude mcp add --scope user dispatch -- <dispatch>
    mcp`.
  - Codex: a marked `[mcp_servers.dispatch]` block at the end of `config.toml`, with
    `default_tools_approval_mode = "approve"`, without which `codex exec` refuses every
    call to the server's tools.
  - Cursor: `mcpServers.dispatch` in `~/.cursor/mcp.json`.
  - Hermes: a marked `mcp_servers:` block at the end of `config.yaml`, or, when the file
    has an `mcp_servers:` key of its own, the lines to add under it by hand.
- **Kept safe.** Every other byte of Codex's and Hermes's files is kept, and Cursor's other
  settings. A file Dispatch writes is left readable by you alone, with what it held kept
  beside it. A `dispatch` server of your own, and a file Dispatch cannot read, are left as
  they are.
- **Updates and removal.** An agent whose server runs an earlier Dispatch's path, or a
  release's, shows `(update)` and starts unticked, so Connect replaces it only when you
  tick it. A connected agent's row reads `connected in <file> · Remove…` and opens the
  removal confirm, with focus on *Cancel*; Runtime integrations… lists and removes the
  server too. Only Dispatch's own entry goes.

### Setup, shorter

- **The steps are 0.5.1's,** then a last screen: the checks, the check consent, Claude
  Code's hooks and Hermes's hooks, then `This project is set up. Dispatch watches it in the
  background.`, with `Done` (it starts watching), `Connect your agents to Dispatch…`, `Let
  an orchestrator start agents here…` and `Agents Dispatch launches…`. Each row but Done
  comes back to it.
- **Each screen is a short question** with two or three lines:

  ```text
  Claude Code: track its sessions as Work?
  Adds Dispatch's hooks to ~/.claude/settings.json.
  Your other settings stay; a backup is kept.
  ```

  Its *Show exactly what changes* row (*Show what this covers* for the check consent,
  *Show exactly what runs* for launches) prints the full text the screen sums up (for the
  hooks and the check consent, the text 0.5.1's screen showed) to the scrollback, then the
  same screen returns.
- **Focus** starts on Skip, Back or Cancel, as before, and now stays on a row after a
  toggle or a count change, in `dispatch setup --checks` too.
- **Every choice says what it did,** in one line, Skip included: `Skipped: nothing changed
  in ~/.claude/settings.json.` A step that is not offered says why: `Claude Code hooks:
  claude not found on PATH.`
- **Esc on the last screen** starts and stops nothing, and says `Setup stopped; Dispatch is
  still watching this project.` or `Setup stopped; Dispatch is not watching this project.`,
  or `Setup stopped; later steps were left unchanged.` when it cannot tell. Esc on an
  earlier step ends setup with `Setup stopped; later steps were left unchanged.`, as
  before.

### `watch --json`

Work objects gain `task`, `workspace`, `subagent`, `files_changed`, `ready_for_review` and
`asked_to_catch_up`: the rows `dispatch mcp`'s `work` gives. Every existing key keeps its
name and value, and a row is printed again when only a new key changes.

### Fixed

- `dispatch accept <id>` landed a result whose own checks failed, or were inconclusive,
  when no merged checks ran because the merged result was the Work's own tree (the source
  had not moved, or `coherence.accept: strict`). Those checks are that tree's checks, so
  accept now refuses: `<id> was not applied: its own checks failed, and the merged result
  is the Work's own tree, so they are its checks. Nothing was applied and no review was
  recorded. Next: dispatch show <id> for its checks' output, then dispatch reject <id>.`
  `--despite-refresh` does not get past it, and `finish`, `check` and accept's batch list
  no longer suggest accept for such a result.
- A STOP that finds a result's change already in the source names the Work that landed it,
  now also in the moment just after that landing, before its `metadata.json` is written.
- A menu taller than its pane hid its lower rows, and the arrow went on to rows nobody
  could see. The hooks screens, whose full JSON or YAML could be taller than the pane, were
  the worst: their choices could be off screen, as in 0.5.1. Every menu now keeps its
  focused row in view at any height: when it does not fit, the blank line before its rows
  goes first; then a body that leaves room for two rows stays whole and the rows scroll,
  and a taller body is cut and leaves the rows the room: every row in view when they fit,
  and always the focused one.
- A Claude Code session whose shell had `cd`'d into another Work's worktree registered
  itself there at its next compaction, and closed that Work's ready result as superseded,
  or joined that Work in progress. A compaction now registers nothing.
- Notes, messages and asks to catch up now go only to a session of the Work they are for:
  one the Work records or, in the interactive Claude Code CLI, one its worktree's Claude
  Code lock names. A session resumed from the main checkout into Work whose sessions ended
  takes that Work's notes that way, with any message or ask already waiting; that Work gets
  no new ask, and `send` refuses it, since asks and messages go only to Work with an open
  session. A session's waits and end are recorded on its own Work, wherever its shell is.
- A run could fail at launch with `failed to clone the frozen baseline: … failed to copy
  file`, or start in a workspace missing some of the baseline's Git objects: Git's
  automatic maintenance, started by the baseline's own commit, packed the baseline while
  Dispatch copied it (seen on macOS with Apple Git 2.54). Dispatch's private repositories
  now turn Git's automatic maintenance off.
- A native run in a Git project whose `.git/info/exclude` ignores files that exist (Claude
  Code writes such lines) no longer fails with `candidate workspace has unexpected
  changes`. A run no longer copies other worktrees the project ignores: on Dispatch's own
  integration clone the baseline went from 60 GB and 21 s to 12 MB and 4.6 s (release
  builds, load averages 34 to 37 and 28 to 30).
- A mid-run stop is recorded once: a verdict that arrives while the agent is being stopped
  is kept as a verdict, not as a second stop.
- A write that fails to commit no longer makes the run's next write fail as a concurrent
  change.
- When discovery cannot track a session yet, the owner's log now names what failed first,
  then the session, and says it looks again at the next tick. A listing that fails while
  Git adds another worktree reads as the repository's failure, not the session's.
- An empty `CLAUDE_CONFIG_DIR` counts as unset. Setup put Claude Code's hooks in
  `settings.json` in the current directory before.
- Two backups of Hermes's `config.yaml` made in the same second no longer share a name.
- A Work's `metadata.json` and `events.jsonl` no longer go back to an older state when a
  read and a write cross. Finishing Work now commits its finished state and its finish
  event as one: a failure between them no longer leaves the Work finished with no finish
  event, and `wait` no longer reports a finish that `metadata.json` doesn't show yet.
- A note, message or ask to catch up is now recorded as delivered only once the hook that
  took it has read it. Before, an owner tick between a hook's claim and its read could
  record one the agent never got. This was seen once, on macOS under load.
- On macOS, an agent or a check that Dispatch started while it was creating another
  command's pipes could inherit them, and that command's reader waited until the agent or
  check exited: a native run's mid-run watcher recorded no verdict until its agent exited,
  and the owner's ticks waited for a finish's checks. Dispatch now starts its children one
  at a time, so none can hold another's pipes.

### Measured, honestly

This release's second wave of work was orchestrated through the candidate's own `dispatch
mcp`, by one Claude Code session, with the person approving each landing.

- **Proven on itself:** [[C2: hand steps per landed Work (0.5.0: 5.5), hand-orchestration
  failures (0.5.0: 8) and screen polls in wave 2, from the integrator's record]].
- **`wait`:** [[C2: the time from a finish, and from a needs-input, to `wait`'s answer, and
  an idle `wait`'s CPU, on the release build, with the load]].
- **MCP conformance** (`docs/harness-conformance.md`, "MCP cells"): [[C2: per harness, the
  connect, start, wait, send and proposal cells, with an orchestrator driving two workers
  from task to proposal; Claude Code also through worktree subagents]].
- **Counts from the documented queries:** [[C2: this build's notes, asks and batches, as
  0.5.1's notes give them]].

Nothing here says tokens, minutes or money were saved.

### Upgrading to 0.6.0

- No migration; the schema stays at 24.
- `dispatch setup` has the shorter screens and the new last screen ("Setup, shorter"),
  and a script that reads its `--plain` output sees them. Connecting and launches are
  rows of the last screen, and passing them by changes nothing. The hooks of Claude Code
  and Hermes, the check consent, the standing native consent and the agent profiles are
  unchanged, so nothing asks again.
- 0.5.1 has no `dispatch mcp`, so an agent still configured to start it with a 0.5.1 binary
  gets `error: unrecognized subcommand 'mcp'`. Before going back, remove Dispatch's server
  from each agent with the 0.6.0 binary, from its `· Remove…` row on the connect screen or
  in Runtime integrations….
- "Upgrading to 0.6.0" in `docs/release-install.md` has the details. As since 0.4.17, the
  next command after an upgrade in place restarts the owner.

### Not in 0.6.0

- Task splitting. Your orchestrator splits the task; Dispatch never does.
- Landing, refresh or retry by an agent, and stopping a run through `dispatch mcp`.
- Messages to Codex, Cursor or native runs mid-run: no hook carries them.
- Waking a subagent that stopped, and a waiter for a Claude Code session wrapped by
  `dispatch attach -- claude`: its message comes at its next tool call or start.
- Tracking Hermes's `delegate_task` children apart from their parent: they share its
  directory.
- Claude Code `--bg` sessions as `start`'s launcher. Native runs are the one path for all
  four agents.
- A launch consent that pins an agent profile of yours in `resources.yml`: it pins the
  project's command and checks.

Production code under `src/`, excluding `#[cfg(test)]` items, grew by 2,966 non-blank lines
since 0.5.1 (2,456 without comment lines), against an estimate of 900 to 1,300 for the
connector before the work began:
- the server and its six tools, 1,076 of them (958);
- setup, with its two new steps, its last screen and its short screens, 603 (540);
- registration in each agent, 481 (387);
- the message relay and delivery by session, 286 (194);
- accept's refusal for a Work's own checks, the landing proposal and a run's final
  message, 184 (127);
- the launch consent, 114 (96);
- wave 2's other fixes (snapshots, projections, one spawn at a time and smaller ones),
  127 (84);
- and the rest, the command line, `watch`'s rows, the owner and small changes elsewhere,
  95 (70).

Site impact: new command `dispatch mcp`, a local MCP server for one project whose six tools (`work`, `status`, `wait`, `start`, `send`, `propose_landing`) see, wait on and launch Work and relay messages, and none of which lands; `dispatch setup`'s screens are shorter, each a question with its full text a Show row away, focus stays on a toggled row and every choice says in one line what it did; its flow is 0.5.1's (checks, check consent, Claude Code's hooks, Hermes's hooks), and a new last screen, `This project is set up. Dispatch watches it in the background.`, replaces "Project setup is ready" with the rows `Done`, `Connect your agents to Dispatch…` (Claude Code, Codex, Cursor and Hermes, for your user), `Let an orchestrator start agents here…` (per project: which agents and how many native runs at once, the `--allow-unsafe-local` acknowledgement for them) and `Agents Dispatch launches…`, and Esc there says whether Dispatch still watches the project; Runtime integrations lists and removes Dispatch's MCP server; `dispatch accept <id>` refuses a result whose own checks failed or were inconclusive when the merged result is the Work's own tree, with a new line (`<id> was not applied: its own checks failed, and the merged result is the Work's own tree, so they are its checks. …`) and the next step `dispatch show <id>`, then `dispatch reject <id>`, which `finish` and `check` now give for such a result in place of `dispatch accept`; `status --json` and `run --json` gain `final_message`; `dispatch mcp --help` ends "…; only you land Work, with dispatch accept"; `watch --json` work objects gain `task`, `workspace`, `subagent`, `files_changed`, `ready_for_review` and `asked_to_catch_up`; the claims gain launches by an orchestrator under that consent and an orchestrator's messages relayed verbatim under a label to live Claude Code and Hermes sessions; notes, messages and asks go only to a session of the Work they are for (one the Work records or, in the interactive Claude Code CLI, one its worktree's Claude Code lock names), and a Claude Code compaction no longer registers a session where its shell is; the limits' "never launches" holds for the watcher, not for `dispatch mcp`'s `start`.
