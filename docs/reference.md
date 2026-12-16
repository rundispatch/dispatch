# Dispatch reference

Commands, configuration and current boundaries, versioned with the code. The
[README](../README.md) says what Dispatch is and how to start, and
[rundispatch.sh/docs](https://rundispatch.sh/docs) has the guides.

## Core commands

```text
dispatch setup [codex|claude | --checks [--verify command]...]
dispatch resources
dispatch run "<task>" [--source path] [--agent claude|codex|cursor|hermes]
dispatch run "<task>" --json|--jsonl
dispatch status [run-id] [--json|--jsonl]
dispatch diff [run-id]
dispatch accept [run-id] [--expect <Δ digest | batch digest>]
dispatch reject [run-id]
dispatch close <run-id> --reason unfinished|workspace-removed|already-present|superseded [--replacement run-id]
dispatch explain [run-id]
dispatch check [run-id] [--json] [--merged [--allow-unsafe-local]]
dispatch refresh [run-id] [--allow-unsafe-local] [--json|--jsonl]
dispatch answer <run-id> <question-id> --revision n --answer text [--json]
dispatch cancel <run-id> <question-id> --revision n [--json]
dispatch attach [--workspace path] [--auto-apply] [-- command...]
dispatch finish <run-id> [--allow-unsafe-local]
dispatch start [--root path]
dispatch watch [--root path] [--json]
dispatch stop [--root path]
dispatch mcp [--root path]
dispatch clean [--dry-run] [--yes]
dispatch serve [--root path] [--json]
dispatch history [--limit count]
dispatch version
```

Without a run ID, `status`, `diff`, `explain`, `check`, and `refresh` resolve the latest relevant single-result run for the current source tree; `status`, `diff`, `explain` and `check` print which run they describe. `reject` without an ID acts only when exactly one result waits for review for the source; with none or several it changes nothing and lists the explicit commands. `accept` without an ID does the same, except in a Git project where two or more waiting results can land together: it then proposes landing them as one batch (see "One-shot CLI"). Since 0.6.1, when stdin or stdout is not a terminal, `accept` with neither an ID nor `--expect` lands nothing, even when only one result is waiting: it shows that result and the command that lands it. `close` and `finish` always need an ID. An explicit ID may be a unique, case-insensitive prefix; an ambiguous one is refused. `--task-file path|-` reads a task from a file or stdin, and `--source path` overrides the current directory.

`run --json` writes one versioned result object to stdout. `run --jsonl` writes each committed, sequenced event followed by a final result object; `status --jsonl` replays that committed journal. Machine modes require non-interactive authorization flags when local execution needs acknowledgement, keeping stdout parseable.

Advanced automation can follow committed events without controlling execution:

```bash
dispatch events <run-id> --after 0 --until attention --timeout 30
dispatch events <run-id> --after <cursor> --until finished --timeout 30
```

Output is JSON Lines with a final committed cursor. `attention` includes human
waiting or a finished outcome; `finished` waits for the core lifecycle to finish
(including a result awaiting review). Timeout exits 124 without answering,
launching, or repairing anything. Omit `--until` to replay through the current
journal. Events now include their committed `payload.outcome`, so a transient
question cannot disappear merely because it was answered before the next poll.
A cursor ahead of the journal is rejected. Historical events written before
Phase 4 remain readable, but cannot reconstruct transient states they did not
record; current state is still available.

One-shot exit codes are:

- `0`: a result is ready for review and verification passed or was not configured;
- `3`: a result is ready for review, but configured verification failed;
- `4`: the goal is waiting on a human (a durable clarification);
- `124`: the goal-wide deadline expired;
- `1`: execution or orchestration failed (including work stopped by the mid-run coherence watcher);
- `2`: command-line usage error.

`--help`, and a command that only reads and prints (`version`, `history`, `status`, `explain`, `show`, `diff`, `events`, `resources`, `check` without `--merged`, `watch --json`), is ended by `SIGPIPE` (141 in a shell) when its reader goes away. Every other command keeps running to stop its agents and checks on the way out.

The result keeps execution, verification, review, and application as separate fields. Attempt records also keep requested, resolved, and harness-observed model/effort values separate; an unknown or mismatched observed identity is not replaced by configuration.

### Resource profiles

`dispatch setup codex` or `dispatch setup claude` writes a profile to the
user-level `$DISPATCH_HOME/resources.yml` (normally `~/.dispatch/resources.yml`);
project configuration cannot enable one. A profile names the exact model, effort
and included funding you confirmed, and the account it was confirmed for:

```yaml
version: 1
allocation_enabled: true
profiles:
  - provider: openai
    funding_source: chatgpt-plus
    harness: codex
    model: your-included-model-id
    effort: low
    service_mode: standard
    runtime: local
    pool: chatgpt-codex
    tier: standard        # written for older versions; nothing selects on it
    included: true
    no_overage_verified: true
    authorization_revision: 1
    codex_account: {account_sha256: "…", checked_at: "…"}   # recorded by setup
```

`no_overage_verified` is an explicit assertion that the account cannot fall
through to paid overage; an included model name or visible credits are not
enough. Profiles without it are shown in `dispatch explain` but are ineligible.

Immediately before each launch, the adapter checks the funding identity it can
observe. Codex: authentication must be ChatGPT, no paid credits available, the
standard service tier, the configured plan, and the account setup recorded; an
identity that cannot be observed is refused. Claude: the subscription evidence
must be current, and the executable, CLI version, account and settings must
match it. A refusal names the reason and is sticky: that
`authorization_revision` stays refused, even if the account switches back,
until `dispatch setup` re-authorizes the profile with a new revision.

Claude assertions expire after at most 24 hours; revalidate the profile with
`dispatch setup`. A bounded live run passed with Claude Code 2.1.274, personal
Pro, `claude-sonnet-5` at medium effort and usage credits disabled; this is
specific to that account state and configuration. See
[provider support](provider-support.md).

### Clarification

A goal is one agent invocation. Codex may ask one essential clarification
question with this exact JSON envelope in its final `agent_message` event,
followed by a successful process exit:

```json
{"dispatch_checkpoint":{"version":1,"question":"Which behavior is required?","choices":["A","B"]}}
```

Dispatch validates the report after the agent's process has been cleaned up,
then persists a question with `lifecycle=waiting` and `waiting_on=human`. It
never pauses a live model process, and it never asks while an agent it launched
may still be running. Malformed, non-final or unsuccessful reports do not create
a question. Answer or cancel the specific question with its current revision
(available in `dispatch status <run-id> --json`):

```bash
dispatch answer <run-id> <question-id> --revision 1 --answer "A" --json
dispatch cancel <run-id> <question-id> --revision 1 --json
```

Answers are authorized by the local run owner's OS identity and accepted once.
The answer command runs one continuation from the original baseline with the
answer; a second question cannot start a third invocation. `--timeout` is one
goal-wide deadline covering baseline checks, the invocations, verification and
human waiting. There is no automatic retry, crash replay or separate `resume`
command, and the background watcher (`dispatch start`) never answers a question
or continues a goal. Pending questions and all attempt evidence survive process
exit and reload, and every launch is recorded durably, so a run is never closed
while an agent it launched may still be alive.

## How Dispatch chooses an agent

Each run uses exactly one agent:

- With profiles in `resources.yml` (written by `dispatch setup`), Dispatch uses
  the first eligible profile in file order. `--agent`, `--model` and `--effort`
  only narrow the choice. If no eligible profile matches, the run is refused
  with each profile's reason; it never falls back to an unchecked agent.
- With no profiles configured (no `resources.yml`, or `allocation_enabled:
  false`), `--agent claude|codex|cursor|hermes` runs that agent with its own
  login and no funding contract is checked.
- With neither, `dispatch run` refuses: run `dispatch setup`, or pass `--agent`.

There is no ranking, benchmark data or automatic fallback to another agent.

## Interactive loop

From a source directory, open Dispatch. Missing resources lead to guided setup
and preserve your goal. You can also configure resources first:

```bash
dispatch setup                 # checks, consent, hooks, then a last screen: Done starts watching; its rows connect your agents, allow launches, or open "Agents Dispatch launches…" for provider login and funding consent
dispatch setup --checks        # approve a known project check
dispatch setup --checks --verify 'cargo test'   # or save an exact one, no terminal needed; grants nothing
dispatch                      # direct goal → work → verification → review
```

Enter the outcome, then approve local execution for that goal. Dispatch displays
the chosen resource, work and verification. A durable clarification
appears directly in the session; submitting its answer continues automatically.
At review, enter `d` for the diff, `a` to accept and safely apply, `r` to reject,
`i` for artifact details, or `n` to leave the result pending and start another goal.
These actions retain the displayed run, question, and candidate identities.
Verification and human acceptance remain separate.

The compact inline view preserves scrollback and uses the terminal's background.
Enter submits, Alt+Enter inserts a newline, bracketed paste inserts without
submitting, Ctrl+C cancels, and Ctrl+D exits an empty editor. During work,
Ctrl+C waits for process cleanup; EOF/hangup also requests controlled cancellation.
Input entered while work is active is discarded rather than queued as another goal.

Use `dispatch --plain` for ordinary line input, `--ascii` for ASCII graph marks,
and `--no-color` (or `NO_COLOR`) for native colors. `TERM=dumb` selects plain mode.
Plain input is line-oriented; the integrated editor supports multiline paste.
Bare invocation without terminal input and output prints help and exits 2.

Use `/resources` for Accounts / Resources and `/checks` for project checks.
`dispatch resources` prints cached configuration status without a prompt or model
call. Discovery never authorizes spending. Codex and Claude use their own supported
CLI login; no Dispatch account is required. Confirm the exact model, effort and
included funding. Claude assertions expire after at most 24 hours and have an
explicit refresh path. Changed/rejected funding epochs need fresh owner consent.
No paid fallback, credits or account switch is automatic.
See [setup and review](product-guide.md), [visual system](design-system.md)
and [candidate validation](product-rc-validation.md).

## One-shot CLI

From a repository or plain directory:

```bash
cd my-project
dispatch run "Fix the retry race"
```

Local agents run with your operating-system permissions. On a terminal Dispatch asks first: `[1] This run only  [2] Allow for this project  [Enter] Cancel`. Allowing the project covers later runs and refreshes with exactly the same agent command and checks; any change asks again. A piped `y` allows one run; scripts can also use `--allow-unsafe-local` after accepting that risk.

Review and apply the result. Without an ID, `diff` shows the latest result and
names it, and `accept`, on a terminal, applies the only result waiting for review for
this source:

```bash
dispatch diff
dispatch accept
```

Off a terminal (stdin or stdout is not one), `dispatch accept` with neither an ID nor
`--expect` decides nothing, `--despite-refresh` included (0.6.1). With one result waiting
it prints the result, its verdict and reasons, and exits 1:

```text
01MA00HQVG35GD90JBG72PNXJN  attached work in wt
  Coherence: CONTINUE
  file_changed: edited file README.md changed since the work started
error: nothing was decided: to land it, run dispatch accept 01MA00HQVG35GD90JBG72PNXJN --expect 6f98f7ab526b
```

When it cannot land now, the last line is `error: it cannot land now, so nothing was
decided`; when its verdict, or accept's refusal of it, is why, the line goes on with
`. Next: <step> (or <alternative>)`, the step `check` gives. It records nothing and runs
no checks.
Several results that can land together are proposed as below, and several that cannot
are each named, as before. This prevents an accident: a process that can type a command
can also read the digest.

When the merged result is the Work's own tree (the source has not moved, or
`coherence.accept: strict`), no merged checks run, and the Work's own checks are its
checks. If they failed or were inconclusive, accept refuses, records nothing, and says
`<id> was not applied: its own checks failed, and the merged result is the Work's own
tree, so they are its checks. Nothing was applied and no review was recorded. Next:
dispatch show <id> for its checks' output, then dispatch reject <id>.`
`--despite-refresh` does not get past it ([coherence.md](coherence.md#the-accept-path)).
Under `coherence.accept: strict` the sentence reads `its own checks failed, and strict
accept runs no merged checks in their place.`, and since 0.6.1 only on a source unchanged
since the Work began: a source that changed is refused as drift first, `source has
changed since this run was created; refusing to apply <patch>`, and `check` and `finish`
give the REFRESH step.

When several wait in a Git project, `accept` proposes landing together every one it
can, behind one approval:

- **Which.** Each is finished, unapplied and waiting for review, its own checks passed
  or none are configured, and it was frozen with the same checks, execution and
  authority as the others. The rest are listed, each with why, to decide on its own.
- **Order.** A change comes before what uses it, and the one writer of a file before
  the other side. Otherwise the result that finished first comes first. Each line says
  why: `before <id>: …`, `after <id>: …` or `by finish time`.
- **Judged in turn.** Each result is judged against the source with every result
  before it, 3-way from its S0 where its context moved, so a result the earlier ones
  make stale (REFRESH) or already contain (STOP) is left out, with its reasons.
- **What you approve.** The batch digest, SHA-256 over the ordered run IDs and Δ
  digests, shown as 12 hex characters. On a terminal Dispatch asks `Land <n> results
  together?` with Cancel focused. Without one, it prints `nothing was decided: to land
  <n> results together, run dispatch accept --expect <batch digest>` and exits 1.
- **With `--expect`.** The batch is judged again under the locks and refused, with
  nothing applied, if the results that can land changed. The project's checks run once
  on all of it together. If they fail, Dispatch checks shorter prefixes, each tree once
  (at most ⌈log₂ n⌉ more runs; a tree with a recorded pass is reused), finds the first
  result they fail with, lands only the results before it, names that result with its
  logs and exits 1. If they fail with the first result alone, nothing lands, because
  the source's own checks may be failing.
- **How it lands.** The verified results are applied as one patch, under the world
  digest of the source as it was judged, and each is recorded as a single accept
  records it, naming the batch.

For example, with one result that changes the signature of `validate` and another
that calls it:

```text
2 results can land together, in this order:
  1. 01M7AS495DQCJSFDXVTAKXWMYE  Δ 35ab8c60d91a  attached work in wt-cli
       by finish time
  2. 01M7AS4AKN3RTDCFNSSKBQ2AMF  Δ 720be956c2a1  attached work in wt-changer
       before 01M7AS48: this Work changes the signature of validate (src/auth.rs), which it uses
Left out:
  01M7AS484ZM3BC5WK8YQ5H88DF  attached work in wt-user
       REFRESH: fact_broken: pub fn validate(token: &str) -> bool => pub fn validate(token: &str, strict: bool) -> bool
Batch d965aef1c1f4. The project's checks run once on all of them together; if they fail, only the results before the first one that fails land.
error: nothing was decided: to land 2 results together, run dispatch accept --expect d965aef1c1f4
```

A result's own Δ digest given to `--expect` without its ID is refused, with the command
that names it. One waiting result, an explicit ID, `--despite-refresh` and plain
directories behave as a single accept (off a terminal, without an ID or `--expect`, as
the preview above).

A result whose patch no longer applies as it is, but merges 3-way from its S0, is
CONTINUE `merged_three_way` ([coherence.md](coherence.md#l0-file-and-patch-state-coherencers)).
Accept runs the merged checks on the merged tree and, once they pass, and only if Git's
merge onto the source as it is still gives that tree, applies the patch from the source
to it, kept as `runs/<id>/delta-landed.patch`, and prints `Merged 3-way from S0; what
landed: <path>`. It then compares each path it changed with that tree: a path that
changed as the patch landed is named on stderr (`Warning: not confirmed at <paths>: …`),
and the landing is recorded either way. Δ never changes, and `--expect` names Δ's digest.

A result that edits a file without symbol support (Markdown, TypeScript, YAML, …) that
also changed in the source is CONTINUE `file_changed` since 0.6.1, where 0.6.0 said
REFRESH `fact_broken`:

```text
Coherence: CONTINUE
Analysis: files_only
World changed files: 1
  file_changed: edited file README.md changed since the work started
At accept: merged checks will run (checks.verify on the source as it is then, with this patch) and must pass before anything is applied
```

Accept lands it only once the merged checks pass on the merged tree, and refuses, saying
why, when they cannot run; `--despite-refresh` cannot stand in for them. Two disjoint
edits of one file can still contradict each other in ways your checks do not test.
Automatic application never lands such a result: it holds it for you
([coherence.md](coherence.md#automatic-application-auto-apply)).

Or reject it without changing the source tree:

```bash
dispatch reject
```

The summary at the end of the run prints these commands with the run's ID.

To run a specific agent:

```bash
dispatch run "Fix the retry race" --agent claude
```

`dispatch explain` shows which agent and resource the last task used.

## Orchestrating agents: `dispatch mcp`

`dispatch mcp` is a local MCP server for one project, on stdin and stdout (JSON-RPC 2.0,
one message per line). An orchestrating agent's runtime starts it: Claude Code, Codex or
Cursor, once `dispatch setup` has connected it (below). Setup connects Hermes too, but
Hermes 0.23.2 starts `dispatch mcp` in its gateway, outside the project, so it is not an
orchestrator in 0.6.0. The server serves the project at
`--root`, or else the main worktree of the current directory, so a server started in a
subdirectory or a linked worktree serves the whole project. Stdout carries the protocol
only, and errors go to stderr. Nothing is uploaded. The guide is
[Orchestrating agents](orchestrating.md).

| Tool | What it returns |
|---|---|
| `work` | `{watched, work}`: one row for each Work in progress, result waiting for review, and Work that finished in the last hour, the rows `watch --json` prints ([attach.md](attach.md#the-project-owner-start-stop-serve-and-watch)). The hour counts from when the Work finished, not from when its result later landed or was rejected or closed. Since 0.6.1 a result automatic application held reads `state: "held"`, and one a session went on from as new Work reads `state: "reopening"` with `ready_for_review` false until it closes. While nothing watches the project, `watched` is false and a `note` says that verdicts, needs-you and interactions are not kept until you run `dispatch start` there. `launch_failed` lists, once, each run `start` launched that exited before it was created |
| `status` | one Work in full, as `dispatch status <id> --json` prints it |
| `wait` | `{woke, work}` as soon as a Work changes from the row this server last gave: `woke` is `needs_you`, `verdict` (any change but a first `continue`), `finished`, or `timeout` after `timeout_s` (50 by default, 1 to 900). `ids` names the Work to wait on; without it, `wait` waits on every Work, on Work that appears, and on Work this server gave before, by `work` or `wait`, that lands, is rejected, closed or superseded, even after that Work has left `work`'s listing. With a `progressToken` it sends progress every 10 s |
| `start` | `{id, agent, log, note}`: a native run of `agent` (`claude`, `codex`, `cursor` or `hermes`) on `task`, detached, as `dispatch run --agent <agent>` starts it, once the run is created, or after at most 5 s while it is still being prepared |
| `send` | `{id, message, delivered_by}`: `text`, relayed verbatim to the live Claude Code session of Work `id`, and when it arrives: `next_tool_call` or `waiter`. `next_turn` is for a Hermes session, which Hermes 0.23.2 doesn't take: the message waits until the Work ends ([attach.md](attach.md#messages-from-an-orchestrating-session)) |
| `propose_landing` | `{batch, members, left_out, accept, note}`: what `dispatch accept` would land now, the members in order with why, the results left out with their verdict and reasons, and the exact command for you to type, `dispatch accept --expect <batch digest>`, or, since 0.6.1, `dispatch accept <id> --expect <Δ>` for a result that lands alone (0.6.0 gave `dispatch accept <id>`). A left-out result's reasons say why it cannot simply land: its verdict's, that its own checks failed, were inconclusive or did not run, that it cannot be applied, or what accept says before landing Work whose worktree is gone. It carries `accept` only when that command would land it as it is. When the only result waiting for review can land, it is the member, with its reasons as a left-out result's. A result a session went on from (`reopening`) is neither proposed nor left out |

Ids are this project's Work, by run ID or a unique prefix. No tool lands, accepts,
rejects, closes, refreshes or retries anything, and none splits a task. `start` launches
only what your launch consent allows, and `send` writes only a message. `propose_landing`
records no proposal and waits for no lock: while checks or a landing hold the source, it
says so at once. Only you land Work, by typing the command it gives.

These are rules of the tools, not guards. An agent with a shell runs with your
permissions: it can type `dispatch accept` itself (off a terminal, since 0.6.1, only with
an ID or a digest, which it can read too), write the launch consent file in Dispatch's
state, which is yours, or start a run with the hidden `--requested-by mcp` flag, so that
it is recorded as an MCP launch. `dispatch setup` at a terminal is the supported way to
give a launch consent.

While Dispatch is recording something on the Work, for example for a moment just after it
appears, `send` waits for it, up to 5 seconds, as typed commands do. It then judges the
Work again under its lock: a Work that finished or closed, whose session ended, or a
subagent that stopped while `send` waited is refused, as it would be without the wait, and
`delivered_by` says how the message comes as the Work is then (`waiter` if the idle
session's waiter started meanwhile). Only when the Work stays busy longer than 5 seconds
does `send` answer `Work <id> is busy; call again shortly.`, and then nothing was sent.
Limit: a `send` cancelled while it waits for a busy Work's lock is still written if the
lock frees within those 5 seconds, and recorded as `message.written`; the cancelled call
gets no answer.

### Launches

`start` launches only under the project's launch consent, which you give at a terminal in
`dispatch setup` (below).

- **Which agents.** Only those the consent names, each only while its command and the
  project's checks are as they were when you allowed it: the agent's executable as found
  then (on PATH, or where `dispatch.yml` names it), its settings in `dispatch.yml`, and
  `checks.baseline` and `checks.verify`. After a change to either, the agent is not
  launched until you allow it again. A profile in your own `resources.yml` is not part of
  the project's command, so a change to it asks nothing.
- **How many at once.** Only while fewer of the project's native runs are running than the
  consent allows (3 unless you chose another number). The cap counts what is running:
  every native run of the project not yet finished whose `dispatch run` or agent may still
  run, the ones you start yourself included. A run waiting on you, for an answer or for
  your review, holds no place. A run this server launched counts from its launch; one
  started elsewhere counts once it is created, not while it is being prepared. So the cap
  holds within one server: two servers for the same project, each with a launch still
  being prepared, can both take the last place.
- **What it allows.** The consent is the `--allow-unsafe-local` acknowledgement, given once
  for those agents. Each runs on this machine with your permissions, not in a sandbox, in
  its own snapshot of the project, and the project's checks run there too. A project whose
  `dispatch.yml` forwards environment variables is refused: only you can launch one, at a
  terminal, with `--allow-forwarded-env`.
- **Recorded.** Each launch is recorded on its run as `launch.requested`, right after
  `run.created`, with the name the MCP client gave itself (`unknown` when it gave none).
  The task and the run's own output are kept as `<state>/started/<id>.task` and
  `<state>/started/<id>.log`, readable by you alone.
- **Never again by itself.** A launch that exits before its run is created is reported
  once, by `start`, `work` or `wait`, with the end of its log, and is never launched again.
  What a launched agent makes lands only when you run `dispatch accept`.
- **A limit.** `start` checks the launch consent, and the run it starts trusts that check:
  it is launched with `--allow-unsafe-local` and does not compare again. The run reads
  `dispatch.yml` again milliseconds later, and looks up the agent's executable on PATH
  again only when the agent starts, after the snapshot and any baseline checks. A change to
  either in between is not caught.

### Setup: your agents and launches

On a terminal in a project, `dispatch setup` goes through the checks, the check consent
and the hooks, then ends on a last screen, `This project is set up. Dispatch watches it in
the background.`, with the rows `Done` (focused; it starts watching),
`Connect your agents to Dispatch…`, `Let an orchestrator start agents here…` and
`Agents Dispatch launches…`. Each row but Done comes back to that screen, so someone who
orchestrates nothing never sees the two steps below. Each is a short question; its *Show…*
row prints the full text it sums up to the scrollback, and the same screen returns. Focus
starts on *Back* and stays on a row after a toggle or a count change, and every choice
says in one line what it did.

**Connect your agents to Dispatch…**

```text
Connect your agents to Dispatch?
A connected agent can see this project's Work and wait on it; its tools land nothing.
This is for your user, in every project; each file changed keeps a backup.
```

- **One row per agent found on PATH:**
  - `[x] <Agent>   <file>`: an agent without Dispatch's server. It starts ticked.
  - `[ ] <Agent>   <file> (update)`: an agent whose server runs another Dispatch's path, an
    earlier one or a release's. Connect would replace it, so it starts unticked.
  - `    <Agent>   connected in <file> · Remove…`: already connected. Choosing it opens the
    removal confirm, with focus on *Cancel*.
  - a row that cannot be chosen, the agent's name followed by its reason: a `dispatch`
    server setup did not write, a Hermes `mcp_servers:` key of the file's own (add it there
    by hand), a server no longer as Dispatch added it, or a file Dispatch cannot read.
- **Then** *Connect*, *Show exactly what changes* and *Back*. Show prints, for each agent
  Connect would change, exactly what it runs or writes and where; for an Update, the
  existing server command first.
- **Lines:** `<Agent>: Dispatch's MCP server connected in <file>.`, or `updated`, with
  `Previous configuration: <backup>.` when a backup was kept; `<Agent>: not connected:
  <error>`; `Choose at least one agent to connect, or Back.`; `Skipped: no agent was
  connected.` (Back or Esc); `Connect: no agent found on PATH.`

**What connecting writes.** For each agent ticked, for your user, in every project: the
agent starts the server in the project it works in.

- Claude Code: its own CLI adds it, `claude mcp add --scope user dispatch -- <dispatch>
  mcp`, in `.claude.json`. Dispatch only reads that file.
- Codex: a marked `[mcp_servers.dispatch]` block at the end of `config.toml`, with
  `default_tools_approval_mode = "approve"`; without that line, `codex exec` refuses every
  call to the server's tools.
- Cursor: `mcpServers.dispatch` in `~/.cursor/mcp.json`.
- Hermes: a marked `mcp_servers:` block at the end of `config.yaml`. A `config.yaml` with
  an `mcp_servers:` key of its own is left alone, and Show gives the lines to add under it.

The command is the absolute path of the `dispatch` you ran setup with, then `mcp`, with
`--state-dir <dir>` before `mcp` when the state is not `~/.dispatch`. A file Dispatch
writes is left readable by you alone, and what it held before is kept beside it as
`<file>.dispatch-backup-<time>`. A `dispatch` server of your own, and a file Dispatch
cannot read, are left as they are.

**Removing it.** From the agent's `connected in <file> · Remove…` row, or from *Agents
Dispatch launches…* → *Runtime integrations…*, which lists Dispatch's server in each agent
(`connected`, `not connected`, `a dispatch server of your own`, or `unknown, its
configuration is unreadable`) and offers `Remove Dispatch's MCP server from <Agent>` for
each connected one. The confirm says what goes, with focus on *Cancel*: Claude Code's own
CLI runs `claude mcp remove --scope user dispatch`; Cursor loses only
`mcpServers.dispatch`; Codex and Hermes lose only the block Dispatch added, and only as it
added it. Each but Claude Code's keeps a backup. A Hermes file that `hermes config set`
rewrote is listed as `connected, but not as Dispatch added it`, with `dispatch:` under
`mcp_servers:` to remove by hand. Lines: `<Agent>: Dispatch's MCP server removed from
<file>.`, with `Previous configuration: <backup>.` when a backup was kept; `Cancelled:
nothing changed in <file>.`; and, when the removal fails, `<Agent>: not removed: <error>`
from the connect screen, or `Nothing changed: <error>` from Runtime integrations.

**Let an orchestrator start agents here…**

```text
Let an orchestrator start agents here?
With your permissions, not in a sandbox, the same as --allow-unsafe-local.
Nothing lands until you run dispatch accept.
```

- **Rows:** one per agent, `[ ] <Agent>`, with the model the project sets for it, if any,
  or, when it is not on PATH, the reason `not found on PATH`, and it cannot be chosen;
  `At most 3 running at once`, which opens `How many of this project's native runs may run
  at once?` (1 to 9); *Allow*; *Remove*, when a consent exists; *Show exactly what runs*;
  and *Back*, focused.
- **Nothing is ticked at first.** A consent already given opens with its agents ticked.
  An agent whose command or checks changed since adds a line, `Changed since you allowed
  launches, so not launched until you allow them again: <agents>.`
- **Show** prints the full acknowledgement: that an orchestrator connected through
  `dispatch mcp` may start the agents you allow, each on a task it gives, with at most N
  of the project's native runs running at once, counting your own; that each runs on this
  machine with your permissions, not in a sandbox, in its own snapshot, with the project's
  checks; that it is the same acknowledgement as `--allow-unsafe-local`; and that nothing
  they make lands until you run `dispatch accept`, though unsandboxed they can change any
  file you can. Then each agent's executable, and the baseline and verification checks.
- **On a short pane** the warning stays whole and the rows scroll, with the focused row in
  view.
- **Lines:** `Launch consent saved in Dispatch's state: an orchestrator may start <agents>
  here, with at most N native runs running at once.`; `Launch consent removed: no
  orchestrator may launch agents here.`; `Choose at least one agent to allow, or Back.`;
  `Skipped: launch consent unchanged.`; and `Launches: no agent found on PATH.` when there
  is no consent and no agent.

**What a launch consent holds.** Which of the agents found on PATH an orchestrator may
`start` in this project, each with what its launch runs ("Launches", above), and how many
of the project's native runs may run at once, 3 unless you choose another number. It is
kept in Dispatch's state, `<state>/projects/launch-<sha256 of the project root>.json`,
never in the repository. Only `dispatch setup` gives it, changes it or removes it, and
setup refuses without a terminal. That is the supported path, not a guard: the file is
yours, and any process running as you, an agent's shell included, can write it.

## Configuration and verification

Configuration is optional. Dispatch discovers `dispatch.yml`, `dispatch.yaml`, `.dispatch.yml`, or `.dispatch.yaml` at the source root. `dispatch init` can create a starting file for advanced setup.

```yaml
execution:
  backend: local
  timeout_secs: 1800
  forwarded_env: []

checks:
  baseline: []
  verify:
    - cargo test

harnesses:
  claude:
    model: null
    extra_args: []
  codex:
    model: null
    extra_args: []
  cursor:
    model: null
    extra_args: []
  hermes:
    model: null
    provider: null
    extra_args: []
```

Use the command that actually verifies the project, such as `pytest`, `npm test`, or `go test ./...`. Repository configuration cannot grant itself local-execution or environment-forwarding permission.

Before a native run's agent starts, Dispatch makes sure each program in `checks.baseline` and `checks.verify` can be found, and runs the `checks.baseline` commands, if you listed any, on the run's snapshot (S0). With an empty `checks.baseline` nothing runs before the agent: afterwards, only the `checks.verify` commands that failed are run again on S0, to tell work that broke them from a project that was already broken.

## Safety and source behavior

> **Local execution is not a security sandbox.**

Real agents and project checks run with the permissions of the Dispatch process and receive `HOME` so installed harnesses can use local authentication. Dispatch clears most other child environment variables. Configured extra variables require the separate `--allow-forwarded-env` acknowledgement and their values are redacted from persisted logs.

Dispatch freezes the source into an internal Git baseline and gives the selected agent an independent candidate workspace. It does not run the agent directly in the original tree. `dispatch accept` uses the existing safe apply path. If the source moved since the snapshot, [work coherence](coherence.md) decides whether the patch is still valid; a stale result is refused and the source is left unchanged, and the refusal ends with the next step `dispatch check` gives. With `coherence.accept: strict`, any source drift is refused. `dispatch reject` never applies candidate changes.

If verification is configured, the same commands run against the candidate and their output is retained. Without configured checks, Dispatch reports `Verification: Not configured`. Verification is mechanical evidence, not a universal code-quality judgment. A completed harness invocation is reported as `Ready for review` when its patch still holds against the source now, `Finished, but stale (REFRESH)` or `Finished, already in the source (STOP)` when it does not; failed checks are reported as `Verification failed`, never as completed or verified work, and accept refuses such a result when the merged result is its own tree ("One-shot CLI"). The summary shows the patch, the verdict and what accept would verify; a `CONTINUE` there does not mean merged checks have passed.

The local backend is the supported real-agent path in this candidate. Docker execution is advanced and experimental: users must provide a suitable image containing the agent and project toolchain.

## Events

Each run's committed events are in the `events` table, and `dispatch events` and `status --jsonl` replay them. Every payload also carries the run's `outcome`. The coherence events are listed in [coherence.md](coherence.md#events), and those of attached Work in [attach.md](attach.md#events).

0.6.1 adds no event. Events that gain values or fields in 0.6.1:
- A verdict's reasons can carry `file_changed`, and a run's `outcome.application` can be `held_for_review`.
- `result.applied` gains `delta_digest` on every landing, `gate` (`path`, `validity`, `overridden`, `checks`) and `trees` (`before`, `expected`, `after`, `matches`), and a batch member carries the batch's patch as `landed_patch`, `landed_digest`, `confirmed` and `unconfirmed`. It is committed with the applied state in one transaction ([coherence.md](coherence.md#the-accept-path), "What each landing records").
- `auto_apply.blocked` gains `checks` and the reason `file_changed_requires_review`.
- `coherence.merged_checks` and `checks.reused` gain the `by` `auto_apply`: automatic application records its merged checks, every attempt.
- `interaction.outcome` has `classifier_version` 2, and each counterpart of `interaction.landed` gains `names` ([coherence-validation.md](coherence-validation.md#measuring-interactions-049)).
- `runtime.session_ended` has a new reason, `not_running`: a Claude Code subagent's run that stopped under its agent lock ended once a later stop of its parent session listed neither it nor any task its stop listed. Its payload adds `stop` and `later`, each `{"at", "event", "agent", "tasks": [{"id", "type"}]}` ([attach.md](attach.md#subagents)).

New in 0.6.0:

| Event | When | Payload |
|---|---|---|
| `launch.requested` | right after `run.created`, on a run that `dispatch mcp`'s `start` launched ("Launches", above) | `{"by": "mcp", "client", "agent"}`; `client` is the name the MCP client gave itself, or `unknown` |
| `message.written` | an orchestrating session's message was put in the Work's inbox ([attach.md](attach.md#messages-from-an-orchestrating-session)) | `{"message": <ULID>, "text", "client"}`; `text` as sent, without the label line |
| `message.delivered` | the owner saw a hook take and read it; timed when the hook took it | `{"message", "via"}`, `via` as for `note.delivered` |
| `message.expired` | the Work stopped being in progress before a hook took it | `{"message", "lifecycle"}` |

Events that gain values in 0.6.0:
- `note.delivered` has a new `via`, `wake`: an idle Claude Code session's waiter delivered the notes waiting before a message (in the table below).

New in 0.5.1:

| Event | When | Payload |
|---|---|---|
| `subagent.stopped` | a Claude Code subagent's `SubagentStop` kept its Work's exact Δ ([attach.md](attach.md#subagents)) | `{"agent_id", "sessions": [<session id>], "files_changed"}` |

Events that gain values in 0.5.1:
- `runtime.session_ended` has a new reason, `subagent_stop`: a subagent's run that started without its agent lock, as a run resumed with `SendMessage` does, ended at its `SubagentStop`.
- `catchup.delivered` has a new `via`, `subagent_stop`, and `note.delivered` a new `via`, `SubagentStart` (both in the tables below).
- A subagent's session, in `runtime.session_started` and the Work's record, carries `subagent`: `{"parent_session", "agent_id", "agent_type", "locked", "stopped_at", "kept_on"}`. Every other session has none.

New in 0.5.0:

| Event | When | Payload |
|---|---|---|
| `batch.proposed` | `dispatch accept` without an ID proposed a batch; on every result it judged, members and left out | `{"batch", "members": [{"run_id", "delta_digest", "why"}], "left_out": [{"run_id", "decision", "reasons"}]}` |
| `batch.verified` | `accept --expect <batch>` ran, or skipped, the merged checks; on every member | `{"batch", "tree", "passed": true \| false \| null, "runs", "lands", "failed": <run id> \| null}`; `runs` counts the check runs that ran commands, bisection included, not reuses; `passed` is `null` when the checks were skipped |
| `batch.landed` | the verified results landed as one patch; on each landed member | `{"batch", "members", "tree", "patch", "patch_digest", "world_before", "world_after", "confirmed", "unconfirmed"}` |
| `catchup.written` | the owner wrote or added to an ask for live Work to catch up with landings ([attach.md](attach.md#catch-up-in-place)) | `{"landings": [<run id>], "targets", "text"}`; `landings` are the ones new in this write, `text` the whole ask |
| `catchup.delivered` | the owner saw a hook take and read the ask; timed when the hook took it | `{"via": "stop" \| "wake" \| "verify" \| "turn" \| "subagent_stop", "landings"}`; `subagent_stop` since 0.5.1 |
| `catchup.expired` | before a hook took the ask, the Work's S0 moved to a source recorded at or after its landings, or the Work was no longer in progress | `{"why": "s0_moved" \| "left_working", "landings"}` |

Events that gain fields in 0.5.0:
- A batch member's `result.applied`, `interaction.landed`, `review.accepted`, `coherence.merged_checks` and `checks.reused` carry `batch`, the batch digest. The merged checks are recorded on the first member, with `members` (the results in the checked tree); the other members record `checks.reused` naming that run. A member's `interaction.landed` lists none of the Work that landed with it as a counterpart.
- `result.applied` of a 3-way landing also has `delta_digest` (Δ, what `--expect` names), `landed_patch`, `landed_digest`, `confirmed` and `unconfirmed` (the paths that did not hold the merged tree once applied).
- `ReasonCode` gains `merged_three_way`.

New in 0.4.18:

| Event | When | Payload |
|---|---|---|
| `attach.s0_moved` | the project owner moved attached Git Work's S0 to a recorded source or the root's HEAD that the workspace's HEAD descends from, or back when it no longer does | `{"from", "to", "workspace_head", "proof": "ancestor of workspace HEAD" \| "workspace HEAD no longer descends from S0", "recorded_at", "landed_run": <run id> \| null, "delta_before_sha256", "delta_after_sha256"}` |
| `note.written` | the owner put a note in the Work's inbox | `{"note": <16 hex characters>, "text"}` |
| `note.delivered` | the owner saw a hook take and read the note; the event's time is when the hook took it | `{"note", "via": "PostToolUse" \| "SessionStart" \| "SubagentStart" \| "pre_llm_call" \| "wake"}`; `SubagentStart` since 0.5.1, `wake` since 0.6.0 |
| `note.expired` | the Work stopped being in progress before a hook took the note | `{"note", "lifecycle"}` |
| `note.touched` | the first change the Work's Δ made, after the note was written, at a target the note named: the declaration, compared by its full text, or the file for a textual overlap; once per target | `{"note", "key": [kind, other run, path, name, change]}` |

`runtime.session_ended` (from a hook) and `runtime.needs_you` are now recorded by the project owner from a file the hook left, at the time the hook saw them; their payloads are unchanged.

## Local state and artifacts

Normalized state lives in `~/.dispatch/dispatch.db`; `--state-dir` or `DISPATCH_HOME` overrides that location. Per-run evidence lives under `~/.dispatch/runs/<run-id>/`, including the frozen baseline, candidate workspace, bounded stdout/stderr, structured agent output, checks, patch, events, and inspectable metadata.

After a landing on a Git project, Dispatch records the project's source as a commit and points `refs/dispatch/source` in that repository at it, with a reflog entry `dispatch: Work <id> landed`. A batch makes one commit, `dispatch: <n> results landed together (batch <12 hex>)`, and one `sources.json` entry per result, all naming it. No branch, HEAD, index or file of yours changes. Notes for live agents, and the marks hooks leave for the project owner, are files under `<state>/inbox/` and `<state>/marks/`; an orchestrating session's messages wait in the same inbox. A project's launch consent is `<state>/projects/launch-<sha256>.json`, beside its check consent, and the task and log of each run `dispatch mcp`'s `start` launched are in `<state>/started/`. Asks to catch up are files under `<state>/catchup/` (`<key>.json` pending, `delivered/<ULID>.<via>.json` taken by a hook (`.<ULID>.<via>.json` while the hook reads it, and left there if the hook stopped before reading it), `work/<key>.json` the landings each Work in progress was asked about), and each Claude Code session's newest waiter is named in `<state>/waiters/<session>`. A 3-way landing keeps what it applied as `runs/<id>/delta-landed.patch`, and a batch as `runs/<first member>/batch-<12 hex>.patch`. Since 0.6.1 `<state>/tasks/` holds the running tasks the stops of a Claude Code session list: `<session>.json`, the newest, and `<session>.<agent id>.json`, what that subagent's own last stop listed; files no stop wrote for a day are removed.

No network service is required to create, execute, inspect, accept, or reject a task, and Dispatch uploads nothing.

## Current boundaries

- Experimental developer preview, not a stable 1.0 service.
- Real-agent testing centers on Codex CLI and Claude Code (see [provider support](provider-support.md)); Cursor Agent and Hermes Agent remain available as an explicit `--agent cursor` or `--agent hermes` choice without a funding contract. Hermes passed attach and native runs in the 0.4.14 conformance trials; its own worktree mode, which 0.4.14 did not recognize, passed with 0.4.15 on 2026-10-16, in one trial without the hook (the last-seen path). Agent installation, authentication, quotas, and provider availability remain external prerequisites.
- Coherence evidence comes from the fixture matrix and a small number of runs. False-refresh and false-continue rates on real repositories are not measured, no real run has been stopped by the mid-run watcher, and no token, time or cost saving is claimed.
- One agent per run, no automatic retry, no task decomposition, no agent racing, ML, embeddings, LLM judging, background refresh or network service. The background watcher (`dispatch start`) is one local process per project: it keeps verdicts current, finishes Work whose session ended when you allowed the project's checks, applies only attached work you allowed to integrate, holding for you any whose edited file changed (0.6.1), leaves notes for live Claude Code and Hermes 0.18.2 sessions that their hooks deliver, asks such an agent once per landing to catch up when a landing broke a declaration its Work relies on, and moves the S0 of attached Git Work whose agent merged a recorded source; it never launches, refreshes or signals agents, and never merges for them. A note asks nothing of an agent; the catch-up ask is the one request Dispatch makes, and only through the runtime's hooks. It recognizes only Claude Code's, Codex's, Cursor Agent's and Hermes Agent's worktrees by itself, sees only Claude Code's and Hermes's sessions end, and scans no processes.
- `dispatch mcp` is a stdio child of an orchestrating agent's runtime, never a daemon, socket or network listener. Its `start` launches native runs only under the project's launch consent, and its `send` relays an orchestrator's messages only to live Claude Code sessions: no hook carries messages to Codex, Cursor or native runs, and Hermes 0.23.2's hooks, which run in its gateway, don't take them. No tool lands, refreshes or retries anything, and Dispatch never splits a task.

## Testing and CI

The tests need only Rust, `git`, `python3` and `sh`; no `docker` CLI.
`scripts/test-in-docker.sh` runs the same validation in `ci/test.Dockerfile`, a
pinned Rust 1.97.1 Linux image, as an ordinary user with your uid. Your checkout
is mounted read-only, `target/` lives in a Docker volume, and the container runs
with `--init`, so orphaned processes are reaped as on a real system. Give it a
command to run that instead, for example `scripts/test-in-docker.sh cargo test
--locked some_test`. `DISPATCH_DOCKER_STRESS=1 scripts/test-in-docker.sh cargo
test --locked` runs the suite on a loaded machine (2 CPUs, 16 busy loops, 8 test
threads), as CI's `tests under load` job does on every pull request. Build first
without it: `scripts/test-in-docker.sh cargo test --locked --no-run`.

CI runs the suite on every pull request and push to `main`, on Linux (in the test
image) and macOS. A release runs the same suite on its tag before it builds any
asset. `stability.yml` runs the suite 20 times a night on both platforms, and 10
times on macOS under load (16 busy loops, 4 loops that start processes without
pause, 8 test threads), and lists every failing test with its count.
`harness-trials.yml` runs real agents through `scripts/harness-trial.sh`, only
by hand or weekly, never on pull requests, with keys from a protected
environment. Only the fixture reaches the model providers, sent by the agents;
Dispatch uploads nothing.

Dispatch's promise is tested per agent: `scripts/harness-trial.sh <harness>
<path>` runs one shared scenario through each path Dispatch offers an agent and
records pass or fail against Dispatch's own contract. It never compares the
agents. Results: [harness-conformance.md](harness-conformance.md).
