# Work with Dispatch

Start from your project directory using the candidate's **absolute binary path**.
A goal is one supervised agent invocation, plus one continuation if the agent asks
an essential clarification question.

## Setup and resources

**In a project, on a terminal, `dispatch setup` is one pass**, and each step can be
skipped; nothing is granted without a deliberate choice:
1. **Checks:** the commands Dispatch detected, as a multi-select, plus *Other
   command…*, which asks `Other check command (one line, run on this host)`; *Save
   selected checks* writes them to `dispatch.yml`. Focus starts on *Continue without
   checks* (or *Keep current checks*), and stays on the row you last toggled or typed.
   A typed line that is empty or holds a line break ends setup with `error: a check is
   one non-empty command line`.
2. **Consent:** *Allow checks for this project?* with the exact commands and `They run
   project code with your permissions, not in a sandbox.`; *Allow*, *Show what this
   covers* or *Cancel*, focus on *Cancel* (see below).
3. **Hooks:** for `claude` and `hermes` found on `PATH`, a short question, such as
   `Claude Code: track its sessions as Work?`, with the file Dispatch changes and that a
   backup is kept; *Install* (or *Update*), *Show exactly what changes* or *Skip*, focus
   on *Skip*. Hooks edited by hand are left alone. One not on `PATH` gets one line, such
   as `Claude Code hooks: claude not found on PATH.`
4. **The last screen:** `This project is set up. Dispatch watches it in the
   background.` *Done*, focused, starts watching, unless it already runs. Each other row
   comes back here:
   - *Connect your agents to Dispatch…* and *Let an orchestrator start agents here…*,
     for an agent that orchestrates others ([Orchestrating agents](orchestrating.md));
   - *Agents Dispatch launches…*, for the provider accounts below and Runtime
     integrations.

Each screen is a short question with two or three lines. Its *Show…* row prints the full
text the screen sums up, such as the exact hooks or commands, to the scrollback, and the
same screen returns. Every choice says in one line what it did, Skip included
(`Skipped: nothing changed in ~/.claude/settings.json.`). A menu keeps its focused row in
view at any height. Esc on a step before the last screen ends setup with `Setup stopped;
later steps were left unchanged.` Esc on the last screen starts and stops nothing and says
`Setup stopped; Dispatch is still watching this project.` or `Setup stopped; Dispatch is
not watching this project.`, or `Setup stopped; later steps were left unchanged.` when it
cannot tell which.

Runtime integrations installs and removes the hooks, and lists Dispatch's MCP server in
each agent and removes it. Without a terminal setup refuses and names `dispatch setup
--checks --verify '<command>'`.

`dispatch setup` and the session's `/resources` action share the same handlers for
agents Dispatch launches.
Every step is a menu: ↑/↓ (or j/k) move, a digit moves to that row, Enter chooses,
Esc goes back. `dispatch setup codex` or `dispatch setup claude` starts a new
resource; choosing an existing profile's row revalidates it without retyping
anything. Each profile row shows whether it is ready and, for Claude, when its
authorization expires. `dispatch resources` is noninteractive, does not probe
accounts, and reports configuration eligibility separately from launch-time
validation.

1. Install the provider CLI yourself. Setup resolves the named tool on PATH, not
   a repository-supplied harness override. Existing advanced overrides still work
   through the execution core; guided setup does not silently run them. A
   provider that is not on PATH is shown but cannot be chosen.
2. Choose a provider. Read-only discovery uses Codex account/read and rate-limit
   data, or Claude's controlled `auth status --json`. Unknown auth fails closed;
   unknown quota is not an invented balance. No model prompt is sent.
3. If login is needed, choose *Provider login…*, the provider, then *Open login*.
   Codex uses `login --device-auth`; Claude uses `auth login`. These can require a
   browser and can change the provider's saved account. Terminal ownership is
   restored on return. No OAuth token is extracted or stored by Dispatch.
4. Choose the model and effort. Codex lists its models itself (`model/list`), and
   setup offers only the efforts both Codex and Dispatch accept. Claude Code cannot
   list models, so setup suggests fixed model IDs. Models your profiles already use
   come first. *Other model ID…* takes an exact ID, which is validated and shown
   verbatim before you authorize. A listed model is never proof that your plan
   includes it.
5. Authorize. The authorization screen lists the CLI, the account fingerprint, the
   model, the effort, the service and every funding assertion you are making.
   Focus starts on *Cancel*, so Enter alone never authorizes; move to *Authorize
   and save* to save.
6. Claude additionally requires you to confirm that controlled print mode is
   included, usage credits are disabled and the account is unmanaged. Its
   authorization expires within 24 hours. Revalidate its row after expiry;
   cancelling leaves it expired.

The service writes `resources.yml` atomically, with mode 600, under a short
cooperating-writer lock. A changed file invalidates the displayed proposal.
Discovery/cancellation cannot renew a rejected epoch. A confirmed revalidation
advances its epoch; retained conflicts and actual account/funding evidence are
still checked by core at launch. Disabled profiles, explicit pool mappings,
unsupported service modes and changed Claude account scope require deliberate
advanced configuration or a separately confirmed new resource. Setup does not
change global provider settings.

`--plain`, `--ascii`, `--no-color` and `TERM=dumb` apply to setup too. In plain mode
each menu is a numbered list; type a number, or press Enter for the focused row
(Cancel on the authorization screen). Non-TTY setup refuses to prompt. There is no Dispatch login for ordinary local work.

## Checks and direct work

After intent, approve local execution for that goal. It uses a separate workspace
but is **not a security sandbox**. If no checks are configured, Dispatch offers the
checks it can detect: `verify.sh`, `Cargo.toml`, `Makefile`, `package.json`
(`npm test`), `go.mod` (`go test ./...`), and Python (`python3 -m pytest` when pytest
is configured, otherwise `python3 -m unittest` when `test_*.py` files exist). *Other
command…* takes one command line you type. Choosing or typing a command explicitly
approves saving and later executing it. The command may execute project
code and is not proof of task-specific correctness. No script or tool is installed.
Use `/checks` or `dispatch setup --checks` to do this independently. Advanced
`checks.verify` configuration remains supported.

**The first `dispatch start`** in a project without checks:
- On a terminal, it shows the checks Dispatch detected, with "Continue without
  checks" focused. Enter alone starts watching and writes nothing; "Save these
  checks" (↑, Enter) writes them to `dispatch.yml` first. Esc starts nothing.
- Without a terminal (a script, CI, an agent's shell), it starts watching at once
  and says that no checks are configured.

Either way nothing of the project runs, and Work is not allowed to run checks by
itself.

**Saving checks without a terminal.** `dispatch setup --checks --verify 'cargo test'
--verify 'cargo clippy -- -D warnings'` writes exactly those commands, in that order,
to `checks.verify`, and keeps the rest of `dispatch.yml`. It never lets Work run them
by itself; that needs `dispatch setup` (or `dispatch setup --checks`) in a terminal, or
`--allow-unsafe-local` on a single `finish`. On a terminal, `--verify` pre-fills the
same menu.

`dispatch setup` (or `dispatch setup --checks`) can also let Work in the project run
its checks by themselves: Work that a runtime reports, or that Dispatch finds, then has
them run when its worktree is removed or its session ends; a typed `dispatch attach` or
`dispatch finish` runs them without `--allow-unsafe-local`; and accept runs them on the
merged tree.
- Checks run project code, including code an agent wrote, on your machine with
  your permissions, not in a sandbox. They run in the Work's workspace and, on the
  source as it is then with the Work's change, in the project's check workspace at
  accept and at a finish that finds the source moved.
- The screen shows the exact commands, and focus starts on Cancel.
- The permission lives in Dispatch's state, never in the repository, and names
  those exact commands. If `checks.verify` changes, it no longer holds until you
  approve the new commands; `dispatch status` and `dispatch watch` say which.
- It runs checks only. Applying still needs your review.
- Stop it on the same screen.
- A consent given before 0.4.17 covered less, so it no longer holds; `status` and
  `watch` say so, and `dispatch setup` asks once more.

**Native runs.** On a terminal, `dispatch run` and `dispatch refresh` ask `[1] This run
only  [2] Allow for this project  [Enter] Cancel`. *Allow for this project* lets later
native runs and refreshes in this project launch exactly the same agent command (the
resolved executable, model, effort, provider, arguments and service mode) and the same
checks without asking; any change asks again. It is kept in Dispatch's state, and is
given only on a terminal: a piped `1`, `y` or `yes` allows that one run, a piped `2` is
refused. `--allow-unsafe-local` still works.

Work shows the actual selected resource, committed phase, elapsed time and launch
accounting. Recorded launches, uncertain spawn and configured limits are distinct;
counts are read from the committed per-attempt launch record. The elapsed indicator covers
this foreground work call, not full submission latency or only provider time.
Tool output remains in private logs; Dispatch does not invent file-reading activity
or turn a provider's tool success into authoritative verification.

Enter submits a goal; Alt+Enter adds a newline; bracketed paste never submits.
During work, input is paused and drained; Ctrl+C cancels with process cleanup.
No live steering or hidden next-goal queue exists. A goal interrupted by setup
returns as an editable draft and requires explicit submission. Plain mode prints
that preserved goal because cooked line input cannot prefill an editor.

## Decisions and review

A durable clarification is answered inside the same goal, targeting its exact
question/revision/generation. No agent process runs while a question waits. Ctrl+C
cancels; answers never reset limits or authorize spending. A question ends at the
goal's original deadline.

Review separates configured verification, human acceptance, and application:
`Unverified — no checks configured` is attention, not success. Enter/d opens native
changes; it never accepts. Choose `a` then Enter to accept and safely apply, `r`
then Enter to reject, `n` to leave pending, or `i` for evidence and full paths.
If the source moved and the result no longer holds, accepting it applies nothing,
records no review and leaves the result pending, so you can refresh or reject it,
or, when its changes are already in the source (STOP), close it.

While a result waits for review the source may keep changing. A Ready run's
summary, at the end of the run and in `dispatch status`, shows its verdict
(`CONTINUE`, `REFRESH` or `STOP`) with up to five reasons, computed fresh from
the run's baseline, its patch and the source as it is now; it is display only
and is never stored. Its heading follows the verdict (`Ready for review`,
`Finished, but stale (REFRESH)`, `Finished, already in the source (STOP)`), and
an `At accept` line says whether accept would run your checks on the merged
result, why not, or that accept would refuse it now. `dispatch explain` adds a
Coherence section when the source moved or the run is a refresh.

- `dispatch check [run] [--json]` prints that verdict, the analysis level, how
  many files changed underneath the work, the reasons, the `At accept:` line,
  and the next command: `dispatch accept`, `dispatch refresh`, `dispatch reject`,
  or for STOP `dispatch close <id> --reason already-present`. It changes
  nothing and exits 0 whenever the evaluation succeeds, whatever the verdict.
  It ends with `Δ <12 hex>`, the start of the SHA-256 of the patch, which
  `finish` and `diff --stat` print too.
- `dispatch check <id> --merged` also runs your checks on the source as it is
  now with the Work's change applied, in the project's check workspace, as accept
  would, and prints one line per command: `PASS` or `FAIL`, exit code, duration and
  logs. A tree that already passed the same checks is not checked again: it prints
  `passed, reused from <run> at <time>; logs: …`, and for finished Work whose source
  has not moved it runs nothing, as accept does.
  For unfinished attached Work it takes the change from the workspace now, new
  files included, as `finish` would. It applies nothing, changes no verdict, and
  exits 1 if a check fails. It needs the authority `finish` has, or
  `--allow-unsafe-local` for that check alone. Accept checks again only a tree
  with no recorded pass, because the source can move after.
- `dispatch accept [run]` prints `Merged checks:` before it applies: passed, with
  the logs and one line per command; `passed, reused from <run> at <time>` when
  that exact tree already passed, for example at finish or `check --merged`, and
  nothing ran; or not run and why (the source has not moved, no checks are
  configured, and so on). When they don't run because the merged result is the Work's
  own tree (the source has not moved, `coherence.accept: strict`), the Work's own
  checks are that tree's checks: if they failed or were inconclusive, accept refuses
  with `<id> was not applied: its own checks failed, and the merged result is the
  Work's own tree, so they are its checks. Nothing was applied and no review was
  recorded. Next: dispatch show <id> for its checks' output, then dispatch reject
  <id>.`, and `--despite-refresh` does not get past it; `finish` and `check` give that
  step in place of `dispatch accept`. Under `coherence.accept: strict` the sentence says
  `strict accept runs no merged checks in their place`, and since 0.6.1 a source that
  changed since the Work began is refused as drift first. `--expect <digest>` accepts only
  the Δ you reviewed: if the frozen Δ's digest does not start with it, nothing
  happens and both digests are named. If another process holds the Work (the
  project owner recording a verdict, another accept running the merged checks),
  `accept` waits, saying `Waiting for Work <id>: another process is using it.`
  Without an ID, `dispatch reject` acts only when exactly one result waits for
  review for the source, and with several changes nothing and lists each one's
  command. `dispatch accept` without an ID does the same, except in a Git project
  where two or more waiting results can land together: it then proposes them as
  one batch, in a safe order, behind one approval, and runs the merged checks
  once on all of them ([reference](reference.md#one-shot-cli)). Since 0.6.1, when
  stdin or stdout is not a terminal, as for an agent's shell or a script, an accept
  without an ID or `--expect` lands nothing, even when only one result is waiting:
  it prints that result, its verdict and reasons, and `nothing was decided: to land
  it, run dispatch accept <id> --expect <Δ>`, or why it cannot land now and the next
  step, and exits 1.
- `dispatch close <id> --reason <reason>` retires a result without judging it:
  `already-present` when its whole patch is already in the source, or
  `superseded --replacement <id>` when other Work replaces it: a finished result, or,
  since 0.6.1, attached Work still in progress. It records no review and applies
  nothing.
- `dispatch refresh [run]` starts a new run of the same task against the
  current source. The task gets a fixed addendum naming the earlier run and up to
  ten reasons it went stale. The old run is untouched. It repeats the original
  launch choices (fixed agent/model/effort, or the same harnesses) and asks again
  for `--allow-unsafe-local` / `--allow-forwarded-env` if the original run needed
  them. It is always a new, human-typed launch; nothing refreshes automatically.

`check`, `refresh` and the `Coherence:` line act only on a finished, ready result
that is not yet applied (`check` and the line also need exactly one candidate,
which any single-agent run has). The verdict rules, limits and events
are in the [coherence reference](coherence.md), with a worked example.

### Auto-apply

A session mode applies eligible results automatically instead of waiting for your
review. It is off by default in every new session and is never persisted between
sessions. Application is not acceptance: an auto-applied result never records a
human review, so `outcome.review` stays `pending` until you look at it.

Toggle it with **Shift+Tab** on any screen (the goal prompt, while working, or the
review menu), or with `/auto-apply on|off` (bare `/auto-apply` toggles) — the path
for `--plain` mode, where raw keys are not readable. The current mode is always the
first segment of the hint row:

| Mode | Unicode | ASCII |
|---|---|---|
| Off | `⏸ review before apply · Shift+Tab` | `[review before apply] Shift+Tab` |
| On | `⏵⏵ auto-apply on · Shift+Tab to pause` | `>> AUTO-APPLY ON - Shift+Tab to pause` |

Toggling prints one line: "Auto-apply on: eligible results will be applied without
review." or "Auto-apply off: results wait for your review." In `--plain` mode, the
goal prompt also gets `(auto-apply on)` appended while the mode is on.

The review menu carries one extra action, `[aa] Accept & apply, then auto-apply the
next results`: it records your acceptance exactly like `a`, applies the result, and
only then turns the mode on for later results. It never reinterprets a result you
have not looked at.

When a goal reaches a Ready, review-pending result under this mode, Dispatch
validates it against the current source and either applies it or drops into the
ordinary review menu with a notice explaining why:

- **Applied**: the session shows "Auto-applied · review not performed" plus the
  `Coherence:` line for a moved world, and returns to the goal prompt. No accept/reject
  attest offer follows, because no human review happened.
- **Skipped or blocked**: the session enters the review menu with a notice above the
  actions — "Auto-apply skipped: `<reason>`" (for example "no checks configured",
  "verification failed", "checks cannot run on the merged tree") or "Auto-apply
  blocked: `<Coherence: REFRESH/STOP line>`" (or the bare reason when no verdict was
  computed, for example a strict-mode drift).
- **Held** (0.6.1): a result whose edited file without symbol support changed
  underneath it is never applied automatically, even with passing merged checks. The
  session enters the review menu with a notice that it is held for review, followed by
  its `Coherence: CONTINUE` line, and the result stays unapplied until you accept or
  reject it.
- **Failed** (an apply that was authorized still failed, for example a Git error):
  "Auto-apply failed: `<error>`", also into the review menu.

Ctrl+C is not honored while an auto-apply attempt is in flight: integration checks
on the merged tree are not cancellable, the same as at accept time. The attempt is
bounded by the checks' own timeout.

**Headless.** `dispatch run --auto-apply "<task>"` and `dispatch refresh --auto-apply
[run]` apply the result the same way immediately after the run returns Ready, and
print one line: "Auto-applied Candidate `<label>` to `<source>` (`<n>` file(s)
changed). Review not performed." or "Not applied automatically: `<reason>`. Review
with dispatch check `<id>` or dispatch accept `<id>`." `--json` adds an `auto_apply`
object to the result (`outcome`: `applied`/`blocked`/`skipped`/`failed`; `reason`;
`coherence`; `files_changed`); `--jsonl` streams the run's own events as usual, then
a trailing `{"type":"auto_apply", "run_id", "auto_apply": {...}}` line. Exit code
`6` means the run finished Ready but was not applied automatically (skipped or
blocked); it is used only when the run's own exit code would otherwise have been
`0` — a run that already failed for its own reason (for example failed
verification) keeps that exit code unchanged.

Eligibility, in plain words: verification must be configured and must have passed;
on a moved source, the project's own checks must pass on the merged tree; a
`REFRESH` or `STOP` verdict is never applied, and since 0.6.1 neither is a `CONTINUE`
with `file_changed`: it is held for you ("Not applied automatically:
file_changed_requires_review. …"). Nothing is ever refreshed
automatically under this mode. There is no `dispatch.yml` key for it: the policy
lives only in the process that owns the run (the TUI session or the CLI
invocation), never on the run record and never across a restart. The exception is
`dispatch attach --auto-apply`, which stores the policy on the attached run; the
project's background owner then applies that Work once it is eligible. See
[coherence.md](coherence.md#automatic-application-auto-apply) for the full
eligibility and authorization rules.

### What `explain` shows

`dispatch explain` prints a **Coherence** section when the run's current verdict
says the source moved or is not `CONTINUE`, or when the run is a refresh of an
earlier one. It lists the decision, the analysis level (`symbols`, `files_only` or
`integration`), whether the world changed and how many files, up to ten reasons
as `code: detail`, `first invalid at`, and `refreshed from` for a refreshed run.
For a Ready, unapplied run the verdict is recomputed for display; otherwise the
last stored verdict is used. Viewing it never writes anything.

A reason such as `fact_broken` carries the old and new signature
(`old => new`), since 0.6.1 without comments and, in a long declaration, from just
before where the two first differ. `same_symbol_edited`, `patch_conflict`, `fact_missing`,
`integration_check_failed` (with the check and its log path) and
`analysis_uncertain` (a file that does not parse, or a check that could not run)
also make the verdict `REFRESH`; `already_applied` makes it `STOP`.

The line **Agent time after the work became invalid: 4m12s of 9m40s (43%)**
measures wall-clock time only. It sums the run's attempt durations, from their
recorded start and end times, and counts the part after `first invalid at`. It is
time, not dollars, on purpose: Dispatch does not know a transaction cost for every
harness (the Claude adapter discards the nominal figure), and a dollar amount would
be invented. `first invalid at` is stamped only when an invalid verdict is stored,
by the mid-run watcher or by a blocked accept. `check`, `status` and `explain` never
store one, and a blocked accept happens after the attempts have ended, so the
figure is nonzero only for a run whose watcher saw the change while the agent worked.

### While the agent works

For runs that use included-resource allocation, a watcher runs beside each attempt.
Every `coherence.poll_secs` it checks a cheap signal (Git `HEAD`, `git status`, and
file metadata; for a plain directory, a metadata walk). Only when that signal moves
does it observe the tree, capture the work so far with a temporary Git index, and
evaluate it with the file, patch and symbol layers. Integration checks never run
mid-run, and a file that does not parse is ignored, because a person may be
mid-edit. The watcher never writes state; the run's own loop records what it
reports, as events:

- `coherence.invalidated`: the verdict became `REFRESH` or `STOP`, or is still
  invalid for a different source state. At most one message per minute.
- `coherence.checked`: the verdict is `CONTINUE` again after an invalid one.
- `coherence.stopped`: recorded right before cancellation in `stop` mode.

The payload carries the full validity object under `coherence`. In the default
`observe` mode the agent is never touched. With `mid_run: stop`, a `STOP` verdict
cancels the attempt through the normal cancellation path, and so does `REFRESH`
if `stop_on_refresh: true`. The run then ends interrupted with work result
`cancelled`, failure kind `stale_work` and exit code 1; the message reads "work
stopped: the source changed underneath it (...)". The partial patch is kept, the
result cannot be accepted, and no review is recorded, so the agent is not counted
as having failed. The deadline
still takes precedence if it had already passed.

### `status --json`

`dispatch status --json` (and `run --json`) adds a `coherence` object only when the
source moved or the verdict is not `CONTINUE`: `decision` (`continue`, `refresh`
or `stop`), `analysis`, `changed_files`, and `reasons` (at most five, each with
`code`, `fact_id`, `path` and `detail`). It is absent for a run whose source did
not move, so existing consumers are unaffected.

Since 0.6.0 it also has `final_message`: a native run's agent's final message, as its
adapter parsed it, at most 4,000 characters, ending in `…` when it was cut. The key is
always there, and is `null` for attached Work and for a run whose adapter parsed no final
message. `dispatch mcp`'s `status` tool gives the same object.

Small diffs have an inline preview. Large sets open a file index: arrows/j/k select,
`/` filters, Enter opens, Esc returns to files, and q returns to the same review.
Within a file, arrows/h/l pan, arrows/j/k scroll, n/p navigate hunks, brackets switch
files, and Space loads another bounded page. `>` at the right edge marks clipping;
truncated pages say so. `v` opens a full patch pager and `e` the chosen editor.
Use a wide terminal for the complete shortcut footer; these bindings also work
at 38 columns. Generated-file labels are filename/directory hints (`generated?`),
not content classification, and never exclude data. Binary, rename, deletion and
permission changes remain in the exact candidate and index.

External tools inspect disposable exact-baseline/candidate copies. Closing a tool
is not approval; edits there are not imported. Missing/failed tools return to native
inspection. Use an explicit private `reviewer.json` preference as documented in
[review adapter details](phase4-ux-refinement.md); `$EDITOR` receives only supported
file arguments. Repository-supplied shell reviewer commands are never automatic.

One-shot JSON/JSONL uses the same foreground core independently of the renderer.
It runs in the foreground and starts no background process; watching a project is
the separate, explicit `dispatch start`.

## Using your own agent

`dispatch attach` puts work an external coding agent produces — Claude Code, Codex,
Cursor, a script, anything with a terminal — under the same coherence checking as a
run Dispatch launched itself, without Dispatch ever driving that agent. Full details,
every flag and every refusal message are in [attach.md](attach.md); this is what you
see day to day.

There are two forms.

**Wrap the agent**, when you are about to start it: Dispatch becomes the thing you
type instead of the agent, stays completely silent in your terminal while the agent
runs, and does its own work only once the agent exits.

```sh
dispatch attach --auto-apply -- claude -p "add input validation to the parser"
```

Ctrl+C, terminal resize and everything else behave exactly as if you had typed
`claude -p ...` yourself — the wrapper only ignores Ctrl+C/Ctrl+\ for its own process
while the agent runs (so they reach the agent, not it) and forwards a `kill`/hangup it
receives to the agent. When the agent exits, Dispatch freezes the patch, runs your
configured checks in that same worktree, and — only with `--auto-apply` — applies it
if the checks pass and the source coherence gate allows it. Either way it prints one
line: what happened, and the next command (`dispatch check`/`dispatch accept`) if
anything is still waiting on you.

**Attach an already-running agent**, when it is already working in its own worktree
and you did not start it through Dispatch:

```sh
dispatch attach --workspace ../scratch-worktree --agent codex --auto-apply
dispatch finish <run-id>          # once you know the agent is done
```

`finish` is the only thing that decides a foreign attachment is done — there is no
timeout or idle heuristic. Until you run it, or until the agent's own driving script
does, the work stays observed but not judged. Its checks run on what would land:
in the workspace when the source has not moved since its S0, otherwise on
the source as it is now with the Work's change, as accept checks it, so accept can
reuse that pass; only if that fails do they also run in the workspace, to show
whose change broke it. Its summary shows the patch, the
verdict against the source now, what accept would verify, and the commands for
this Work by its full ID. A stale result offers no accept, and accept's refusal names
the same step as the summary. Neither does a result whose own checks failed when the
merged result is its own tree, which accept refuses (above). When its session can be
resumed in its worktree (registered by its runtime's hook or, since 0.6.1, found by
discovery, every session ended, the worktree still there), the step is to resume it
there and merge the newest recorded source by its commit: the session goes on as new
Work from the same S0, this Work closes as superseded, and the merge moves S0. Otherwise
run the agent again on the current source, then `dispatch close <old-id> --reason
superseded --replacement <new-id>`, or reject it. Since 0.6.1 that close may come as soon
as the new Work is attached. Unfinished Work nobody will finish is closed with
`dispatch close <id> --reason unfinished`; `reject` refuses it, because there is no
result to judge.

An existing worktree may not have begun from the current source: accept does not
commit, so a worktree made from HEAD lacks accepted changes that were never
committed. `attach --workspace` compares the source with the Work's S0 once and
prints it as a `Source` line. `status` repeats it, and `watch` shows it when
they differed or nobody observed the start. When they
differed, it lists the paths, names the Work that landed a path last since S0,
where one did, and recommends `dispatch attach -- <agent>`, which begins from
the current source, uncommitted changes included. Nothing is recomputed later,
and no verdict depends on it.

Both forms need a **separate worktree**: attaching your own checkout in place is
refused (`attach needs a separate worktree; run git worktree add`), because Dispatch
cannot tell your edits from the agent's inside one tree. The snapshot Dispatch starts
from (S0) is the Git merge base of your worktree and the root's `HEAD` whenever both
are Git — full confidence, edits made before you ran `attach` are still counted. For a
plain (non-Git) directory, only the wrapped form works, and S0 is a snapshot taken at
the moment of attach — partial confidence: anything already changed before that moment
is invisible to the patch Dispatch judges.

**`dispatch start`** watches the project in the background, one owner per
repository, and returns your shell. The owner:
- keeps every attached run with no live owner observed: a foreign attachment, or a
  wrapped attach whose wrapper process died;
- keeps the verdict of every result waiting for your review current as the code
  moves, native or attached;
- applies the attached work you marked `--auto-apply` once it is ready and coherent,
  and holds for your review one whose edited file changed underneath it (0.6.1).

**`dispatch watch`** shows the project view under a line saying who watches. It
redraws as things change, and leaving it does not stop watching. Piped, or with
`--plain` or `--json`, it prints one line per run,
`<id> · agent · CONTINUE/REFRESH/STOP · working/question/ready/held/applied/blocked · reason`.

On a terminal it is a table: WORK, AGENT, STATE, VERDICT, CHECKS and TOUCHES,
one row per Work. Work is named by its worktree folder, else its task, else its
short ID. Work that needs you (a question, ready, blocked, a removed or lost
worktree) comes first, then Work in progress, then Work that is done, which
shows `–` as its verdict. Below the table, the selected Work's details: how it
came to be listed, its progress while it is in progress (`files: 3 changed ·
tracked for 12m · agent running (pid 4242)`), its verdict and reasons (or how
it landed), its checks, the
Work it touches, what it began against (a Dispatch snapshot is called that, not
a commit), and the next thing to do. Below 90 columns each Work is a two-line
card. The selection follows the Work, not the row: if the selected Work leaves
the list, the next key only says where the selection went. ↑/↓ select, and a
key acts on the selected Work as the command would; the bottom line offers the
keys that apply:
- `f` finishes attached Work, asking first, naming it, before running checks
  nobody has allowed;
- `a` accepts, through the same gate as `dispatch accept`, and says what became
  of the merged checks; a refusal names the Work and what to do instead (for a
  REFRESH, `See its Next line.`, where the step is), and its details show the reason;
- `r` rejects, after asking, naming it, with focus on Cancel. Unfinished Work has
  no result to reject, so `r` refuses and names `dispatch close`;
- `c` closes it without a review, after asking why and then for a confirmation,
  each with focus on Cancel. STOP, an ended session and a removed or lost
  worktree suggest it;
- `d` or Enter opens the review;
- `q` leaves.

`NO_COLOR`, `--no-color` and `--ascii` work as everywhere else; color only
repeats what the words say.

The TOUCHES column names the other Work not yet integrated that this Work
already touches, and the selected Work's details say how, naming both, for
example "auth-ctx changes the signature of validate (auth.py), which me-endpoint
uses". `dispatch status` shows the same section. This is advisory and separate from
the verdict: it blocks nothing, and once one piece lands the other is judged
against the project as before. **`dispatch stop`** ends watching. `dispatch serve` is
the same owner in the foreground, with the view.

**Work in progress shows what it changes now.** While a project is watched,
`dispatch watch` and `dispatch status` show how many files attached Work has
changed so far, as the project owner last counted them (`files: 3 changed`), and
how long Dispatch has tracked it (`tracked for 12m`). Until the owner has looked,
and whenever nothing watches the project, the count reads `files: unknown`, never
0. Runtime is shown as `unknown` until the Work is finished. A finished result
keeps the numbers recorded when it was delivered.

Watching needs no agent profile. It covers:
- the Work Dispatch launched;
- the Work you attached;
- sessions a runtime reports;
- Claude Code, Codex and Cursor Agent worktrees it finds by itself (below).

It never scans for agent processes. Wrapped attach and the TUI need no owner at
all.

**Work that appears without hooks.** While a project is watched, Dispatch looks
at its Git worktrees on every tick (`git worktree list`; it never walks your
directories). A worktree Claude Code made under `.claude/worktrees/` that appears
after watching began, and is locked by a `claude session`, becomes Work by
itself, for `claude --worktree` and `claude -p --worktree` alike. When that
session already ended before Dispatch looked (a short `claude -p --worktree`
run), the Work shows its session ended. Its starting state (S0) is the worktree's
merge base with the project, with full confidence, because everything in a
worktree that appeared while you watched is its session's. `watch` shows it as
`S0 merge-base 1a2b3c4d (full; found by Dispatch)`. If you have the hooks
installed too, whichever sees the worktree first creates the Work and the other
joins it. There is only ever one Work per worktree.

**Found, not tracked.** Claude worktrees that were already there when you ran
`dispatch start`, and new ones without a `claude session` lock (a subagent or
background worktree, or one with no lock), are not turned into Work, because
Dispatch cannot know what they held before. `dispatch watch` lists them under the
Work, `dispatch status` in a "Found, not tracked" section, and `dispatch watch
--json` in the `inventory` field of the `watcher` record, each with the command
that attaches it: `dispatch attach --workspace <path>`. Worktrees you made
yourself (`git worktree add`) are never listed. The list belongs to the watch: it
survives the owner being restarted after a crash, and `dispatch stop` clears it.

**Codex and Cursor Agent worktrees.** They are found the same way, each by the
one reliable sign it leaves. A Codex worktree (`codex exec --worktree`) counts
wherever it is, by the `codex-thread.json` Codex keeps in its Git metadata. A
Cursor Agent worktree (`cursor-agent --worktree <name>`) counts at exactly
`~/.cursor/worktrees/<project folder, lowercased>/<name>`, on branch `<name>`.
One that appears after watching began becomes Work with S0 at its merge base;
one that was already there is listed as found, not tracked. Neither agent
records anything that names its running process, so Dispatch cannot see their
sessions end. Their Work never reads `agent running` and never turns idle by
itself, and `status` says so: when the agent is done, `dispatch finish <id>`, or
`dispatch close <id> --reason unfinished`.

**Agent running.** Claude Code locks a worktree it made with the process ID of
its session. While that exact process runs, the Work shows `agent running (pid
N)`; a reused pid never counts. When the process is gone, or the lock is
released, Dispatch records the end of the session, `claude -p` included. The
Work then reads `idle`, with "session ended — finish, resume or close". If you
allowed the project's checks to run by themselves, the watching owner then finishes
it: its changes are frozen, the checks run, and it waits for your review. It is
never applied or closed by this. A process Dispatch never saw running
proves nothing, and nothing is recorded. The end is recorded even when you
`finish` the Work first. Other agents' worktrees are not recognized:
`dispatch attach -- <agent>` gives any agent a workspace of its own.

**Work that appears with hooks.** `dispatch setup` installs Claude Code's ten hooks into
`~/.claude/settings.json`; [attach.md](attach.md#work-a-runtime-registers) lists them
with their matchers and timeouts. Discovery
needs none of them; they add an S0 taken before the session's first edit, the exact
changes kept when Claude Code removes a worktree, and "waiting on you".
- **Consent:** the screen asks `Claude Code: track its sessions as Work?` and names the
  file; *Show exactly what changes* prints exactly what is added, and focus starts on
  *Skip*. A backup of the previous settings is kept, and **Remove** takes out exactly
  what was added. These hooks observe; they involve no account, model or funding.
- **What they do:** in a project you watch, a Claude Code session in its own
  worktree (`claude --worktree`) becomes Work by itself, with S0 taken before its
  first edit. When Claude Code removes the worktree, its exact changes are kept
  first. If you allowed the project's checks to run by themselves, Dispatch then
  runs them and the Work waits for your review. Otherwise it waits for you to
  `finish` or `close` it. When the session ends and its process is gone, Dispatch
  finishes it the same way if you allowed the checks; otherwise `status` and `watch`
  say so: finish it, resume it, or close it. `/clear` and `/resume` finish nothing. A
  session resumed in that worktree goes on from the same S0, and the earlier result
  closes as superseded by the new Work. The watching owner also compares the
  source with the worktree's start once, and says so if they differed (above).
- **Waiting on you:** when Claude Code asks for a permission, waits for input, or ends
  its turn, the Work shows `waiting on you: permission` (or `input`, `turn ended`) in
  `watch`, under "needs you", and in `status`, until the session moves again.
- **Sessions in your checkout:** a fresh one is told that Dispatch cannot follow it.
- **Other agents:** `dispatch attach -- <agent>` from your checkout gives any agent
  CLI a workspace of its own. It begins from the current source, uncommitted
  changes included. It is removed once the work is applied. After a reject or
  a close it stays until `dispatch clean`:
  - `clean` lists the leftover workspaces Dispatch made and asks before removing
    them. It never lists one that unfinished Work, or Work waiting for review,
    still uses;
  - it lists worktrees you or an agent's runtime made, once their Work is over,
    with Git commands to inspect and remove them, and never removes them;
  - `--dry-run` only lists them;
  - `--yes` skips the question where there is no terminal.

What shows in the CLI: `dispatch status` and `dispatch check` treat an attached run
exactly like any other single-result run once it is finished — same `Coherence`
section, same accept/reject/apply commands. `dispatch explain` shows an **Attached
work** section (workspace, root, where S0 came from and with what confidence, the
agent, who owns the work, what it may do) in place of a selection explanation, then
the verdict. `dispatch refresh` has no
target for attached work (there is no Dispatch task to relaunch) and is refused;
`dispatch attach` again for another pass, and close the old one as superseded by
it, since 0.6.1 as soon as the new Work is attached. In `--json`, an
attached run appears with `mode: "attached"`; every other run is `mode: "native"`.

No foreign process is ever signaled or killed by Dispatch, and a `REFRESH`/`STOP`
verdict on attached work is only ever recorded, never enforced against the agent.

## When your agent orchestrates others

An orchestrating agent connected through `dispatch mcp` sees the project's Work, waits
on it, launches the agents you allowed on tasks it gives, sends live Claude Code workers
messages, and gets what `dispatch accept` would land, with the exact command for you to
type, `dispatch accept --expect <digest>` or `dispatch accept <id> --expect <Δ>`. No tool
lands anything. Hermes 0.23.2 is not an orchestrator, and its sessions don't get
messages. [Orchestrating agents](orchestrating.md) walks through it.
