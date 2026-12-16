## Dispatch 0.6.1: Verdicts you can act on, and a record of every landing

A result lands only while its patch still applies to the source as it is now. When the
source moved and your checks can run, accept runs them on the merged result and lands it
only if they pass. When they cannot run, a verdict that rests on them is refused. In
0.6.1 that gate, not a REFRESH, decides edits to files without symbol support, and every
landing leaves its evidence. The facts Dispatch derives still drive notes, asks to catch
up and the order of a batch; as the December 2026 review decided, they decide fewer
verdicts, not more.

- **Two disjoint edits of one Markdown or TypeScript file can land.** A file without
  symbol support that the Work edits is now a weak fact. When it changed underneath, the
  verdict is CONTINUE `file_changed`, and your merged checks decide at accept, where
  0.6.0 said REFRESH `fact_broken` for any change to that file.
- **Automatic application holds those results for you,** even when the merged checks
  pass.
- **A bare `dispatch accept` off a terminal decides nothing.** It shows the one result,
  its verdict and the exact command that lands it.
- **Every landing records what landed, on what source, by which path and on which
  checks,** in one transaction with the Work's applied state.
- **A refusal stays a refusal.** A merged-check failure behind twenty changed weak facts
  is no longer cut from the verdict, and the next `check` keeps it.

### Edited files without symbol support

- **A weak fact.** Symbol facts are still Rust and Python only. Every other text file the
  Work modifies or deletes (Markdown, TypeScript, Go, YAML, shell, CI files and the rest)
  is now a weak fact, as a file named only in tests already was. When the source changed it
  too, `check` says:

  ```text
  Coherence: CONTINUE
  Analysis: files_only
  World changed files: 1
    file_changed: edited file README.md changed since the work started
  At accept: merged checks will run (checks.verify on the source as it is then, with this patch) and must pass before anything is applied
  ```

  Accept runs your checks on the merged tree and lands it only once they pass. When they
  cannot run (none configured, turned off, no permission, or unable to start), accept
  refuses and says why, and `--despite-refresh` cannot stand in for them.
- **What stays strong.** A path that new Rust or Python production code names, and a Rust
  or Python file whose baseline does not parse, still give REFRESH when they change.
  Overlapping edits that Git cannot merge are still `patch_conflict`, and a patch already
  in the source is still STOP.
- **The cost.** Two disjoint edits of one file can contradict each other in ways your
  checks do not test. Dispatch lands them when the patch applies and the checks pass. No
  query measures how often that happens.
- **Always seen.** A change to any file the Work edits is found however many facts the
  Work has: those facts are kept beyond the cap of 200.
- **No new language.** TypeScript, Go and the rest get no symbol facts, as the December
  2026 review decided.

### Automatic application holds a changed edited file

- **Held, not applied.** `run --auto-apply`, `refresh --auto-apply`, the session mode and
  attached Work with `--auto-apply`, after an owner restart too, never land a result with
  `file_changed`, even after CONTINUE and passing merged checks. The source and the
  pending review stay as they were. On the command line:

  ```text
  Not applied automatically: file_changed_requires_review. Review with dispatch check <id> or dispatch accept <id>.
  ```

- **A quiet state of its own.** The result's application is `held_for_review`, never
  "blocked: source changed". `watch`, `dispatch mcp`'s `work` and, for attached Work,
  `status` show the state `held`, and `watch` says it is held because an edited file
  changed. Nothing tries it again, and `dispatch accept <id>` lands it, through the
  merged checks, as any accept does.
- **Recorded.** `auto_apply.blocked` carries the reason `file_changed_requires_review`,
  the CONTINUE it held and the checks it ran. Every other automatic rule is unchanged,
  `mention_changed` included.

### `dispatch accept` off a terminal

- **A preview.** When stdin or stdout is not a terminal, as in an agent's shell or a
  script, `dispatch accept` with neither an ID nor `--expect`, `--despite-refresh`
  included, lands nothing, even when only one result is waiting. It prints that result,
  its verdict and reasons, and exits 1:

  ```text
  01MA00HQVG35GD90JBG72PNXJN  attached work in wt
    Coherence: CONTINUE
    file_changed: edited file README.md changed since the work started
  error: nothing was decided: to land it, run dispatch accept 01MA00HQVG35GD90JBG72PNXJN --expect 6f98f7ab526b
  ```

  A result that cannot land now ends `error: it cannot land now, so nothing was decided`,
  and, when its verdict or accept's refusal is why, `. Next: <step> (or <alternative>)`,
  the step `check` gives. Nothing is recorded and no check runs.
- **Unchanged.** On a terminal at both ends, an accept without an ID works as before.
  Several results that can land together are proposed as a batch, as before. An explicit
  ID, an ID with `--expect`, a digest alone and the stale-digest refusal keep their rules.
- **What it is for.** It prevents an accident. A process that can type a command can
  also read the digest it needs.
- **`propose_landing`** now gives `dispatch accept <id> --expect <Δ>` for a result that
  lands alone, the lone member included, where 0.6.0 gave `dispatch accept <id>`.

### A record of every landing

- **One transaction.** Each Work a landing applies, by accept, a batch or automatic
  application, gets one `result.applied`, committed with its applied state. If that
  commit fails after the source changed, accept says so and says not to accept again.
- **What it holds.**
  - `delta_digest`, read before anything is applied, on every landing; for a 3-way
    landing or a batch member, the patch that landed and its digest too.
  - `gate`: how it was let land (`compatible`, `overridden`, `batch` or `legacy`); the
    verdict when the source had not moved, or a batch member's verdict on the source with
    the members before it; the REFRESH a person overrode; and the merged checks it landed
    on, or why they did not run.
  - `trees`: the source's Git tree before, the tree expected, the tree observed after,
    and whether they match. Plain directories record none.
- **Automatic application's checks are recorded too,** as `coherence.merged_checks` or
  `checks.reused` with `by: auto_apply`, every attempt, the one a moved source discarded
  included.
- **`docs/queries/file-changed.sql`** reconciles the Work recorded as applied with its
  events in both directions, and counts `file_changed` per Work, per landing and in all:
  exact, a lower bound at the 20-reason bound, inapplicable for the fingerprint path, or
  unknown before 0.6.1. It counts how often the reason appeared, not whether landing it
  was wise.

### Overrides, reasons and declarations

- **`--despite-refresh` reaches further.** It now also covers a REFRESH that merges 3-way
  from S0, and one with `file_changed` beside a strong reason. It still needs the merged
  checks to pass on the exact tree that lands, and lands only that tree. STOP,
  `patch_conflict` and a failed or unrunnable check stay out of its reach.
- **Reasons that decide stay.** A verdict still keeps at most 20 reasons, and what the
  merged checks found, a check that could not run and the 3-way marker are always among
  them.
- **A broken declaration shows its change.** A `fact_broken` reason shows each side
  without comments and, in a long declaration, from just before where the two first
  differ. Fingerprints are unchanged.
- **Python call compatibility ignores comments.** An optional parameter added after a
  comment in a function's header keeps its callers valid: CONTINUE, where 0.6.0 said
  REFRESH `fact_broken`. A required parameter still breaks them.

### Next steps, replacements and reopening

- **One next step in every view.** Work that discovery registered and whose session can be
  resumed is now told to resume it and merge the landing, as Work a hook registered was.
  `check`, accept's refusal and the off-terminal preview give the same step.
- **A replacement in progress.** `dispatch close <id> --reason superseded --replacement
  <new-id>` may name attached Work still in progress. The old Work leaves the
  interactions at once, gets no more notes, and keeps its Δ.
- **Reopening shows as reopening.** When a Claude Code follow-up reopens a subagent's
  result as new Work, `work` and `watch --json` show the old result `reopening`, with
  `ready_for_review` false, until it closes as superseded. `wait`, `propose_landing`,
  batches and an accept or reject without an ID leave it out.

### The owner

- **It waits out a merge.** While a Work's worktree is mid-merge, mid-rebase or
  mid-cherry-pick, the owner takes no patch from it and stores no verdict. No note,
  `patch_conflict` or measured outcome comes from the files the merge brings in. The first
  pass after the merge is committed or aborted evaluates the Work.
- **It stores what changed.** A verdict whose reasons changed at the same source is now
  stored, and so is the first verdict after a Work's S0 moves, so the catch-up query finds
  it.
- **Marks on the fast loop.** A hook's needs-you or session-end mark is recorded on
  the owner's fast loop, about once a second, where 0.6.0 waited for its main tick, every
  10 s by default.

### Claude Code subagents

- **A locked subagent's session ends when Claude Code says it is done.** Claude Code
  2.1.335 keeps the worktree lock of a subagent whose response ended while a shell it
  started still ran, and resumes it when the shell ends; the lock can then stay until the
  parent exits. Each `Stop` and `SubagentStop` of 2.1.335 lists the session's running
  tasks. Once a later stop of its parent lists neither the subagent nor any task its own
  stop listed, other than another subagent, its session ends (`not_running`), and with
  your check consent its Work finishes, the lock still there. Nothing ends at the
  subagent's own stop, a later start opens it again, and a payload without the list, as
  2.1.296 sends it, changes nothing. Built on stand-in payloads in 2.1.335's shape, from
  one probe. In 0.6.1's own build the rule then ended a real subagent's session, with no
  hand finish, 13 minutes after its last stop, held that long by the orchestrator's
  background `wait`.
- **Its limits.** An orchestrating session's background MCP call, such as a `wait` on
  that Work, a shell of the parent's, or any task but a subagent, running at its stop
  delays that end until it is gone. After `/clear` gives the parent a new session ID, the
  subagent waits for the lock or the parent's exit, as before.

### Fixed

- With 20 or more weak facts changed, a merged-check failure at accept could be cut from
  the stored REFRESH, and the next `check` showed CONTINUE again. The failure, and a check
  that could not run, now always stay among the reasons.
- Strict accept, or a frozen configuration that cannot be read, refused a result whose own
  checks failed by saying the merged result was its own tree, even after the source had
  moved. A source that changed is now refused as drift first, and on an unchanged source
  the refusal says `its own checks failed, and strict accept runs no merged checks in
  their place`.
- The owner could record a note, or a `patch_conflict`, about a file a Work's merge
  brought in, while the merge was in progress.
- The owner could lose a landing's interaction outcomes when it read the landed Work
  between its applied state and its landing record. It now waits for the record.
- A setup write lets go of its configuration lock as soon as it has written, so a later
  write never waits on a process that was starting at that moment.

### Measurement

- **`interaction.outcome` is classifier 2.** After a whole-file interaction, the other
  Work's next verdict can now be CONTINUE `file_changed`, left to the merged checks,
  where classifier 1 recorded REFRESH `fact_broken`. Agreement under 2 is not comparable
  with 1, and the queries keep the two apart.
- **`interaction.landed`** gives each counterpart `names`, the names its footprint tried
  to bind, beside `unresolved`. Absent before 0.6.1 means unknown, and zero means no share
  is defined.

Nothing here says tokens, minutes or money were saved.

### Upgrading to 0.6.1

- No migration; the schema stays at 24. Existing records are not rewritten.
- **Back up the state directory first.** 0.6.0 and earlier cannot read a run whose stored
  verdict has `file_changed` or whose application is `held_for_review`: their `history`
  and `status` fail with ``unknown variant `file_changed` `` or ``unknown variant
  `held_for_review` ``. Roll back only by restoring the backup.
- A script that relied on a bare `dispatch accept` landing the one waiting result, off a
  terminal, now lands nothing. Give it the ID and `--expect <Δ>`.
- `result.applied` carries the landing's verdict in `coherence` only for a single landing
  onto a source that had moved; otherwise it is in `gate.validity`.
- "Upgrading to 0.6.1" in `docs/release-install.md` has the details. As since 0.4.17, the
  next command after an upgrade in place restarts the owner.

### Not in 0.6.1

- No new landing authority. No tool lands, accepts, rejects, closes, refreshes or retries,
  and automatic application lands less than in 0.6.0, not more.
- No offer tool, shadow evaluation, automatic branch commit, undo or planner.
- No symbol facts for another language.
- No prompt for one result at a terminal: a bare accept there lands it, as before.
- `check <id>` and `watch`'s rows for people do not show a result as reopening, and
  `dispatch accept <id>` by its ID can still land one.
- `dispatch status <id>` of a native run held for review does not say it is held; the
  run's own output, `watch`, `work` and an attached Work's `status` do.
- The launch cap holds within one `dispatch mcp` server. Two servers for one project can
  both take the last place.
- A shell can still do what a person can: type `dispatch accept` with an ID, write the
  launch consent file in your state, or start a run recorded as an MCP launch.
  `dispatch setup` at a terminal is the supported way to allow launches.

Production code under `src/`, excluding items marked exactly `#[cfg(test)]`, grew by 686
non-blank lines since 0.6.0 (`840f0eb`), not counting comment lines, or 935 with them,
measured at `f9ad046` (2026-12-16 17:28 UTC) with this release's help text. 52 of the 686
are a test module in `liveness.rs` marked `#[cfg(all(test, unix))]`, which this method
counts; 634 without it. The estimate before the work began was 250 to 500.
- a subagent's end (`liveness.rs`, the Claude Code adapter), 219;
- the landing record, the preview's rule and the automatic hold and evidence
  (`apply.rs`, `batch.rs`, `source.rs`), 215;
- the owner (`serve.rs`, `s0.rs`, `inbox.rs`, `notify.rs`), 100;
- the facts, the reason bound, overrides, declarations and name counts (`coherence.rs` and
  `coherence/`), 89;
- and the rest (`orchestrator.rs`, `attach.rs`, `mcp.rs`, `models.rs`, the presenters and
  `setup.rs`), 63.

Site impact: verdicts on a file without symbol support that the Work edits are weak: a change to it underneath is CONTINUE with the new reason `file_changed` ("edited file <path> changed since the work started"), decided by the merged checks at accept, where 0.6.0 showed REFRESH `fact_broken`; accept refuses it with why when the merged checks cannot run, and `--despite-refresh` cannot stand in for them; automatic application (`run --auto-apply`, `refresh --auto-apply`, session mode, `attach --auto-apply`) holds such a result for review, "Not applied automatically: file_changed_requires_review. …", with the new state `held` (`held_for_review`) in `watch`, `work` and an attached Work's `status`, and the `--auto-apply` help says so; `dispatch accept` off a terminal without an ID or `--expect` previews one result and exits 1 ("nothing was decided: to land it, run dispatch accept <id> --expect <Δ>", or "it cannot land now, so nothing was decided. Next: …"), and its help says so; `propose_landing` gives `dispatch accept <id> --expect <Δ>` for a result that lands alone; `interaction.outcome` moves to classifier 2, so interaction agreement is not comparable with 0.6.0's; `--despite-refresh` also covers a REFRESH with `merged_three_way` or with `file_changed` beside a strong reason; a `fact_broken` detail shows each side without comments, from just before the first difference; Python calls stay valid when an optional parameter follows a comment in the header; strict accept's own-check refusal reads "its own checks failed, and strict accept runs no merged checks in their place" and a moved source is refused as drift first; discovered Work whose session can be resumed gets the resume-and-merge step; `close --replacement` accepts attached Work in progress, and the `superseded` value's help reads "Work that other Work replaces"; `work` and `watch --json` show a reopening result as `reopening`; hook marks are recorded about once a second; a locked Claude Code subagent's session ends `not_running` once Claude Code lists it as done; `result.applied` gains `delta_digest`, `gate` and `trees`; the claims table gains the weak edited-file fact, its cost, the landing record and the off-terminal preview; the limits gain an orchestrator's background MCP call delaying a subagent's end, and a native held run's `status`, which does not say it is held.
