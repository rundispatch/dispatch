-- Edited files that changed, measured (0.6.1): how often the Work that
-- landed carried `file_changed`, a file without symbol support that it
-- edits and that changed underneath it, which the merged checks decided.
--
-- It only reads. Run it against a consistent copy of a Dispatch state
-- database, made while nothing lands:
--
--   sqlite3 <state>/dispatch.db ".backup copy.db"
--   sqlite3 copy.db < docs/queries/file-changed.sql
--
-- Every statement only reads. Do not add -readonly: the database uses a
-- write-ahead log, and a read-only connection fails when no process has the
-- database open, because it cannot create the log's shared-memory file.
--
-- Add `-header -column` for aligned output. Every row starts with its result
-- set's label. It starts from the Work the state holds as applied
-- (`runs.status`), each with its `result.applied`, which 0.6.1 commits with
-- the applied state in one transaction, and reads there:
--
-- - `gate.path`: how the Work was let land: `compatible`, `overridden`,
--   `batch`, or `legacy`, the fingerprint rules alone, which judge no fact;
-- - the verdict whose reasons are counted: `gate.overridden`, the REFRESH a
--   person overrode, which holds the analysis's reasons; else
--   `gate.validity`, a batch member's verdict on the source with the members
--   before it, or the verdict on a source that had not moved; else
--   `coherence`, the verdict on a source that had moved;
-- - `batch`: the batch the Work landed in, as one patch for all of its
--   members; a landing is that batch, or the Work alone;
-- - `trees.matches`: whether the source's working tree right after the
--   landing was the tree its patch makes of the one right before; NULL when
--   either was not seen, as for a plain directory.
--
-- A count's coverage:
-- - `exact`: the verdict holds every reason it found (fewer than 20);
-- - `lower_bound`: the verdict kept 20 reasons, its bound, so it may have
--   found more;
-- - `inapplicable`: `legacy`, which evaluated no fact;
-- - `unknown`: no `result.applied`, or one recorded before 0.6.1, which has
--   no `gate`.
-- A count that is not known is NULL, never 0. These are counts of how often
-- the reason appeared, not whether accepting it was wise, and no count, 0
-- included, says whether automatic application would have landed the Work.

-- 1. applied_reconciliation: every disagreement between the Work recorded
--    as applied and the `result.applied` events, each row with how many of
--    those the Work has:
--    - `missing_event`: applied, with no `result.applied`;
--    - `duplicate_events`: more than one `result.applied`;
--    - `orphan_event`: a `result.applied` on Work not applied;
--    - `batch_member_unrecorded`: a batch's `batch.landed` lists the Work,
--      and no `result.applied` of it names that batch;
--    - `batch_member_unlisted`: a `result.applied` names a batch whose
--      `batch.landed` does not list the Work, or that has none, as when the
--      recording stopped part way through a batch.
--    A member whose landing was never recorded at all is not in the database;
--    only Git shows it. No row when everything agrees.
WITH applied_events AS (
    SELECT run_id, COUNT(*) AS events
    FROM events
    WHERE event_type = 'result.applied'
    GROUP BY run_id
), landed AS (
    SELECT DISTINCT json_extract(event.payload_json, '$.batch') AS batch,
           member.value AS run_id
    FROM events AS event, json_each(event.payload_json, '$.members') AS member
    WHERE event.event_type = 'batch.landed'
), named AS (
    SELECT DISTINCT json_extract(payload_json, '$.batch') AS batch, run_id
    FROM events
    WHERE event_type = 'result.applied'
      AND json_extract(payload_json, '$.batch') IS NOT NULL
), problems AS (
    SELECT 'missing_event' AS problem, run.id AS run_id, NULL AS batch
    FROM runs AS run
    WHERE run.status = 'applied'
      AND NOT EXISTS (SELECT 1 FROM applied_events WHERE applied_events.run_id = run.id)
    UNION ALL
    SELECT 'duplicate_events', run_id, NULL FROM applied_events WHERE events > 1
    UNION ALL
    SELECT 'orphan_event', applied_events.run_id, NULL
    FROM applied_events
    LEFT JOIN runs AS run ON run.id = applied_events.run_id
    WHERE run.status IS NOT 'applied'
    UNION ALL
    SELECT 'batch_member_unrecorded', landed.run_id, landed.batch
    FROM landed
    WHERE NOT EXISTS (
        SELECT 1 FROM named WHERE named.batch = landed.batch AND named.run_id = landed.run_id
    )
    UNION ALL
    SELECT 'batch_member_unlisted', named.run_id, named.batch
    FROM named
    WHERE NOT EXISTS (
        SELECT 1 FROM landed WHERE landed.batch = named.batch AND landed.run_id = named.run_id
    )
)
SELECT 'applied_reconciliation' AS result_set, problem, problems.run_id, batch,
       COALESCE(applied_events.events, 0) AS applied_events
FROM problems
LEFT JOIN applied_events ON applied_events.run_id = problems.run_id
ORDER BY problem, problems.run_id, batch;

-- 2. file_changed_by_work: one row per applied Work, a count of 0 included:
--    its landing, who applied it (`human` or `auto_apply`, which says what
--    path recorded it, not who typed a command), its gate's path, how many
--    `file_changed` reasons its verdict holds, their coverage, the verdict
--    they were counted in, and whether the source's tree matched after the
--    landing. A Work with several `result.applied` is read from its first.
WITH first AS (
    SELECT run_id, MIN(id) AS id
    FROM events
    WHERE event_type = 'result.applied'
    GROUP BY run_id
), landed AS (
    SELECT DISTINCT json_extract(event.payload_json, '$.batch') AS batch,
           member.value AS run_id
    FROM events AS event, json_each(event.payload_json, '$.members') AS member
    WHERE event.event_type = 'batch.landed'
), work AS (
    SELECT run.id AS run_id, event.payload_json AS payload,
           COALESCE(json_extract(event.payload_json, '$.batch'),
                    (SELECT batch FROM landed WHERE landed.run_id = run.id),
                    run.id) AS landing,
           COALESCE(json_extract(event.payload_json, '$.outcome.applied_by'),
                    json_extract(run.outcome_json, '$.applied_by')) AS applied_by,
           json_extract(event.payload_json, '$.gate.path') AS path,
           CASE
               WHEN json_type(event.payload_json, '$.gate') IS NOT 'object'
                    OR json_extract(event.payload_json, '$.gate.path') = 'legacy' THEN NULL
               WHEN json_type(event.payload_json, '$.gate.overridden') = 'object'
                   THEN '$.gate.overridden'
               WHEN json_type(event.payload_json, '$.gate.validity') = 'object'
                   THEN '$.gate.validity'
               WHEN json_type(event.payload_json, '$.coherence') = 'object'
                   THEN '$.coherence'
           END AS reasons_from,
           json_extract(event.payload_json, '$.trees.matches') AS trees_match
    FROM runs AS run
    LEFT JOIN first ON first.run_id = run.id
    LEFT JOIN events AS event ON event.id = first.id
    WHERE run.status = 'applied'
), counted AS (
    SELECT work.*,
           CASE
               WHEN path = 'legacy' THEN 'inapplicable'
               WHEN reasons_from IS NULL THEN 'unknown'
               WHEN json_array_length(payload, reasons_from || '.reasons') >= 20
                   THEN 'lower_bound'
               ELSE 'exact'
           END AS coverage,
           CASE WHEN reasons_from IS NOT NULL THEN (
               SELECT COUNT(*) FROM json_each(payload, reasons_from || '.reasons')
               WHERE json_extract(value, '$.code') = 'file_changed'
           ) END AS file_changed
    FROM work
)
SELECT 'file_changed_by_work' AS result_set, run_id, landing, applied_by, path,
       file_changed, coverage, reasons_from, trees_match
FROM counted
ORDER BY landing, run_id;

-- 3. file_changed_by_landing: one row per landing, the Work alone or a
--    batch with the members that landed in it, each member's reasons counted
--    once, even when two members name the same path: how many Works landed,
--    how many carried a `file_changed`, how many reasons in all (NULL unless
--    every member's count is known), the least certain member's coverage,
--    the digest of the patch that was applied, and whether the source's tree
--    matched after it (0 when any member's did not).
WITH first AS (
    SELECT run_id, MIN(id) AS id
    FROM events
    WHERE event_type = 'result.applied'
    GROUP BY run_id
), landed AS (
    SELECT DISTINCT json_extract(event.payload_json, '$.batch') AS batch,
           member.value AS run_id
    FROM events AS event, json_each(event.payload_json, '$.members') AS member
    WHERE event.event_type = 'batch.landed'
), work AS (
    SELECT run.id AS run_id, event.payload_json AS payload,
           json_extract(event.payload_json, '$.batch') AS batch,
           COALESCE(json_extract(event.payload_json, '$.batch'),
                    (SELECT batch FROM landed WHERE landed.run_id = run.id),
                    run.id) AS landing,
           json_extract(event.payload_json, '$.gate.path') AS path,
           CASE
               WHEN json_type(event.payload_json, '$.gate') IS NOT 'object'
                    OR json_extract(event.payload_json, '$.gate.path') = 'legacy' THEN NULL
               WHEN json_type(event.payload_json, '$.gate.overridden') = 'object'
                   THEN '$.gate.overridden'
               WHEN json_type(event.payload_json, '$.gate.validity') = 'object'
                   THEN '$.gate.validity'
               WHEN json_type(event.payload_json, '$.coherence') = 'object'
                   THEN '$.coherence'
           END AS reasons_from,
           json_extract(event.payload_json, '$.trees.matches') AS trees_match
    FROM runs AS run
    LEFT JOIN first ON first.run_id = run.id
    LEFT JOIN events AS event ON event.id = first.id
    WHERE run.status = 'applied'
), counted AS (
    SELECT work.*,
           CASE
               WHEN path = 'legacy' THEN 2
               WHEN reasons_from IS NULL THEN 3
               WHEN json_array_length(payload, reasons_from || '.reasons') >= 20 THEN 1
               ELSE 0
           END AS uncertainty,
           CASE WHEN reasons_from IS NOT NULL THEN (
               SELECT COUNT(*) FROM json_each(payload, reasons_from || '.reasons')
               WHERE json_extract(value, '$.code') = 'file_changed'
           ) END AS file_changed
    FROM work
)
SELECT 'file_changed_by_landing' AS result_set, landing,
       CASE WHEN landing IN (SELECT run_id FROM counted) THEN 'single' ELSE 'batch' END
           AS kind,
       COUNT(*) AS works,
       SUM(COALESCE(file_changed, 0) > 0) AS works_with_hit,
       CASE WHEN MAX(uncertainty) <= 1 THEN SUM(file_changed) END AS file_changed,
       CASE MAX(uncertainty)
           WHEN 0 THEN 'exact' WHEN 1 THEN 'lower_bound'
           WHEN 2 THEN 'inapplicable' ELSE 'unknown'
       END AS coverage,
       MAX(COALESCE(json_extract(payload, '$.landed_digest'),
                    json_extract(payload, '$.delta_digest'))) AS patch_digest,
       MIN(trees_match) AS trees_match
FROM counted
GROUP BY landing
ORDER BY landing;

-- 4. file_changed_totals: one row, zeros included: the Works landed and the
--    landings they made, the landings with any `file_changed` seen, the
--    landings by coverage, and those whose tree after differed from what its
--    patch makes, or was not seen.
WITH first AS (
    SELECT run_id, MIN(id) AS id
    FROM events
    WHERE event_type = 'result.applied'
    GROUP BY run_id
), landed AS (
    SELECT DISTINCT json_extract(event.payload_json, '$.batch') AS batch,
           member.value AS run_id
    FROM events AS event, json_each(event.payload_json, '$.members') AS member
    WHERE event.event_type = 'batch.landed'
), work AS (
    SELECT run.id AS run_id, event.payload_json AS payload,
           COALESCE(json_extract(event.payload_json, '$.batch'),
                    (SELECT batch FROM landed WHERE landed.run_id = run.id),
                    run.id) AS landing,
           json_extract(event.payload_json, '$.gate.path') AS path,
           CASE
               WHEN json_type(event.payload_json, '$.gate') IS NOT 'object'
                    OR json_extract(event.payload_json, '$.gate.path') = 'legacy' THEN NULL
               WHEN json_type(event.payload_json, '$.gate.overridden') = 'object'
                   THEN '$.gate.overridden'
               WHEN json_type(event.payload_json, '$.gate.validity') = 'object'
                   THEN '$.gate.validity'
               WHEN json_type(event.payload_json, '$.coherence') = 'object'
                   THEN '$.coherence'
           END AS reasons_from,
           json_extract(event.payload_json, '$.trees.matches') AS trees_match
    FROM runs AS run
    LEFT JOIN first ON first.run_id = run.id
    LEFT JOIN events AS event ON event.id = first.id
    WHERE run.status = 'applied'
), landings AS (
    SELECT landing, COUNT(*) AS works,
           MAX(CASE
               WHEN path = 'legacy' THEN 2
               WHEN reasons_from IS NULL THEN 3
               WHEN json_array_length(payload, reasons_from || '.reasons') >= 20 THEN 1
               ELSE 0
           END) AS uncertainty,
           MAX(CASE WHEN reasons_from IS NOT NULL THEN (
               SELECT COUNT(*) FROM json_each(payload, reasons_from || '.reasons')
               WHERE json_extract(value, '$.code') = 'file_changed'
           ) END) > 0 AS hit,
           MIN(trees_match) AS trees_match
    FROM work
    GROUP BY landing
)
SELECT 'file_changed_totals' AS result_set,
       COALESCE(SUM(works), 0) AS landed_works,
       COUNT(*) AS landings,
       COALESCE(SUM(COALESCE(hit, 0)), 0) AS landings_with_hit,
       COALESCE(SUM(uncertainty = 0), 0) AS exact,
       COALESCE(SUM(uncertainty = 1), 0) AS lower_bound,
       COALESCE(SUM(uncertainty = 2), 0) AS inapplicable,
       COALESCE(SUM(uncertainty = 3), 0) AS unknown,
       COALESCE(SUM(trees_match = 0), 0) AS trees_differ,
       COALESCE(SUM(trees_match IS NULL), 0) AS trees_unseen
FROM landings;
