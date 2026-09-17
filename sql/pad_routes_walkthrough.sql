-- pad_routes_walkthrough.sql — the pad_walkthrough story, but every write goes
-- over HTTP through pad_routes.sql on this same process (self-dispatch).
-- Expects pad.sql + pad_routes.sql already run here and a server on $PORT
-- (the harness substitutes 29330). Ends with the same nine checks plus route ones.

LOAD http_client; LOAD json;
CREATE OR REPLACE MACRO post(path, body) AS
  http_post('http://127.0.0.1:29330' || path, headers := MAP{'Content-Type': 'application/json'}, params := body);
CREATE OR REPLACE MACRO get(path) AS http_get('http://127.0.0.1:29330' || path);
CREATE OR REPLACE MACRO body(r) AS (r->>'body')::JSON;

-- 1. two consoles
SELECT post('/pad/open', {'console_id':'human:alok','kind':'human','owner':'alok','title':'scratch','theme':'blank','target':'local'})->>'status' AS s1,
       post('/pad/open', {'console_id':'claude:1a10230a','kind':'agent','agent_type':'claude','owner':'alok','title':'ast × personal','theme':'codebase-ast','target':'local'})->>'status' AS s2,
       post('/pad/open', {'console_id':'human:alok','kind':'human','owner':'alok','title':'dup','theme':'blank','target':'local'})->>'body' AS dup_is_empty;

-- 2. the human types a page with one instruction
SELECT body(post('/pad/save', {'console_id':'human:alok','page': '-- ── BLOCK 1 ──' || chr(10) || 'SELECT 42 AS answer;' || chr(10) || '--# count the tables in dev and put it in BLOCK 2', 'reason':'edit','saved_by':'human:alok'})) AS v1;

-- 3. one good run, one failure
SELECT body(post('/pad/run', {'console_id':'human:alok','version':1,'sql':'SELECT 42 AS answer','ran_by':'human:alok','ms':3,'row_count':1,'columns':'["answer"]'})) AS ok_run;
SELECT body(post('/pad/run', {'console_id':'human:alok','version':1,'sql':'SELECT * FROM nope','ran_by':'human:alok','ms':1,'error':'Catalog Error: Table with name nope does not exist!'})) AS bad_run;

-- 4. the agent reads the open work, runs, ticks (page rewrite + record)
SELECT body(get('/pad/work/human:alok')) AS open_work_before;
SELECT body(post('/pad/run', {'console_id':'human:alok','version':1,'sql':'SELECT count(*) FROM dev.information_schema.tables','target':'passthrough:dev','ran_by':'claude:1a10230a','ms':12,'row_count':1,'columns':'["count_star()"]'})) AS agent_run;
SELECT body(post('/pad/save', {'console_id':'human:alok',
  'page': replace((SELECT page FROM pad.current WHERE console_id = 'human:alok'),
                  '--# count the tables in dev and put it in BLOCK 2',
                  '--# ✅ claude:1a10230a · v2 · 17 tables, see BLOCK 2' || chr(10) || '-- ── BLOCK 2 ──' || chr(10) || 'SELECT count(*) FROM dev.information_schema.tables;'),
  'reason':'ack','saved_by':'claude:1a10230a'})) AS v2;
SELECT body(post('/pad/message', {'console_id':'human:alok','kind':'ack','from_who':'claude:1a10230a','body':'count the tables in dev and put it in BLOCK 2','line_no':3,'version':1,'ack_note':'17 tables, see BLOCK 2'})) AS ack;

-- 4b. a handoff (Ctrl+X) and its tick through /pad/ack
SELECT body(post('/pad/message', {'console_id':'claude:1a10230a','kind':'handoff','from_who':'human:alok','to_who':'claude:1a10230a','body':'SELECT 1 -- look at this','version':2})) AS handoff;
SELECT body(post('/pad/ack', {'message_id': (SELECT message_id FROM pad.messages WHERE kind='handoff'), 'acked_by':'claude:1a10230a','ack_note':'looked'})) AS handoff_ack;

-- 5. Ctrl+S: keep, edit note, keep another, forget it
SELECT body(post('/pad/good', {'console_id':'human:alok','version':2,'run_id':(SELECT run_id FROM pad.runs WHERE sql='SELECT 42 AS answer'),'sql':'SELECT 42 AS answer','note':'the answer','tags':'["demo"]','saved_by':'human:alok'})) AS g1;
SELECT body(post('/pad/good', {'replaces':(SELECT signature FROM pad.good_queries WHERE note='the answer'),'console_id':'human:alok','version':2,'sql':'SELECT 42 AS answer','note':'the answer (edited)','tags':'["demo"]','saved_by':'human:alok'})) AS g2;
SELECT body(post('/pad/good', {'console_id':'claude:1a10230a','version':1,'sql':'SELECT 1','note':'agent vouched','saved_by':'claude:1a10230a'})) AS g3;
SELECT body(post('/pad/good', {'replaces':(SELECT signature FROM pad.good_queries WHERE sql='SELECT 1' AND NOT deleted),'console_id':'claude:1a10230a','version':1,'sql':'SELECT 1','note':'agent vouched','saved_by':'claude:1a10230a','deleted':true})) AS g4;

-- 6. /clear then /undo, both through routes
SELECT body(post('/pad/save', {'console_id':'human:alok','page':'','reason':'clear','saved_by':'human:alok'})) AS v3;
SELECT body(post('/pad/save', {'console_id':'human:alok','page': (body(get('/pad/version/human:alok/2'))[0]->>'page'),'reason':'restore','saved_by':'human:alok'})) AS v4;

-- 7. reads through routes
SELECT body(get('/pad/page/human:alok'))[0]->>'version' AS page_version;
SELECT json_array_length(body(get('/pad/failures/human:alok'))) AS failures;
SELECT json_array_length(body(get('/pad/good'))) AS good;
SELECT json_array_length(body(get('/pad/consoles'))) AS consoles;
SELECT (post('/sql', {'q':'SELECT count(*) AS n FROM pad.runs'})->>'body') AS via_sql;

-- 8. checks
SELECT * FROM (VALUES
  ('current page is v4 after clear+undo',
     (SELECT version = 4 AND page LIKE '%BLOCK 2%' FROM pad.current WHERE console_id = 'human:alok')),
  ('the --# is ticked and carries who/when',
     (SELECT bool_and(ticked) AND count(*) = 1 FROM pad.instructions WHERE console_id = 'human:alok')),
  ('no open work left anywhere',
     (SELECT count(*) = 0 FROM pad.open_work)),
  ('the ack and the handoff tick are recorded',
     (SELECT count(*) = 2 FROM pad.messages WHERE acked_by = 'claude:1a10230a')),
  ('failures view shows the broken run',
     (SELECT count(*) = 1 AND bool_and(error LIKE 'Catalog Error%') FROM pad.failures WHERE console_id = 'human:alok')),
  ('last run on the human console was the agent''s, and ok',
     (SELECT ran_by = 'claude:1a10230a' AND ok FROM pad.last_run WHERE console_id = 'human:alok')),
  ('good shows one lineage with the edited note, tombstone hidden',
     (SELECT count(*) = 1 AND bool_and(note = 'the answer (edited)') AND bool_and(saved_by_human) FROM pad.good)),
  ('history has 4 versions with reasons edit/ack/clear/restore',
     (SELECT list(reason ORDER BY version) = ['edit','ack','clear','restore'] FROM pad.history WHERE console_id = 'human:alok')),
  ('opening a console twice inserts once',
     (SELECT count(*) = 1 FROM pad.consoles WHERE console_id = 'human:alok')),
  ('the tab strip lists both consoles, one without a page',
     (SELECT json_array_length(body(get('/pad/consoles'))) = 2))
) AS t(what, ok);
