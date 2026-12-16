# Work coherence: technical reference

This page describes what the code in `src/coherence.rs` and `src/coherence/` does.
For the short version, see the [README](../README.md); the commands are in the
[reference](reference.md) and the [product guide](product-guide.md). Coherence is part
of the experimental developer preview.

## The problem and the approach

A run works in a private copy of a frozen snapshot while the real source can change:
you edit files, another run is accepted, a build writes output. Before coherence, the
only protection was a whole-tree content hash: any difference (except `.git` and
`.dispatch`) refused the apply, including an edited README or a build directory.

Coherence treats finished work as an optimistic transaction. It asks whether the work
is still valid against the source **as it is now**, using only what the run already
stores. It adds no database table and no index, needs no background process of its
own (watching, with `dispatch start`, re-runs the same check as the code moves), and
does not change how agents are launched or admitted. It never starts an agent by itself.

## Model

| Concept | Meaning | Where it lives in the code |
|---|---|---|
| S0 | The snapshot the run started from. | The run's private baseline repository: `RunRecord.baseline_path`, `baseline_commit` (and `source_fingerprint`: for a Git source, a hash of its tracked and non-ignored untracked files; under `coherence.accept: strict` and for a plain directory, the whole tree, ignored files included). The baseline commit tracks only the paths the source's ignore rules include (repository `.gitignore` files and `info/exclude`); ignored files are still copied onto disk so build caches remain available, and the candidate workspace ignores them too, `info/exclude` included. Another Git repository or worktree inside a Git source that its ignore rules exclude, such as a runtime's worktree under `.claude/worktrees/`, is not copied at all, unless it lies inside another repository that is copied, such as a submodule, which is copied whole with it, and except under `coherence.accept: strict`, which copies the whole tree. A `.git` is never copied. S0, Δ, the world and the verdict are unchanged by this, but a run's own checks no longer see those repositories' files: a check that depends on an ignored nested clone can fail where it passed, and a tracked symlink into one dangles in the workspace. This matches accept time, where the merged checks never had those files. A plain-directory source, which has no ignore rules, keeps tracking everything. |
| Δ | The patch the agent produced. | The candidate's `diff_path` (`git diff --binary --full-index --no-renames`). Mid-run, a work-in-progress patch of the live workspace. |
| World (S1) | The source tree now, minus what its own ignore rules exclude. | Computed on demand as `world::WorldObservation`; never stored as a snapshot. |
| MustHold | A fact the work relied on, derived from (S0, Δ). | `MustHold` (`kind`: `Signature` or `File`; `origin`: `Modified`, `Referenced`, `FileFallback`, or a weak fact: `Edited` (0.6.1) or `Mentioned`). |
| Validity | The verdict. | `Validity { decision, evaluated_at, world_digest, world_changed, changed_files, reasons, analysis }`. |
| Decision | What to do. | `Decision`: `Continue`, `Refresh`, `Stop`. |
| Reason | Why, with evidence. | `Reason { code, fact_id, path, detail }`; `ReasonCode` is `fact_broken`, `fact_missing`, `same_symbol_edited`, `patch_conflict`, `already_applied`, `integration_check_failed`, `analysis_uncertain`, `mention_changed`, `merged_three_way` (0.5.0), `file_changed` (0.6.1). |
| Analysis level | How deep the check went. | `AnalysisLevel`: `symbols`, `files_only`, `integration`. |
| Per-run record | Latest verdict and lineage. | `RunRecord.coherence: Option<CoherenceRecord>` with `version` (1), `refreshed_from`, `facts`, `validity`, `first_invalid_at`. |

Facts are derived only from S0 and Δ, so they can be recomputed at any time.

### S0 history

S0 is fixed for native runs and plain directories. Since 0.4.18, attached Git Work in
progress can move its S0 when its workspace's HEAD descends from a source Dispatch recorded
after a landing (`refs/dispatch/source`), or from the root's HEAD with nothing uncommitted
there, and never otherwise (`orchestrator::s0`, "When S0 moves" in [attach.md](attach.md)).

- A move materializes the new S0 in a new baseline directory and keeps the old one.
  `RunRecord.baseline_path` and `baseline_commit` then name the new S0, and
  `RunRecord.baseline_history` keeps each earlier one (`EarlierBaseline`: its
  `baseline_path` and `baseline_commit`, the project commit it was and the one it moved to,
  `moved_at`, `recorded_at`, `landed_run`, and `back` for a move back).
- `attach.s0_moved` records the move with its proof and the Δ digests before and after.
- Every verdict was taken against the S0 of its time, and that baseline and its Δ are kept,
  so each earlier (S0, Δ) stays recomputable. From the move on, facts are derived from the
  new S0 and the Δ against it: the agent's own change, without what it merged.
- Without the ancestry proof S0 stays, and the verdict is what it would have been.
- Work a resumed session reopens keeps the S0 it goes on from: its `baseline_history`, and,
  when that S0 never moved, the earlier Work's start as `attachment.s0_since` (0.5.0). A
  landing recorded after that time is newer than its S0, so merging it moves S0.

### Verdicts

`evaluate` (in `src/coherence.rs`) returns `Continue` unless a reason says otherwise:

| Reason code | Produced by | Decision |
|---|---|---|
| `already_applied` | L0: the patch reverses cleanly against the current source, or its 3-way merge from S0 changes nothing | `Stop` |
| `patch_conflict` | L0: the patch does not apply cleanly, and a 3-way merge from S0 conflicts or cannot be tried | `Refresh` |
| `merged_three_way` | L0: the patch does not apply as it is, but merges 3-way from S0 without conflict (0.5.0) | `Continue` when the merged checks can run, which then decide at accept; otherwise `Refresh` |
| `fact_broken` | L1: a referenced declaration's contract, or a strong file fact's bytes, changed | `Refresh` |
| `fact_missing` | L1: the declaration or strongly watched file no longer exists | `Refresh` |
| `same_symbol_edited` | L1: a declaration the patch edits was also edited in the source | `Refresh` |
| `file_changed` | L1: a file without symbol support that the patch edits (`Edited`) changed or is gone (0.6.1) | `Continue` when the merged checks can run, which then decide at accept; otherwise `Refresh` |
| `mention_changed` | L1: a file named only by a weak mention (`Mentioned`) changed or is gone | `Continue` when the merged checks can run, which then decide at accept; otherwise `Refresh` |
| `analysis_uncertain` | L1: a file that holds a fact does not parse; L2: a check could not run; a weak-only `Continue` whose merged checks cannot run | `Refresh` at accept; dropped mid-run |
| `integration_check_failed` | L2: a configured check failed or timed out on the merged tree | `Refresh` |

At most 20 reasons are kept in a `Validity`; result projections keep 5. Since 0.6.1 the
reasons cut at 20 are analysis reasons, from the end: what the merged checks found, a
failure to run them and the `merged_three_way` marker always stay, so a refusal they
decide still shows as one however many facts changed.

### A worked example

A run adds a call to `auth::validate(&token)` in `src/handler.rs`.
While it waited for review:

```text
# You edit README.md and an unrelated function in src/util.rs.
$ dispatch check
Run <id>
Coherence: CONTINUE
Analysis: files_only
World changed files: 2
At accept: merged checks will run (checks.verify on the source as it is then, with this patch) and must pass before anything is applied
Next: dispatch accept <id>  (or dispatch reject <id>)
$ dispatch accept <id>     # runs your checks on the merged tree, then applies onto the edited tree

# Instead, someone changes validate's signature in src/auth.rs.
$ dispatch check
Run <id>
Coherence: REFRESH
Analysis: symbols
World changed files: 1
  fact_broken: pub fn validate(token: &Token) -> Result<User, AuthError> => pub fn validate(ctx: &AuthContext, token: &Token) -> Result<User, AuthError>
At accept: accept would refuse it now (REFRESH), before any merged checks
Next: dispatch refresh <id>  (or dispatch reject <id>)
```

## The pipeline

### World observation (`world.rs`)

`observe(source, baseline, baseline_commit, kind)` compares the current source with S0.

- A Git source (or linked worktree) contributes what `git ls-files -co --exclude-standard`
  lists: tracked and untracked files that its ignore rules do not exclude. A plain
  directory contributes everything except `.git` and `.dispatch`, so it cannot honor
  `.gitignore` and sees build output as change. The baseline commit (`source::create_snapshot`)
  is built to match: for a Git source it tracks only the same non-ignored paths, so a build
  artifact that exists at snapshot time is never force-tracked into S0 and later mistaken
  for part of Δ.
- Each present file is hashed as a Git blob (`hash-object --no-filters`) using the run's
  baseline repository, and compared with `git ls-tree -r` of `baseline_commit`. Symlinks
  are hashed by target text and never followed; parents that became symlinks are
  skipped.
- Changes are `Added`, `Modified`, `Deleted`, `ModeOnly` (executable bit) or `Symlink`.
  A baseline path missing now is `Deleted` unless the source's ignore rules exclude it
  (`git check-ignore --no-index`).
- A nested repository (a committed gitlink, or an untracked directory with its own
  `.git`) is not comparable and is skipped on both sides; it is never reported as
  deleted.
- `digest` is a SHA-256 over the sorted current non-ignored tree
  (`dispatch-world-v1`), not over the diff. It identifies the exact world that was
  evaluated.
- `signal(source, kind)` is the cheap change doorbell used by the watcher; it reads
  no file contents (see below).

### L0: file and patch state (`coherence.rs`)

1. World unchanged, or the patch file is empty: `Continue`, no Git or parsing work.
2. `git apply --check --reverse` in the source succeeds: `Stop`, `already_applied`.
3. `git apply --check` fails: since 0.5.0, Dispatch asks Git to merge Δ 3-way from S0
   onto the source as it is (`git apply --3way` in a temporary index, reading S0's blobs
   from the run's baseline; the source's files, index and HEAD are not touched):
   - A merge with conflicts, or none tried (a plain directory, a SHA-256 repository, a
     source with an untracked nested repository or bytes Git converts as it stores them):
     `Refresh`, `patch_conflict`. The detail names the conflicting paths (`Reason.path` is
     the first) and says whether the 3-way merge was tried (`the patch does not apply as
     it is to src/lib.rs, and a 3-way merge from its S0 conflicts`), then, when Git's full
     output was kept, where it is (`<run dir>/patch-conflict.txt`, Git's complaint followed
     by what the 3-way merge said), then Git's words, at most 300 characters in all. The
     file is written only when finish, the end of a native run or accept evaluates;
     `check`, `status`, `explain`, `watch` and `refresh` write nothing.
   - A merged tree equal to the source's: `Stop`, `already_applied`.
   - Otherwise L1 runs against the source as usual, never on the merged tree (where every
     declaration Δ edits would read as edited on both sides), and `merged_three_way`
     (`applied 3-way from S0`) is added after L1's reasons. Alone it leaves `Continue`.
4. Otherwise go to L1.

During evaluation `git apply` runs on the source only with `--check`, and 3-way only in a
temporary index, so evaluation never modifies the source.

A `merged_three_way` result lands only through the merged checks. Like a changed weak
fact, it rests on them (`coherence::rests_on_merged_checks`): when they cannot run (none
configured, turned off, no recorded permission to run commands, strict accept, an
unreadable frozen configuration), the verdict is `Refresh`. Then accept lands exactly the
merged tree the checks passed on ("The accept path", below).

Limits: 0.5.0 and 0.6.0 judged any change the source made to a file without symbol
support that Δ edits as `Refresh` `fact_broken`, merged or not, so 3-way turned
`patch_conflict` into `Continue` only for Rust and Python files. Since 0.6.1 such a change
is `file_changed`, a weak fact, so a clean 3-way merge of a Markdown or TypeScript file is
`Continue` with `file_changed` and `merged_three_way`, and the merged checks decide. Git's
3-way merge cannot take a file Δ creates when the source created it too, so that stays
`patch_conflict`. Since 0.6.1 `--despite-refresh` also covers a REFRESH that includes
`merged_three_way`, when the rest of it is overridable ("Human override", below).

### L1: symbol and file facts (`facts.rs`, `symbols.rs`)

The work is proportional to the patch and the changed files, not the repository.
Everything is read from the baseline commit through the hardened Git wrappers.

**Symbol extraction** (`symbols.rs`, tree-sitter) handles `.rs` and `.py` only.

- Rust: `fn`, `struct`/`union`, `enum`, `type`, `const`/`static`, `trait` (members as
  `Trait::method`), `impl` methods (`Type::method` or `<Type as Trait>::method`) and
  items inside `mod` blocks. Nested items in function bodies, macros and `use`/`mod x;`
  are not symbols.
- Python: `def`, `class` (methods as `Class.method`) and module-level `ALL_CAPS`
  assignments. Definitions nested in functions or compound statements are not symbols.
- `sig_fp` is a SHA-256 over the declaration's tokens with comments dropped, preceded by
  its attributes or decorators, leaving out function bodies and, for traits and
  classes, their members. Struct and enum field lists are part of `sig_fp`.
  `full_fp` covers everything except comments and whitespace; a container's `full_fp`
  folds in its members'.
- If the parse tree has any error or missing node, the whole file is flagged
  (`has_error`) and its table is not trusted.

**Deriving facts** from the patch (`derive_facts`):

- The patch is parsed for text files. Binary files, symlinks and mode-only changes are skipped.
- `Modified` (signature) facts: for a modified `.rs`/`.py` file whose baseline parses,
  every baseline declaration that a removed line falls in, or into which text is
  inserted strictly inside its span. Context lines never count. A class or trait counts
  only for changes outside its members and is compared by header (`sig_fp`) alone.
- `Referenced` facts: identifiers on the lines the patch adds (identifiers, type names and
  method-call names), after removing names shorter than 3 characters, a fixed denylist
  (`new`, `get`, `len`, `main`, `self`, `default`, `clone`, `from`, `into`, `map`,
  `unwrap`, ... see `DENYLIST`) and names the patch itself declares. A name binds to a
  baseline declaration only when exactly one declaration with that base name exists in
  the baseline's `.rs`/`.py` files. Names found in more than 8 files, or whose `git grep`
  matches more than 40 files, and ambiguous names are left unbound and skipped. There is
  no scope or import resolution.
- `File` facts: the fact is the SHA-256 of the baseline bytes.
  - Strong (`FileFallback`): a modified `.rs`/`.py` file whose baseline does not parse, and
    baseline files the added lines mention by path (an exact tracked path, or a bare or
    partial name that matches exactly one tracked file), as below.
  - Weak (`Edited`, 0.6.1): a file in a language without symbol support that the patch
    modifies or deletes. 0.6.0 and earlier made it a strong file fact, so any change to it
    in the source was `Refresh` `fact_broken`.
  - An added file in an unsupported language produces no fact.
- **Mentions** (`facts::mentioned_files`, with `symbols::code_and_tests`). Each changed
  `.rs`/`.py` file's post-image is parsed once with tree-sitter into two copies that keep
  every byte and line position: its code outside test items, and its test items.
  - A path named in a Rust or Python comment, doc comment or docstring (module, class or
    function) makes no fact. Code on a line with a trailing comment still counts.
  - A path named in test code makes a weak fact, origin `Mentioned`, even inside a string or
    `include_str!`. Test code is a Rust item under `#[cfg(test)]` (the attribute exactly,
    then the item it applies to), a `.rs` file under a `tests/` directory, and a Python file
    named `test_*.py` or `*_test.py` or under `tests/`.
  - A path named in a file without symbol support (YAML, Markdown, TOML, shell, …) makes a
    weak fact too.
  - A path used by other code, in a string literal or `include_str!` (`open("x.json")`),
    stays a strong `FileFallback` fact. When the same path is named both ways, the strong
    fact wins.
  - When a post-image cannot be built or does not parse, its added lines are read as before,
    with the file's own origin, so a Rust file whose `#[cfg(test)]` module cannot be parsed
    stays strong: the conservative side.
- Facts are deduplicated by id (`sha256(kind|path|subject)` prefix), ordered Modified,
  Referenced, then file facts strong before weak, and capped at 200. Since 0.6.1 every
  `Edited` fact is kept beyond the cap, so a change to any file the patch edits is always
  seen. Evaluation stops at 20 reasons, in the order Modified, Referenced, `FileFallback`,
  `Edited`, `Mentioned`, so strong failures come before weak reasons.

**Evaluating facts**: only facts whose path is among the world's changed files are
checked, always from what is on disk now.

- Strong `File` fact: file gone is `fact_missing`; different bytes is `fact_broken`.
- Weak fact: either change to a `Mentioned` file is `mention_changed`
  (`mentioned file Cargo.lock changed since the work started`), and to an `Edited` file
  `file_changed` (`edited file README.md changed since the work started`, or `edited file
  <path> no longer exists`; 0.6.1). Alone, weak reasons leave the verdict `Continue`, and
  the merged checks decide at accept. When those cannot run for the run's frozen
  configuration and authority (any reason `integration::checks_skipped` gives, or an
  error), the verdict is `Refresh` with one `analysis_uncertain` reason first, `merged
  checks cannot run — <why>`, so the REFRESH headline says why. The accept gate applies the
  same rule: a weak-only `Continue` whose merged checks come back skipped is blocked. The
  summary line reads `Coherence: CONTINUE — <first reason>; the merged checks decide at
  accept`, or `…; the merged checks passed` once they have. An override
  (`accept --despite-refresh`) still needs the checks to run and pass, so it cannot stand in
  for checks that cannot run.
- The cost of weak edited-file facts: two disjoint edits of one file can contradict each
  other in ways the project's checks do not test.
  Dispatch lands them when the patch applies and the merged checks pass. Automatic
  application never lands a `file_changed` result ("Automatic application", below).
- `Signature` fact: file gone is `fact_missing`; file does not parse is `analysis_uncertain`;
  no declaration with that qualified name is `fact_missing`.
  For a `Modified` fact, no declaration with the same `full_fp` (or `sig_fp` for
  containers) is `same_symbol_edited`. For a `Referenced` fact, no declaration with the
  same `sig_fp` is `fact_broken`, with the detail `old signature => new signature`.
  Since 0.6.1 each side leaves comments out and is at most 100 characters: from the start,
  or, when their first 80 characters are the same, from 20 characters before the first
  difference, after `…`, so the change is in view. Two sides that still read the same
  end `, which differ beyond what is shown`. One exception keeps compatible calls valid: a
  referenced Python function whose header only gained optional parameters (defaults,
  `*args`, `**kwargs`, or keyword-only parameters with defaults after `*`), with every
  original parameter, the name, `async` and the return annotation unchanged, still
  holds (`symbols::python_call_compatible`). It compares the displays, so since 0.6.1 a
  comment in the header no longer decides it: an optional parameter added after a
  comment keeps the call valid (`Continue`), where 0.6.0 said `Refresh` `fact_broken`. A
  required parameter added after a comment still breaks it. Rust signatures compare
  exactly. Fingerprints are unchanged.
- The analysis level is `symbols` when any signature fact's file was among the changed files,
  otherwise `files_only`. If the baseline repository cannot be read, L1 returns no
  reasons and `files_only`.

### L2: integration checks (`integration.rs`)

Run only at accept time, only when L0 and L1 said `Continue` **and** the world moved,
`coherence.integration_checks` is true, `checks.verify` is not empty, for the
local backend the run itself was approved for local execution (the run's
`unsafe_local` flag), and the patch is not empty. Otherwise the verdict is returned
unchanged. These conditions live in one function, `integration::checks_skipped`,
which names the reason (`ChecksSkipped`: `ConfigUnreadable`, `Strict`, `Unmoved`,
`Disabled`, `NotConfigured`, `NoAuthority`, `EmptyPatch`). `verify_integration`
returns the verdict together with `MergedChecks` (`Skipped(reason)`, `Passed(run)` or
`Failed(run or none)`), which accept prints, followed by one line per command.

The steps below are `integration::run_merged`, the one merged-check runner. Accept's
gate, `dispatch check --merged` and attached `finish` on a moved source call it,
through `integration::run_or_reuse`, which first asks the verification memo (below).
`check --merged` is an explicit request, so it ignores `coherence.accept: strict` and
`integration_checks: false` and runs whether or not the world moved, but it still
needs a non-empty `checks.verify`, a non-empty Δ and authority: the Work's own
`unsafe_local`, standing consent for exactly these commands, or
`--allow-unsafe-local` on that check alone. For finished Work it applies accept's
`Unmoved` rule: when the source has not moved since S0 it runs nothing and
prints `Merged checks: not run — …`, unless the memo holds a pass for that tree. It
changes no verdict and applies nothing.

1. Take the project's source lock (`apply::source_lock_path`), unless the caller
   already holds it: accept and auto-apply take it before their gate and pass it down.
   When another merged check or apply holds it, print `Merged checks: waiting for the
   source lock on <path>` once and wait.
2. Prepare the project's check workspace (`source::prepare_check_workspace`):
   `<state>/check-workspaces/<sha256 of the source path>`, one internal Git repository
   per project. It is never a worktree of the source's repository, and its Git
   directory and work tree are always named explicitly.
   - The source's current world (for Git sources exactly the non-ignored files; for
     plain directories the whole tree) is copied into a staging directory inside its
     `.git`, staged into a kept index (`check.index`), and the patches are staged on it in
     order with `source::stage`: a plain `git apply --cached`, and, for an exact Git
     source, `git apply --3way --cached` from the run's S0 objects when a patch does not
     apply as it is (0.5.0). The staged tree's id is the run's `tree_id`.
   - The checkout is then updated from its previous tree with `read-tree --reset -u`
     after refreshing its index, and `git clean -fd` removes non-ignored leftovers.
     Ignored build output and the times of unchanged files survive, so builds are
     incremental.
   - The checked-out tree is verified to equal the staged one, with no tracked
     modification left. An internal `info/attributes` turns off every conversion, so
     the checked bytes are the source's even under its own `.gitattributes`.
3. Run each `checks.verify` command there with the run's execution configuration and
   timeout. The load average is sampled first. Logs stay under
   `<run dir>/coherence-checks/<id>/`. The workspace is kept for the next run.
4. Any check that did not pass adds a reason (`integration_check_failed` with the
   command, what failed in the check's own words and the log path, or
   `analysis_uncertain` if it could not run, which since 0.6.1 reads ``integration checks
   could not run: check `<command>` did not run; logs: <path>``, so the reason bound keeps
   it and no override passes it) and the verdict
   becomes `Refresh`. A failure to build the check workspace or apply the patch also
   yields `Refresh` with `analysis_uncertain`. All passing sets the analysis level to `integration`.
   The words are an excerpt of the check's output: the first two lines that read
   like a failure (containing `FAIL`, `ERROR`, `Error`, `error:` or `panicked`, or
   starting with `assert`), stderr first, else the last non-empty line, for example
   `ERROR: test_admin_token (…) / TypeError: validate() missing 1 required positional
   argument: 'token'`.

There is no cooperative cancellation of these checks. They run under the project's
source lock, so merged checks and applies for one project run one at a time. At accept
the run's lock is held too, and the source lock is held from the gate through the
apply. `check --merged` takes no run lock.

Each run is recorded as one `coherence.merged_checks` event (see "Events"). Its
`source` is observed just before the check workspace is prepared, under
`GIT_OPTIONAL_LOCKS=0`: `{"git": {"head", "dirty"}}` or the plain directory. It also
records the `tree_id` that was checked, `warm: true` (the persistent workspace was used,
which says nothing of how full its cache was) and `load_average`. A failing check is
not retried.

`dispatch clean` lists each check workspace and removes it after confirmation, under
its source lock; the next run starts it again from nothing.

### The verification memo

`coherence::memo` keeps a record of passes, so a tree that passed its checks is not
checked again with the same commands in the same environment, whichever of finish,
`check --merged` or accept asks. It records outcomes, not code: nothing in it indexes a
tree's contents.

- **An entry** is one JSON file, `<state>/memo/<key digest>.json`, holding the key's
  parts, the run that passed, its logs directory and the time. Only passes are
  recorded, never failures.
- **The key** is the SHA-256 of:
  - the tree that was checked: for merged checks, the source's world
    (`source::world_tree`) with Δ staged on it in a temporary index, 3-way when needed
    (0.5.0); for finish in the
    workspace, the workspace's world. Both are Git tree ids, ignored files left out;
  - the exact ordered commands;
  - an execution fingerprint: the frozen `execution` settings, the Docker image id for
    the docker backend, the environment a check gets (`PATH`, `HOME`, `TMPDIR`,
    `LANG`), each command's program as `PATH` resolves it (symlinks followed, local
    backend only) and the Dispatch version.
- **No key, so the checks run as without it:** a plain directory; a SHA-256 repository
  (since 0.5.0); a Docker image that
  cannot be identified; any Git failure; a tree holding an untracked nested repository
  (the world leaves it out while the checks may see it); and a checkout where Git
  converts file contents, so that two different files could make one tree:
  `core.autocrlf` set to anything but `false`, `core.eol` set, or a `text`, `crlf`,
  `eol`, `ident`, `filter` or `working-tree-encoding` attribute that is set for any
  existing file, from any attributes file.
- **A lookup** needs an exact key, an entry under 24 hours old, and its logs directory
  still on disk. A hit runs nothing and records `checks.reused`, naming the run whose
  pass and logs it reuses. Output says `passed, reused from <run> at <time>; logs: …`.
- **A merged pass is stored** only when the key's tree is the `tree_id` the check
  workspace actually staged, so a pass is never filed under a tree the checks did not
  see. A finish in the workspace computes its key again after the run and stores the
  pass only if it is unchanged.
- **Removal.** Expired entries are ignored, not removed. `dispatch clean` lists the memo
  (`<state>/memo · recorded passes (N)`) and removes it only after confirmation.
- A reused result is counted as reused, never as time saved.

## The accept path

`dispatch accept <id> --expect <digest>` first resolves the run as accept would and
compares the frozen Δ's SHA-256 (the `Δ <12 hex>` that `finish`, `check` and `diff
--stat` print) with the given prefix of 12 to 64 hex characters, before any lock, gate
or apply. A mismatch refuses with `the frozen Δ of <id> is <digest>, not the expected Δ
<expected>; nothing was applied`. A finished run's Δ is never written again, so the run
accept then judges has exactly the compared Δ; unfinished Work is refused. The full
digest is recorded on the `review.accepted` or `review.rejected` event as
`delta_digest`.

**Off a terminal, a bare accept decides nothing** (0.6.1). When stdin or stdout is not a
terminal (`presenter::suitable`), `dispatch accept` with neither an ID nor `--expect`, with
or without `--despite-refresh`, lands nothing, even when only one result is waiting
(`orchestrator::preview`). It prints the one result waiting for review, its verdict and
reasons, judged as accept would land it alone (`batch::judged_alone`, the rule
`propose_landing` uses), and exits 1 with `nothing was decided: to land it, run dispatch
accept <id> --expect <Δ>` when it could land, or `it cannot land now, so nothing was
decided`, followed by `Next: <step>` when its verdict or accept's refusal of it is why. It
records nothing and runs no merged check. Two or more results that can land together are
proposed as a batch, as before, and with several that cannot, accept still names each.
On a terminal, at both ends, nothing changed. This prevents an accident: a process that
can type a command can also read the digest it needs.

`apply_locked` (used by `dispatch accept`, the review view and `dispatch apply`) runs
under the run's lock, takes the per-source lock (waiting up to the run's
`execution.timeout_secs`, and saying `Apply: waiting for the source lock on <path>` when
another holds it), and calls `coherence::gate` under both, so no other application writes
the source between the evaluation and the apply:

- The configuration frozen with the run (`config.snapshot.yml` in the run directory)
  is read. If it cannot be read or parsed, the gate is `Legacy` (strict).
- `coherence.accept: strict`, or a source whose fingerprint equals the
  snapshot's: `Legacy`. The patch applies all or nothing through `source::apply_checked`, fenced by the snapshot's fingerprint. **Attached work
  (`run.mode == RunMode::Attached`) never takes the fingerprint half of this
  shortcut**: its S0 is a merge-base commit while its `source_fingerprint` is the
  root's working tree at attach time, so an equal fingerprint does not reliably mean
  an unmoved world the way it does for a run Dispatch launched. Attached work still
  goes `Legacy` under `coherence.accept: strict`. See
  [attach.md](attach.md#the-gate-rule-for-attached-runs).
- Otherwise `evaluate_run`, then L2 if the verdict was `Continue`. `Continue` yields
  `Compatible`; `Refresh` and `Stop` yield `Blocked`.

Every gate result says what became of the merged checks: `Legacy` carries its
`ChecksSkipped` reason (unreadable configuration, strict, or unmoved), and
`Compatible`, `Blocked` and `Overridden` carry `MergedChecks` (`Blocked` carries none
when the verdict refused the Work before the checks). Unless quiet, `apply_locked`
prints it before applying anything:

```text
Merged checks: not run — the source has not moved since the Work began, so the merged result is the Work's own tree
Merged checks: passed on the current source with this patch; logs: <run dir>/coherence-checks/<id>
Merged checks: not run — no checks are configured (checks.verify is empty)
```

For Work whose S0 moved (see "S0 history"), the unmoved reason names it: `Merged checks: not
run — the source has not moved since the Work's S0 moved to <8 hex>, so the merged result is
the Work's own tree`, in `finish`, `check` and `accept` alike (0.4.18).

**A result whose own checks failed** (0.6.0). When the merged checks do not run because
the merged result is the Work's own tree (the source has not moved since its S0,
`coherence.accept: strict`, or a frozen configuration that cannot be read), the Work's
own checks are that tree's checks. If they failed or were inconclusive, accept refuses
before it applies anything, and records nothing:

```text
<id> was not applied: its own checks failed, and the merged result is the Work's own tree, so they are its checks. Nothing was applied and no review was recorded. Next: dispatch show <id> for its checks' output, then dispatch reject <id>.
```

For inconclusive checks it says `its own checks were inconclusive`. `--despite-refresh`
does not get past it. `finish` and `check` give the same next step in place of `dispatch
accept`, and `dispatch mcp`'s `propose_landing` offers no `accept` for such a result.

Under `coherence.accept: strict`, or a frozen configuration that cannot be read, the
Work's own tree is the merged result only while the source is as it was. Since 0.6.1
accept compares the source's fingerprint first: a source that changed since the Work began
is refused as drift (`source has changed since this run was created; refusing to apply
<patch>`), whatever its own checks did, and `check`, `finish` and a result's summary give
REFRESH's next step. On an unchanged source, a result whose own checks failed is refused
with `its own checks failed, and strict accept runs no merged checks in their place` in
place of the own-tree sentence. For attached Work the fingerprint is of the root at
attach, which need not be its S0, so that sentence claims no more.

`watch`'s accept notice and the review screen show the same outcome. `finish`, a
native result's summary and `check` print the line that predicts it (`At accept: …`),
from the same conditions.

Attached runs go through this same `gate` and the same `auto_apply` as native work —
there is no second accept path for work Dispatch did not launch.

`Compatible` applies through `apply::land` and `source::apply_checked`, which requires the current
world digest to equal the evaluated one before the dry run and again after it, so a
change during validation aborts with nothing applied. The error then says that the
source changed after accept checked it, so nothing was applied, and to accept again
to check it as it is now. All-or-nothing `git apply` semantics and the existing path
safety checks are unchanged.

**A 3-way landing** (0.5.0). When the verdict carries `merged_three_way`, `apply::land`
merges Δ 3-way onto the source as it is again and lands only if that gives the tree the
merged checks passed on (the run's `tree_id`, or the reused pass's); otherwise it refuses
with `the 3-way merge is now tree <t>, which no longer matches the tree <v> the merged
checks verified; the source was left unchanged`, before writing or applying anything. A
3-way landing with no verified tree is refused too. It writes the patch from the source's
tree to the merged tree as `runs/<id>/delta-landed.patch`, applies it through the same
digest fence, and prints `Merged 3-way from S0; what landed: <path>`. Each path it changed
is then compared with the merged tree; one that does not hold it is named on stderr
(`Warning: not confirmed at <paths>: it changed as the patch landed; look at it in the
source`) and in `result.applied`'s `unconfirmed`, and the landing is recorded as applied
either way. Δ never changes: `--expect` binds Δ's digest, and `result.applied` records it
with the landed patch's digest.

### Landing order: batches (0.5.0)

`dispatch accept` without an ID, in a Git project, may land several results together
(`orchestrator::batch`; the commands are in [reference.md](reference.md#one-shot-cli)):

- **Who.** Every result waiting for review there, finished, ready and unapplied, whose own
  checks passed or are not configured, with a non-empty Δ, a readable frozen
  configuration and no `coherence.accept: strict`. They are grouped by their frozen
  `checks.verify`, execution and the reason the merged checks would not run; the largest
  group is the batch. With fewer than two, accept is the single accept it always was.
- **Order.** Footprints and edges come from `interactions` over the batch alone, as the
  owner derives them, with no owner needed. Kahn's algorithm puts a `Uses` writer before
  its reader and a file's one writer before the other side; ready results, symmetric edges
  and cycles go by finish time, then ID. A change first is the safe order: a result that
  uses what another changes is judged against that change, and left out when it breaks,
  instead of landing first and leaving the break to the merged checks alone.
- **Evaluation, under each member's run lock (taken in ID order) and the source lock.**
  The source as it is, D0, is observed once. The warm check workspace is staged with the
  source (T0). For each result in order, the workspace is checked out at T(k-1) and the
  result evaluated against it as if it were the source, with L0's 3-way rule. A REFRESH or
  STOP leaves the result out with its reasons; a CONTINUE that rests on merged checks the
  batch cannot run is left out too. Otherwise its Δ is staged onto T(k-1), 3-way when
  needed, giving T(k). These verdicts are proposal data only: never stored, never a fence.
- **The digest** is SHA-256 over `<run id> <Δ sha256>\n` for each member, in order.
- **Verification** (`accept --expect <batch digest>`): the batch is judged again, and
  refused with nothing applied unless it is the same ordered set. The merged checks run
  once on T(n), through `integration::run_or_reuse` with a patch from T0, so the memo and
  the warm workspace apply as for any accept, and the checked tree must be the staged one.
  If they fail, prefixes are checked by bisection, each tree once (at most ⌈log₂ n⌉ more
  runs), to find the first failing member. If T(1) fails, nothing lands. When the batch's
  checks are skipped for a reason every member shares (none configured, for example), it
  lands on L0 and L1, as a single accept would.
- **Landing.** The verified prefix is one patch, `git diff --binary --full-index T0 Tm` in
  the check workspace, kept as `runs/<first member>/batch-<12 hex>.patch` and applied once
  through `apply::land` with the D0 digest fence, so nothing half-lands. Every path it
  touched is then compared with Tm, as for a 3-way landing. One `refs/dispatch/source`
  commit is made for the batch, with a `sources.json` entry per member. Then, per member,
  the single accept's recording tail: `result.applied`, `interaction.landed` (with D0 and
  D(m), and no co-batched counterpart), `review.accepted`, and the workspace release.
  `decide` is never called per member. Since 0.6.1 each member's `result.applied` carries
  the batch's one patch and its digest, the trees before and after it, the member's own
  verdict on T(k-1) as `gate.validity`, and the checks that vouch for the prefix that
  landed, never a failed full-batch run. No member is claimed to have been checked alone.

A human acceptance is recorded only once the work has landed (since 0.4.4); a reject
only records the review. When the gate blocks:

- nothing is applied and the source is unchanged;
- the run's application state becomes `blocked_by_source_drift`, and the review stays
  pending;
- the latest validity is stored in `run.coherence.validity`;
- an `application.failed` event carries `application`, `error` and `coherence`;
- the error text says the merged checks did not run when the verdict refused the Work
  before them (or why they were skipped), then names the step `check` gives
  (`orchestrator::next_step`): for `Stop`, `Run 'dispatch close <id> --reason
  already-present'.`; for `Refresh`, `Next: <step> (or dispatch reject <id>).`. The step
  is `dispatch refresh <id>` for a native run; for attached Work whose session can be
  resumed in its worktree, resuming it and merging the newest recorded source by its
  commit; for other attached Work, running the agent again on the current source
  (0.5.0; 0.4.18 wrote its own REFRESH sentence, and for attached Work always said to run
  the agent again).

When a moved-world apply succeeds, the validity is stored and the `result.applied`
event includes it under `coherence`. A typed error (`CoherenceBlocked`) replaced the
former matching on error text for this path.

**What each landing records** (0.6.1). Every landing, by accept, a batch or automatic
application, records one `result.applied` on each Work it applied, committed with the
Work's applied state in one SQLite transaction. Δ's digest, and a 3-way or batch landing's
own patch digest, are read before anything is applied; a digest that cannot be read
refuses with the source untouched. If the transaction fails after the source changed,
accept says that the Work was applied but recording that failed, to look at the source
before anything else, and not to accept it again. The payload keeps 0.6.0's
keys (`files_changed`; `coherence` only when the source had moved; `applied_by` only for
automatic application; `batch`) and adds:

- `delta_digest`, always, and, when what landed is not Δ itself, `landed_patch`,
  `landed_digest`, `confirmed` and `unconfirmed`: a 3-way landing's patch, or a batch's one
  patch on each member;
- `gate`: `path` (`compatible`, `overridden`, `batch`, or `legacy`, the fingerprint rules,
  which judge no fact); `validity`, the verdict when the source had not moved, or a batch
  member's verdict on the source with the members before it; `overridden`, the REFRESH a
  person overrode; and `checks`, the merged checks it landed on (`passed`, `tree`, `logs`,
  `reused_run`), `{passed: false}` when they could not start, or `{skipped: <why>}`, with,
  when they did not run because the merged result is the Work's own tree, `own_checks`
  and `own_tree` (whether that tree is shown to be the Work's own);
- `trees`: the source's Git tree `before` the landing, the tree `expected` from it with
  the applied patch, the tree observed `after`, and whether they `matches`. A tree that
  was not seen is null, as for a plain directory, and `after` is never copied from
  `expected`.

So the verdict a landing was judged on sits in one of two places. A single landing onto
a source that had moved has it in `coherence`, which the notes and catch-up queries read
as a later verdict on the Work. One onto a source that had not moved, and every batch
member, have it in `gate.validity`, with `coherence` null. An override's original REFRESH
is `gate.overridden`, and a `legacy` landing has none. `docs/queries/file-changed.sql`
reads all three keys.

## Automatic application (auto-apply)

Auto-apply applies a finished result to the source under a session or invocation
policy. It is never acceptance: acceptance is a human quality judgment, application
is a mechanical source change, and auto-apply performs only the second. An
auto-applied run never writes `review.accepted`; `outcome.review` stays `pending`
until a human looks at it, and nothing about the policy itself is persisted, only
its evidence. `orchestrator::apply::auto_apply` (`src/orchestrator/apply.rs`) is the
one function that performs it: the TUI session mode calls it right after a goal
reaches a Ready, review-pending result; `dispatch run --auto-apply` and
`dispatch refresh --auto-apply` call it right after the run returns.

The attempt has three stages, each recorded.

### Stage 1: eligibility

Checked before the source lock is taken. The run lock is acquired first (waited up
to 5 s). Every failure below returns `Skipped`, and every one except `run_busy` and
`not_ready` commits `auto_apply.skipped {reason}`.

| Check | Skip reason |
|---|---|
| The run's operation lock is free within 5 s | `run_busy` (nothing persisted) |
| `lifecycle == Finished`, `work_result == Ready`, `status == ReadyForEvaluation`, `review == Pending`, `application == NotApplied` | `not_ready` (nothing persisted) |
| Exactly one candidate | `not_sole_candidate` |
| `planning::verify_delivery` passes | `delivery_unverifiable` |
| `config.snapshot.yml` is readable | `config_unreadable` |
| `checks.verify` is non-empty | `verification_not_configured` |
| `outcome.verification == Passed` | `verification_failed`, `verification_inconclusive`, `verification_not_run`, or `verification_not_configured` |
| On the local backend, `environment.unsafe_local` is true | `integration_checks_unavailable` |
| The sole candidate's `diff_path` is non-empty | `empty_delta` |
| The source lock is free within the run's `execution.timeout_secs` (a wait prints `Auto-apply: waiting for the source lock on <path>`) | `source_busy` |

`verification_not_configured` is never eligible: without `checks.verify` there is no
L2, and the only evidence would be that the agent exited zero. No configuration key
relaxes this.

`empty_delta` keeps a run that produced no change — an agent (native or attached) that
edited nothing, or touched only ignored paths — reviewable instead of recording it as
applied with zero files changed.

`run_busy` and `not_ready` persist nothing because the run may be owned by a live
process holding no operation lock, or by a human review holding it; writing an event
here would bump the run's `state_revision` out from under that owner.

### Stage 2: the gate under both locks

With both locks held, `decide()` (`src/orchestrator/apply.rs`) calls
`coherence::gate` and applies a stricter authorization predicate than human accept. The
gate's merged checks run under the source lock auto-apply already holds:

| Gate result | Authorized | Else |
|---|---|---|
| `Legacy`, current `fingerprint_tree(source) == source_fingerprint` (byte-identical world) | yes, via `apply_checked` with the fingerprint fence | |
| `Legacy`, fingerprint differs (strict mode with a moved world; a config that was readable in stage 1 and became unreadable here) | no | `auto_apply.blocked { reason: strict_mode_drift }` |
| `Compatible(v)`, any reason `file_changed` (0.6.1) | no | `auto_apply.blocked { reason: file_changed_requires_review }`, held for review |
| `Compatible(v)`, `!v.world_changed` | yes, via `apply_checked` with the digest fence | |
| `Compatible(v)`, `v.world_changed && v.analysis == integration` | yes, via `apply_checked` with the digest fence | |
| `Compatible(v)`, `v.world_changed` and analysis is `symbols` or `files_only` (L2 skipped or disabled) | no | `auto_apply.blocked { reason: integration_evidence_missing }` |
| `Blocked(v)`, `v.decision == Stop` | no | `auto_apply.blocked { reason: verdict_stop }` |
| `Blocked(v)`, `v.decision == Refresh` | no | `auto_apply.blocked { reason: verdict_refresh }` |

A blocked outcome stores the validity (`remember_validity`), sets
`application: blocked_by_source_drift` (`held_for_review` for the hold, below), commits
`auto_apply.blocked {reason, coherence, checks}`, and leaves `review` untouched. Nothing
is applied and nothing is rejected automatically. Since 0.6.1 `checks` names the merged
checks the gate ran or reused (`passed`, `tree`, `logs`, `reused_run`), `{passed: false}`
when they could not start, or null when the gate refused before them.

This is the accept-time safety invariant plus one stricter rule: **a policy applies
only a verdict whose evidence is complete for the exact world it names** — an
unmoved world with passed candidate verification, or a moved world whose merged
tree passed the project's own checks. Human accept applies a moved world on L0/L1
evidence alone when L2 was skipped for lack of authority (see "The accept path"
above); auto-apply refuses that case (`integration_evidence_missing`).

**The hold** (0.6.1), a second stricter rule. A result with a `file_changed` reason, a
file without symbol support that it edits and that changed underneath it, is never
applied automatically, even after CONTINUE and passing merged checks. Every automatic
path holds it: `run --auto-apply`, `refresh --auto-apply`, the session mode, and attached
Work with `--auto-apply`, whose stored `capabilities.integrate` the owner reads again
after a restart. It records
`auto_apply.blocked { reason: file_changed_requires_review }` with the CONTINUE and its
checks, keeps the source and the pending review as they are, and sets `application:
held_for_review`, never `blocked_by_source_drift`. That state is quiet: eligibility needs
`not_applied`, so nothing retries it or runs its checks again. The Work line's state is
`held` (`rejected` once a person rejects it), and `watch` says it is held because an edited
file changed. A person lands it with `dispatch accept <id>`, which runs the merged checks
as any accept does, or reuses their pass on the same tree. The `mention_changed` rule and
every other automatic decision are unchanged.

### Stage 3: apply, and the one retry

`apply::land` runs `source::apply_checked` with the gate's fence. If
the digest fence fails — someone edited the source between authorization and the
real `git apply` ("source changed during apply validation" or "source has changed
since this run was created") — stage 2 is re-run exactly once against the new
world. A second fence failure ends as `auto_apply.blocked { reason:
world_moved_during_validation }`. There is no further loop and no sleep-and-retry.

Since 0.6.1 each attempt's merged checks are recorded, the first attempt of that retry
included: `coherence.merged_checks` when they ran, `checks.reused` when a recorded pass
stood in, each with `by: "auto_apply"`. Checks that were skipped or could not start record
no run. The `result.applied` of an automatic landing names the checks of the attempt that
landed, as a human accept's names its own, and on an identical source and change the two
record the same trees.

Any other apply failure (for example a Git error after authorization) commits
`application.failed {application: "failed", error, applied_by: "auto_apply"}` and
returns `Failed { error }`; the policy itself is unchanged for later runs — a Git
failure is per-run, not a reason to silently stop applying.

### Locks

| Lock | Path | Bound |
|---|---|---|
| Run | `runs/<id>/.operation.lock` | 5 s |
| Source | `locks/source-<sha256(source_path)>.lock` | the run's `execution.timeout_secs` (an L2 run by another applier can take that long) |

Both are acquired with `OperationLock::acquire_wait`, a bounded poll (100 ms) of the
existing non-blocking `flock` acquisition; the non-Unix branch polls `create_new`
the same way. No SQLite transaction is held while either lock is held.

### `RunOutcome.applied_by`

`Option<AppliedBy>`: `human` or `auto_apply`
(`#[serde(default, skip_serializing_if = "Option::is_none")]`). `None` for a run
that was never applied, and for a record written before this field existed.
`apply_locked` sets it once, at the moment of application, from the caller's
`ApplyAuthority`; only `ApplyAuthority::Human` also sets `review: Accepted`, so an
auto-applied run's review stays `pending`.

### Post-hoc review

A human may still accept or reject an auto-applied run afterward. This is recorded
review only — there is no second apply, and rejection does not revert the source:

- `dispatch accept <id>` on an auto-applied run prints "Result was already applied
  by auto-apply; your review is recorded." and records `review.accepted`.
- `dispatch reject <id>` prints "Result rejected. The source tree was not changed."
  and "Rejection does not revert the source." and records `review.rejected`.

Both leave `application: applied` and `applied_by: auto_apply` unchanged; only
`outcome.review` moves off `pending`. This is the signal for a human later
disagreeing with a CONTINUE verdict that was acted on automatically.

## The mid-run watcher (`watch.rs`)

For native runs, the native engine starts one `Watcher` per attempt. It stops when the
attempt returns or the watcher is dropped. It evaluates again whenever the source or
the agent's work so far changed, so the order in which they change does not matter.

Attached work uses this same `Watcher` type, not a different mechanism: the wrapped
attach owner loop starts one for the agent it spawned, and the project owner
(`dispatch start`, or `serve` in the foreground) follows every foreign or orphaned
attached run on its own tick, evaluating when the source or that work moved. The
project owner also keeps the stored verdict of every Ready result awaiting review,
native or attached, equal to what `check` shows, recording it when the source
moves. All of them persist through the same
`apply::persist_verdict` step described above (`remember_validity` plus
`coherence.checked`/`coherence.invalidated`) — only `native::apply_watch` still
implements `mid_run: stop`, and it never applies to attached work. See
[attach.md](attach.md#shared-verdict-persistence) for the wrapped owner loop and
[the project owner](attach.md#the-project-owner-start-stop-serve-and-watch).

The project owner also runs a fast loop beside its tick, about once a second whatever
`poll_secs` says: it lists the project's worktrees for discovery, records the marks hooks
left (since 0.6.1), and, for Work whose agent can remove its own worktree (Hermes),
rewrites `delta-live.patch` when the tree changed, so a worktree that vanishes leaves a
recent last-seen Δ. It evaluates nothing and records no verdict; verdicts, liveness and
interactions stay on the `poll_secs` tick.

- Every `coherence.poll_secs` it takes `world::signal`: for Git, `HEAD`, the hash of
  `git status --porcelain=v2 -z --untracked-files=all`, and size and modification time of
  the reported files (at most 5,000); for plain directories a metadata walk. Dispatch's
  Git commands run with `GIT_OPTIONAL_LOCKS=0`, so this `git status` never refreshes the
  source's index under `index.lock`, and a person's own `git commit` cannot collide with
  it (before 0.4.13, from 0.4.5, it could). If the signal
  is unchanged nothing else happens.
- If it moved, it observes the world, writes the work so far as a patch (no
  validation, to `delta-live.patch` outside the workspace) and runs L0 and L1. It never
  runs L2. The watcher keeps one Git index in a temporary directory for its life and
  takes the patch again only when a `git status` against that index sees the workspace
  changed (`source::snapshot_delta_if_changed_indexed`); without a temporary directory
  it takes a fresh one each time.
- `analysis_uncertain` reasons are dropped, because a person may be mid-edit, and a
  `Refresh` left with no reason but weak ones (`mention_changed`, `file_changed`) or the
  `merged_three_way` marker becomes `Continue` (since 0.6.1; before, only a `Refresh` left
  with nothing or the marker alone did).
- The watcher never touches the database or the run record. It sends a message over a
  channel; the run's owning loop applies it (`apply_watch`) through the ordinary
  transition path, so there is a single writer of the run's revision.
- A message is sent only when the decision differs from the last one sent (a run is
  assumed valid until a message says otherwise), or when the verdict is still invalid
  for a different world digest. At most one message per 60 seconds; a held-back
  verdict is sent later unless superseded. A verdict that stops the attempt
  (`mid_run: stop`: `Stop`, and `Refresh` with `stop_on_refresh`) is never held back.
- The applied verdict is stored via `remember_validity`, which stamps `first_invalid_at`
  the first time a non-`Continue` verdict is stored.
- `mid_run: stop`: after `coherence.stopped` is recorded, the attempt's cancellation
  token is cancelled: `Stop` always stops, `Refresh` only with `stop_on_refresh: true`.
  The existing supervisor kills the process group, again while anything is left in it
  (0.5.0), and confirms cleanup. The run ends
  `Interrupted` with work result `cancelled`, `FailureKind::StaleWork` and exit code 1.
  If the goal deadline had already passed, the failure is `Deadline` instead. The partial
  patch is kept; no review is recorded (asserted by `tests/coherence_watch.rs`). A verdict that arrives after the attempt has
  ended is recorded but can no longer stop anything. Since 0.6.0 only the first verdict
  that stops the attempt stops it: one that arrives while the agent is being stopped is
  recorded as a verdict (`coherence.invalidated`), not as a second `coherence.stopped`.

## Work against Work: interactions (`interactions.rs`)

Coherence judges Work against the World. While a project is watched, the owner
also compares every piece of Work that is not yet integrated with every other,
and reports where they already touch. It is advisory: it changes no verdict,
and it blocks, reorders, refreshes or stops nothing. When one piece lands, the
others are judged by coherence as before.

**Who takes part** (`serve.rs` `Owner::delta_of`), with the Δ that stands for
each:
- a delivered result awaiting review: its kept patch (frozen);
- attached Work whose workspace a runtime removed with its exact Δ kept: the
  kept patch (frozen);
- live Work, native or attached: its workspace now, snapshotted into the
  owner's scratch with a stat-cached index.

Applied, reviewed, closed and lost Work never lands, so it takes no part.

**Footprint** (`interactions::footprint`). Derived from each Work's own (S0, Δ)
through the facts layer; there is no second parser.
- **Symbol writes:** the declarations the Δ modifies, and whether each keeps its
  contract. The contract is what a `Referenced` fact relies on: the signature,
  or for Python a compatible call. A declaration can also be removed.
- **Symbol adds:** the declarations it introduces.
- **Symbol reads:** its `Referenced` facts.
- **File writes:** added and deleted files, and modified files without
  declaration-level analysis (an unsupported language, binary, symlink or
  mode-only, or an unreadable baseline).
- **File reads:** files its code names.
- **Text edits:** removed lines, insertions and hunk spans, against the S0 blob
  (`index <old>..`) of each supported file.

Identities are the root-relative path plus the qualified declaration name, so
Work with different S0s is compared by what it names.

**Rules** (`interactions::between`), strongest first:
1. **File:** a path either side judges as a whole, which the other touches in
   any way. When both write it, the entry is symmetric.
2. **Same declaration:** both write it.
3. **Uses:** one changes the contract of, or removes, a declaration the other
   reads. A change to a body alone is not reported: the other relies on the
   signature only, so the World check would not act on it either. Behaviour
   is the checks' business.
4. **Textual overlap:** the same file from the same S0 blob, where one's
   changed lines fall inside the other's hunk, context included, or both insert
   at one place. It is evidence of overlap, not a prediction that `git apply`
   fails. It is not evaluated across different S0 blobs, and it is not shown
   for a path where both change the same declaration.

Read/read never interacts, and neither do different declarations of one file
whose hunks keep apart.

**Mid-edit.** Live Work often has a file that does not parse for a moment.
Such a file never becomes a file-level interaction: the Work keeps its last
clean footprint (`last_seen`), or claims nothing yet (`pending`). Once the Work
is frozen, a file that does not parse is judged as a whole, as the facts layer
does.

**Cost.** Pairs are compared each tick: O(n²), and 1 ms for 50 pieces of Work
on this machine. A footprint is derived again only when that Work's Δ, or
whether it is frozen, changes; that costs about 150–260 ms on a 2,000-file
repository.

**Where it shows.** The view's rows, the interactive `watch`, `status`, and
`watch --json`/`status --json`: see
[attach.md](attach.md#the-project-owner-start-stop-serve-and-watch). The
owner's view of it (`watchers/<key>.interactions.json`) is disposable: it is
written only by the owner, trusted only while the owner holds the project, and
removed when it exits.

**Notes.** Since 0.4.18 the owner also turns `SameDeclaration`, `Uses` and
`TextualOverlap` interactions, and landings that had one with a Work, into a note
for that Work's live Claude Code or Hermes 0.18.2 session, in fixed text
(`coherence::notes`; "Notes to live agents" in [attach.md](attach.md)). A
file-level interaction never makes a note. The note changes no verdict.

## Measuring interactions (`measure.rs`)

Interactions are advisory, so whether they are right is measured from real use
before anything relies on them. Both measurements are events on the landed run.
The contract and its fixtures are in `docs/plan-0.4.9.md` and
`tests/fixtures/measurement/`.

- **`interaction.landed`** is recorded once, after `result.applied`, by
  whatever applied the Work: `accept` or the owner's auto-apply. Since 0.6.1 each
  counterpart carries `names`, how many names its footprint tried to bind, beside
  `unresolved`, how many of them it left unbound. A counterpart recorded before 0.6.1
  has no `names`: unknown. Zero means nothing was tried, so no share is defined.
  - It is captured under the apply locks, before the patch is applied. The
    owner's view at that moment gives the status: `observed`, `stale` (the
    view lists no Work or an older patch for it), `unwatched` or
    `unavailable`.
  - It lists every other participant with its S0, Δ digest, analysis, stored
    verdict, and the interactions reported between them.
  - It also records the world digests before and after applying.
  - A measurement error is printed and never changes the apply.
- **`interaction.outcome`** is recorded once per counterpart by the watching
  owner, at its first tick after the landing: the verdict `check` would give,
  against the source then.
  - It is classified, never attributed: `scorable` only when the landing was
    observed, the counterpart was analysed and not already invalid, and
    neither the world nor its Δ moved since the landing. Otherwise the class
    names why it cannot be scored.
  - CONTINUE is recorded like any verdict, whatever the usual suppression of
    unchanged coherence events.
  - A counterpart with no Δ left is `counterpart_gone`.
  - The owner looks back one day, and writes each (landing, counterpart) once,
    across restarts.
  - It carries `classifier_version`, 2 since 0.6.1. Under 1, a whole-file
    interaction on a file without symbol support was followed by REFRESH
    `fact_broken` whenever the landing changed that file; under 2 the
    counterpart's next verdict can be CONTINUE `file_changed`, which the merged
    checks decide later. So agreement under 2 is not comparable with 1, and the
    queries never count the two together.
- **The queries** (`docs/queries/interactions-measured.sql`) read these events.
  [coherence-validation.md](coherence-validation.md#measuring-interactions-049)
  says how to run them and what the numbers can and cannot support.

## Human override (`dispatch accept --despite-refresh`)

The file and symbol analysis can be more cautious than the work requires. A human who
has checked that the work still holds may apply it anyway:

- only a `Refresh` whose every reason is `fact_broken`, `fact_missing`,
  `same_symbol_edited`, `analysis_uncertain`, a weak `mention_changed` or `file_changed`,
  or the `merged_three_way` marker, with at least one that is neither weak nor the marker
  (`coherence::overridable`; `file_changed`, the marker and the need for a strong reason
  since 0.6.1). `Stop`, `patch_conflict` and a failed or unrunnable integration check
  are never overridable, and the refusal says so;
- an explanation is required (`--explanation` or `--explanation-file`);
- `coherence::gate` then runs `checks.verify` on the merged tree regardless of the
  analysis level (`AcceptGate::Overridden`) and needs them to pass on that exact tree, or
  a recorded pass of it to stand in; a failing check refuses, and so does a configuration
  where no check can run. A result accept refuses for its own checks ("A result whose own
  checks failed", above) is refused with or without it;
- the apply goes through `source::apply_checked` against the verified world digest, under
  the same locks and fences as any accept. With `merged_three_way` it lands 3-way, only as
  the tree the checks passed on ("A 3-way landing", above);
- `CoherenceRecord.overridden` keeps the overridden verdict, `coherence.validity`
  the verification (with `merged_three_way` when Δ merged 3-way), and a
  `coherence.overridden {coherence, explanation}` event is committed before the human
  review. `result.applied` keeps the overridden REFRESH as `gate.overridden`. The Work
  line shows the verdict `overridden`.

Auto-apply and `serve` never override. The review menu does not offer it; it is a
typed, explained command.

## Refresh (`orchestrator::refresh_request`)

`dispatch refresh [run]` requires a finished, Ready, unapplied run and returns a
`RunRequest` for a **new** run:

- the task is the original text with a fixed addendum naming the earlier run and up to
  ten reasons (from a fresh evaluation), replacing any earlier addendum;
- launch choices are repeated: the backend and timeout, and an explicit agent, model
  or effort (a run made before 0.4.1 without a profile redoes the agent that produced
  its result);
- `--allow-unsafe-local` and `--allow-forwarded-env` must be passed again if the original
  run needed them; without them the command fails before any launch;
- the new run's `coherence.refreshed_from` names the old run; the old run is unchanged;
- it goes through `run_dispatch` like any other run (a new launch, budget and funding check).

There is no automatic refresh and no retry loop.

## Events

Events are free-form `event_type` strings in the existing `events` table; every payload
also gets the run's `outcome`, as for all events.

| Event | When | Payload |
|---|---|---|
| `coherence.invalidated` | Watcher verdict is `Refresh` or `Stop`. | `{"coherence": <Validity>}` |
| `coherence.checked` | Watcher verdict is `Continue` after an invalid one was sent. | `{"coherence": <Validity>}` |
| `coherence.stopped` | `mid_run: stop` is about to cancel the attempt. | `{"coherence": <Validity>}` |
| `application.failed` | Apply refused or failed. | `application`, `error`, and `coherence` when the gate blocked it; `applied_by: "auto_apply"` on the policy path only |
| `result.applied` | Apply succeeded; committed with the applied state in one transaction since 0.6.1. | `files_changed`, and `coherence` when the world had moved (a single landing); `applied_by: "auto_apply"` on the policy path only (absent, not `null`, on the human path). A 3-way landing adds `landed_patch`, `landed_digest`, `confirmed` and `unconfirmed`, and a batch member `batch` (0.5.0), and since 0.6.1 its batch's patch under those keys. Since 0.6.1 every one has `delta_digest`, `gate` (`path`, `validity`, `overridden`, `checks`) and `trees` (`before`, `expected`, `after`, `matches`): see "What each landing records" |
| `batch.proposed`, `batch.verified`, `batch.landed` | A batch was proposed, verified or landed (0.5.0; see "Landing order: batches"). | Payloads in [reference.md](reference.md#events). A member's `coherence.merged_checks` and `checks.reused` carry `batch`, and the merged checks, recorded on the first member, carry `members` |
| `run.stopped` | After a watcher stop. | `failure: "stale_work"`, `reason` |
| `auto_apply.skipped` | An auto-apply attempt was not eligible (see "Automatic application" above). | `{"reason": <string>}` |
| `auto_apply.blocked` | The gate, or its stricter authorization predicate, refused an auto-apply attempt, or held it for review (0.6.1). | `{"reason": <string>, "coherence": <Validity or null>, "checks"}`; `checks` since 0.6.1, as `gate.checks` in `result.applied`, or null when the gate refused before the checks; `reason` `file_changed_requires_review` for a hold |
| `coherence.merged_checks` | Merged checks ran, at accept (a transition), for `dispatch check --merged` (an observation that does not move the state revision), at an attached finish on a moved source, or, since 0.6.1, for an auto-apply attempt. | `by` (`accept`, `check`, `finish` or `auto_apply`), `source`, `delta_digest`, `passed`, `duration_ms`, `results` (each command's `status`, `exit_code`, `duration_ms` and logs), `logs`, `tree_id`, `warm`, `load_average` (`[1, 5, 15 min]` or `null`); `patch` for `check`. A finish whose merged tree could not be built records `by`, `delta_digest`, `error` and `logs` |
| `checks.reused` | finish, `check --merged`, accept or, since 0.6.1, an auto-apply attempt found a recorded pass for the exact tree and ran nothing (see "The verification memo"). | `by`, `reused_run`, `logs` (the reused run's), `passed_at`, `key`, `tree`, `delta_digest`, `passed: true`; `source` for merged checks; `patch` for `check` |

## Configuration

All keys are optional (`coherence:` in `dispatch.yml`); the block is not serialized when
every value is default. Unknown keys are ignored. The block is frozen with each run.

| Key | Default | Meaning |
|---|---|---|
| `accept` | `validate` | `validate` checks the moved source; `strict` restores the whole-tree refusal. |
| `mid_run` | `observe` | `observe` records verdicts; `stop` cancels the agent. |
| `stop_on_refresh` | `false` | With `mid_run: stop`, also cancel on `Refresh` (otherwise only on `Stop`). |
| `poll_secs` | `10` | Watcher interval, and the project owner's tick; must be positive (validation error otherwise). Worktree discovery does not use it. |
| `integration_checks` | `true` | Run `checks.verify` on the merged tree when the world moved. |

## Persisted or recomputed

Recomputed on every use: the world, symbol tables, facts and the verdict shown by
`status`, `check`, `explain` and the control `result`. Accept never trusts a stored verdict.
Interactions between Work are derived by the project owner from each Work's (S0, Δ).
The file it keeps them in is disposable and removed when it stops; nothing about them
is stored in the database or the run. The owner's file hashes, baseline trees and
facts are kept in its memory only, for as long as it runs.

Kept outside the database: the verification memo (`<state>/memo/`), which records
passes, never verdicts or facts, and the check workspaces (`<state>/check-workspaces/`).
Both are disposable; `dispatch clean` removes them.

Since 0.4.18 also kept outside the database: the recorded sources
(`refs/dispatch/source` and its reflog in the project's repository, and
`<state>/projects/<key>/sources.json`), each run's earlier baselines (`runs/<id>/s0/`), and
the notes' inbox files (`<state>/inbox/`, `<state>/marks/`). Each S0 move is stored on the
run as `baseline_history`. None of these is a symbol index: they hold commits, notes and
what each Work was sent, and facts are still derived from (S0, Δ).

Since 0.5.0 also kept outside the database: asks to catch up and the landings each Work was
asked about (`<state>/catchup/`), the Claude Code waiters' files (`<state>/waiters/`), what a
3-way landing applied (`runs/<id>/delta-landed.patch`) and the patch a batch landed
(`runs/<first member>/batch-<12 hex>.patch`). Batch proposals and their per-member verdicts
are never stored: each accept computes them again.

Since 0.6.1 also kept outside the database: the running tasks the stops of a Claude Code
session list (`<state>/tasks/`; "Subagents" in [attach.md](attach.md#subagents)), which
decide when a subagent's session ends and never a verdict.

Stored: `RunRecord.coherence` in the run projection JSON (`runs.run_projection_json`
and `run.json`): `refreshed_from`, the latest stored `validity` (with its world
digest) and `first_invalid_at`. History is in the `events` table. The `facts` field
exists on the record but current code does not populate it; facts are always
recomputed from the baseline and the patch. Coherence data is not part of any sync envelope.

`RunOutcome.applied_by` is also stored (`human` or `auto_apply`, `None` when
unapplied). It is set once, at application, and never recomputed; a later post-hoc
`review.accepted`/`review.rejected` does not change it.

There is no schema migration; the schema version stays 20. Every field is
`#[serde(default)]`, so a `run.json` written by an older version deserializes, and
such a run gets coherence checking at accept time because everything needed
(baseline, patch, current source) already exists.

## Safety properties preserved

- No SQLite write transaction is held across parsing, `git` or checks; evaluation itself writes nothing to the database.
- The watcher never writes state, and there is one writer of the run's revision.
- Evaluation is read-only (`git apply --check` only); the check workspace is separate from the source and never one of its worktrees.
- The apply is guarded by the evaluated world digest, before and after the dry run.
- Strict mode and unmoved sources apply under the snapshot's fingerprint fence, as before.
- Nothing launches an agent except an explicit `run` or `refresh`; refresh needs the same acknowledgements again.
- Local execution is still not a sandbox; integration checks add no authority beyond the run's own approval.
- The original-baseline lineage, completed-attempt evidence, the launch record and cancellation fencing are untouched. Coherence-stopped runs are not counted as agent failures.
- Auto-apply reuses `gate` and `apply::land` verbatim; it adds a
  stricter authorization predicate on top, never a weaker one, and applies through
  the same digest and fingerprint fences as human accept.
- Auto-apply never records a review: it never writes a review revision or
  `review.accepted` and never changes `outcome.review`. Human evidence stays human.
- Since 0.6.1 auto-apply never lands a result with a changed edited file (`file_changed`):
  it holds it for a person, however the merged checks went.
- A run whose operation lock is held by another owner (a live process, or a human
  review) is left untouched by an auto-apply attempt: nothing is persisted and
  nothing is applied out from under that owner.
- For `run`, `refresh` and the TUI session mode, the auto-apply policy itself is
  never persisted; only what happened is (`applied_by`, the `auto_apply.*` events).
  A process restart loses the policy. `dispatch attach --auto-apply` is the one
  exception: it stores `capabilities.integrate` on the run, and the project's
  background owner applies that Work once it is eligible, after a restart too
  ([attach.md](attach.md)).

## Fixture matrix

`tests/coherence_matrix.rs` (Unix only) builds real repositories, takes a real Dispatch
snapshot, edits a real candidate workspace, collects the real patch, moves the source, and
asks three detectors: **strict today** (whole-tree fingerprint), **file overlap** (a changed
file is also a patch file) and **coherence** (`coherence::evaluate`). It has 36 scenario entries,
each run on a Git source and a plain-directory source (some in Rust and Python variants):
unrelated changes, same-file edits, callee signature and body changes, struct field
changes, transitive behavior, a JSON schema file, an identical patch already landed,
same-symbol edits, ignored build output, syntax errors, deleted and renamed files,
binary, mode and symlink changes, nested repositories, and Python/Rust class, trait and
impl cases.

```sh
cargo test --test coherence_matrix -- --nocapture
cargo test --test coherence_matrix -- --ignored --nocapture   # timing report only
```

The first prints a table per row (`strict`, `overlap`, `coherence`, `expect`, `status`,
changed-file count, evaluate and observe milliseconds) and a summary per detector.
The JSON report is written to `target/tmp/coherence-report.json`.

How to read it:

- **FC** (false continue) means the detector would let stale work through; it is the
  dangerous error. The test requires 0 for coherence.
- **FR** (false refresh) means it would block valid work; it costs a rerun. The test
  requires 0 for coherence and strictly fewer than file overlap.
- **Invalidation recall** is the share of rows that should be invalidated and were.
- `status` is `ok`, `FAIL`, `pending` (expected verdict not yet reachable) or `known_gap`
  (reported, not asserted). Currently every row is asserted.
- The matrix runs L0 and L1 only. Row 07 (transitive behavior change) expects `CONTINUE`
  on purpose: it is what integration checks are for.
- The matrix measures a designed set of scenarios, not real-world precision. It says nothing about repositories or edit patterns it does not contain.

## Known limits

- Symbol facts: Rust and Python only. Other languages get file-level facts. Since 0.6.1 a file the Work edits without symbol support is a weak fact, as a file only mentioned by path from test code or from a file without symbol support is: a change to it is `CONTINUE` `file_changed`, decided by the merged checks, and when they cannot run, `REFRESH`. Two disjoint edits of one such file can still contradict each other in ways the checks do not test, and Dispatch lands them when the patch applies and the checks pass. Automatic application holds every such result for a person. A path that new Rust or Python production code names, and a Rust or Python file whose baseline does not parse, stay strong: any change to them is `REFRESH`, even a harmless one.
- `dispatch status <id>` of a native run held for review (0.6.1) does not say it is held; the run's own output, `watch`, `work` and an attached Work's `status` do.
- Comments and test code are recognized only in Rust and Python. `#![cfg(test)]`, `#[cfg(all(test, …))]` and a file reached only through `#[cfg(test)] mod x;` are not test code, so paths there stay strong.
- Referenced symbols bind by unique base name, not by name resolution; ambiguous, very common and short names are skipped. Names left unbound, and files whose baseline could not be analysed, are counted internally but not reported. Since 0.6.1 `interaction.landed` records, for each counterpart, the names its footprint tried to bind (`names`) beside those it left unbound (`unresolved`).
- 3-way merging needs an exact Git source: never a plain directory, a SHA-256 repository, an untracked nested repository or bytes Git converts. Git's merge cannot take a file both sides created. A source with `core.fileMode=false` and an executable file could give the verified tree and the landing's different ids, so the landing would be refused (not observed).
- A batch's order sees only the interactions among its own members, from their (S0, Δ); a member left out stays pending, with no stored verdict from the batch, and is accepted on its own or in a later batch.
- Same-symbol concurrent edits are `REFRESH` (`same_symbol_edited` or `patch_conflict`).
  A Python edit that only appends after the last line of a function is not seen as a same-symbol edit by the symbol layer; the patch check and your checks still apply.
- Transitive behavior changes are caught only if `checks.verify` covers them.
- Integration checks use your `checks.verify` in one check workspace per project, so one project's merged checks run one at a time. Its first run builds from nothing; later runs keep its ignored build output. They hold the project's source lock while running, and cannot be cancelled.
- A recorded pass is reused only for an identical tree, commands and execution fingerprint. A check run from an agent's shell, whose `PATH` differs from yours, does not match; neither do two Dispatch versions. Plain directories, checkouts where Git converts file contents and trees holding an untracked nested repository get no record. A native run's own checks and its S0 checks do not use the memo.
  They do not run for a local-backend run that was not approved for local execution.
- `dispatch check`, `status`, `explain`, the finish summary and a native result's summary evaluate L0 and L1 only, fresh and never stored; integration checks run at accept, or on request with `dispatch check --merged`, which records the run but changes no verdict. `check`, finish and the native summary also print `At accept: …`, what accept would verify now, and a `Next` step driven by the verdict, the step accept's refusal also ends with: REFRESH and STOP never offer accept. When accept refused a result on the merged tree, they show that refusal for as long as the source is unchanged, and `refresh` passes its reason to the new agent. Once the source moves, they show the fresh L0 and L1 verdict until the next accept runs the checks again.
- Plain-directory sources cannot honor `.gitignore`; ignored build output counts as world change (the patch usually still applies).
- Nested repositories and submodules are not analysed.
- A source that moved since S0 does not stop a native run, including the continuation after a clarification answer: every attempt starts from the run's original snapshot, the mid-run watcher reports what the move means for the work, and the accept gate judges the result against the source as it is then. (Before 0.4.4 a continuation stopped with `source_drift` whenever the tree differed.)
- The mid-run watcher covers native runs and wrapped attach, and observes by default. Every `poll_secs` it builds the work-in-progress patch with a kept temporary Git index (taken with the trusted baseline repository, so ignored build output never counts; rebuilt only when the workspace changed) and evaluates again when either the source's signal or that patch changed. A change that landed before the agent touched the same code is therefore reported once the agent touches it.
- Agent time after invalid is wall-clock time from attempt timestamps; it is not cost, and it is only meaningful for a run whose watcher stored an invalid verdict during the attempt.
- Apply is not crash-atomic: a crash between `git apply` and the database update leaves patched source and an unapplied run (pre-existing).
- Interactions between Work are advisory. They exist only while the project is
  watched, and they are exact to the declaration only for Rust and Python;
  other files interact as whole files. A change to a body alone is never an
  interaction, even when behaviour its callers rely on changes. Referenced
  declarations bind by unique base name, so a wrong binding can report a use
  that is not one. Their precision on real repositories is not measured yet.
- Evidence is from fixtures and a small number of runs. False-refresh and false-continue rates on real repositories are not measured. What is claimed today, what is recorded during real use, and what would falsify the thesis are in [coherence-validation.md](coherence-validation.md).
