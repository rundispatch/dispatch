# Orchestrating agents

This guide is for you when your coding agent orchestrates others: it splits your task,
hands out the parts, follows the workers and tells you what is ready. Since 0.6.0 it can
do that through Dispatch's MCP server, `dispatch mcp`. Your orchestrator then sees every
Work in the project, launches agents on tasks, tells a live worker something, waits for
what changes and gets what can land. Dispatch keeps each worker's Work checked against
the source as it moves, as it does for any Work, and only you land it.

The tools and their answers are in [reference.md](reference.md#orchestrating-agents-dispatch-mcp).

## Connect your agents

In any project, on a terminal, run `dispatch setup`, and on its last screen choose
*Connect your agents to Dispatch…*:

```text
Connect your agents to Dispatch?
A connected agent can see this project's Work and wait on it; its tools land nothing.
This is for your user, in every project; each file changed keeps a backup.
```

Each of Claude Code, Codex, Cursor and Hermes found on your PATH has a row with the file
it changes, ticked when the agent lacks Dispatch's server. Choose *Connect*. Focus starts
on *Back*, and *Show exactly what changes* prints exactly what is run or written for each
agent, then the same screen returns.

This is for your user, in every project. Claude Code, Codex and Cursor Agent start
`dispatch mcp` in the project they work in, and the server serves that project. Hermes
0.23.2 does not (below).

- **Claude Code:** setup runs Claude Code's own CLI,
  `claude mcp add --scope user dispatch -- <dispatch> mcp`, which writes `.claude.json`
  (in `$CLAUDE_CONFIG_DIR`, else your home directory). Dispatch only reads that file.
- **Codex:** a marked block at the end of `config.toml` (in `$CODEX_HOME`, else
  `~/.codex`), with `[mcp_servers.dispatch]` and `default_tools_approval_mode =
  "approve"`. That line lets Codex call Dispatch's tools without asking you each time;
  without it, `codex exec` refuses every call to them.
- **Cursor:** `mcpServers.dispatch` in `~/.cursor/mcp.json`, beside your other servers.
- **Hermes:** a marked `mcp_servers:` block at the end of `config.yaml` (in
  `$HERMES_HOME`, else `~/.hermes`). If the file already has an `mcp_servers:` key,
  Dispatch leaves it alone, and *Show exactly what changes* gives the lines to add under
  it. Hermes 0.23.2 then lists Dispatch's six tools, but it is not an orchestrator: it
  starts MCP servers in its gateway, whose working directory is not your project, so
  `dispatch mcp` serves the wrong folder. In 0.6.0's conformance trial
  it served the home folder, `work` said nothing watched it, and every `start` was
  refused.

`<dispatch>` is the absolute path of the `dispatch` you ran setup with, and `--state-dir
<dir>` comes before `mcp` when your state is not `~/.dispatch`, so the server reads the
same state. A file Dispatch writes is left readable by you alone, and what it held before
is kept beside it. After you move or upgrade Dispatch to another path, an agent's row
ends in `(update)` and starts unticked: tick it, then choose *Connect*, to replace its
entry with this Dispatch's.

To disconnect an agent, choose its row on the same screen, `connected in <file> ·
Remove…`, then *Remove*, since focus starts on *Cancel*. *Agents Dispatch launches…* →
*Runtime integrations…* lists and removes Dispatch's server in each agent too. Only
Dispatch's own entry goes.

Keep the project watched: *Done* on setup's last screen starts watching, or run `dispatch
start`. While nothing watches the project, verdicts, needs-you and interactions are not
kept, and `work` says so.

## Allow launches

For your orchestrator to start agents, allow it once per project. On `dispatch setup`'s
last screen, choose *Let an orchestrator start agents here…*:

```text
Let an orchestrator start agents here?
With your permissions, not in a sandbox, the same as --allow-unsafe-local.
Nothing lands until you run dispatch accept.
```

Nothing is ticked at first, and focus starts on *Back*. Tick the agents it may start,
among those found on PATH, choose *At most 3 running at once* to change how many of the
project's native runs may run at once, then choose *Allow*. *Show exactly what runs*
prints the whole acknowledgement, each agent's executable and the project's checks.

What you allow:

- Each agent runs on this machine with your permissions, **not in a sandbox**, in its own
  snapshot of the project, and the project's checks run there too.
- It is the same acknowledgement as `--allow-unsafe-local`, given once for these agents.
- Dispatch lands nothing they make until you run `dispatch accept`. Unsandboxed, they can
  still change any file you can.

The consent is kept in Dispatch's state, never in the repository, and only setup at a
terminal gives it. That is the supported path, not a guard: the file is yours, so a
process running as you can write it ("Landing stays with you", below). It holds for
exactly the commands and checks you were shown. When an
agent's executable or its settings in `dispatch.yml`, or the project's checks, change,
that agent is not launched until you allow it again. Run `dispatch setup` again to see
the consent, change it or remove it: the screen opens with its agents ticked and a
*Remove* row, and names any agent that changed, `Changed since you allowed launches, so
not launched until you allow them again: <agents>.`

The executable is the file the agent's command resolves to, so an agent that updates
itself into a new place changes it. Cursor Agent can update itself at launch, as it did
in the release's conformance trial: its command resolved to
`~/.local/share/cursor-agent/versions/<version>/cursor-agent`, and once it had updated
itself, every `start` of it was refused:

```text
This project's command or checks for Cursor changed since the person allowed launches; ask them to allow it again with `dispatch setup`.
```

`dispatch setup` then named Cursor on its screen, as above, and once launches were allowed
again for the new executable, `start` launched it.

The cap counts what is running, your own native runs included. A run waiting on you, for
an answer or for your review, holds no place. The cap holds within one server: a second
server for the same project does not count the first one's launches still being prepared.

## The loop

An orchestrating session's loop is a few calls, each answered with JSON.

1. **`work`** first. It lists every Work in the project, one row each: what it was asked
   to do (`task`), its agent and origin, its workspace, its state, verdict and reason,
   whether it waits on you (`needs_you`), whether Dispatch asked it to catch up with a
   landing (`asked_to_catch_up`), whom it touches (`interactions`), how many files it
   changes, and whether it is ready for review. These rows are what `wait` compares with
   next. Work stays listed for an hour after it finished, counted from its finish, so a
   result that lands later than that leaves the list as it lands. Since 0.6.1 two states
   say a result is not simply waiting: `held`, a result that automatic application held
   for you because a file it edits without symbol support changed underneath it, and
   `reopening`, a result a session went on from as new Work, with `ready_for_review`
   false until it closes as superseded.
2. **`start {agent, task}`** for each part of the task. Dispatch launches the agent
   (`claude`, `codex`, `cursor` or `hermes`) as a native run, as `dispatch run --agent
   <agent>` does, with the task verbatim, in its own snapshot of the project. It answers
   with the run's id, the log and a note, once the run is created, or within 5 s while it
   is still being prepared.
   - **Refused,** in one sentence that says why, when you have not allowed that agent,
     when its command or the project's checks changed since you allowed it, when as many
     of the project's native runs are running as you allowed, or when the project's
     `dispatch.yml` forwards environment variables.
   - **Never retried.** A launch that exits before its run is created is reported once,
     by `start`, `work` or `wait`, with the end of its log, and is not launched again.
   - **Other workers.** Workers need not come from `start`. In a watched project, Claude
     Code subagents in their own worktrees (`isolation: worktree`) and sessions in their
     own worktrees are Work by themselves, and `work` lists them too.
3. **`wait`**, with the ids your orchestrator follows, or none for every Work, including
   Work that appears meanwhile. It returns as soon as a Work comes to need you
   (`needs_you`), changes verdict (`verdict`) or finishes (`finished`), with the rows that
   changed. Otherwise it returns `timeout` after `timeout_s` seconds, and your
   orchestrator calls it again. A change between two calls is the next call's. Without
   ids it also wakes when Work this server gave before, by `work` or `wait`, lands, is
   rejected, closed or superseded, even after that Work has left `work`'s listing, such as
   a result applied long after it finished.
   - `timeout_s` is 50 by default, below the shortest limit measured on 2026-11-18:
     - Cursor Agent 2026.11.13 returned a 50 s call and timed out a 130 s one (about
       60 s);
     - Codex 0.170.0 timed out at 300 s;
     - Claude Code 2.1.296 let 200 s and 650 s calls finish (at least 650 s);
     - Hermes was not measured.

     A client that allows longer may ask for up to 900.
   - **How soon.** `wait` looks for a change every 500 ms, so a finish comes within about
     half a second of being recorded (0.012 to 0.507 s in 10 scripted finishes on
     0.6.0's release build). A needs-you comes once the owner has recorded the session's
     mark. Since 0.6.1 it records marks on its fast loop, about once a second; 0.6.0
     recorded them only on its main tick, every `coherence.poll_secs` (10 s by default),
     and in 0.6.0's conformance trial `wait` answered 9.2 and 8.8 s after Claude Code's
     hook made the mark.
   - **A background call keeps a subagent open.** A background MCP call of the
     orchestrating session, a `wait` on a subagent's Work for example, is a task Claude
     Code lists (type `MCP task`). A Claude Code subagent whose stop listed it stays
     `working` while the call runs, and until a later stop of the session no longer
     lists it ([attach.md](attach.md#subagents), "When Claude Code lists it as done").
4. **`send {id, text}`** tells a live worker something: a Claude Code session or
   subagent. The worker gets it exactly as written, under `Message from the orchestrating
   session (<client>):`.
   - **When:** after its next tool call, or within about a second when it is an idle
     Claude Code session whose waiter waits. The answer's `delivered_by` says which.
   - **Refused** for Codex, Cursor and native runs, which no hook carries messages to, and
     for Work that is finished or closed, a session that ended and a subagent that
     stopped.
   - **Hermes 0.23.2 sessions don't get messages.** For a Hermes session's Work, `send`
     accepts the message and answers `next_turn`, for the hook that runs before the
     session's next turn. But Hermes 0.23.2 runs a session's turns and hooks in its
     gateway, where the hook cannot tell which worktree a turn belongs to, so the message
     waits in Dispatch's inbox and is recorded `message.expired` when the Work ends.
   - **Busy Work.** While Dispatch is recording something on the Work, for example for a
     moment just after it appears, `send` waits for it, up to 5 seconds, as typed commands
     do. It then judges the Work again under its lock: a Work that finished or closed,
     whose session ended, or a subagent that stopped while `send` waited is refused, as it
     would be without the wait, and `delivered_by` says how the message comes as the Work
     is then (`waiter` if the idle session's waiter started meanwhile). Only when the Work
     stays busy longer than 5 seconds does `send` answer `Work <id> is busy; call again
     shortly.`, and then nothing was sent. Limit: a `send` cancelled while it waits for a
     busy Work's lock is still written if the lock frees within those 5 seconds, and
     recorded as `message.written`; the cancelled call gets no answer.
   - **Not Dispatch's words.** Dispatch's own notes and asks stay its fixed text, and your
     orchestrator's messages are recorded as messages, never as notes. The details are in
     [attach.md](attach.md#messages-from-an-orchestrating-session).
5. **`propose_landing`** once results are ready for review: the results that land together,
   in order and why, each one left out with its verdict and reasons, and the command for
   you to type. A left-out result's reasons say why it cannot simply land: its verdict,
   its own checks failing, being inconclusive or not running, that it cannot be applied,
   or that its worktree is gone and only the changes last seen were kept, or none. It
   carries its own `accept`, `dispatch accept <id> --expect <Δ>` since 0.6.1, only when
   that would land it as it is. When the only result waiting for review can land, it is
   the member, with its reasons, and the proposal's `accept` is that same command. A
   `reopening` result is neither proposed nor left out.

`status {id}` gives one Work in full, as `dispatch status <id> --json` prints it, when a
row is not enough.

A verdict is information for your orchestrator, not an order. A Claude Code worker in a
session of its own also hears Dispatch's notes while it runs, and its ask to catch up
once a landing changes what it relies on, as Hermes 0.18.2 sessions did in 0.5.0's
trials. A native run that `start` launched hears neither, and nor does a Hermes 0.23.2
session, for the reason above. A REFRESH or STOP on a finished result is yours to act
on, with `dispatch refresh`, `dispatch close` or `dispatch reject`.

## Landing stays with you

`propose_landing` lands nothing, accepts nothing and records nothing. It gives the
command for you to type in the project:

```sh
dispatch accept --expect <batch digest>
```

or `dispatch accept <id> --expect <Δ>` for a result that lands on its own (0.6.0 gave
`dispatch accept <id>`). With a batch digest, Dispatch judges the batch again under its
locks, and refuses it, with nothing applied, if what can land changed since the proposal.
The project's checks run once on all of it together. If they fail, only the results
before the first one they fail with land. With a result's Δ, it lands nothing unless that
result's frozen Δ is the one named.

A landing changes your source, and the checks that decide it run on your machine with
your permissions. Checks that pass are not a review, and your review is what accepts a
result. So no tool lands, accepts, rejects, closes or refreshes Work: the proposal gives
you the exact command. That is a rule of the tools, not a guard. An agent with a shell
runs with your permissions:
- it can type `dispatch accept` itself. In 0.6.0 a bare `dispatch accept` with one result
  waiting landed it without asking, recorded as your decision. Since 0.6.1, off a
  terminal, as in an agent's shell, a bare accept lands nothing: it shows the result and
  the command that lands it. That prevents an accident, not a decision: the agent can
  read the digest and type the command too;
- it can write the launch consent file in Dispatch's state, which is yours, or start a
  run with the hidden `--requested-by mcp` flag so that it is recorded as an MCP launch.
  `dispatch setup` at a terminal is the supported way to allow launches.

## What is not built

- **Task splitting.** Your orchestrator splits the task; Dispatch never does.
- **Landing, refresh or retry by an agent.** No tool lands, accepts, rejects, closes or
  refreshes Work, and none stops a run. A refused or failed launch is never launched
  again, and `dispatch refresh` stays a command you type.
- **Messages to Codex, Cursor or native runs.** No hook carries them. A native run gets
  its task and nothing more.
- **Hermes 0.23.2 as an orchestrator, and notes, asks and messages to its sessions.** It
  runs MCP servers, turns and hooks in its gateway, outside the project and the session's
  worktree.
- **Waking a subagent that stopped.**
- **A daemon, a socket or a network listener.** The server is a stdio child of your
  agent's runtime, for one project, and uploads nothing.
