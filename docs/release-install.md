# Dispatch: install, upgrade, uninstall

Dispatch is an experimental developer preview. It runs a coding agent from a frozen snapshot,
or watches one you run yourself ([attached work](attach.md)), and judges the result against
the source as it is now ([work coherence](coherence.md)).

Releases are built for macOS on Apple silicon and Intel, and Linux on x86_64 and aarch64.
Each archive is built and smoke-tested (`dispatch version`, and an install with
`install.sh`) on its own architecture by CI; macOS arm64 is the platform exercised
interactively. Windows, SSH/tmux and native GUI terminals are not certified. Packages are
unsigned and not notarized. The archive contains only `dispatch`, `LICENSE`, `INSTALL.md`
(this page) and `BUILD.json`, which records source and binary identities. No account state,
logs, grants, credentials or fonts are bundled. Dispatch needs Git and the tools your
project's checks use, and installs no agent or provider tool.

## Install

```sh
curl -fsSL https://rundispatch.sh/install | sh
```

`rundispatch.sh/install` redirects to the latest release's `install.sh`, which you can also
fetch directly:

```sh
curl -fsSL https://github.com/rundispatch/dispatch/releases/latest/download/install.sh | sh
```

The script:
- picks this machine's archive: `dispatch-macos-arm64.tar.gz`,
  `dispatch-macos-x86_64.tar.gz`, `dispatch-linux-x86_64.tar.gz` or
  `dispatch-linux-aarch64.tar.gz`. A shell running under Rosetta on Apple silicon gets the
  arm64 build. Any other system is refused, saying so;
- downloads it and `SHA256SUMS` from the latest release, or from the release named by
  `DISPATCH_VERSION` (`DISPATCH_VERSION=0.4.17`, a leading `v` is accepted). A release that
  has no archive for this machine installs nothing and says so;
- verifies the archive's checksum (`shasum -a 256`, or `sha256sum`), and installs nothing on a
  mismatch;
- puts `dispatch` in `~/.local/bin`, or `DISPATCH_INSTALL_DIR`, made if missing. It copies the
  binary there under a temporary name and renames it into place, so an existing binary, even a
  running one, is never written into;
- prints `Installed dispatch <version> at <path>`, from the installed binary itself;
- never edits a dotfile. When the directory is not on `PATH`, it prints the line to add and the
  file it belongs in (`~/.zshrc`, `~/.bash_profile` on macOS or `~/.bashrc` elsewhere,
  `fish_add_path` in `~/.config/fish/config.fish`, otherwise `~/.profile`):

  ```text
  Installed dispatch 0.4.17 at /Users/you/.local/bin/dispatch

  /Users/you/.local/bin is not on your PATH. Add this line to ~/.zshrc, then open a new terminal:

    export PATH="/Users/you/.local/bin:$PATH"
  ```

Run it again to upgrade. A project owner started from that path is restarted by the next
Dispatch command there (see "Upgrading to 0.4.17").

Files fetched with `curl` carry no quarantine attribute, so the unsigned binary runs. Only a
browser download needs `xattr -d com.apple.quarantine dispatch` on macOS.

Downloads are counted by GitHub, not by Dispatch: each install downloads `install.sh`, the
archive and `SHA256SUMS` once, and the repository's nightly job copies GitHub's counts to its
`stats` branch. Dispatch itself sends nothing.

### Manual download and verification

Download the archive for your machine and `SHA256SUMS` from the
[GitHub release](https://github.com/rundispatch/dispatch/releases), into one directory:

| Machine | Archive |
|---|---|
| macOS, Apple silicon | `dispatch-macos-arm64.tar.gz` |
| macOS, Intel | `dispatch-macos-x86_64.tar.gz` |
| Linux, x86_64 | `dispatch-linux-x86_64.tar.gz` |
| Linux, aarch64 | `dispatch-linux-aarch64.tar.gz` |

Verify it, extract it into a new directory, and run the executable by its path:

```sh
shasum -a 256 -c SHA256SUMS --ignore-missing     # Linux: sha256sum -c SHA256SUMS --ignore-missing
mkdir -p ~/dispatch-0.4.17
tar -xzf dispatch-macos-arm64.tar.gz -C ~/dispatch-0.4.17
~/dispatch-0.4.17/dispatch version
```

The expected version is `dispatch 0.4.17`. Use `command -v dispatch` and `type -a dispatch`
to find other installations on `PATH`. To try a build without replacing a working one, run it
by its path with its own state: `~/dispatch-0.4.17/dispatch --state-dir
/path/to/private/dispatch-state setup`. Ordinary work uses the provider's account; test-only
setup must use fixture homes and fake executables, as the acceptance scripts do.

## First use

In a project, on a terminal:

```sh
dispatch setup
```

One pass: choose the checks, allow them to run by themselves (or not), install Claude Code's
and Hermes's hooks if they are on `PATH`, then *Done* on the last screen starts watching.
That screen's other rows connect your agents to Dispatch's MCP server and let an
orchestrator start agents in the project ([orchestrating.md](orchestrating.md)). Then run
your agent in its own worktree (`claude --worktree`, `hermes chat --worktree`), or
`dispatch attach -- <agent>`, and `dispatch accept` once the result is ready. See the
[README](../README.md#quick-start).

## Upgrade, restore, uninstall

Back up the complete private state directory before upgrading, and keep the matching binary.
SQLite migrations preserve a consistent 600-permission `dispatch.schema-N-*.db` backup beside
the database before upgrading historical schemas. These backups preserve database state, not
artifact files; keep a full state-directory copy as well. Schema is 24 as of 0.4.1. Newer
schemas are refused.

To roll back, stop every session and restore a complete matching backup into a separate
directory; point the matching old binary at it with `--state-dir`. Never point an old binary
at current state or restore only a DB over newer artifacts.

### Upgrading to 0.6.1

No migration; the schema stays at 24. Existing records are not rewritten.
- **Rollback.** Back up the whole state directory before upgrading, and roll back only by
  restoring it. 0.6.0 and earlier cannot read a run whose stored verdict has the new reason
  `file_changed`, or whose application is the new `held_for_review`: their `history` and
  `status` then fail with ``unknown variant `file_changed` `` or ``unknown variant
  `held_for_review` `` (checked with 0.6.0 on scratch copies of a 0.6.1 state).
- **The owner.** After an upgrade in place, the next Dispatch command in a watched project
  restarts its owner with 0.6.1, as since 0.4.17.
- **Nothing asks again.** The hooks of Claude Code and Hermes, the check consent, the
  launch consent, the MCP server entries and the agent profiles are unchanged.
- **Additive JSON and events.** No new event. Payloads gain keys and values
  ([reference.md](reference.md#events)):
  - `result.applied`: `delta_digest` on every landing, `gate` and `trees`, and a batch
    member's patch keys. A script that reads `coherence` as the landing's verdict finds it
    there only for a single landing onto a source that had moved; otherwise it is
    `gate.validity` ([coherence.md](coherence.md#the-accept-path)).
  - `auto_apply.blocked`: `checks`, and the reason `file_changed_requires_review`.
  - `coherence.merged_checks` and `checks.reused`: `by` can be `auto_apply`.
  - `interaction.outcome`: `classifier_version` 2. `interaction.landed`: `names` on each
    counterpart.
  - `runtime.session_ended`: the reason `not_running`, with `stop` and `later`.
  - `watch --json` and `dispatch mcp`'s `work`: the states `held` and `reopening`.
- **New files in the state directory:** `tasks/<session>.json` and
  `tasks/<session>.<agent id>.json`, the running tasks a Claude Code session's stops list.
  Files no stop wrote for a day are removed.
- **Changed behaviour.**
  - **A file without symbol support that the Work edits** is a weak fact: when it changed
    underneath, the verdict is CONTINUE `file_changed`, and accept lands it only on
    passing merged checks, where 0.6.0 said REFRESH `fact_broken`. With no merged checks
    that can run, accept refuses it and says why.
  - **Automatic application holds** such a result for your review, on every automatic
    path, after an owner restart too.
  - **`dispatch accept` off a terminal**, with neither an ID nor `--expect`, lands no
    single result: it prints the result and the command that lands it, and exits 1. A
    script that relied on a bare `dispatch accept` landing the one waiting result now
    lands nothing: give it the ID and `--expect <Δ>`.
  - **`propose_landing`** gives `dispatch accept <id> --expect <Δ>` for a result that
    lands alone, where 0.6.0 gave `dispatch accept <id>`.
  - **Strict accept** refuses a source that changed as drift before it looks at the
    Work's own checks.
  - **Python call compatibility** ignores comments in a header, so a REFRESH
    `fact_broken` for an optional parameter added after a comment is now CONTINUE.
  - **`close --reason superseded --replacement`** may name attached Work in progress.
  - **Hook marks** (needs-you, session ends) are recorded on the owner's fast loop, about
    once a second, not on its tick.
  - **A setup write** lets go of its configuration lock as soon as it has written, so a
    later write never waits on a process that was starting at that moment.

### Upgrading to 0.6.0

No migration; the schema stays at 24. Existing records are not rewritten.
- **Rollback.** Back up the whole state directory before upgrading, and roll back only by
  restoring it. 0.5.1 has no `dispatch mcp`: an agent still configured to start it with a
  0.5.1 binary gets `error: unrecognized subcommand 'mcp'`. Remove Dispatch's server from
  each agent first with the 0.6.0 binary (`dispatch setup` → *Connect your agents to
  Dispatch…* → the agent's `· Remove…` row, or Agents Dispatch launches… → Runtime
  integrations…). 0.5.1 against a 0.6.0 state directory was not tried.
- **The owner.** After an upgrade in place, the next Dispatch command in a watched project
  restarts its owner with 0.6.0, as since 0.4.17.
- **Setup.** The steps are 0.5.1's: checks, check consent, Claude Code's hooks, Hermes's
  hooks. Each screen is now a short question with two or three lines, and its *Show…* row
  prints the full text the screen sums up (for the hooks and the check consent, the text
  0.5.1 showed), then the same screen returns. Focus starts on Skip,
  Back or Cancel, and stays on a row after a toggle or a count change. Every choice says
  in one line what it did, Skip included. A new last screen replaces *Project setup is
  ready*: *Done* starts watching, and its rows *Connect your agents to Dispatch…* and *Let
  an orchestrator start agents here…* are the two new steps
  ([reference.md](reference.md#setup-your-agents-and-launches)). Esc there says whether
  Dispatch still watches the project. A script that reads setup's `--plain` output sees
  the new screens.
- **Nothing else asks again.** The hooks of Claude Code and Hermes, the check consent, the
  standing native consent and the agent profiles are unchanged.
- **Additive JSON and events.**
  - New events: `launch.requested {by, client, agent}` on a run `dispatch mcp`'s `start`
    launched, and `message.written`, `message.delivered` and `message.expired` for an
    orchestrating session's messages ([reference.md](reference.md#events)).
  - `note.delivered` gains the `via` `wake`.
  - `watch --json` work objects gain `task`, `workspace`, `subagent`, `files_changed`,
    `ready_for_review` and `asked_to_catch_up`. A script that compares a row's whole key
    set sees six more keys, and a row is printed again when only one of them changes.
  - `status --json` and `run --json` gain `final_message`: a native run's agent's final
    message, at most 4,000 characters, or `null`.
- **New files in the state directory:** `projects/launch-<sha256>.json`, a project's launch
  consent, and `started/<id>.task` and `started/<id>.log` for each run `start` launched.
  `dispatch clean` does not remove `started/`. A note or ask whose hook stopped between
  taking and reading it stays in `inbox/delivered/` or `catchup/delivered/` under a
  dot-name, and is never counted as delivered.
- **Changed behaviour.**
  - **An idle Claude Code session's waiter** also wakes the session for a message from an
    orchestrating session, as it does for an ask to catch up.
  - **An empty `CLAUDE_CONFIG_DIR`** counts as unset: setup puts Claude Code's hooks in
    `~/.claude/settings.json`, where 0.5.1 would have used `settings.json` in the current
    directory.
  - **`dispatch accept <id>`** refuses a result whose own checks failed or were
    inconclusive when the merged result is the Work's own tree, where 0.5.1 landed it
    ([coherence.md](coherence.md#the-accept-path)).
  - **Notes, messages and asks** go only to a session of the Work they are for, and a
    Claude Code compaction registers nothing ([attach.md](attach.md#notes-to-live-agents)).
  - **Hermes 0.23.2 sessions** in their own worktrees, locked
    `hermes pid=<pid> db=<path>`, are now Work, and their end is seen through the lock.
    Two limits: notes, asks to catch up and messages don't reach them, since Hermes 0.23.2
    runs their turns and hooks in its gateway, and Hermes 0.23.2 is not an orchestrator
    ([attach.md](attach.md#work-that-appears-without-hooks)).

### Upgrading to 0.5.1

No migration; the schema stays at 24. Existing records are not rewritten.
- **Rollback.** Back up the whole state directory before upgrading, and roll back only by
  restoring it. 0.5.0's `history` and `status` read a state directory with subagent Work
  (checked on a stand-in project); nothing else was tried.
- **The owner.** After an upgrade in place, the next Dispatch command in a watched project
  restarts its owner with 0.5.1, as since 0.4.17.
- **Claude Code hooks.** They are now ten: `SubagentStart` and `SubagentStop`, 60 s each. A
  settings file holding 0.5.0's eight, 0.4.18's seven, 0.4.17's six or 0.4.16's four is
  offered once as an Update in `dispatch setup`, which keeps every hook of yours and adds
  one sentence to the consent screen: `With SubagentStart and SubagentStop, each subagent in
  its own worktree is Work of its own.` After it, setup says `Claude Code hooks: already
  running this Dispatch`. Until then, discovery still finds a subagent's worktree once it
  is locked: it becomes Work from its merge base, with no type, notes after its tool calls,
  and no ask and no Δ kept at its stops.
- **`SubagentStop`** keeps a subagent's Δ under its Work's lock in a watched project,
  within a 40 s budget in its 60 s timeout. In a project nobody watches it decides from the
  files alone, as every hook does there.
- **Going back to 0.5.0** with 0.5.1's hooks in place: its hook prints nothing for
  `SubagentStart` and `SubagentStop`, and its setup reads the ten hooks as `changed by hand`
  and leaves them. Remove Dispatch's Claude Code hooks first with the 0.5.1 binary
  (`dispatch setup` → Agents Dispatch launches… → Runtime integrations → Remove Claude
  Code hooks), then install them with 0.5.0.
- **Nothing else asks again.** The check consent, Hermes's hooks and the agent profiles are
  unchanged.
- **Additive JSON and events.**
  - A new event, `subagent.stopped {agent_id, sessions, files_changed}`, at each
    `SubagentStop` that keeps Δ. Its payload is in [reference.md](reference.md#events).
  - A subagent's session record carries `subagent` (`parent_session`, `agent_id`,
    `agent_type`, `locked`, `stopped_at`, `kept_on`); it is absent for every other session,
    and a record without it reads as before.
  - `runtime.session_ended` gains the reason `subagent_stop`, `catchup.delivered` the `via`
    `subagent_stop`, and `note.delivered` the `via` `SubagentStart`.
- **Changed behaviour.**
  - **Claude Code subagents** started with `isolation: worktree` are Work, registered by
    `SubagentStart` or by discovery from their agent lock ([attach.md](attach.md),
    "Subagents"). Where 0.5.0 listed their worktrees as found, not tracked, `status` and
    `watch` now show their Work.
  - **A payload with an `agent_id`** outside `.claude/worktrees/agent-<agent_id>` (a
    subagent without isolation, Claude Code's own agents) takes none of the notes or asks
    of the Work there; in 0.5.0 its `PostToolUse` took that Work's notes.
  - **A subagent's Work** says `start Claude Code in <worktree>` in its REFRESH next step
    and its "session ended" line, where other Work says `resume its session in
    <worktree>`. Its "source at start" lines give, in place of the `dispatch attach` and
    `worktree.baseRef` advice, `Claude Code: a subagent's worktree starts from the
    checkout's HEAD; uncommitted changes are not copied.`
  - **Menus** show a blank line before their choices, in `--plain` too, the question in
    bold, and the focused choice as the only colored one. A script that reads `--plain`
    output sees one more blank line before the numbered choices.

### Upgrading to 0.5.0

No migration; the schema stays at 24. Existing records are not rewritten.
- **Rollback.** Back up the whole state directory before upgrading, and roll back only by
  restoring it. 0.4.18 cannot read a run whose verdict carries the new reason
  `merged_three_way`: ``error: invalid committed run projection: unknown variant
  `merged_three_way`, …``.
- **The owner.** After an upgrade in place, the next Dispatch command in a watched project
  restarts its owner with 0.5.0, as since 0.4.17. Until then no ask to catch up is written.
- **Claude Code hooks.** They are now eight: `Stop` gets a second entry, the waiter (`…
  hook claude-wait`, `asyncRewake: true`, timeout 28800). A settings file holding 0.4.18's
  seven, 0.4.17's six or 0.4.16's four is offered once as an Update in `dispatch setup`,
  which says what the waiter is for and keeps every hook of yours. Claude Code reads hooks
  again mid-session (observed with 2.1.296), so live sessions pick up the update. Until it,
  an ask arrives as a turn ends, through the existing `Stop` hook, but an idle session is
  not woken.
- **One sleeping waiter per idle Claude Code session** in a watched project whose
  workspace has Work. It looks for an ask once a second, and ends with its session, when
  the next turn's waiter replaces it, or after 8 hours. Outside a watched project, or in a
  workspace with no Work, it ends at once. `pgrep -fl 'hook claude-wait'` lists them.
- **Going back to an older Dispatch** with 0.5.0's hooks in place: it refuses the waiter
  with `unknown agent runtime: claude-wait` and status 1 at the end of every turn, which
  wakes nothing; Claude Code may show the hook's error in verbose output. The older setup
  reads the eight hooks as changed by hand and leaves them, so remove Dispatch's Claude
  Code hooks first with the 0.5.0 binary (`dispatch setup` → Agents Dispatch launches… →
  Runtime integrations → Remove Claude Code hooks), then install them with the older one.
- **Hermes hooks.** The block in `config.yaml` gains `pre_verify` (5 s) beside
  `on_session_finalize` and `pre_llm_call`. `dispatch setup` offers 0.4.18's two-hook block,
  or the one hook of 0.4.15 to 0.4.17, as an Update, and says: `The pre_verify hook is new:
  at the end of a turn that edited files, it gives the agent an ask to catch up if one
  waits, so Hermes asks you about it once more, the first time Hermes starts.` Hermes asks
  for it at its next start in a terminal, and it does not run until you allow it; a run
  without a terminal needs `hermes --accept-hooks`. If `hermes config set` rewrote the file,
  setup shows the lines to set by hand and writes nothing.
- **New state files.** `<state>/catchup/` (pending asks; `delivered/`, asks a hook took;
  `work/`, the landings each Work in progress was asked about), `<state>/waiters/` (each
  Claude Code session's newest waiter), `runs/<id>/delta-landed.patch` for a 3-way landing,
  and `runs/<first member>/batch-<12 hex>.patch` for a batch.
- **Additive JSON and events.**
  - New events: `batch.proposed`, `batch.verified`, `batch.landed`, `catchup.written`,
    `catchup.delivered`, `catchup.expired`. Their payloads are in
    [reference.md](reference.md#events).
  - A batch member's `result.applied`, `interaction.landed`, `review.accepted`,
    `coherence.merged_checks` and `checks.reused` gain `batch`; the merged checks gain
    `members`. A 3-way landing's `result.applied` gains `delta_digest`, `landed_patch`,
    `landed_digest`, `confirmed` and `unconfirmed`.
  - A new reason code, `merged_three_way`, which leaves CONTINUE.
  - Work a resumed session reopened carries `attachment.s0_since`, since when its first S0
    has been the source; it is absent otherwise, and a record without it reads as before.
  - Attached Work carries `attachment.began_detached`, whether its workspace's HEAD was
    detached when the Work began; a record without it reads as `false`.
  - `status --json` with no Work prints `{"found_not_tracked": [{"path", "attach"}]}` when
    something is found, and `null`, as before, when nothing is.
- **Changed behaviour.**
  - **`dispatch accept` without an ID**, in a Git project where two or more results can
    land together, proposes them as one batch instead of refusing with `<n> results wait
    for review for <source>`. Without a terminal it exits 1 and prints the `dispatch accept
    --expect <batch digest>` to run. `reject` without an ID is unchanged.
  - **3-way.** A result whose patch no longer applies as it is but merges 3-way from S0 is
    CONTINUE where it was REFRESH `patch_conflict`, and accept runs the merged checks before
    landing it. `patch_conflict` now says when a 3-way merge was tried.
  - **REFRESH next steps** are one step, the same in `check`, `finish`, `watch` and
    accept's refusal, and a result whose session can be resumed gets the resume step.
    Watch's REFRESH Next reads `It can't be accepted as is: <step>. Or r reject it.`.
    Accept's refusal of a REFRESH ends `Next: <step> (or dispatch reject <id>).` (for a
    native run, `Next: dispatch refresh <id> (or dispatch reject <id>).`), and watch's
    notice after it reads `<name>: not applied: stale (REFRESH). See its Next line.`. A
    script that matched 0.4.18's `Run 'dispatch refresh <id>' to redo the work …` or `Run
    your agent again …` needs the new text. A STOP's refusal is unchanged.
  - **Asks to catch up** reach live Claude Code and Hermes agents, and `dispatch status
    <id>` shows a `Catch-up` section for asked Work.
  - **Landing notes** end `The source with this change is commit <40 hex>.`, without
    `(refs/dispatch/source)`.
  - **S0** follows the merge of an agent whose workspace's HEAD was detached when its Work
    began, as every Codex worktree's is. Work registered before 0.5.0 reads as begun on a
    branch and keeps 0.4.18's rule. Any HEAD with no merge, rebase or cherry-pick in
    progress can now move S0 back, and a finish moves it back first when the HEAD no
    longer has it.
  - **`source at start`** names the Work beside a differing path only when that Work
    landed after this Work's S0, from the recorded landings. A plain directory, and
    landings before 0.4.18, name none.
  - **`dispatch setup --checks`** opens on letting Work run the checks while consent does
    not hold, and keeps every configured check selected when you change them.
  - **`status` with no Work** lists the worktrees found, not tracked.
  - **A command that only reads and prints**, and `--help`, are ended by `SIGPIPE` (status
    141 in a shell) when their reader goes away (`dispatch history | head -1`), instead of
    panicking with `failed printing to stdout: Broken pipe`.

### Upgrading to 0.4.18

No migration; the schema stays at 24. Existing records are not rewritten.
- **Rollback.** Back up the whole state directory before upgrading, and roll back only by
  restoring it.
- **The owner.** After an upgrade in place, the next Dispatch command in a watched project
  restarts its owner with 0.4.18, as since 0.4.17. Until then, the marks hooks leave (a
  session's end, a wait on you) wait for an owner that reads them, and no notes are
  written. Nothing is lost.
- **Claude Code hooks.** They are now seven: `PostToolUse` (every tool, 5 s) joins the six of
  0.4.17. A settings file holding 0.4.16's four or 0.4.17's six is offered once as an
  Update in `dispatch setup`, showing the hooks it becomes, and keeps every hook of yours.
  Until the update, notes arrive only when a session starts. Hooks edited by hand are left
  alone and reported as changed by hand.
- **Hermes hooks.** The block in `config.yaml` gains `pre_llm_call` (5 s) beside
  `on_session_finalize`. `dispatch setup` offers the one-hook block 0.4.15 to 0.4.17 wrote as
  an Update. Hermes asks once for the new hook at its next start in a terminal, and it does
  not run until you allow it; a run without a terminal needs `hermes --accept-hooks`. If
  `hermes config set` rewrote the file, setup recognizes Dispatch's hook there but writes
  nothing, and shows the exact lines to set by hand.
- **One ref in your repository.** After each landing on a Git project Dispatch points
  `refs/dispatch/source` at a commit of the project's source, with a reflog entry `dispatch:
  Work <id> landed`. No branch, HEAD, index or file changes.
- **New state files.** `<state>/inbox/` (notes not yet delivered, and `inbox/sent/<run
  id>.json`, what each Work in progress was sent), `<state>/marks/` (marks hooks left for the
  owner), `<state>/projects/<key>/sources.json` (the recorded sources), and
  `runs/<id>/s0/<n>/baseline` for each S0 a Work moved to.
- **Additive JSON and events.**
  - Runs gain `baseline_history` (each earlier S0 and its move), absent when S0 never moved.
  - New events: `attach.s0_moved`, `note.written`, `note.delivered`, `note.expired`,
    `note.touched`. Their payloads are in [reference.md](reference.md#events).
  - `runtime.session_ended` from a hook and `runtime.needs_you` are recorded by the owner,
    with the hook's time.
  - `watch --json` work lines keep `s0`; for Work whose S0 moved it reads `commit <sha>
    (moved from <sha>)`.
  - The `-v` tick line gains `notes N ms`.
- **Changed behaviour.**
  - **S0 follows integration.** Attached Git Work whose agent merges or rebases onto
    `refs/dispatch/source` (or the root's HEAD, with nothing uncommitted there) has its S0
    moved there, so its Δ shrinks to the agent's own change.
  - **`f` in `watch`** finishes without asking when standing check consent covers exactly
    the Work's checks.
  - **The unmoved reason** of `finish`, `check` and `accept` (and `check --merged --json`'s
    `merged_checks.skipped`), for Work whose S0 moved, reads `the source has not moved since
    the Work's S0 moved to <sha>, …` instead of `…since the Work began…`. Other Work is
    unchanged.

### Upgrading to 0.4.17

No migration; the schema stays at 24. Existing records are not rewritten.
- An empty `dispatch.setup-lock` next to `dispatch.yml`, left by an earlier Dispatch, can be
  deleted; Dispatch no longer makes it.
- **Rollback.** Back up the whole state directory before upgrading, and roll back only by
  restoring it. 0.4.16 cannot read a run whose stored verdict has the new reason
  `mention_changed`: its `history` then fails with ``unknown variant `mention_changed` ``.
- **No restart by hand.** After an upgrade in place (the same executable path, as
  `install.sh` does), the next Dispatch command in a watched project (`status`, `watch`,
  `attach`, `finish`, `check`, `accept` or `start`) replaces the owner and says `Restarted
  watching <root> with Dispatch 0.4.17 (was 0.4.16).`. There is no `dispatch stop && dispatch
  start`. An owner started from another path keeps running, and `status` names its version.
- **Watcher record version 2.** `watchers/<key>.json` gains `exe`, the canonical path of the
  binary that started the owner, and `environment`, the `PATH`, `HOME`, `TMPDIR` and `LANG`
  it was started with, which a revived owner is given again. Version 1 records are still read:
  an owner they name is replaced only by a newer version, and is revived with the caller's
  environment.
- **Check consent version 2.** `projects/<key>.json` records now have `version: 2`, whose
  scope adds typed `attach` and `finish`, and Work the owner finishes when its session ends.
  A version 1 consent no longer holds: `status` and `watch` say `check consent no longer
  holds: it did not cover typed attach, finish, or session end`, and `dispatch setup` asks
  once more, saying why. Until then, Work registered by a hook gets no authority from it.
- **Native standing consent.** "Allow for this project" on a native `run` or `refresh`
  writes `projects/native-<key>.json`, one per project and harness: the agent's resolved
  executable, its configured model, effort, provider, arguments and service mode, and
  `checks.baseline` and `checks.verify`. A later launch with exactly those needs no prompt and
  no flag; any change asks again. Nothing is stored in the repository.
- **Hooks.** Claude Code's hooks are now six: `Notification` (matcher
  `permission_prompt|idle_prompt|agent_needs_input`, 5 s) and `Stop` (5 s) join
  `SessionStart`, `SessionEnd`, `WorktreeRemove` and `PreToolUse`/`ExitWorktree`. A settings
  file from 0.4.6 to 0.4.16 holds the earlier four: `dispatch setup` offers to update them,
  showing the hooks they become, and keeps every hook of yours. Hooks edited by hand are left
  alone and reported as changed by hand; remove and install them from "Agents Dispatch
  launches…" → Runtime integrations. Until the update, nothing says when an agent waits on
  you. The Hermes hook is unchanged.
- **Additive JSON and events.**
  - `runtime.needs_you`: `{kind (permission | input | turn_ended), message, at, transcript,
    session_id}`, when Claude Code's `Notification` or `Stop` hook marks the Work.
    `runtime.needs_you_cleared`: `{by: transcript | session_end | work_finished}`.
  - The attachment gains `needs_you` (`{kind, message, at, transcript, provider,
    session_id}`), absent when nothing waits. `watch --json` work lines gain `needs_you`:
    `{kind, message, since}` or `null`; their `state` stays `working`.
  - `work.reopened {reopens, provenance}` on Work a resumed session started from an earlier
    Work's S0, and `work.closed {reason: "superseded", by: "reopen", replacement}` on the
    earlier one. `work.not_reopened {reopens, reason}` when that S0 could no longer be read.
  - Facts gain the origin `mentioned` (a weak fact), and reasons the code
    `mention_changed`. A weak-only CONTINUE whose merged checks cannot run becomes REFRESH
    with an `analysis_uncertain` reason first, `merged checks cannot run — <why>`.
  - `attach.authorized {by: "project consent"}` is now also recorded by a typed `attach` or
    `finish` that ran on standing consent.
  - `status --json` with no Work prints `null`, and `status --jsonl` prints nothing; both exit
    0.
  - `runs/<id>/finishing-by-consent` exists, holding the owner's pid, while the owner finishes
    that Work by consent; `reopen/<id>` notes a reopen until the earlier Work is closed.
- **Changed behaviour.**
  - **Session end.** With consent, the owner finishes Work a Claude Code or Hermes session
    registered once its session ended and its process is gone.
  - **Mentions.** Paths in Rust and Python comments make no fact any more, and paths in test
    code or in files without symbol support are weak. A Work whose verdict was REFRESH only
    for such a path can read CONTINUE now.
  - **The wrapped exit** prints finish's verdict and next steps; its first line still begins
    `Attached work <id> finished`.
  - **The owner exits** when its project or the state directory is deleted.

### Upgrading to 0.4.16

No migration; the schema stays at 24. Existing records are not rewritten.
- **Rollback.** Back up the whole state directory before upgrading, and roll back only by
  restoring it. 0.4.15 reads 0.4.16's records and ignores the two new state directories; its
  `dispatch clean` neither lists nor removes them, so delete `check-workspaces/` yourself if
  you go back.
- **Additive JSON and events.**
  - `checks.reused`, recorded instead of `coherence.merged_checks` when finish, `check
    --merged` or accept finds a recorded pass for the exact tree: `by` (`finish`, `check` or
    `accept`), `reused_run`, `logs` (the reused run's), `passed_at`, `key`, `tree`, `source`,
    `delta_digest` and `passed: true`; `patch` for `check`. When finish reuses a pass, its
    candidate checks are recorded as passed with duration 0 and point at the reused logs.
  - `coherence.merged_checks` gains `tree_id` (the Git tree that was checked), `warm`
    (always `true`: the run used the project's check workspace) and `load_average` (1, 5 and
    15 minutes when the checks started, or `null` where it cannot be read). `by` can now be
    `finish`. A finish whose current source with Δ could not be built records `error` and
    `logs` instead of results.
  - `baseline.finished` gains `programs_resolved` and `checks_deferred`. Without
    `checks.baseline`, a native run no longer runs a suite on S0 before the agent: it has
    `checks_passed: null`, and `baseline_checks` holds only the commands checked on S0 after
    the candidate failed them, so it is often empty with checks configured.
  - `status --json` gains `checks_reused`, every `checks.reused` payload of the run, present
    only when there is one. `check --merged --json` puts a reuse's payload in
    `merged_checks`, and a skip as `{"skipped": "<why>"}`.
- **New state directories.**
  - `memo/`: one JSON file per pass, named by its key's digest. An entry is used for 24 hours
    and only while the logs it names still exist. Expired entries stay until `dispatch clean`,
    which lists it as `<state>/memo · recorded passes (N)` and removes it only after you
    confirm.
  - `check-workspaces/<sha256 of the source path>/`: one internal Git repository per project,
    with the project's ignored build output. It can grow as large as your own build. `dispatch
    clean` lists it and removes it after you confirm, unless its source lock is held.
- **Changed behaviour.**
  - **Finish on a moved source** checks the current source with Δ in the check workspace, not
    the Work's workspace, and checks S0 + Δ in the workspace only when that fails. Consent
    finishes do the same.
  - **Native baselines.** Without `checks.baseline`, no checks run before the agent. Each
    check's program is resolved first, and a missing one still stops the run, now saying
    `` check program not found: <program> (from `<command>`); the agent was not started ``. Without `checks.baseline`, S0 is
    checked afterwards with only the `checks.verify` commands the candidate failed, and
    `baseline_checks` holds those. Commands you list in `checks.baseline` still run on S0
    before the agent, as in 0.4.15, and `baseline.finished` then also records `checks_passed`
    with `checks_deferred: false`. For Git sources, outside strict mode, the
    source fingerprint covers tracked and non-ignored untracked files only, so a change to
    ignored build output after a run no longer blocks its accept. Strict mode and plain
    directories keep the whole-tree fingerprint. A native run that 0.4.15 made, in a Git source
    with ignored build output, still checks as unmoved and accepts with 0.4.16.
  - **Merged checks take the project's source lock.** `check --merged` and finish wait for
    it, saying `Merged checks: waiting for the source lock on <path>`. Accept and auto-apply
    hold it from their evaluation through the apply, as in 0.4.15, with their merged checks
    under it. An accept that finds it held now waits, up to the run's
    `execution.timeout_secs`, saying `Apply: waiting for the source lock on <path>`, where
    0.4.15 refused at once; a waiting auto-apply says `Auto-apply: waiting for the source
    lock on <path>`.
  - **`dispatch check --merged`** on finished Work whose source has not moved runs nothing,
    as accept does, unless a recorded pass is reused first. Its closing line now reads
    `accept checks again only if the source moves; a tree with a recorded pass is not checked
    again`.
  - **Git failures.** A source whose `git rev-parse` fails for any reason other than "not a
    git repository" is now an error carrying Git's message, no longer a plain directory.
- **Restart the owner.** Run `dispatch stop && dispatch start` so the project owner is 0.4.16.
  An older owner records verdicts as before, but re-reads every worktree each tick, and its
  consent finishes neither consult the memo nor check what would land.

### Upgrading to 0.4.15

No migration; the schema stays at 24. Existing records are not rewritten.
- **Rollback.** Back up the whole state directory before upgrading, and roll back only by
  restoring it.
- **Additive JSON and events.**
  - `workspace_removed` on `status --json` results, when the Work's workspace was removed:
    `{at, exact, last_seen_at}`. `last_seen_at` is when the kept last-seen changes were
    written, and `null` for an exact capture. `check --json` carries the same object only when
    there is a removal; otherwise its keys are unchanged.
  - `workspace.removed` events for a workspace seen missing add `last_seen_at`:
    `{"exact": false, "no_changes", "last_seen_at"}`. `attach.finished` adds
    `workspace_removed`, `null` unless the workspace was removed.
  - Older records have no `last_seen_at`, and show the time of their last-seen changes as
    unknown.
  - Discovered Work can have agent `hermes`. Its one session has the worktree's name,
    `hermes-<8 hex>`, as `session_id`, `source: "discovered"`, and `started_at` from when Git
    made the worktree.
- **Sessions end after removal.** `runtime.session_ended` (`process_gone`) and
  `runtime.agent_gone` can now come after `workspace.removed`: the owner follows a removed
  workspace's recorded agent process by its exact identity until it is gone.
- **Work whose worktree vanished** can now be finished from its last-seen changes with
  `dispatch finish <id>`, or `f` in `watch`. Its `status` line now reads `removed <time>: only
  the changes last seen were kept; finish them yourself (dispatch finish <id>) or close it
  (dispatch close <id> --reason workspace-removed)`. Close still works as before.
- **`dispatch start` waits for the first scan.** It returns once the owner has listed the
  worktrees already there, still within 120 s, and the watcher record
  (`watchers/<key>.json`) gains `discovery_ready`. An "Already watching" start waits for that
  too.
- **The Hermes hook.** `dispatch setup` → Runtime integrations → `Install the Hermes hook`
  appends one block to `~/.hermes/config.yaml` (or `$HERMES_HOME/config.yaml`), after a
  backup beside it (`config.yaml.dispatch-backup-<time>`):

  ```yaml
  # Added by dispatch setup, which removes it unless it is edited.
  hooks:
    on_session_finalize:
      - command: "'<dispatch>' --state-dir '<state>' hook hermes"
        timeout: 300
  ```

  `Remove the Hermes hook`, in the same menu, takes out exactly that block and gives the file
  its bytes back. If the Dispatch binary moves, the command changes, and Hermes asks for consent
  again on the hook's next run.
- **`hermes config set` drops the marker.** Hermes 0.18.2 writes `config.yaml` with PyYAML's
  `yaml.dump` (`set_config_value` → `atomic_yaml_write`), which drops every comment, Dispatch's
  marker line included, and reformats the block. The hook still runs, and setup still reports
  `Hermes hook: installed`, but `Remove the Hermes hook` then changes nothing and says:

  ```text
  Nothing changed: Dispatch's hook in <path>/config.yaml is not as Dispatch added it; it was edited or added by hand, so remove it there yourself
  ```

  Remove it by hand: delete the `on_session_finalize` entry whose command ends in
  `hook hermes`, and the `hooks:` key if nothing else is under it.
- **Restart the owner.** Run `dispatch stop && dispatch start` so the project owner is 0.4.15.
  An older owner discovers once per `poll_secs` tick, does not recognize Hermes worktrees, does
  not keep a fresh Δ for them, and records no session's end once a worktree was removed. Hermes worktrees present when the 0.4.15 owner first scans
  are listed, not tracked.

### Upgrading to 0.4.14

No migration; the schema stays at 24. Existing records are not rewritten.
- **Rollback.** Back up the whole state directory before upgrading, and roll back only by
  restoring it. In a check on a scratch state directory, 0.4.13's `history` and `status` still
  read Work that 0.4.14 had recorded: merged-check events, review digests and a discovered Codex
  Work.
- **Additive JSON and events.**
  - `coherence.merged_checks`, with `by` (`check` or `accept`), `source` (`{"git": {head,
    dirty}}` or the plain directory), `delta_digest`, `passed`, `duration_ms`, `results` (each
    command with its `exit_code`, `status`, `duration_ms` and logs) and `logs`. `check --merged`
    adds `patch`. An observation from `check --merged` does not move the run's state revision;
    one from `accept` is part of the accept.
  - `delta_digest`, the full SHA-256 of the patch bytes, on `check --json` and on the
    `review.accepted` and `review.rejected` events. `check --merged --json` has exactly
    `delta_digest`, `merged_checks`, `run_id` and `validity`.
  - Discovered Work can have agent `codex` or `cursor`, with `workspace_owner: "runtime"` and
    the provenance `discovered` from 0.4.13. Its one session has the Codex thread or the Cursor
    worktree name as `session_id`, `source: "discovered"`, and `started_at` from when Git made
    the worktree. It never has an `agent_process` or an end.
  - New Cursor runs record `cache_read_tokens` and `cache_write_tokens` categories, and a total
    labelled `uncached-input+output+cache-creation`. New Codex runs record cache-write and
    reasoning-output counters; their total is unchanged.
- **Waits and error texts.** `dispatch start` and `dispatch stop` wait up to 120 s for the
  background owner. Their errors read `the background owner for <root> did not become ready in
  120 s; see <log>` and `the watcher for <root> (pid N) did not stop within 120 s`. Provider
  probes wait up to 60 s, and a setup write waits up to 30 s for another writer before
  `another setup write is in progress`.
- **`harnesses.hermes` in `dispatch.yml`** takes `model`, `provider`, `executable` and
  `extra_args`. 0.4.14 refuses a `provider` that is not one plain identifier; 0.4.13 ignores the
  section.
- **New flags.** `dispatch check --merged [--allow-unsafe-local]` and
  `dispatch accept --expect <digest>`. Output without them is unchanged, except the new `Δ` line
  on `finish`, `check` and `diff --stat`, and the per-command lines on `finish` and `accept`.
- **Restart the owner.** Run `dispatch stop && dispatch start` so the project owner is 0.4.14.
  An older owner does not see Codex or Cursor worktrees, and does not record a session's end
  after `finish`. Codex and Cursor worktrees present when the 0.4.14 owner first scans are
  listed, not tracked.

### Upgrading to 0.4.13

No migration; the schema stays at 24. New fields live in the existing run JSON, and existing
records are not rewritten.
- **No rollback without a backup.** Once a 0.4.13 owner has found Work, 0.4.12 cannot read the
  state directory: `status` and `history` fail on the `discovered` provenance. Back up the
  whole state directory before upgrading, and roll back only by restoring it.
- **Additive JSON.**
  - The attachment's `provenance` can be `{"discovered": {"commit"}}`: Work the owner found
    in a Claude Code worktree that appeared while the project was watched. Its S0 is that
    commit, the worktree's merge base with the project, with `confidence: "full"`. Its
    observed session has `session_id` `lock:<name>@<pid>` and `source: "discovered"`.
  - `attach.created` records `via: "discovery"` for that Work. Its `registration_ms` is
    measured from the session's process start, as the lock records it, not from a hook.
  - New events `runtime.agent_running` and `runtime.agent_gone`, each with
    `{agent_process, previous}`, when the owner records or clears the process a session lock
    names.
  - `runtime.session_ended` has two more reasons: `process_gone` (the lock was left by a
    process that is gone) and `lock_released`. A session discovery found already ended carries
    `end_reason: "process_gone"` on the attachment, with no separate event.
  - `watch --json`'s `watcher` record carries `inventory`, a list of `{path, first_seen,
    base?, lock?, attach}`, only when something is found, not tracked.
  - The owner keeps two more files beside its record: `watchers/<key>.inventory.json`, the
    watch's list of worktrees found, not tracked, and `watchers/<key>.live.json`, its file
    counts for the Work it follows. `dispatch stop` removes both. Readers ignore the counts
    unless the owner that wrote them holds the project.
- **`status` changed for working attached Work.** Instead of `Runtime 0.0s`,
  `Files changed 0` and `Diff +0 / -0`, it prints `Runtime unknown`, a new
  `Tracked for 12m` line, and `Files changed <n> now` or `unknown`. There is no Diff line
  until the Work is finished. Under Workspace it adds `agent running (pid N)` while a
  recorded agent process runs. After `Project:` it adds a "Found, not tracked" section when
  there is something to list. Delivered results print as before. `status --json` is
  unchanged.
- **`start` and `setup`.**
  - `dispatch start` on a terminal, in a project without `checks.verify`, now offers the
    checks it detected before it starts watching. "Continue without checks" is focused, and
    Esc starts nothing. Without a terminal it watches at once, as before, and prints one line
    saying no checks are configured.
  - `dispatch setup --checks --verify '<command>'`, repeatable, saves exactly those commands
    without a terminal. It never grants consent. `dispatch setup --checks` without a terminal
    and without `--verify` fails, naming `--verify`. Provider setup is unchanged.
- **Restart the owner.** Run `dispatch stop && dispatch start` so the project owner is 0.4.13.
  An older owner discovers nothing, records no liveness, and counts no files, so `status`
  shows files as `unknown`. Worktrees present when the 0.4.13 owner first scans are listed,
  not tracked.

### Upgrading to 0.4.12

No migration; the schema stays at 24. New fields live in the existing run JSON, and existing
records are not rewritten.
- **ID-less `accept` and `reject` refuse when several results wait.** Without an ID they act
  only when exactly one result waits for review for the source. With none or several they
  change nothing, exit 1 and list the waiting results with explicit commands. Scripts should
  pass the Work's ID; a unique prefix still works.
- **`reject` no longer closes unfinished Work.** In 0.4.11, rejecting unfinished Work whose
  workspace was gone closed it. Now `reject` refuses unfinished Work and names
  `dispatch close <id> --reason unfinished` or `--reason workspace-removed`. STOP now points
  to `dispatch close <id> --reason already-present` instead of `reject`.
- **Additive JSON.**
  - `outcome.closed` (`{reason, at, replacement?, explanation?}`) on Work a person closed, in
    the run's metadata, `status --json` and every event's `outcome`. Closed Work reads as the
    state `closed` in `watch --json`, `serve --json` and `history`, with `review` null.
  - `work.closed` gains the reasons `unfinished`, `already_present` (with `world_digest`) and
    `superseded` (with `replacement`). Records 0.4.11 wrote, `workspace_removed`, read as
    before.
  - The attachment gains `source_at_start`: `"not_observed"`, or `{"observed": {at,
    source_head, differing, paths: [{path, applied_work?}]}}`. It is absent for workspaces
    Dispatch made and for Work created before 0.4.12. `attach.created` carries
    `"not_observed"`, and the new event `attach.source_observed` carries the observation once.
    `status --json` does not include it.
- **Human output changed.** Anyone parsing it should read `check --json`, `status --json` or
  `watch --json` where they exist.
  - `accept` prints `Merged checks: …` before it applies.
  - `finish` and a native result's summary are headed by the verdict (for example
    `Finished, but stale (REFRESH)`), add `Work <id>` with its patch, `Coherence:` and
    `At accept`, and list verdict-driven commands under `Then`. The trailing
    `Next: dispatch check <id>` is gone.
  - `check` adds `At accept: …`, and its `Next` for attached REFRESH and for STOP changed.
  - `clean` shows full Work IDs and adds a "Kept, because Dispatch did not make them" list.
- **Worktree session ends are recorded.** Claude Code reports a `claude --worktree`
  session's end from the main checkout; 0.4.12 records it on the Work by session. Sessions
  that ended before the upgrade still read as open: finish or close their Work. `claude -p`
  sessions report no end at all.
- **Restart the owner.** Run `dispatch stop && dispatch start` so the project owner is 0.4.12.
  An older owner never records the start observation, so Work a runtime registers while it
  runs stays "not observed".

### Upgrading to 0.4.11

No migration; the schema stays at 24, and nothing on disk changes.
- **`dispatch watch` on a terminal looks different.** It now shows a table of named Work,
  with the selected Work's details below, or two-line cards below 90 columns. Piped `watch`,
  `watch --plain`, `watch --json`, `serve`, `status` and every JSON contract are unchanged. A
  script that reads the interactive screen should read `watch --json` instead.
- **No auto-apply mode in `watch`.** It no longer shows the `Shift+Tab` mode hint or reacts to
  it. Auto-apply for attached Work is still set per Work (`attach --auto-apply`).
- **Restart the owner.** Run `dispatch stop && dispatch start` so the project owner is 0.4.11.
  Otherwise `watch`'s header reports the version mismatch, as `status` does.

### Upgrading to 0.4.10

No migration; the schema stays at 24.
- **Registration in progress.** Work being registered is assembled in
  `<state>/registrations/` and moved into `runs/` only when complete. The
  watching owner publishes pending registrations and removes failed ones.
- **Old partial runs stay.** Partial run directories that 0.4.9 or earlier left
  in `runs/` (no `metadata.json`) are not touched.
- **Attach is cheaper outside strict mode.** Attaching Work no longer
  fingerprints the integration root's whole tree; the fingerprint was read only
  in strict mode. With `coherence.accept: strict`, attach still walks the root,
  but a file that disappears during that walk now counts as a difference, not an
  error.
- **Restart the owner.** Run `dispatch stop && dispatch start` so the project
  owner is 0.4.10. Only a 0.4.10 owner publishes pending registrations.

### Upgrading to 0.4.9

No migration; the schema stays at 24.
- **New events.** Two event types are written to the existing events table:
  `interaction.landed`, once on each applied run, and `interaction.outcome`,
  recorded by the watching owner. 0.4.8 reads a state directory that contains
  them and ignores them.
- **Restart the owner.** Run `dispatch stop && dispatch start` so the project
  owner is 0.4.9. A 0.4.8 owner records no outcomes, so its landings would show
  as having no outcome in the queries.
- **Live patches are now written by rename.** `delta-live.patch` and the
  owner's scratch patches are published atomically, as files of mode 0600.

### Upgrading to 0.4.8

No migration; the schema stays at 24, and 0.4.7 reads everything 0.4.8
writes.
- **The owner compares Work.** While it watches a project, it compares the Work
  not yet integrated. It keeps that view in
  `watchers/<key>.interactions.json`, which is removed when the owner stops.
  After upgrading, run `dispatch stop && dispatch start` so the owner is 0.4.8;
  an older owner writes no interactions.
- **New output fields.** `watch --json` work objects gain `interactions`
  (`null` while not watched). `status --json` gains it while watched. `status`
  gains a `Concurrent` section.
- **Claude preflight.** A `claude --version` that gives no answer no longer
  refuses the profile, and an `auth status` that gives none refuses that launch
  only. A refusal recorded before upgrading still holds until you authorize
  again in `dispatch setup`.

### Upgrading to 0.4.7

No migration; the schema stays at 24. State is forward-only: a run finished by
check consent records `finish_reason: by_consent`, which 0.4.6 cannot read.
- The state directory gains `projects/`, one private file per project whose checks
  you let run by themselves (`dispatch setup --checks`). Each file names the exact
  `checks.verify` commands approved; a change to them voids the consent until you
  approve again.
- New command: `dispatch clean`. Rejected workspaces that 0.4.6 kept under
  `<state>/workspaces/` are listed by it; nothing is removed without asking.
- `dispatch watch` on a terminal is now interactive. `watch --json`, `--plain` and
  output that is not a terminal are unchanged.
- After upgrading, `dispatch stop && dispatch start` replaces an owner started by
  the old binary; only a 0.4.7 owner verifies Work by consent.

### Upgrading to 0.4.6

No migration; the schema stays at 24. State is forward-only: runs written by 0.4.6
use new attachment values (`workspace_at_start`, `workspace_owner`, `sessions`,
`workspace_removed`, `managed`) that 0.4.5 cannot read.
- `dispatch attach -- <agent>` run from the checkout itself now makes the agent a
  workspace under `<state>/workspaces/` instead of refusing.
- `dispatch finish` counts only paths that can enter Δ. Ignored build output no
  longer fails it.
- **Claude Code hooks** are installed only through `dispatch setup` → Runtime
  integrations. The hook command names the Dispatch binary and state directory it
  was installed with; if you move either, install the hooks again.

### Upgrading to 0.4.5

No migration; the schema stays at 24.
- New commands: `dispatch start`, `watch` and `stop`.
- The project owner (`start`, or `serve` in the foreground) now also records
  verdicts on Ready results awaiting review, native or attached, when the source
  moves. So `serve`, `watch` and `history` agree with `check`.
- The state directory gains `watchers/` (one record and one log per watched
  project).
- `status` ends with a `Project:` line. `serve --json` is unchanged; `watch --json`
  adds a `watcher` object.
- After upgrading, `dispatch stop && dispatch start` replaces an owner started by
  the old binary; `watch` names the version the owner runs.

### Upgrading to 0.4.4

No migration; the schema stays at 24. An accept that coherence refuses now leaves
the result pending instead of recording an acceptance. `check` and `status` show a
refusal by the merged-tree checks until the source moves. Answering a native run's
question after the project changed now continues the run instead of stopping it with
`source_drift`, and `history`, `status` and `serve` show such a waiting run as
`question` (it was `working`). `CoherenceRecord` gains an
optional `overridden` field, `serve --json` gains `overridden`, and `check --json`
gains `landed_by`.

### Upgrading to 0.4.3

No migration; the schema stays at 24. Setup is now menus; the `resources.yml` it
writes has the same fields as before, so 0.4.1 and 0.4.2 still read it. `serve
--json` work objects gain `origin`, `s0`, `verification`, `review` and `applied_by`,
and `agent` names the harness for native runs (it was `dispatch`). `history` shows
WORK, STATE and VERDICT instead of STATUS and CANDIDATES.

### Upgrading to 0.4.2

0.4.2 fixes `dispatch setup` in 0.4.1, which could not save a profile once the state
directory had a database: it reported `no such table: capacity_authorizations`. No
migration; the schema stays at 24. If setup failed under 0.4.1, run it again.

### Upgrading to 0.4.1

0.4.1 removes sync, public priors and routing, capacity and admission, the control
protocol, private evidence, planning, blind comparison and the automatic retry. Its
first open migrates the database to schema 24 and leaves a `dispatch.schema-21-*.db`
backup. Migration 24 drops the tables of the removed features; the backup keeps
every row. Human judgments stay in the database: reviews, and the blind evaluations
and routed-run feedback recorded before 0.4.1. Earlier runs keep loading; their run
mode reads as `native`, and fields that 0.4.1 no longer uses are kept in their
metadata as they were.

Finish, accept or reject work started by 0.4.0 before upgrading. A 0.4.0 run still
queued or executing when you upgrade is not closed by 0.4.1, because Dispatch never
closes a run whose attempt may still have a live agent. It stays unfinished.

In `resources.yml`, the `capacity:` block is ignored. A Codex profile now needs the
account evidence that `dispatch setup codex` records, so run setup again for an
existing Codex profile. In `dispatch.yml`, `execution.max_parallel` is ignored.
`--json` output names the execution policy `execution` (it was `phase3`) and the run
mode `native`.

### Upgrading to 0.2.0

Work coherence adds no database migration: the schema version stays at 20, the
version of the unreleased 0.1.3 candidate. A state directory created by the
published 0.1.x releases is older (v0.1.2 is at schema 11), so its first open runs
the normal historical migrations to 20 and leaves a private
`dispatch.schema-N-*.db` backup beside the database (see above). Work coherence
itself adds one optional field to a run's stored record and needs no backfill. A run created by an older version has no stored coherence data;
when you accept it, Dispatch derives everything it needs from the run's baseline,
its patch and the current source, so it gets coherence checking at accept time
automatically. It reads the configuration frozen with that run, which is a file
copied at run creation; if that copy cannot be read, accept keeps the strict
any-drift refusal.

The `coherence:` block in `dispatch.yml` is optional. With no block, accepting a
result onto a source that changed elsewhere now validates the patch instead of
refusing on any difference. To restore the old any-drift refusal, set
`coherence.accept: strict` before starting the run. See the
[coherence reference](coherence.md) for every key.

### Upgrading to 0.3.0

No database migration: the schema version stays 20, unchanged since 0.2.0.
Auto-apply adds one optional field to a run's stored outcome,
`RunOutcome.applied_by` (`human` or `auto_apply`), serialized only when a run was
actually applied; it is omitted entirely (not `null`) on every unapplied run and on
every run written by an older version, so old `run.json`/database records still
deserialize with no backfill. Every TUI session still starts with auto-apply off,
exactly as before this release, because the mode is session memory and was never
persisted. Nothing changes for existing runs: a run created by 0.2.0 or earlier is
reviewed exactly as it always was unless you explicitly opt into `--auto-apply` or
the session toggle for the *next* run.

### Upgrading to 0.3.1

No migration: a new baseline no longer force-tracks files a Git source's own ignore
rules exclude (see `docs/coherence.md`, "World observation"). Runs created before
0.3.1 keep their old baselines untouched and may still show a `.gitignore`'d build
artifact in their patches; only runs created by 0.3.1 or later get the fix.

### Upgrading to 0.4.0

**Migration 21** (`attached_work_mode`) rebuilds the `runs` table the same way
migration 13 did: rename to `runs_v20`, recreate `runs` with the same columns plus a
widened `CHECK (run_mode IN (..., 'attached'))`, copy every row across, drop
`runs_v20`, then recreate the index and trigger migration 19 added on `runs` (the
rename leaves them bound to the old table name). Foreign keys are turned off for the
duration of this migration only, exactly as for migration 13, so the drop does not
fail on a database with rows in `attempts`, `control_runs` or `planned_goals` that
reference a run. Opening a schema-20 state directory creates a
`dispatch.schema-20-*.db` backup first, like any other historical-schema upgrade (see
above); schema becomes 21. An older 0.3.x or earlier binary refuses a schema-21 state
directory, exactly as it already refuses any newer schema — do not point it at
upgraded state.

Nothing changes for a run that already existed before the upgrade: `attach`,
`finish` and `serve` are new commands that only ever create `RunMode::Attached` runs
going forward; no existing run's stored record, outcome or events are rewritten by
this migration beyond the table rebuild itself. See [attach.md](attach.md) for what
the new commands do.

Uninstall by running `dispatch stop` in each watched project, removing Dispatch's hooks and
its MCP server from each agent (`dispatch setup` → "Agents Dispatch launches…" → Runtime
integrations), then removing only
the executable you installed (`~/.local/bin/dispatch` for `install.sh`) and any
archive/extraction directory. An owner left running keeps running after its binary is
removed, so stop it first. Keep `~/.dispatch` (or your explicit state directory), project files and
provider accounts. State deletion and provider logout are separate owner actions.

## Build a local archive

```sh
cargo build --release --locked --target-dir /tmp/dispatch-rc/current/target
python3 scripts/package-local.py /tmp/dispatch-rc/current/target/release/dispatch /tmp/dispatch-rc/release
```

The archive is named for this machine (`dispatch-<macos|linux>-<uname -m>.tar.gz`), or for
`--target macos-arm64|macos-x86_64|linux-x86_64|linux-aarch64` after a cross build. The package metadata, ordering and compression are deterministic for the same
binary and declared source manifest. This does not claim bit-identical Rust builds
across different machines or toolchains. No signing keys, tags, pushes or uploads
are involved. Publication is a separate owner decision.
