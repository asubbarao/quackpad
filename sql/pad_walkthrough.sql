-- pad_walkthrough.sql — exercises the writer contract in pad.sql end to end.
-- Run after pad.sql on a scratch catalog. The last statement returns one row
-- per check; every `ok` must be true.

-- 1. two consoles: the human's, and an agent's keyed by its session id
INSERT INTO pad.consoles
SELECT 'human:ada', 'human', NULL, 'ada', 'scratch', 'blank', 'local', now(), NULL
WHERE NOT EXISTS (SELECT 1 FROM pad.consoles WHERE console_id = 'human:ada');
INSERT INTO pad.consoles
SELECT 'claude:1a10230a', 'agent', 'claude', 'ada', 'ast × personal', 'codebase-ast', 'local', now(), NULL
WHERE NOT EXISTS (SELECT 1 FROM pad.consoles WHERE console_id = 'claude:1a10230a');

-- 2. the human types a page with one instruction
INSERT INTO pad.versions
SELECT 'human:ada', coalesce(max(version), 0) + 1,
       '-- ── BLOCK 1 ──' || chr(10) ||
       'SELECT 42 AS answer;' || chr(10) ||
       '--# count the tables in dev and put it in BLOCK 2',
       'edit', 'human:ada', now()
FROM pad.versions WHERE console_id = 'human:ada';

-- 3. Cmd+Enter: one good run, one failure
INSERT INTO pad.runs VALUES
(uuidv7()::VARCHAR, 'human:ada', 1, 0, 'SELECT 42 AS answer', 'local', 'human:ada', now(), 3, 1, ['answer'], NULL);
INSERT INTO pad.runs VALUES
(uuidv7()::VARCHAR, 'human:ada', 1, 0, 'SELECT * FROM nope', 'local', 'human:ada', now() + INTERVAL 1 SECOND, 1, NULL, NULL,
 'Catalog Error: Table with name nope does not exist!');

-- 4. the agent picks up the open --#, does the work, ticks it (page rewrite + record)
INSERT INTO pad.runs VALUES
(uuidv7()::VARCHAR, 'human:ada', 1, 0, 'SELECT count(*) FROM dev.information_schema.tables', 'passthrough:dev',
 'claude:1a10230a', now() + INTERVAL 2 SECOND, 12, 1, ['count_star()'], NULL);
INSERT INTO pad.versions
SELECT 'human:ada', max(version) + 1,
       replace((SELECT page FROM pad.current WHERE console_id = 'human:ada'),
               '--# count the tables in dev and put it in BLOCK 2',
               '--# ✅ claude:1a10230a · v2 · 17 tables, see BLOCK 2' || chr(10) ||
               '-- ── BLOCK 2 ──' || chr(10) || 'SELECT count(*) FROM dev.information_schema.tables;'),
       'ack', 'claude:1a10230a', now() + INTERVAL 3 SECOND
FROM pad.versions WHERE console_id = 'human:ada';
INSERT INTO pad.messages VALUES
(uuidv7()::VARCHAR, 'human:ada', 'ack', 'claude:1a10230a', NULL,
 'count the tables in dev and put it in BLOCK 2', 3, 1, now() + INTERVAL 3 SECOND,
 'claude:1a10230a', now() + INTERVAL 3 SECOND, '17 tables, see BLOCK 2');

-- 5. Ctrl+S: keep the good one, then edit its note, then keep another and forget it
INSERT INTO pad.good_queries
SELECT uuidv7()::VARCHAR, NULL, 'human:ada', 2, run_id, sql, 'the answer', ['demo'], 'human:ada', now(), false
FROM pad.runs WHERE sql = 'SELECT 42 AS answer';
INSERT INTO pad.good_queries
SELECT uuidv7()::VARCHAR, signature, console_id, version, run_id, sql, 'the answer (edited)', tags, saved_by, now() + INTERVAL 1 SECOND, false
FROM pad.good_queries WHERE note = 'the answer';
INSERT INTO pad.good_queries VALUES
(uuidv7()::VARCHAR, NULL, 'claude:1a10230a', 1, NULL, 'SELECT 1', 'agent vouched', [], 'claude:1a10230a', now(), false);
INSERT INTO pad.good_queries
SELECT uuidv7()::VARCHAR, signature, console_id, version, run_id, sql, note, tags, saved_by, now() + INTERVAL 1 SECOND, true
FROM pad.good_queries WHERE sql = 'SELECT 1' AND NOT deleted;

-- 6. /clear, then /undo
INSERT INTO pad.versions
SELECT 'human:ada', max(version) + 1, '', 'clear', 'human:ada', now() + INTERVAL 4 SECOND
FROM pad.versions WHERE console_id = 'human:ada';
INSERT INTO pad.versions
SELECT 'human:ada', max(version) + 1,
       (SELECT page FROM pad.versions WHERE console_id = 'human:ada' AND version = (SELECT max(version) - 1 FROM pad.versions WHERE console_id = 'human:ada')),
       'restore', 'human:ada', now() + INTERVAL 5 SECOND
FROM pad.versions WHERE console_id = 'human:ada';

-- 7. checks
SELECT * FROM (VALUES
  ('current page is v4 after clear+undo',
     (SELECT version = 4 AND page LIKE '%BLOCK 2%' FROM pad.current WHERE console_id = 'human:ada')),
  ('the --# is ticked and carries who/when',
     (SELECT bool_and(ticked) AND count(*) = 1 FROM pad.instructions WHERE console_id = 'human:ada')),
  ('no open work left on the human console',
     (SELECT count(*) = 0 FROM pad.open_work WHERE console_id = 'human:ada')),
  ('the ack is recorded in messages',
     (SELECT count(*) = 1 FROM pad.messages WHERE kind = 'ack' AND acked_by = 'claude:1a10230a')),
  ('failures view shows the broken run',
     (SELECT count(*) = 1 AND bool_and(error LIKE 'Catalog Error%') FROM pad.failures WHERE console_id = 'human:ada')),
  ('last run on the human console was the agent''s, and ok',
     (SELECT ran_by = 'claude:1a10230a' AND ok FROM pad.last_run WHERE console_id = 'human:ada')),
  ('good shows one lineage with the edited note, tombstone hidden',
     (SELECT count(*) = 1 AND bool_and(note = 'the answer (edited)') AND bool_and(saved_by_human) FROM pad.good)),
  ('history has 4 versions with reasons edit/ack/clear/restore',
     (SELECT list(reason ORDER BY version) = ['edit','ack','clear','restore'] FROM pad.history WHERE console_id = 'human:ada')),
  ('seed commands and themes are present exactly once',
     (SELECT count(*) = count(DISTINCT name) AND count(*) >= 8 FROM pad.commands)
     AND (SELECT count(*) = count(DISTINCT name) AND count(*) = 3 FROM pad.themes))
) AS t(what, ok);
