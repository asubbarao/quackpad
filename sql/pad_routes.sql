-- pad_routes.sql — the pad's writer contract as quackapi routes on the system duck.
--
-- Run after pad.sql in the same process (routes are instance-scoped; re-run on
-- restart, e.g. from ~/.duck/setup.sql). Every body field binds as $name and is
-- a prepared-statement parameter — nothing here builds SQL from a request.
-- Reads that need arbitrary SQL go through /sql (SELECT only, ndjson out).
-- Writes are one statement each and answer [{"Count":n}] (DuckLake tables do
-- not support RETURNING yet); read back through /pad/page, /pad/work, /sql.
-- Optional fields are declared with PARAM … DEFAULT NULL; leave them out of the
-- body rather than sending JSON null (null binds as the string 'null').

LOAD quackapi;

-- ── reads ─────────────────────────────────────────────────────────────────────

-- arbitrary SELECT; the executor the self-dispatch molecule posts to
CREATE OR REPLACE ROUTE sql POST '/sql' FORMAT ndjson AS
SELECT * FROM query($q);

-- the live page of one console
CREATE OR REPLACE ROUTE pad_page GET '/pad/page/:console' AS
SELECT console_id, kind, agent_type, title, theme, target, version, page, reason, saved_by, saved_at
FROM pad.current WHERE console_id = $console::VARCHAR;

-- what is waiting for an agent on a console: untick'd --# lines and unacked handoffs
CREATE OR REPLACE ROUTE pad_work GET '/pad/work/:console' AS
SELECT * FROM pad.open_work WHERE console_id = $console::VARCHAR ORDER BY line_no NULLS LAST;

-- failed runs, newest first — "did my query break"
CREATE OR REPLACE ROUTE pad_failures GET '/pad/failures/:console' AS
SELECT run_id, version, sql, target, ran_by, started_at, error
FROM pad.failures WHERE console_id = $console::VARCHAR;

-- versions of a page, for /history
CREATE OR REPLACE ROUTE pad_history GET '/pad/history/:console' AS
SELECT version, reason, saved_by, saved_at, chars, delta_chars
FROM pad.history WHERE console_id = $console::VARCHAR ORDER BY version DESC;

-- one old version, for /undo and for reading what an agent was looking at
CREATE OR REPLACE ROUTE pad_version GET '/pad/version/:console/:version' AS
SELECT console_id, version, page, reason, saved_by, saved_at
FROM pad.versions WHERE console_id = $console::VARCHAR AND version = $version::BIGINT;

-- the good queries, latest per lineage, tombstones hidden
CREATE OR REPLACE ROUTE pad_good GET '/pad/good' AS
SELECT signature, console_id, version, run_id, sql, note, tags, saved_by, saved_at, saved_by_human
FROM pad.good;

-- every open console: the tab strip (a console with no page yet is version NULL)
CREATE OR REPLACE ROUTE pad_consoles GET '/pad/consoles' AS
SELECT c.console_id, c.kind, c.agent_type, c.title, c.theme, c.target, cur.version, cur.saved_at
FROM pad.consoles c LEFT JOIN pad.current cur USING (console_id)
WHERE c.closed_at IS NULL ORDER BY coalesce(cur.saved_at, c.created_at) DESC;

-- ── writes ────────────────────────────────────────────────────────────────────

-- open a console; idempotent by console_id (0 rows back = it already existed)
CREATE OR REPLACE ROUTE pad_open POST '/pad/open' STATUS 201
  PARAM agent_type VARCHAR DEFAULT NULL PARAM theme VARCHAR DEFAULT NULL PARAM target VARCHAR DEFAULT 'local'
  AS
INSERT INTO pad.consoles
SELECT $console_id::VARCHAR, $kind::VARCHAR, $agent_type::VARCHAR, $owner::VARCHAR,
       $title::VARCHAR, $theme::VARCHAR, $target::VARCHAR, now(), NULL
WHERE NOT EXISTS (SELECT 1 FROM pad.consoles WHERE console_id = $console_id::VARCHAR);

-- save the page as the next version; reason: edit | clear | restore | agent | theme | ack
CREATE OR REPLACE ROUTE pad_save POST '/pad/save' STATUS 201 AS
INSERT INTO pad.versions
SELECT $console_id::VARCHAR, coalesce(max(version), 0) + 1, $page::VARCHAR,
       $reason::VARCHAR, $saved_by::VARCHAR, now()
FROM pad.versions WHERE console_id = $console_id::VARCHAR;

-- record one statement's run; error NULL = ok. This is how anyone learns a query failed.
CREATE OR REPLACE ROUTE pad_run POST '/pad/run' STATUS 201
  PARAM stmt_index INTEGER DEFAULT 0 PARAM target VARCHAR DEFAULT 'local' PARAM ms BIGINT DEFAULT NULL
  PARAM row_count BIGINT DEFAULT NULL PARAM columns VARCHAR DEFAULT NULL PARAM error VARCHAR DEFAULT NULL
  AS
INSERT INTO pad.runs
SELECT uuidv7()::VARCHAR, $console_id::VARCHAR, $version::BIGINT, $stmt_index::INTEGER,
       $sql::VARCHAR, $target::VARCHAR, $ran_by::VARCHAR, now(),
       $ms::BIGINT, $row_count::BIGINT, $columns::VARCHAR::JSON::VARCHAR[], $error::VARCHAR;

-- a message about a console: instruction | handoff | reply | ack
CREATE OR REPLACE ROUTE pad_message POST '/pad/message' STATUS 201
  PARAM to_who VARCHAR DEFAULT NULL PARAM line_no INTEGER DEFAULT NULL PARAM version BIGINT DEFAULT NULL PARAM ack_note VARCHAR DEFAULT NULL
  AS
INSERT INTO pad.messages
SELECT uuidv7()::VARCHAR, $console_id::VARCHAR, $kind::VARCHAR, $from_who::VARCHAR, $to_who::VARCHAR,
       $body::VARCHAR, $line_no::INTEGER, $version::BIGINT, now(),
       CASE WHEN $kind::VARCHAR = 'ack' THEN $from_who::VARCHAR END,
       CASE WHEN $kind::VARCHAR = 'ack' THEN now() END,
       $ack_note::VARCHAR;

-- tick an existing message (a handoff or an instruction row) as done
CREATE OR REPLACE ROUTE pad_ack POST '/pad/ack'
  PARAM ack_note VARCHAR DEFAULT NULL
  AS
UPDATE pad.messages
SET acked_by = $acked_by::VARCHAR, acked_at = now(), ack_note = $ack_note::VARCHAR
WHERE message_id = $message_id::VARCHAR AND acked_by IS NULL;

-- keep a good query. replaces = previous signature to edit; deleted = true to forget.
CREATE OR REPLACE ROUTE pad_good_save POST '/pad/good' STATUS 201
  PARAM replaces VARCHAR DEFAULT NULL PARAM run_id VARCHAR DEFAULT NULL PARAM tags VARCHAR DEFAULT '[]' PARAM deleted BOOLEAN DEFAULT false
  AS
INSERT INTO pad.good_queries
SELECT uuidv7()::VARCHAR, $replaces::VARCHAR, $console_id::VARCHAR, $version::BIGINT, $run_id::VARCHAR,
       $sql::VARCHAR, $note::VARCHAR, $tags::VARCHAR::JSON::VARCHAR[], $saved_by::VARCHAR, now(),
       $deleted::BOOLEAN;

-- close a tab (the rows stay)
CREATE OR REPLACE ROUTE pad_close POST '/pad/close' AS
UPDATE pad.consoles SET closed_at = now()
WHERE console_id = $console_id::VARCHAR AND closed_at IS NULL;

-- ── how to call them ──────────────────────────────────────────────────────────
-- From any duck (agent or app), JSON body fields bind as $name:
--   SELECT http_post('http://127.0.0.1:9497/pad/save', headers := MAP{'Content-Type':'application/json'},
--                    params := {'console_id':'claude:SESSION','page':'SELECT 1;','reason':'edit','saved_by':'claude:SESSION'});
-- or as a form, which is what the self-dispatch molecule already sends:
--   SELECT http_post_form('http://127.0.0.1:9497/pad/run', MAP{}, MAP{'console_id':'human:alok','version':'3','sql':'SELECT 1','ran_by':'human:alok','ms':'2','row_count':'1'});
-- From a shell:
--   curl -s -X POST localhost:9497/pad/open -H 'content-type: application/json' -d '{"console_id":"claude:SESSION","kind":"agent","agent_type":"claude","owner":"alok","title":"ast × personal","theme":"codebase-ast","target":"local"}'
-- Reads: GET /pad/page/<console>, /pad/work/<console>, /pad/failures/<console>, /pad/history/<console>, /pad/good, /pad/consoles;
--        POST /sql with q=<SELECT> for anything else.
