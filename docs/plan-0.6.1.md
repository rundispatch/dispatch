# Dispatch 0.6.1 — verdicts people can act on and a record of every landing

Revision 3.2 · 12 December 2026 · Execution plan for the Opus 5.5 integrator

The person approved revision 3 on 11 December 2026 with the integrator's amendments folded in (3.1;
revision 3 as written is kept with the private inputs, outside the repository, with the list of amendments).
On 12 December P0.1 found the subagent lock's cause, and the person chose to build D with a third trigger (3.2).

**Start with P0 after the person approves this revision.** Keep all 17 items. Give each worker the
common instructions, its packet, the relevant exit tests and the SHA it starts from. Work down the
build-order table in sequence. Record actual results and the path to each log.

**Goal.** Let a person land two compatible edits of the same file when the patch and merged checks
allow it. Explain a refusal even when many files changed. Leave enough evidence to reconstruct which
bytes landed, on what source, by which path, with which checks. Collect the versions that review sent
back too. They show what a policy acting at Ready might have applied before review.

## Decisions and limits

| Status | Instruction |
|---|---|
| Chosen on 10–11 December | Option B applies to every language without symbol support, including TypeScript and Go, and to prose, scripts and CI. Keep strong facts on paths cited by new production code with symbol support and on supported files whose baseline fails to parse. Count weak file reasons per landing. |
| Chosen on 11 December | Full scope, both waves through one orchestrating Claude Code session using `dispatch mcp`, three green Stability workflows on the release head. Keep PR #36’s narrower claims. |
| Carried from revision 2 | Use the limited off-terminal guard in C1. Draft a correction to the published 0.6.0 body. Editing that release still requires approval of the exact text. |
| **Approved on 11 December for 0.6.1** | Every existing automatic application path must hold `file_changed` results for human review, even after CONTINUE and passing merged checks. This includes stored attachment flags after owner restart. A person can still accept a result that passes the gate. |
| **Chosen on 12 December** | D is built: a locked subagent's session also ends when its runtime reports it no longer running (`background_tasks`, see D). |
| **Chosen on 11 December** | A held result gets its own quiet application state (A1). The lone landing proposal and C1's preview both give `dispatch accept <id> --expect <Δ>` (C1). P0.1 approved. |
| Separate permissions | The person approves the live probes P0.1 and V3, gives the applicable check and launch consents, approves the AGENTS.md text and each release landing, and controls merge, tag and publication. Keep existing unsafe-local acknowledgements. |
| Deferred | The trigger, review requirement, weak-file rule and standing consent for 0.7.0 remain open. 0.6.1 adds no landing authority, offer tool, shadow event, automatic branch commit, undo or planner. MCP gains no write authority over results. |

Code references use `d94e6ed`. Its Rust sources match `840f0eb`, the release base including PRs #35
and #36. Documentation references use `840f0eb`. Locate functions by name if line numbers move.
The private inputs and revision history are kept outside the repository.

**When resuming this build**, read the latest private log entry, compare it to the actual release
HEAD, active Work IDs, supervisor hash and pending approvals, then continue from the first unfinished
step. A previous offer is invalid if its Work, digest or target has changed.

## Build order and ownership

| Order | Supervisor | Owner and output | Start the next step when |
|---|---|---|---|
| P0 | Pinned 0.6.0 | Integrator prepares the clone, private log, lock probe and V1 baseline | Probe disposition recorded and all nine baseline cases identified and reproduced |
| Wave 1a | Pinned | A owns verdicts, automatic hold, classifier and name counts | A has landed and CI is green |
| Wave 1b | Pinned | B1 maintains the owner loop. C owns accept and evidence. Run in parallel from landed A. | Both have landed in review order and CI is green |
| D, conditional | Pinned | Only the fix justified by P0.1. Base it on landed B1 and C to avoid owner conflicts. | D landed and green, or the known limit is recorded |
| Switch | Integrator | Build and verify the candidate that includes A, B1, C and D if applicable | Every active entry point uses the candidate. Record the boundary below. |
| Wave 2 | Candidate | B2 owns advice, replacement and reopen. T owns the named tests and config lock. | Both landed and green. Agree the `tests/mcp.rs` split before launch. |
| R | Candidate | One worker owns docs, AGENTS.md, version and release notes | Reviewed R landed, CI green, final tree and version known |
| V | Final release build | Integrator runs V1–V3, reconciles the log, collects release-head CI and Stability | Exit table complete before draft PR. The person merges and authorizes the tag. |

A4 changes the `Participant` literal in `serve.rs` where B1 works. A1 changes `apply.rs` where C works.
C must be in the **running** candidate to record wave 2 landings. B2 can change the views in
`batch.rs` only after C. T owns the launch tests in `tests/mcp.rs`. B2 owns the reopen tests there.
If two packets need the same helper, assign it to one and sequence the other behind it. Recheck the
combined tree even when Git merges cleanly.

## Instructions for every packet

1. Work from the assigned commit in an isolated worktree. Read AGENTS.md, the implementation and
   the closest tests. Use Claude Code `--model claude-opus-5-5` for the workers. Verify actual model and
   runtime from the transcript. Keep one worker per packet. Record any substitution.
2. Start a defect fix with a failing regression on the old code where reproducible. Use the trial
   sequence when available. Save the command, old failure and new result. For a race, separate
   observed failure, suspected cause and demonstrated fix. Limit production edits to the packet.
3. Run the focused tests, `cargo fmt --check`, `cargo test`, `cargo clippy --all-targets -- -D warnings`
   and `git diff --check`. Inspect the final diff, remove obsolete code, record production LOC.
   No new dependencies, infrastructure or unrelated refactors. Keep failed attempts and partial logs.
4. Return a handoff giving packet, full Work ID, base, candidate commit/tree, frozen Δ SHA-256 when
   available, paths changed, test evidence, LOC, unverified cases and limits. The worker never accepts
   its own result. A reply end can freeze a provisional version.
5. Integrator reviews the diff line by line, verifies the frozen patch against the reviewed tree and
   runs **CI and Stability** (`runs=10`) on the exact prospective integration tree. When a sibling
   landed first, test the combined tree on the new base. Record SHA, tree, run IDs and all outcomes.
   CI runs on pushes to main, PRs or explicit dispatch. Trigger the workflows on the intended branch
   for pre-PR checks and verify the reported head SHA. Require CI 3/3 and Stability 4/4.
   Stability's default is 20 runs, so always pass it: `gh workflow run stability.yml --ref <branch> -f runs=10`.
   Send back findings before offering. A changed patch or target needs fresh verification.
6. After review and green checks, record the offer **before** the person decides. Obtain approval
   of that version. Recheck the clean integration checkout, parent, current Work, digest, reopen
   state and verdict. The authorized landing command is `dispatch accept <id> --expect <digest>`
   by ID, using the selected binary and state. Respect the connector rule that the person lands.
   No bare accepts, implicit batch, worker acceptance or standing approval. Stop on drift or refusal.
7. Compare the actual working tree to the reviewed target, then commit the landing by hand as in
   the previous build. Verify parent and tree. Record the commit and run CI on the landed head.
   If the source changed but recording failed, inspect Git and SQLite before any further action.
   Never issue a second accept to repair a missing record.

## P0 — integrator preflight

- Under `~/dispatch-dev/` use `integration-0610` on `release-0.6.1` from `840f0eb`, `state-0610`
  for build state and `notes-0610/` for private logs. Inspect any pre-existing directory before use.
  Keep the working checkout, `~/.dispatch` and unrelated user settings untouched. Give the owner,
  hooks, MCP and CLI the same project and explicit state. Check the pinned executable against the
  private inputs. Put the approved working plan in the new clone as `docs/plan-0.6.1.md`, excluding
  the private appendix and raw evidence. Keep the replay harness and manifest outside the repository.
  Start workers from a clean, recorded base that includes the plan. Exclude preparation commits from
  landing counts.
- **P0.1 — lock probe.** With approval, spend under 30 minutes in a scratch project on Claude Code
  2.1.335. Recreate N1 with a subagent in its own worktree. Try a reply ending with its background
  shell running, an idle end and three clean ends in a row. Timestamp `SubagentStop`, worktree
  `locked` creation and removal, process state, parent turns and actual finish. Record the installed
  version and any coverage gap. If a reliable distinguishing signal is visible to Dispatch, write D’s
  cause, reproducer, file ownership and negative test before assigning it. Otherwise omit D and
  document the limit. An unavailable or unapproved probe remains pending.
- **P0.2 — pinned replay.** Use the V1 procedure on 0.6.0 in `replay-0610/`. Save a row per case and
  the raw JSON. Resolve a mismatch in inputs or environment before using V1 to judge A. The same
  script and inputs run again at release. No agents in V1 or V2.
- **P0.3 — measurement.** Open the version and hand-step logs below before the first worker starts.
  Track the first ready versions and follow-ups, including those never offered.

## A — verdicts and measurements

Own `src/models.rs`, `src/coherence.rs`, `src/coherence/{facts,symbols,interactions,measure,watch,integration}.rs`,
`src/coherence/measure/{landing,outcome}.rs`, the automatic authorization predicate in `src/orchestrator/apply.rs`,
the participant constructor in `src/orchestrator/serve.rs` and relevant tests. Search for
`Participant {` and `Counterpart {` across `src` and `tests`. Serde defaults cannot supply a Rust
struct literal. Leave the handoff to C explicit about fields, cap behavior and automatic refusals.

### A1 — option B without silently extending automatic application

- In `facts::derive_facts` (`facts.rs:644–649`) give the existing whole-file fact for a non-added
  unsupported path its own `FactOrigin::Edited`. Preserve L0 for collisions, deletions and already
  applied patches. Keep `FileFallback` strong for a broken supported baseline and a path cited by new
  supported production code. Keep current `Mentioned` classification for mentions in tests or
  unsupported files. Add `ReasonCode::FileChanged` serialized as `file_changed` for edited files
  whose bytes changed or disappeared. Use the detail prefix `edited file`.
- In `assess`, weak reasons alone mean CONTINUE. Include `file_changed` wherever `mention_changed`
  leads to required merged checks, including refusal text, batch exclusions and the presenter.
  Preserve `merged_three_way` as a marker. In `watch::settle` (`watch.rs:191–203`), which drops every
  `AnalysisUncertain` and today downgrades only when all that remains is `MergedThreeWay`, downgrade
  REFRESH only when no strong reason remains. Exercise mixed weak reasons
  and the marker both with and without a strong fact.
- Apply the automatic hold inside `apply::decide` after the shared gate (`apply.rs:843–861`).
  Use `auto_apply.blocked` with a specific reason such as `file_changed_requires_review`.
  Keep the genuine validity, source unchanged and review pending. **Leave the Work in a new
  application state of its own** (the person's choice), never `BlockedBySourceDrift`: the only
  existing writer, `persist_blocked` (`apply.rs:764–797`), sets that state, which shows "Application
  blocked: source changed" (`presenter.rs:126–127`), the status word "blocked" (`orchestrator.rs:3042`)
  and a gate refusal in watch (`presenter/watch.rs:1141`). The new state must be quiet: both
  `ready_for_auto_apply` (`serve.rs:1726`) and `auto_apply`'s precondition require `NotApplied`,
  so the owner never retries it or reruns the merged checks. `apply_locked` checks only status
  (`apply.rs:483–491`), so a human accept still lands it. Status, watch and `work` say it is held
  for review because an edited file changed. A later explicit human accept
  must work. Cover native run/refresh flags, session mode and an attachment with persisted
  `capabilities.integrate` across owner restart (`serve.rs:1718–1731`). Preserve the existing
  `mention_changed` policy and ordinary automatic eligibility. Do not invent a REFRESH or an override.
  Test a restarted owner with integration already enabled on a pending Work, including a case where
  a prior block must stay quiet. Check `tests/auto_apply*.rs` and `tests/coherence_override.rs`.
- Keep file interactions, note rules, batch ordering and symbol-only catch-up intact. A listed file
  interaction can now be followed by CONTINUE. Bump `CLASSIFIER_VERSION` to 2 in `measure.rs`.
  Keep historical v1 fixtures. Test that the query separates v1 and v2, including an interaction
  followed by a weak CONTINUE. R explains the change in what agreement measures.

**Regression matrix** — begin in `tests/coherence_matrix.rs` and update the old expectations in
`facts.rs:1796–1813` and `2182–2203` after checking them.

| Scenario | Required result |
|---|---|
| Work and root make disjoint changes in one Markdown or TypeScript file | CONTINUE with `file_changed`. With passing merged checks a person lands the verified target. Automatic application holds. |
| Same case, merged checks fail | REFRESH `integration_check_failed`. Source and review unchanged. |
| Required checks absent, disabled, unauthorized or unable to start | Refuse with the actual reason. `--despite-refresh --explanation …` cannot authorize a missing pass. Test the single and applicable batch paths. |
| Actual overlapping edits that Git cannot merge | `patch_conflict`. An already present patch remains STOP. |
| Production Rust cites a changed path, or supported baseline fails to parse | Strong file fact survives. Weak test mentions still use `mention_changed`. |
| A weak file reason plus a clean three-way merge | CONTINUE pending mandatory merged checks. The applied tree must match the verified one. |

### A1 boundary tests — two caps and one reproduced defect

1. **200 facts.** Preserve modified and referenced symbol priority. Order strong file facts ahead
   of weak ones **before** `take(MAX_FACTS)` (`facts.rs:748–764`). Deduplication does not affect it:
   a file fact's id is `file|path|` (`facts.rs:550–573`) and `mentioned_files` drops paths in Δ
   (`:1144`), so edited, parse-fallback and cited facts never share an id. Today edited unsupported
   files and parse fallbacks sit together in Δ order and cited files follow (`:646`, `:744`, `:755`).
   Exercise 200 edited Markdown files plus a Rust-cited dependency and a parse fallback. Prioritizing
   only during evaluation cannot recover a discarded fact.
2. **20 reasons.** Keep the decisive integration failure or inability to run, and the three-way
   marker where needed, within the bound on ordinary and override paths. Check both truncation
   sites (`integration.rs:349–355` and `coherence.rs:523–538`). Two more caps matter:
   `evaluate_facts` stops at 20 reasons (`facts.rs:1193`), which decides which edited-file hits are
   seen at all, and its sort (`:1184–1189`) needs an `Edited` arm; the override's `(Continue, checks)`
   arm pushes a reason without truncating (`coherence.rs:520–530`) and can give 21. Keep the original analysis separately
   on override. Test 20 and 21 weak hits, both reason codes, a strong/weak mix and failure to start.
   A fresh `check`, status and the lone landing proposal on the same world must reflect the refusal.
   A new accept still evaluates afresh.
3. **Authority cannot depend on a shortened display.** Determine edited-file hits from the full
   changed-path and Δ inputs before the limits, or retain explicit incomplete coverage and hold
   when a hit cannot be excluded. Preserve the mandatory merged-check condition even when all edited
   hits would otherwise be dropped. Exercise a changed edited path beyond each cap, including a path
   after 20 mentions. Distinguish incomplete coverage from a measured zero in C. Keep diagnostics
   bounded. Avoid a second fact index or unbounded verdict.

**Pinned reproducer.** In scratch Git, create `file00.txt` onward containing `before`. Have the
candidate add their names to Markdown, with `grep -q before file00.txt` configured as the check.
Finish, change each named file to `after` in the root and try accept. On 0.6.0 both two and twenty
mentions refused. With twenty the next check reported CONTINUE because the failure had been truncated
and `shown_validity_in` (`coherence.rs:154–167`) could no longer recognize it. The integrator traced
this in the code on 11 December: `evaluate_facts` stops at 20 `MentionChanged`, `verify_integration`
appends the failure and truncates to 20 (`integration.rs:349–351`), `apply_locked` stores the REFRESH
(`apply.rs:600–616`), and `check`'s `shown_validity` (`orchestrator.rs:2534`) finds no integration
reason (`integration.rs:621–623`) and shows the live CONTINUE. Preserve this regression
even if no `file_changed` case occurs in the build.

### A2 — override only a genuine analysis refusal

In `coherence::overridable` permit a three-way marker alongside an otherwise overridable analysis
REFRESH, **and add `FileChanged` to the overridable codes** (`coherence.rs:390–403` lists only
FactBroken, FactMissing, MentionChanged, SameSymbolEdited and AnalysisUncertain), or `fact_broken`
plus `file_changed` reopens the same gap. Require a substantive analysis reason. Carry the marker into the validity passed to merged
verification (`coherence.rs:504–513`). `apply::land` chooses the three-way path from that marker.
Keep the original REFRESH for audit and the verified validity for application. Require an actual
`MergedChecks::Passed` for the exact tree, including a valid reuse. Test `fact_broken` plus
`merged_three_way` with pass, failure, skip and a changed target. No override of STOP, patch
conflict, failed integration or missing authority. A1 alone covers the trial’s two weak cases.

### A3 — show the change in a broken declaration

Keep fingerprints unchanged. Exclude comments from the display using syntax boundaries, preserving
comment-like text inside literals. Within the 240-character display show each side from shortly
before its first differing character, at most 100 characters per side. Respect Unicode. If distinct
fingerprints have identical bounded displays, say the difference is outside the shown detail.
Test the calibrated `FactOrigin` addition behind two doc-comment lines, a variant past character
100, equal truncated displays, and a Python signature with a comment. The compatibility comparison
`python_call_compatible` (`symbols.rs:240`) re-parses the display, so **A3 changes Python verdicts**:
today `collapse` (`symbols.rs:391–396`) joins lines with spaces, a `#` then swallows the rest of the
header, and it never parses or matches; `header()` also gives None at 240 characters or more
(`:248`). Without comments some REFRESH `fact_broken` become CONTINUE. Test that change explicitly
and check that unrelated call compatibility stays intact. R names it in the release notes.

### A4 — denominator for unresolved names

Count unique bindable names remaining after `names.retain` and before `bind_names`. Carry `names`
through `Derived → Footprint → Participant → Counterpart` to `interaction.landed`. Use an optional
field with a serde default at persisted boundaries. A missing old value means unknown, zero attempted
means the share is undefined. Test both, a known nonzero ratio, an old projection and a new landing.
Update literal sites including notes, notify, presenter/watch and `tests/notes_contract.rs` as needed.
The production literals are `serve.rs:1387` (`Participant`) and `measure/landing.rs:60` (`Counterpart`);
`measure/outcome.rs` has five test `Counterpart` literals. The count is `unbound` in `Derived` and
`unresolved` from `Footprint` on.

## B1 — the project owner

Own `src/orchestrator/{serve,s0,inbox}.rs` and their tests. Start after A4. Coordinate any MCP
latency fixture with B2 and T. Keep hook text and delivery authority unchanged.

### B1.1 — busy worktrees

Extract the per-worktree busy check already in `s0::workspace_head` (`s0.rs:195–221`).
Check `MERGE_HEAD`, `CHERRY_PICK_HEAD`, `rebase-merge` and `rebase-apply` in the worktree’s Git
directory. A lingering `REBASE_HEAD` alone is insufficient. Preserve the existing ancestry proof.

| Reader | While busy |
|---|---|
| `Owner::interact` | Retain the last stable footprint. With no prior footprint, leave analysis pending. Never attribute imported files to the agent. |
| `reevaluate` | Skip live Δ capture and verdict storage. Ensure the first stable pass runs even if the root did not move. |
| `measure_landing` (`serve.rs:1501–1515`) | Before its independent `delta_of` call, record the existing unscorable `Evaluation::Failed` with a specific busy reason and unobserved digests left null. Preserve the first-outcome rule. Returning `None` from `delta_of` would permanently record `Gone`. This deliberately gives up a scorable outcome; deferring like the busy-lock `Ok(false)` (`:1516–1519`) would score it against post-merge state. |

Use the trial’s sequence. During an uncommitted merge that imports `cli.py`, verify no new note
about that path, no false `patch_conflict`, no S0 move and no outcome derived from imported bytes.
Land another Work while busy and exercise a restart with no cached footprint. Test commit and abort.
After commit, S0 follows the recorded source once and analysis resumes on the agent’s Δ. After abort,
the prior S0 remains. Check each marker and a healthy linked worktree.

### B1.2 — store changes of reason and the first evaluation after an S0 move

Extend the owner’s `worth_storing` (`serve.rs:1712–1715`). Keep decision, world and `world_changed`
checks. Compare stable reason identities by code, path and fact ID. Ignore display text, timestamps
and presentation order. Also store the first evaluation after the latest `baseline_history.moved_at`,
even if otherwise identical. Leave the shared `watch::worth_recording` notification policy alone.
`worth_storing` has two callers, `reevaluate` (`serve.rs:1288`) and the recheck of finished Work
awaiting review (`:1665`). The reason rule applies at both; the S0-move rule never fires at `:1665`.

Test ot-09b’s REFRESH `patch_conflict → fact_broken` at one world, two different declarations in
one file, and an unchanged REFRESH after S0 moves. The next identical observation must be quiet.
Check the first post-move verdict in `docs/queries/catchup-measured.sql` and no duplicate message.

### B1.3 — one consumer for hook marks

Move the complete marks loop from the default 10-second tick to the one-second fast pass
(`serve.rs:325–339,998–1007`, `inbox.rs:376–404`). Process needs-you and end marks once in order.
Delivered and left notes remain on the tick. The move drops the tick's coupling of recorded marks
to its reloaded runs (`serve.rs:997–999`) and the `tick.persisted` flag from marks; check what the
views rely on there. `inbox::apply` (`inbox.rs:445`) is synchronous. Test consecutive marks, owner activity during a scan
and no duplicate needs-you event. Time through to the MCP client. A scan followed by a one-second
sleep and up to 500 ms of client polling can exceed two seconds. Check under load and use measured
elapsed time to guide any scheduling change. V3 tests the real path.

## C — accept guard and landing evidence

Own `accept` in `src/orchestrator.rs`, `src/orchestrator/{apply,batch}.rs`, `ApplyReport` and related
capture helpers in `src/source.rs`, the accept help in `src/main.rs`, focused tests and the new SQL.
Reuse `MergedRun::event` and the DB transition pattern. A owns verdicts. R owns the other
docs. Use `tests/{batch_landing,coherence_accept,measurement_queries,auto_apply_concurrency}.rs`.
Start from landed A and return sample event payloads and query output at handoff.

### C1 — a bare accept off a terminal previews only

Use `presenter::suitable` (both stdin and stdout are terminals). In `accept` before single-result
fallthrough, guard **no ID and no `--expect` off a terminal**, including `--despite-refresh`.
For one result show its ID, verdict, reasons and `dispatch accept <id> --expect <Δ>` only if landable.
Otherwise say why it cannot land now. Exit 1 with nothing decided. Share the landability rule with
`batch::alone` (`batch.rs:515–539`), and **give `alone` the same command**: today it gives
`dispatch accept <id>` without `--expect`, which `propose_landing`'s lone row returns and
`tests/mcp.rs:1793` asserts. Both now give `dispatch accept <id> --expect <Δ>` (the person's choice,
11 December). R lists it under Site impact. Preserve the existing multi-result proposal and batch digest. Retain the normal no-result error.

Test piped stdin and redirected stdout independently, both piped, interactive behavior, one result,
several, a blocked result and override flags. Assert no application, review, closure or merged check
from the preview. Explicit ID, ID plus digest, digest-only single or batch, and stale digest rules
stay as today. Inspect `tests/attach_cli.rs:1295`, `tests/product_ux.rs:219–224` and
`tests/coherence_accept.rs:236–245`. Keep real guard coverage when updating intentional landings.
This prevents an accident. A process able to type a command can also read and supply a digest.

### C2 — one applied event per Work and one account of the physical change

Extend the existing `result.applied`. Trace human single, automatic, three-way, override and batch
from gate to `persist_applied`. Keep the meaning of current fields and the existing evidence files.
Keep additions small. Use the same keys in the fixture and query. If required digests cannot be
read, refuse before mutating the checkout.

| Evidence | Contract |
|---|---|
| Identity | Run and candidate, recorded application path, full `delta_digest` of frozen Δ computed **before mutation**. Preserve `files_changed`. For a direct apply the applied digest equals Δ. For a transformed or combined patch retain its own `landed_digest` and patch reference. |
| Source | Under the source lock record actual Git working tree `tree_before`, expected target and which tree the checks verified when known, then **independently observe** `tree_after`. Reuse `source::world_tree` where appropriate. HEAD, world digest and working tree ID serve different purposes. Plain directories keep Git fields unavailable. |
| Confirmation | Preserve touched-path `confirmed` and `unconfirmed` semantics. Distinguish a whole-tree match, mismatch and unknown observation. An editor can still write under a Dispatch lock. Never substitute a planned tree for a failed observation or pretend an applied patch was rolled back. |
| Decision | Identify the gate path, validity where one exists, the original override if any, the check disposition and a link to the exact evidence. Record why checks were skipped. A skipped gate has no fabricated verdict. |
| Authority | Distinguish CLI human-path records from `auto_apply`. An application path cannot prove who invoked a shell. Automatic application leaves review pending. |

**Which decision goes with which landing**

- `AcceptGate::Legacy` (`coherence.rs:469–478`) may have only a fingerprint decision. Preserve its
  comparison and `Unmoved`, `Strict` or `ConfigUnreadable` reason. `Unmoved` arises only for launched
  runs (`checks_skipped` excludes `RunMode::Attached`, `integration.rs:117–125`); an attachment
  reaches Legacy only through `Strict` or `ConfigUnreadable`. Link own checks when applicable.
  On an attachment the fingerprint is of the root at attach time. Equality alone says nothing about
  whether the merge base equaled that root. A lack of proof stays visible.
- For `Compatible` preserve the actual validity even when the source was unchanged. Today
  `result.applied` carries `coherence` only when `world_changed` (`apply.rs:274–276`), and
  `notes-measured.sql:23–26` counts that key there as a later verdict, so an unchanged-world validity
  goes under a new key. For `Overridden`
  preserve the initial REFRESH and final verified result separately. The original analysis supplies
  the weak-file count once. Keep the existing `coherence.overridden` event.
- For a batch carry each member’s validity from `batch::propose` on its staged predecessor.
  The proposal digest identifies ordered Work IDs and Δs. The physical change is one common patch
  from `trees[0]` to `trees[lands]` (`batch.rs:685–735,990–1049`). Link the applied members to
  that prefix, its check evidence, the common observed trees and the actual patch digest. Retain
  the proposal and failed check history. A failed full `batch.verified.tree` is never the passing
  prefix. Do not claim each member was individually checked.
- Preserve the semantics of `$.coherence.decision`. The notes and catch-up queries treat that key
  on **any** event as a subsequent verdict. Put staged judgments, additional gate data and original
  override evidence under separate keys. Run `notes-measured.sql`, `catchup-measured.sql` and
  `batches-measured.sql` (which reads `result.applied` and `$.batch`, lines 22 and 99–104) on mixed
  old/new fixtures and assert no spurious later verdict or batch row.

**Durability.** Follow `attach.rs:1886` using `Database::commit_run_transition` and `publish_event`
to commit a Work’s applied state and its event together, replacing the split `sync_run` and
`persist_event` at `apply.rs:272–303`. Preserve revision and projection repair. This transaction
covers one Work in SQLite. Git writes and the other members of a batch can still be interrupted.
Test a failed DB transition and a missing or duplicated member in a read-only reconciliation fixture.
Keep a post-apply evidence failure explicit. Never reapply or silently label a mutation unapplied.

**SQL deliverable.** `docs/queries/file-changed.sql` runs on a consistent copy of SQLite. Start
from applied runs and reconcile with events in both directions. Expose missing, duplicate or orphan
events and incomplete batches. Return one row per applied Work including zero, with the physical
landing key, count, coverage and source of the reasons. Provide a roll-up per physical landing.
Use the single Work ID or the batch occurrence and its actual landed membership. Count member reasons
once each, even when two members name the same path. Avoid multiplying rows by per-member batch
events. Include a separate count of landings with any observed hit.

- Count `file_changed` from the selected analysis. A known empty evaluated set is zero. A legacy
  payload, missing evidence or unevaluated fact set is unknown or inapplicable. At the reason cap,
  or with known incomplete fact coverage, report a lower bound. Never use an absent reason as
  proof of automatic eligibility. No duplicate numeric count on the event.
- Fixtures must include a zero, unknown, cap, override, unchanged fingerprint path, plain directory,
  ordinary moved source, three-way, automatic, and three proposed members where only two land.
  For the last case require exactly two applied rows, one physical patch ending at `trees[2]`, no
  applied row for member three and the correct check link even though the command returns failure.
  Also test a full batch, zero landed, observation failure and a concurrent unrelated edit.
- The query measures how often the reason appeared. It cannot judge whether accepting it was wise.

### C3 — evidence for automatic checks

Carry the actual `MergedChecks` through `apply::decide` before it is reduced to a tree ID. Record
each attempted verification once via `MergedRun::event("auto_apply", …)` (`integration.rs:211–238`).
Executed passes and failures emit `coherence.merged_checks`. A reused pass emits `checks.reused`
with its originating run and key. Keep `by`, Δ, tree, command results and available logs. Preserve
an error before start and distinguish skips. Avoid recording imaginary command runs.

Cover pass, reuse, check failure, infrastructure failure, A1’s policy hold and the existing one
retry when the source moves at the apply fence. Preserve the first attempt even if discarded.
The eventual applied record must identify the proof actually used. No new retry. Verify human
and automatic evidence agree on the same tree. On an unmoved source identify the own-check evidence
and its limits. No memoized failures.

### C4 — strict refusal explains the actual failure

At `apply.rs:558–567,689–708`, under strict or unreadable frozen config, check the source
fingerprint before blaming the Work’s checks. On drift report drift. On equality preserve the
applicable own-check refusal, without claiming an attached root equals its S0. Test both configs
with moved and unmoved roots and failing own checks, including a root already ahead at attach.
Keep refusals side-effect free for source and review. Check preview and next-step text too.

## D — conditional subagent fix

Only implement the P0.1 finding. A reply can end and the subagent can run again. Preserve the
session-end rule in `src/orchestrator/liveness.rs:166–176,214–219`. A locked subagent ends
only when the worktree lock goes away or its parent exits, **or (the person's choice, 12 December)
when its runtime reports it no longer running, as below**. Never force finish on `SubagentStop`
or delete a runtime lock. Test the observed stuck case, continuation, background work and parent
exit. If the signal cannot distinguish them, omit D and report the cases in R. To claim a fix, D
must run in the wave 2 owner.

**P0.1 found the cause** (Claude Code 2.1.335, 12 December, findings kept outside the repository). When a subagent's
reply ends while a background shell it started is still running, Claude Code keeps the worktree
lock. When the shell ends it resumes the subagent (`SubagentStart` again, same agent id), which stops
again, and the lock is never removed. Only the parent's exit freed the Work. Idle ends and
`SendMessage` follow-ups are clean: the lock goes at the first stop and a resumed run creates none.
0.6.0's stuck N, D and W were each resumed by a background task first; the unstuck ones never were.

**The signal.** Every `Stop` and `SubagentStop` payload in 2.1.335 carries `background_tasks`, the
session's running tasks: subagents as `{"id": <agent_id>, "type": "subagent", "status": "running", …}`
and shells as `{"id": <task id>, "type": "shell", …}`. In the stuck case the parent's `Stop` two
seconds after the subagent's last stop listed nothing, while the lock stayed.

**The rule.** At a subagent's `SubagentStop`, keep the shell ids its `background_tasks` lists. Its
session also ends when a later `Stop` or `SubagentStop` of the same parent session lists neither
the agent nor any of those shells. A later `SubagentStart` reopens it by the existing path. A
payload without `background_tasks` (2.1.296's shape) changes nothing. Record the end with its
evidence. Keep each hook within its timing budget, for example by a mark that liveness consumes;
measure the `Stop` and `SubagentStop` p95 as in 0.5.1.

**Files.** `src/runtime/claude.rs` (parse the field in the adapter), `src/orchestrator/liveness.rs`
and, if the mark needs it, `src/orchestrator/registration.rs`; tests in `tests/subagents.rs` with
stand-in payloads in the probe's exact key order. B1's `inbox.rs` and `serve.rs` are read only;
any change there goes back to B1. D starts from landed B1 and C and lands before T, which owns
`tests/subagents.rs:803`.

**Reproducer and negative tests.** Reproduce the probe's sequence: start, a `Bash` with
`backgroundTaskId`, a stop listing the agent and the shell, a parent stop listing the shell (stays
open), a resume, a stop listing the agent, then a parent stop listing nothing (ends, lock still
present). It must stay open when a later payload lists the agent, lists one of its shells, comes
from another parent session or lacks the field. A resume after the end reopens. A parent exit still
ends it. The lock file is never touched and nothing finishes at the agent's own `SubagentStop`.

## Supervisor switch — integrator checkpoint

1. Finish wave 1 and record UTC, last prior landing, build-state path and release HEAD. Drain active
   work. Stop the old owner and disconnect the pinned MCP process. Keep a consistent state backup.
2. From the clean integrated commit build the candidate with `cargo build --release --locked`. Use
   a dedicated executable path. Record full source SHA, executable SHA-256, version and start time.
   The package may still report 0.6.0 until R. Replacing a file cannot update an existing process.
3. Start the owner and reconnect the same orchestrating session’s MCP server. Verify the actual live
   executables, accepting CLI and project hook commands, state and project root. Smoke-test a read
   through MCP and the CLI. Confirm the old owner stopped and the new one is watching.
4. Log the first candidate-supervised Work and landing. Never run the old binary on state containing
   the new reason. If switching fails, stop and reconcile before proceeding. Keep earlier landings
   in a separate coverage group. After the first candidate landing verify C’s row immediately.
   For later rebuilds repeat this check and keep all boundaries. B2 and T enter the running binary
   only after a rebuild. Verify them on the final build even if they did not supervise the wave.

## B2 — next steps, replacements and reopening

Own `src/orchestrator/attach.rs`, `resume_step` in `src/orchestrator.rs`, the relevant reads in
`src/orchestrator/{mcp,batch}.rs`, `serve::work_row` if needed, and focused tests. Retain C’s guard and evidence.

- **B2.1.** Reuse `attach::registered_by_runtime` (`attach.rs:2300–2306`, private today, so make it
  `pub(crate)`) for the provenance condition shared with `reopenable`. `resume_step`
  (`orchestrator.rs:1070`) matches only `WorkspaceAtStart` (`:1080–1083`). Both `workspace_at_start` and `discovered` qualify. Keep
  advice-specific checks in `resume_step` for Git, an open result awaiting review, an extant
  workspace, ended sessions and a newer recorded source. Preserve reopen’s separate
  finishing-by-consent case. Reproduce ot-02b and ot-11. `check`, accept refusal and C1's lone
  preview must give the same actionable next step. Include a manual attachment, removed workspace and no newer source.
- **B2.2.** Allow `close --reason superseded --replacement <id>` to name working attached Work
  (`attach.rs:2721–2755`). Keep identity, same-project, open and rejection checks. A finished
  replacement still needs a ready result with kept changes. Test self, foreign, closed, rejected,
  empty and working native replacements. The old Work leaves interactions and stops generating
  notes. Keep its Δ even if the replacement is abandoned. Closing stays explicit.
- **B2.3.** A Claude Code follow-up can reopen a subagent. Dispatch’s own `send` still refuses a
  finished result. Hold the test between the durable reopen note (`registration.rs:402–404`) and
  closing the old result. Use `attach::reopening` in the relevant reads. Show reopening in `work`
  with `ready_for_review` false. Check named and project `wait` reads, including the file signals
  they poll. Suppress stale accept suggestions in `propose_landing`, the lone preview and batch
  membership. Test before, during and after the window and owner restart. Keep the original review
  history. This is a view correction. Future automatic writers must also recheck under lock.

## T — stability and one latent lock

Test-only except the narrow unlock in `src/setup.rs`. Use CI stress mode for repeated runs. Do
not loop the suite on the Mac. Retain the original failure logs and per-test repetition counts.

| Target | Work and acceptance test |
|---|---|
| `tests/subagents.rs:803`, `a_subagent_takes_its_notes_at_its_start_and_after_a_tool` | Check whether the owner can end and finish before `SubagentStart`. Synchronize on real lifecycle events. Assert both delivery points. |
| `tests/mcp.rs:3242`, `launch_requested_names_the_client_that_asked` | Stability run 48679679985, Linux unloaded, iteration 10 of 20. Trace the three launches through shutdown. Diagnose the one-second stdin-close failure at `:906`. Do not mask it by raising a timeout without evidence. Escalate a real server defect outside T. |
| `tests/coherence_watch.rs:466,541` | Check ordered events in `stop_mode_kills_the_agent_when_the_work_is_stale` and the torn-read case `a_file_read_while_it_is_written_is_a_refresh_and_then_the_stop`. Investigate the possible second STOP. Keep assertions on terminal behavior. |
| `tests/fixtures/tui_session.py` | Use `time.monotonic()` for deadlines. |
| Launch cap in `tests/mcp.rs` | Prove a run waiting on the person frees a place and active runs still enforce the cap within one server. |
| `src/setup.rs:375–392`, T4a | Explicitly unlock the config directory with `LOCK_UN` on Unix after persistence and sync. Preserve stale-write checks, error handling and serialization. Test release while an inherited descriptor remains open. |

## R — docs, version and claims

Own `Cargo.toml`, `Cargo.lock`, AGENTS.md, affected help, docs and `.github/release-notes.md`.
Recheck actual output on the built tree. Keep version 0.6.1 consistent. Report the last included
SHA and time for any counts in the notes. Include R itself in the integrator’s final log after it
lands. Avoid a recount commit that changes its own denominator.

- Lead with whether the patch still applies and how merged checks decide on moved source. Describe
  facts as inputs to notes, catch-up and batch ordering. Keep PR #36’s restriction on new languages.
  State the real cost of B. Disjoint edits can contradict each other in ways the checks miss.
- Proposed AGENTS.md replacement for the person’s approval

  > Today Dispatch checks work at accept time. It uses symbol-level facts for Rust and Python.
  > Strong file facts cover paths named by new production code with symbol support and supported
  > files whose baseline fails to parse. Weak facts cover paths named only in tests or in files
  > without symbol support, and files without symbol support that the Work itself edits. A changed
  > weak fact requires passing merged checks at accept.

  Preserve the rest of the product thesis and all current authority limits. Document the automatic
  hold separately. Do not insert a 0.7.0 consent clause.
- Update `docs/coherence.md` facts, reason and evidence tables, refusal, override, batch, strict,
  auto-apply and limitations passages, including `:160–168,419–421,470,820–822,866–872,990` and the
  "Automatic application" section (`:524–622`, verdict rule near `:575–583`), which A1's hold changes most.
  Update `docs/coherence-validation.md`. Its line 25 says "Advisory: no verdict changes and nothing is
  blocked". Interactions still change no verdict in 0.6.1 (`file_changed` is a fact reason), so reword
  the line rather than delete the no-verdict part. Explain classifier 2 in `docs/queries/interactions-measured.sql`. Keep
  the version grouping. Check `file-changed.sql` against C’s final keys.
- Update `docs/attach.md` on resume, early replacement, finish, reopening and acceptance.
  Update `docs/reference.md`, `docs/product-guide.md`, `docs/orchestrating.md` and CLI help for
  single and multiple previews, digest forms, next steps, MCP views, new events and known limits.
  Older binaries cannot read the new reason or the new held state. Include the warning in
  `docs/release-install.md` and release notes, as for `mention_changed` (`release-install.md:368–369`).
  Name A3's change to Python call compatibility.
- Explain that no MCP tool lands Work. A shell can invoke accept, write a user-owned consent file
  or supply `--requested-by mcp`. Describe terminal setup as the supported path. The launch cap is
  enforced inside one server. Two servers can race for the final slot. If D is omitted, describe
  the retained Claude Code lock and manual `dispatch finish`.
- End the release body with a specific `Site impact:` line covering the accept preview, weak
  verdicts, reason code, automatic hold and classifier change. Website review is required.
- Separately draft corrections to 0.6.0’s claims about 17 approvals (17 accepts, one approved
  afterward), terminal-only consent and Work in every state. Keep the draft private pending the
  person’s approval of the exact edit. No publication as part of R.

## V — conformance on the final release build

Record binary hash, source SHA, state location, exact commands, timestamps, exit codes and raw
evidence per cell. Rebuild from the final head. Keep replay state separate from build state.
V1 and V2 use isolated scratch projects with check consent for their exact commands, no agents
and no registration in personal tools. Use the approved scratch landing scope.

### V1 — nine Python replay cases on the pinned and release binaries

Use the private CSV. The recorded S0 commit is provenance. **Start the candidate from
`replay_parent_commit`.** Manual Git attachment uses the merge base with the root
(`attach.rs:197–207`). For cases 5 and 7, using the private source commit would give the wrong
baseline. The chosen parents have the recorded S0 trees and are ancestors of the corresponding
check targets. A regular clone need only contain the replay parents and check heads.

1. For each row start with a clean scratch root at `source_head_at_check`. Verify `source_tree`
   and `git merge-base --is-ancestor <replay_parent_commit> <source_head_at_check>`. Confirm the
   parent’s tree equals `s0_tree`. Verify SHA-256 of the original `delta.patch` against `delta_sha256`.
   Never edit trial state or trial history. Isolate each row and binary from earlier landed changes.
2. Create a separate linked worktree on that parent. Apply the exact frozen patch, commit it and
   verify `candidate_tree`. Verify the actual merge base with the root has `s0_tree`.
   With the selected binary and explicit `--state-dir`, run `attach --root <root> --workspace <worktree>`
   without a command, capture its new ID, then explicitly `finish <id>` under the project’s check
   consent. A manually attached worktree has no runtime session end to wait for.
3. Check Dispatch’s actual S0 tree and frozen digest again. Save `check <id> --json` and
   `check <id> --merged --json` **before accept**. Resolve the checked tree through executed or
   reused evidence. Compare it with `merged_tree` and retain the failing check name for case 3.
   A new scratch memo can differ in reuse. Compare the tree and actual result. Keep reuse distinct.
4. At release, exercise ordinary digest-pinned scratch accept on 1–8. Verify successful source
   trees, C’s event fields and the negative case’s unchanged source and pending review. For case 3
   also read `check` after refusal. Keep the calibration refusal intact. Report a different input as
   a harness problem and a different result on matching inputs as a finding. Never change the
   expected result to fit the new run.

| Cases | Pinned 0.6.0 before accept | 0.6.1 before accept | Required result on 0.6.1 |
|---|---|---|---|
| 1, 2, 5, 6, 7, 8 | REFRESH `fact_broken` on `CLAUDE.md` | CONTINUE `file_changed` | All six merged passes. Each lands its verified tree. |
| 4 | Same REFRESH plus `merged_three_way` | CONTINUE `file_changed` plus `merged_three_way` | Merged pass. Three-way landing equals the verified tree. |
| 3 | REFRESH `fact_broken`, merged check fails | CONTINUE `file_changed` before the accept check | Refuse `integration_check_failed` on `test_cache_only_rebuild_writes_nothing`. Next check retains REFRESH. |
| `cal-b` | REFRESH `fact_broken` on `haversine_m`, merged pass | Same strong REFRESH | A passing check does not clear the fact. |

Exactly seven of the eight ordinary cases pass merged checks. Only case 4 requires three-way
application at these checkpoints. Case 6’s later REFRESH with `merged_three_way` was a finish
verdict (16:15Z) on a different source (`9b1a053`), not a refusal; the refused override was ot-11's.
A matching Git reconstruction alone does not satisfy V1.

### V2 — Rust calibration

Use a fresh clone of Dispatch at `35cbc07` with the trial’s committed offline `dispatch.yml`
(equivalent to the `f9056a4` setup). Check all six patch hashes in the calibration brief. Use the
pair 1 A and B patches in separate worktrees. Attach and finish both, compare patches to the
commits, land A under approval, commit and record B’s verdict and reasons. Run the control pair
the same way starting **after pair 1’s A**. `f9056a4` exists only in the trial clones under
`rust-calibration-trial/`. Take the file with `git -C rust-calibration-trial/dispatch show f9056a4:dispatch.yml`
and commit it on `35cbc07`. The new commit's SHA differs, so log V2's S0 SHA as expected, not as a
mismatch. Budget about 53 minutes for the four finishes (781 to 803 s each in the trial), plus about
13 minutes for each `check --merged` on a B.

- Pair 1 B must be REFRESH `fact_broken` on `FactOrigin` in `src/models.rs`, showing `Edited`
  with no doc-comment text.
- Control B must remain CONTINUE. The earlier control’s separate demonstration caught a behavior
  change missed by both gates. Preserve that limitation. V2 reruns verdicts and finish checks.
  The historical merged checks and demo outcomes remain identified as 0.6.0 observations.

### V3 — live needs-input

With approval, use a watched scratch project and live Claude Code permission prompt at default
polling. Start MCP `wait` before the prompt. Measure from the hook mark until the client receives
needs-you. Save timestamps, elapsed time, Work ID, mark count and response. Require ≤2 s and a
single event. Check the loaded case in B1 tests. Report every matching wave 2 observation, with
the same endpoints. If there were none, write “unobserved, 0 qualifying waits” and retain the
required V3 result. A missing endpoint on an observed wait is a measurement gap.

## Build log — the evidence 0.6.2 will need

Keep a private append-only log from wave 1. Use existing CLI, Git, CI and review evidence. This
is a release procedure with no product code. Log one version per ready result, including repeated
digests under different Work IDs. Preserve earlier review decisions when appending outcomes.

| When | Capture |
|---|---|
| Ready or reviewed | UTC, wave, packet, attempt, full Work ID, frozen Δ SHA-256, S0 and provenance, source HEAD/tree, build SHA, verdict and reasons, available check evidence, review status and reviewer role. Keep unfinished or missing evidence explicit. |
| Review ends | Record send-back, rejection, withdrawal, pending or cleared. Separate a review finding, CI/Stability, failed checks, changed scope, rerun, accident and unknown. Link the supporting observation. |
| Offered | After integrator review and required checks, the orchestrator explicitly names one Work and full digest **before the human decision**. Record UTC, source HEAD/tree, tested target tree, check proof, CI/Stability IDs and the offer’s author. A worker reply, Ready and reading `propose_landing` never count. |
| Change after offer | Append cancellation time and cause for a follow-up, reopen, supersession, withdrawal, changed target or lost evidence. Link any replacement ID and digest. Re-evaluate and explicitly offer again. Never backfill an offer from an accept. |
| Decision and landing | Record the person’s actual decision and time separately, including no decision. Link command, returned status, applied event, verified and observed trees, resulting commit, later corrections and any source movement between offer and decision. |

A compact entry can use this form. Append later events under the same version and a new offer
number when needed. Include versions that never landed.

```text
UTC | wave | packet | Work ID | Δ SHA-256 | offer # | event | actor | source HEAD/tree | target tree | proof | reason | next Work | outcome
```

Reconcile against all finished/ready records, including versions that received no review. Report
ready versions, reviewed versions, pre-offer send-backs, offers, cancelled offers, decisions,
unchanged approvals, later rejections and unknowns with distinct denominators. Deduplicate reviews
of the same version. Group by moved and unmoved source, plus unknown. A reviewer’s finding and a
person’s judgment are different observations. Keep both.

Log each manual step at the time, including unnumbered messages, permission answers, hand finishes,
CI/release actions and orchestration failures. Use the four prior kinds (launch, delivery, typed
answer, end), separate worker and orchestrator counts, report hand finishes separately and show
all steps per landed Work. Mark wave 2 start at the verified switch and end at R’s landing.
Exclude scratch probes and replays from build hand-step counts. Compare with the same categories
in 0.6.0 and give raw counts. Small waves support no claim about time saved.

## Exit table — integrator signs off with evidence

Record pass, fail or unobserved, with artifact paths, counts and SHA. An unmet required check
stays open. Investigate discrepancies and report them to the person. Rebuild and repeat affected
checks on changes. A new release head restarts the final Stability count.

| # | Completion evidence |
|---|---|
| 1 | P0.2 and V1 match all nine identities, verdicts and check outcomes. Seven ordinary accepts land. Case 3 refuses, `cal-b` stays strong, V2 shows `Edited` and the control stays CONTINUE. |
| 2 | A’s cap and authority matrix is green. No override without a pass. The strong three-way override lands exactly the verified tree. Existing automatic paths hold edited-file hits even after restart. |
| 3 | Every Work applied by the recording build reconciles to one `result.applied` with Δ, authority, gate, source observations and proof or a specific absence. For the build’s Git landings require observed before/after trees matching the reviewed transition. No unexplained gaps. C’s full path matrix and old queries pass. |
| 4 | Bare nonterminal accept previews only, single and multiple. Explicit and interactive forms retain their rules. C4 diagnoses drift correctly. |
| 5 | Busy merge, restart and landing tests pass. Changed reasons and the first verdict after S0 moves are stored once. Resume, replacement and reopen tests agree across views. |
| 6 | V3 returns within 2 s. Every observed qualifying wave 2 wait meets the same bound. Report zero qualifying waits as unobserved. |
| 7 | P0.1 ran and is recorded. Classify every wave 2 manual `dispatch finish`. With D require zero, and give the number of subagent finishes observed. Without D document the known limit and counts in R. |
| 8 | T’s targeted stress evidence is green. On the **same final SHA**, three separate green Stability workflows with `runs=10`, each 4/4 jobs. At this base the two unloaded jobs run ten suites each, loaded macOS five, loaded Linux one. Retain failures, cancellations and reruns separately. |
| 9 | Report `file-changed.sql` for every in-scope landing, with zeros, lower bounds and unknowns. Count landed Works separately from physical landings. List pinned-build landings outside coverage. Report version/offer outcomes and wave 2 hand steps against 0.6.0. Include R in the final reconciliation. |
| 10 | Complete the local checks. CI green 3/3 after every landing and on the release head. Report net production LOC versus `840f0eb`, nonblank and excluding comments, using the prior method. Estimate +250 to +500. Stop and replan above +1,000 net nonblank production lines. The prior method drops only items marked exactly `#[cfg(test)]`, so `liveness.rs`'s `#[cfg(all(test, unix))]` module counts as production. Repeat that or state the difference. |

**Final handoff.** Give the person the release SHA/tree, binary digest, exit table, evidence paths,
all failures and recovery, known limits, production size, approval history and outstanding external
actions. Open the draft PR under the agreed release workflow. Leave merge, tag and publication to
the person’s direction.

## What waits

- **0.6.2 proposal.** Run a read-only shadow evaluation at each explicit offer. Record the policy
  version, source, evidence and result before the human decision. Compare two policies on the same
  offers, identical except for the weak-file hold. Keep eligible, held with reasons, cancelled and
  unknown distinct. Measure how many unchanged approvals each would cover and how many results it
  would have landed that were later sent back or rejected. Separate later source drift. Show the
  ready-to-offer losses too. The trigger and required review remain decisions for the person.
  Defer verdict-source queries, L0-decided cases and any need for general verdict logging at
  finish, check or accept. C records the specific basis of applied results.
- **0.7.0 proposal, requiring separate approval.** Before enabling writes require a complete
  prospective wave with nonzero coverage, no known stale or unauthorized would-land cases and no
  review-driven send-backs among would-land offers. Publish counts and leave unobserved cases manual.
  Keep CI and release review external. The person decides the bar, trigger and `file_changed` rule.
  An orchestrator signal that can cause a landing delegates authority. Amend AGENTS.md explicitly,
  including the connector and human-evaluation rules, before any such change.
- **Proposed first pilot.** One explicitly offered Work and digest, full S0 confidence, exact check
  proof, standing terminal consent for the named branch checked out in the project’s clean source
  checkout. Keep batches, overrides, three-way merges and ambiguous evidence manual. Recheck consent,
  branch, HEAD, index, worktree, reopen status and proof at write time. One commit with the expected
  parent and verified tree. Pause on failure or uncertainty. Test revocation during checks, a switch
  to a branch with the same tree, staged edits, interruption between commit and record, and conflicting
  undo. Successful `dispatch undo` creates a revert commit and suppresses the same Work or identical
  Δ on that project and branch until explicitly reauthorized. This identifies bytes only. Retire all
  three old automatic entry points together, including persisted flags. No inherited consent.
  Automatic application leaves human review pending.
- **Rust overlap leg.** Plan separately after 0.6.1. Use `unresolved / names` only with a known
  positive denominator. Set a floor for code interactions with active Work, preclassify enum
  verdicts into the three calibration categories and budget about 3.7 hours of serial checks.
- **Other deferrals.** No extra terminal prompt for one result, Hermes 0.23.2 repair, unobserved
  Linux ETXTBSY fix (T4b), additional languages, retry, planner or benchmark infrastructure.
  Keep the prior backlog deferred, including F-L6–L8, other `sync_run` sites, PID reuse, the
  `claude --bg` probe, shared test module, symbol false positive C3, cancelled `send` writes,
  shared five-second constant, unlocked test helpers, Hermes relock and `removes()`, and idle
  `wait` CPU. Revisit on evidence or the person’s direction.
