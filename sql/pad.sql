-- pad.sql — the pad's state. Small on purpose.
--
-- The pad opens a folder and puts every .sql file in it in a tab, like an IDE.
-- The file on disk is the page. Editing a tab edits the file; saving writes it.
-- There is no page table, no version table, no comment table: a comment is you
-- typing `--` in the file, and the history is whatever your VCS already does.
--
-- What a file cannot hold, and so lives here:
--   files  what is in the open folder right now — a view, not a copy
--   tabs   which of them are open, in what order, cursor where
--   runs   what was executed, from which file and lines, and what broke
--   good   statements worth keeping, with the run that proved them
--
-- Opening a folder is one statement: CREATE OR REPLACE VIEW pad.files (below).
-- Everything else — the app, and every agent reading over duckdb_mcp — points at
-- pad.files and follows you to whatever folder you have open.

INSTALL ducklake; LOAD ducklake;
ATTACH IF NOT EXISTS 'ducklake:~/.duck/pad.ducklake' AS pad (DATA_PATH '~/.duck/pad_data/');

BEGIN;
CALL ducklake_set_commit_message('pad', 'system', 'pad.sql replay');

-- ── tables ───────────────────────────────────────────────────────────────────
-- DuckLake: no PRIMARY KEY, no DEFAULT. Keys are uuidv7(); writers write now().

CREATE TABLE IF NOT EXISTS pad.tabs (
    path        VARCHAR,     -- absolute path of the open file
    folder      VARCHAR,     -- the folder it was opened from
    position    INTEGER,     -- left to right in the strip
    cursor_line INTEGER,     -- where you were, so reopening puts you back
    cursor_col  INTEGER,
    pinned      BOOLEAN,     -- survives "close others"
    opened_at   TIMESTAMPTZ,
    closed_at   TIMESTAMPTZ  -- NULL while open
);

CREATE TABLE IF NOT EXISTS pad.runs (
    run_id      VARCHAR,     -- uuidv7()
    path        VARCHAR,     -- the file it came from; NULL for a scratch statement
    line_from   INTEGER,     -- where in the file, so a failure points at a line
    line_to     INTEGER,
    sql         VARCHAR,     -- exactly what was sent
    target      VARCHAR,     -- 'local' | quack db name | 'passthrough:<db>'
    ran_by      VARCHAR,     -- 'human:alok' | 'claude:<session>'
    started_at  TIMESTAMPTZ,
    ms          BIGINT,
    row_count   BIGINT,      -- NULL on error
    columns     VARCHAR[],   -- names, so a reader knows what came back without re-running
    error       VARCHAR      -- NULL = success. This is how anyone learns a query failed.
);

CREATE TABLE IF NOT EXISTS pad.good_queries (
    signature   VARCHAR,     -- uuidv7(); a new one per edit or tombstone
    replaces    VARCHAR,     -- previous signature in this lineage, NULL for a first save
    path        VARCHAR,     -- the file it was cut from
    run_id      VARCHAR,     -- the run that proved it (NULL if saved unrun)
    sql         VARCHAR,
    note        VARCHAR,     -- why it is good
    tags        VARCHAR[],
    saved_by    VARCHAR,
    saved_at    TIMESTAMPTZ,
    deleted     BOOLEAN      -- soft delete = a new row with deleted = true
);

-- ── the open folder ──────────────────────────────────────────────────────────
-- Placeholder until a folder is opened. Opening one re-runs exactly this
-- statement with the path substituted, and nothing downstream changes:
--
--   CREATE OR REPLACE VIEW pad.files AS
--   SELECT filename AS path, content, size, last_modified
--   FROM read_text('/Users/alok/sql/**/*.sql');
--
-- read_text globs at query time, so the view is never stale: a file someone else
-- writes into the folder shows up on the next SELECT.
CREATE OR REPLACE VIEW pad.files AS
SELECT NULL::VARCHAR AS path, NULL::VARCHAR AS content,
       NULL::BIGINT AS size, NULL::TIMESTAMP AS last_modified
WHERE false;

-- ── views ────────────────────────────────────────────────────────────────────

-- The tab strip: open files, in order, with what is known about each.
CREATE OR REPLACE VIEW pad.open AS
SELECT t.path, t.folder, t.position, t.cursor_line, t.cursor_col, t.pinned,
       f.size, f.last_modified,
       regexp_extract(t.path, '[^/]+$') AS name,
       f.path IS NULL AS missing        -- open tab whose file is gone from disk
FROM pad.tabs t LEFT JOIN pad.files f USING (path)
WHERE t.closed_at IS NULL;

-- The last run per file, and its verdict.
CREATE OR REPLACE VIEW pad.last_run AS
SELECT path, run_id, line_from, line_to, sql, target, ran_by, started_at, ms,
       row_count, columns, error, error IS NULL AS ok
FROM pad.runs
QUALIFY started_at = max(started_at) OVER (PARTITION BY path);

-- Runs that failed, newest first: the file, the lines, the message.
CREATE OR REPLACE VIEW pad.failures AS
SELECT path, line_from, line_to, run_id, sql, target, ran_by, started_at, error
FROM pad.runs WHERE error IS NOT NULL
ORDER BY started_at DESC;

-- Per file: has anything in it ever run, and did it work. The answer to
-- "how much of this folder is actually exercised" without opening a thing.
CREATE OR REPLACE VIEW pad.file_runs AS
SELECT f.path, f.size, f.last_modified,
       count(r.run_id) AS runs,
       count(*) FILTER (r.error IS NOT NULL) AS failed,
       max(r.started_at) AS last_run_at,
       arg_max(r.error, r.started_at) FILTER (r.error IS NOT NULL) AS last_error
FROM pad.files f LEFT JOIN pad.runs r USING (path)
GROUP BY ALL;

-- Good queries, one row per lineage (latest signature wins), tombstones hidden.
CREATE OR REPLACE VIEW pad.good AS
WITH latest AS (
    SELECT * FROM pad.good_queries g
    WHERE NOT EXISTS (SELECT 1 FROM pad.good_queries n WHERE n.replaces = g.signature)
)
SELECT signature, path, run_id, sql, note, tags, saved_by, saved_at,
       starts_with(saved_by, 'human:') AS saved_by_human
FROM latest
WHERE NOT coalesce(deleted, false)
ORDER BY saved_at DESC;

COMMIT;

-- ── writer contract ──────────────────────────────────────────────────────────
-- The complete statements. There is no route layer; the app sends these, and an
-- agent sends them over duckdb_mcp (pad_mcp.sql publishes the read side).
--
-- open a folder — the only statement that changes what the pad is looking at:
--   CREATE OR REPLACE VIEW pad.files AS
--   SELECT filename AS path, content, size, last_modified
--   FROM read_text('FOLDER/**/*.sql');
--
-- open a tab (idempotent by path; reopening a closed one takes a new position):
--   INSERT INTO pad.tabs
--   SELECT 'FOLDER/serve.sql', 'FOLDER',
--          (SELECT coalesce(max(position), 0) + 1 FROM pad.tabs WHERE closed_at IS NULL),
--          1, 1, false, now(), NULL
--   WHERE NOT EXISTS (SELECT 1 FROM pad.tabs WHERE path = 'FOLDER/serve.sql' AND closed_at IS NULL);
--
-- move the cursor / close a tab:
--   UPDATE pad.tabs SET cursor_line = 42, cursor_col = 7 WHERE path = '…' AND closed_at IS NULL;
--   UPDATE pad.tabs SET closed_at = now() WHERE path = '…' AND closed_at IS NULL;
--
-- record a run (every Cmd+Enter; line_from/line_to are where in the file it came
-- from, so a failure highlights the statement rather than the file):
--   INSERT INTO pad.runs VALUES
--   (uuidv7()::VARCHAR, 'FOLDER/serve.sql', 48, 52, 'SELECT …', 'local', 'human:alok',
--    now(), 42, 17, ['a','b'], NULL);
--
-- keep a statement:
--   INSERT INTO pad.good_queries VALUES
--   (uuidv7()::VARCHAR, NULL, 'FOLDER/serve.sql', 'RUN_ID', 'SELECT …',
--    'why it is good', ['ducklake'], 'human:alok', now(), false);
-- edit its note:  same INSERT with replaces = the old signature.
-- forget it:      same INSERT with replaces = the old signature, deleted = true.
--
-- Saving a file is not in this list. It is a write to disk, and nothing here
-- mirrors it: pad.files reads the folder, so the next SELECT already sees it.
--
-- One logical operation = one transaction = one snapshot, signed:
--   BEGIN; CALL ducklake_set_commit_message('pad', 'human:alok', 'ran serve.sql'); …; COMMIT;
-- Snapshots are never expired; pad_maintain.sql flushes and merges on a schedule.
--
-- DATA_PATH is read on the first ATTACH and stored in the catalog; later
-- ATTACHes must match it or omit it. '~' is expanded by DuckDB.
