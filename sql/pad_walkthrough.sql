-- pad_walkthrough.sql — open a folder, open tabs, run things, keep one.
-- Run after pad.sql. The last statement returns one row per check; every `ok`
-- must be true.
--
-- @verified: 2026-09-17, duckdb 1.5.5, every check below true against a scratch
-- folder (/tmp/padf: serve.sql, sub/bundle.sql). The ducklake_snapshots check is
-- the one that needs a real DuckLake catalog rather than a plain schema.
--
-- The point of this file: the folder is the state. Nothing copies a file into a
-- table, nothing versions a page, and a file that appears on disk shows up on
-- the next SELECT with nothing re-run.

-- 1. open a folder. The only statement that changes what the pad is looking at.
CREATE OR REPLACE VIEW pad.files AS
SELECT filename AS path, content, size, last_modified
FROM read_text('/tmp/padf/**/*.sql');

-- 2. open a tab per file, in path order, idempotent
INSERT INTO pad.tabs
SELECT f.path, '/tmp/padf',
       row_number() OVER (ORDER BY f.path)
         + (SELECT coalesce(max(position), 0) FROM pad.tabs WHERE closed_at IS NULL),
       1, 1, false, now(), NULL
FROM pad.files f
WHERE NOT EXISTS (SELECT 1 FROM pad.tabs t WHERE t.path = f.path AND t.closed_at IS NULL);

-- 3. a tab whose file is not there: left open, and flagged, never quietly dropped
INSERT INTO pad.tabs VALUES
('/tmp/padf/ghost.sql', '/tmp/padf', 99, 1, 1, false, now(), NULL);

-- 4. the cursor moves; closing a tab is one UPDATE and touches no file
UPDATE pad.tabs SET cursor_line = 2, cursor_col = 41
WHERE path = '/tmp/padf/serve.sql' AND closed_at IS NULL;

-- 5. Cmd+Enter three times: two statements out of serve.sql, one of which breaks,
--    and one an agent ran out of another file in the same folder
INSERT INTO pad.runs VALUES
(uuidv7()::VARCHAR, '/tmp/padf/serve.sql', 2, 2,
 'SELECT quack_serve(''quack:0.0.0.0:9494'', token := getenv(''QUACK_TOKEN''))',
 'local', 'human:alok', now(), 12, 1, ['listen_url'], NULL);
INSERT INTO pad.runs VALUES
(uuidv7()::VARCHAR, '/tmp/padf/serve.sql', 3, 3,
 'SET GLOBAL lock_configuration = true', 'local', 'human:alok', now() + INTERVAL 1 SECOND,
 1, NULL, NULL, 'Invalid Input Error: Cannot change configuration option after it was locked');
INSERT INTO pad.runs VALUES
(uuidv7()::VARCHAR, '/tmp/padf/sub/bundle.sql', 3, 3,
 'SELECT 1', 'local', 'claude:1a10230a', now() + INTERVAL 2 SECOND, 1, 1, ['1'], NULL);

-- 6. Ctrl+S on the one that worked, then edit its note
INSERT INTO pad.good_queries
SELECT uuidv7()::VARCHAR, NULL, path, run_id, sql, 'the rw door', ['quack'],
       'human:alok', now(), false
FROM pad.runs WHERE sql LIKE '%quack_serve%';
INSERT INTO pad.good_queries
SELECT uuidv7()::VARCHAR, signature, path, run_id, sql, 'the rw door — token from the env', tags,
       saved_by, now() + INTERVAL 1 SECOND, false
FROM pad.good_queries WHERE note = 'the rw door';

-- 7. checks
SELECT * FROM (VALUES
  ('the open folder has both files, and the nested one is found',
     (SELECT count(*) = 2 AND bool_or(path LIKE '%/sub/bundle.sql') FROM pad.files)),
  ('three tabs open, one of them pointing at a file that is not there',
     (SELECT count(*) = 3 AND count(*) FILTER (missing) = 1 FROM pad.open)),
  ('the tab strip is in order and names files, not paths',
     (SELECT list(name ORDER BY position) = ['serve.sql','bundle.sql','ghost.sql'] FROM pad.open)),
  ('the cursor was kept',
     (SELECT cursor_line = 2 AND cursor_col = 41 FROM pad.open WHERE name = 'serve.sql')),
  ('the failure points at a file and a line, not at a page',
     (SELECT count(*) = 1 AND bool_and(path LIKE '%serve.sql' AND line_from = 3) FROM pad.failures)),
  ('coverage: serve.sql ran twice and failed once, bundle.sql ran once and did not',
     (SELECT runs = 2 AND failed = 1 FROM pad.file_runs WHERE path LIKE '%serve.sql')
     AND (SELECT runs = 1 AND failed = 0 FROM pad.file_runs WHERE path LIKE '%bundle.sql')),
  ('the agent''s run is in the same history as the human''s',
     (SELECT count(DISTINCT ran_by) = 2 FROM pad.runs)),
  ('the last run per file is the latest one, with its verdict',
     (SELECT NOT ok FROM pad.last_run WHERE path LIKE '%serve.sql')
     AND (SELECT ok FROM pad.last_run WHERE path LIKE '%bundle.sql')),
  ('good shows one lineage with the edited note, and the run that proved it',
     (SELECT count(*) = 1 AND bool_and(note LIKE '%from the env') AND bool_and(run_id IS NOT NULL)
        FROM pad.good)),
  ('the replay is one snapshot, signed',
     (SELECT count(*) >= 1 FROM ducklake_snapshots('pad')
       WHERE author = 'system' AND commit_message = 'pad.sql replay'))
) AS t(what, ok);

-- 8. and the thing the whole shape is for: write a file into the folder from
--    anywhere — an agent, an editor, git — and it is there on the next SELECT,
--    with nothing re-published and no tab to refresh.
--      $ echo 'SELECT 42;' > /tmp/padf/new.sql
--      SELECT count(*) FROM pad.files;   -- 2 before, 3 after
