-- pad.sql — the Quackpad canvas as DuckLake tables on the system duck.
--
-- Run once on the system duck (the process that owns :9494 / :9497), e.g. from
-- ~/.duck/setup.sql. Every statement is idempotent; run it again after edits.
-- Nothing here is a scalar macro and nothing needs SET VARIABLE or .read:
-- writers send the complete INSERT/UPDATE bodies shown at the bottom.
--
-- One catalog, one story: a console is a tab, a version is the page at one
-- moment, a run is one Cmd+Enter, a message is a --# or a reply, a good query
-- is one you (or an agent) decided to keep. DuckLake snapshots give time travel
-- for free: "the page before /clear" is a query, never a recovery.

INSTALL ducklake; LOAD ducklake;
ATTACH IF NOT EXISTS 'ducklake:~/.duck/pad.ducklake' AS pad (DATA_PATH '~/.duck/pad_data/');

-- Snapshots: DuckLake makes one per transaction, so the whole replay is ONE
-- transaction with an author and a message — one snapshot, not one per
-- statement. Every writer below does the same: one logical pad operation =
-- one transaction = one snapshot. Small writes are inlined into the catalog
-- (ducklake_default_data_inlining_row_limit); pad_maintain.sql flushes and
-- merges on a schedule. Snapshots are never expired: they are the audit log.
BEGIN;
CALL ducklake_set_commit_message('pad', 'system', 'pad.sql replay');

-- ── tables ───────────────────────────────────────────────────────────────────
-- DuckLake: no PRIMARY KEY / DEFAULT, so keys are uuidv7() and timestamps are
-- written explicitly by every writer. Ids are VARCHAR so they can carry a
-- prefix that says who minted them ('claude:<session>', 'human:alok').

CREATE TABLE IF NOT EXISTS pad.consoles (
    console_id  VARCHAR,     -- 'human:alok' | 'claude:1a10230a-…' (read_conversations().session_id)
    kind        VARCHAR,     -- 'human' | 'agent'
    agent_type  VARCHAR,     -- 'claude' | 'codex' | … | NULL for a human
    owner       VARCHAR,     -- who opened it
    title       VARCHAR,     -- tab label
    theme       VARCHAR,     -- pad.themes.name or NULL for blank
    target      VARCHAR,     -- default run target: 'local' | a quack db name
    created_at  TIMESTAMPTZ,
    closed_at   TIMESTAMPTZ  -- NULL while the tab is open
);

CREATE TABLE IF NOT EXISTS pad.versions (
    console_id  VARCHAR,
    version     BIGINT,      -- 1, 2, 3… per console; the page is the max
    page        VARCHAR,     -- the whole editor text
    reason      VARCHAR,     -- 'edit' | 'clear' | 'restore' | 'agent' | 'theme' | 'ack'
    saved_by    VARCHAR,     -- console_id of the writer (agents write to other consoles)
    saved_at    TIMESTAMPTZ
);

CREATE TABLE IF NOT EXISTS pad.runs (
    run_id      VARCHAR,     -- uuidv7()
    console_id  VARCHAR,
    version     BIGINT,      -- page version the statement came from
    stmt_index  INTEGER,     -- 0-based position within the run (Cmd+A runs many)
    sql         VARCHAR,     -- exactly what was sent
    target      VARCHAR,     -- 'local' | quack db name | 'passthrough:<db>'
    ran_by      VARCHAR,     -- console_id; agents run on their own console or yours
    started_at  TIMESTAMPTZ,
    ms          BIGINT,
    row_count   BIGINT,      -- NULL on error
    columns     VARCHAR[],   -- names, so an agent can tell what came back without re-running
    error       VARCHAR      -- NULL = success. This is how an agent knows a query failed.
);

CREATE TABLE IF NOT EXISTS pad.messages (
    message_id  VARCHAR,     -- uuidv7()
    console_id  VARCHAR,     -- the console the message is about
    kind        VARCHAR,     -- 'handoff' (Ctrl+X) | 'reply' | 'instruction' (a --# sent explicitly, not the page's own)
    from_who    VARCHAR,     -- console_id
    to_who      VARCHAR,     -- console_id, or NULL = whoever is listening on console_id
    body        VARCHAR,     -- the --# text, the selection, the reply
    line_no     INTEGER,     -- for instructions: line in the page version below
    version     BIGINT,      -- page version the message refers to
    created_at  TIMESTAMPTZ,
    acked_by    VARCHAR,     -- console_id that ticked it; NULL = open
    acked_at    TIMESTAMPTZ,
    ack_note    VARCHAR      -- what the ✅ says ("2 tables, see BLOCK 4")
);

CREATE TABLE IF NOT EXISTS pad.good_queries (
    signature   VARCHAR,     -- uuidv7(); new signature per edit or tombstone
    replaces    VARCHAR,     -- previous signature in this lineage, NULL for a first save
    console_id  VARCHAR,
    version     BIGINT,      -- page version it was cut from
    run_id      VARCHAR,     -- the run that proved it (NULL if saved unrun)
    sql         VARCHAR,
    note        VARCHAR,     -- why it's good
    tags        VARCHAR[],
    saved_by    VARCHAR,     -- console_id; 'claude:…' means an agent vouched for it
    saved_at    TIMESTAMPTZ,
    deleted     BOOLEAN      -- soft delete = new row, deleted = true
);

CREATE TABLE IF NOT EXISTS pad.commands (
    name        VARCHAR,     -- '/mixtape', '/good', '/clear' …
    runner      VARCHAR,     -- 'sql' | 'app' | 'route' | 'agent'
    template    VARCHAR,     -- SQL with $1…$n, a route path, or an agent prompt
    help        VARCHAR,
    added_by    VARCHAR,
    added_at    TIMESTAMPTZ
);

CREATE TABLE IF NOT EXISTS pad.themes (
    name        VARCHAR,     -- 'codebase-ast', 'crawler', 'routes', 'blank'
    extensions  VARCHAR[],   -- INSTALL/LOAD list, community or core resolved by the app
    starter     VARCHAR,     -- the page a new pad opens with
    agent_prompt VARCHAR,    -- what a spawned agent is told
    added_by    VARCHAR,
    added_at    TIMESTAMPTZ
);

-- ── views: what the app and the agents actually read ─────────────────────────

-- The live page of every open console.
CREATE OR REPLACE VIEW pad.current AS
SELECT c.console_id, c.kind, c.agent_type, c.title, c.theme, c.target,
       v.version, v.page, v.reason, v.saved_by, v.saved_at
FROM pad.consoles c
JOIN pad.versions v USING (console_id)
QUALIFY v.version = max(v.version) OVER (PARTITION BY v.console_id)
  AND c.closed_at IS NULL;

-- Every --# line in every live page, with its line number and whether it is
-- already ticked. The page is the truth; pad.messages is the record.
CREATE OR REPLACE VIEW pad.instructions AS
WITH lines AS (
    SELECT console_id, version, page,
           unnest(string_split(page, chr(10))) AS line,
           generate_subscripts(string_split(page, chr(10)), 1) AS line_no
    FROM pad.current
)
SELECT console_id, version, line_no,
       trim(regexp_replace(line, '^\s*--#\s*', '')) AS text,
       regexp_matches(line, '^\s*--#\s*✅') AS ticked
FROM lines
WHERE regexp_matches(line, '^\s*--#');

-- What is waiting for an agent: untick'd --# lines plus unacked handoffs.
CREATE OR REPLACE VIEW pad.open_work AS
SELECT console_id, 'instruction' AS kind, version, line_no, text AS body,
       NULL AS from_who, NULL AS message_id
FROM pad.instructions WHERE NOT ticked
UNION ALL
SELECT console_id, kind, version, line_no, body, from_who, message_id
FROM pad.messages
WHERE kind IN ('handoff', 'instruction') AND acked_by IS NULL;

-- The last run per console, and its verdict.
CREATE OR REPLACE VIEW pad.last_run AS
SELECT console_id, run_id, version, sql, target, ran_by, started_at, ms, row_count, columns, error,
       error IS NULL AS ok
FROM pad.runs
QUALIFY started_at = max(started_at) OVER (PARTITION BY console_id);

-- Runs that failed, newest first — the agent's inbox for "it broke".
CREATE OR REPLACE VIEW pad.failures AS
SELECT console_id, run_id, version, sql, target, ran_by, started_at, error
FROM pad.runs WHERE error IS NOT NULL
ORDER BY started_at DESC;

-- Good queries, one row per lineage (latest signature wins), tombstones hidden.
CREATE OR REPLACE VIEW pad.good AS
WITH latest AS (
    SELECT * FROM pad.good_queries g
    WHERE NOT EXISTS (SELECT 1 FROM pad.good_queries n WHERE n.replaces = g.signature)
)
SELECT signature, console_id, version, run_id, sql, note, tags, saved_by, saved_at,
       starts_with(saved_by, 'human:') AS saved_by_human
FROM latest
WHERE NOT coalesce(deleted, false)
ORDER BY saved_at DESC;

-- Page history of one console, with what changed (for /history and /undo).
CREATE OR REPLACE VIEW pad.history AS
SELECT console_id, version, reason, saved_by, saved_at,
       length(page) AS chars,
       length(page) - lag(length(page), 1, 0) OVER (PARTITION BY console_id ORDER BY version) AS delta_chars
FROM pad.versions;

-- ── seed rows: the commands and themes the app ships with ─────────────────────
-- Idempotent: insert only names that are not there yet.

INSERT INTO pad.commands
SELECT * FROM (VALUES
  ('/clear',  'app',   NULL,
   'Empty the page as a new version. Nothing is lost: /history lists versions, /undo restores.', 'system', now()),
  ('/undo',   'app',   NULL,
   'Restore the previous version of this page as a new version (reason = restore).', 'system', now()),
  ('/history','sql',   'FROM pad.history WHERE console_id = $1 ORDER BY version DESC',
   'Versions of this page.', 'system', now()),
  ('/good',   'app',   NULL,
   'Save the selection (or the statement at the cursor) to pad.good_queries with a note. Ctrl+S opens the same modal.', 'system', now()),
  ('/send',   'app',   NULL,
   'Hand the selection to an agent session picked from read_conversations(). Ctrl+X opens the same modal.', 'system', now()),
  ('/spawnquackpad', 'app', NULL,
   'Open a new tab from a theme, keyed by your session, and start an agent on it.', 'system', now()),
  ('/mixtape', 'route', '/pad/assist',
   'INSTALL + LOAD the named extensions and leave one grounded comment block per extension above the cursor.', 'system', now()),
  ('/create route', 'route', '/pad/assist',
   'Describe a route in words; get a CREATE ROUTE … AS SELECT … (urlpattern for :params, webbed for html) in the run strip.', 'system', now())
) AS s(name, runner, template, help, added_by, added_at)
WHERE name NOT IN (SELECT name FROM pad.commands);

INSERT INTO pad.themes
SELECT * FROM (VALUES
  ('blank', []::VARCHAR[], '', NULL, 'system', now()),
  ('codebase-ast', ['duck_tails', 'sitting_duck', 'parser_tools'],
   '-- ── theme: Codebase AST · set $repo below ──
-- ── BLOCK 1 — every text file at HEAD ──
CREATE OR REPLACE TEMP TABLE files AS
SELECT t.file_path, t.file_ext, r.text
FROM git_tree(''$repo'') t, LATERAL git_read_each(t.git_uri) r
WHERE t.kind = ''file'' AND t.is_text;

-- ── BLOCK 2 — one row per AST node ──
SELECT file_path, language, type, name, semantic_type, start_line, depth
FROM read_ast(''$repo/**/*'') LIMIT 100;

-- ── BLOCK 3 — the .sql files as DuckDB''s parser sees them ──
SELECT f.file_path, t.schema, t.table, t.context
FROM files f, LATERAL parse_tables(f.text) t WHERE f.file_ext = ''.sql'';

--# populate against $repo; report node counts by semantic_type and which .sql touches which tables',
   'Populate the pad against the repo named in the page. Keep results in the pad''s lake as ast_<repo>. Tick each --# with what you found.',
   'system', now()),
  ('routes', ['quackapi', 'urlpattern', 'webbed'],
   '-- ── theme: Routes on the system duck ──
FROM quackapi_routes();
--# describe the route you want above this line and run /create route',
   'Help write CREATE ROUTE statements. Never CREATE ROUTE without showing the statement first.',
   'system', now())
) AS s(name, extensions, starter, agent_prompt, added_by, added_at)
WHERE name NOT IN (SELECT name FROM pad.themes);

COMMIT;

-- ── writer contract ──────────────────────────────────────────────────────────
-- These are the complete statements the app and every agent send. Copy them
-- whole; substitute the quoted values; never wrap them in a macro.
--
-- open a console (idempotent by console_id):
--   INSERT INTO pad.consoles
--   SELECT 'claude:SESSION', 'agent', 'claude', 'alok', 'ast × personal', 'codebase-ast', 'local', now(), NULL
--   WHERE NOT EXISTS (SELECT 1 FROM pad.consoles WHERE console_id = 'claude:SESSION');
--
-- save the page (next version number, no race for a single writer per console):
--   INSERT INTO pad.versions
--   SELECT 'claude:SESSION', coalesce(max(version), 0) + 1, 'PAGE TEXT', 'edit', 'claude:SESSION', now()
--   FROM pad.versions WHERE console_id = 'claude:SESSION';
--
-- /clear:  same INSERT with page = '' and reason = 'clear'.
-- /undo:   INSERT … SELECT console_id, max(version)+1, (page of version max-1), 'restore', …
--
-- record a run (the app does this for every Cmd+Enter; an agent does it for
-- every statement it runs on a console, so the human sees it too):
--   INSERT INTO pad.runs VALUES
--   (uuidv7()::VARCHAR, 'claude:SESSION', 3, 0, 'SELECT …', 'local', 'claude:SESSION', now(), 42, 17, ['a','b'], NULL);
--
-- tick a --#: ONE write. The page is the record: the line becomes
--   '--# ✅ claude:SESSION · v4 · <ack note>'
-- saved as a new pad.versions row with reason = 'ack' and saved_by = the agent;
-- pad.instructions shows it ticked, pad.history shows who and when.
-- A handoff (Ctrl+X) is a pad.messages row; ticking it is one UPDATE of
-- acked_by / acked_at / ack_note.
--
-- From a duck that talks SQL (not routes), wrap a logical operation in
--   BEGIN; CALL ducklake_set_commit_message('pad', 'claude:SESSION', 'ack line 12'); …; COMMIT;
-- so the snapshot log reads as an audit log. A route call is one statement,
-- so it is one snapshot already.
--
-- keep a good query:
--   INSERT INTO pad.good_queries VALUES
--   (uuidv7()::VARCHAR, NULL, 'human:alok', 3, 'RUN_ID', 'SELECT …', 'why it is good', ['ducklake'], 'human:alok', now(), false);
-- edit its note:   same INSERT with replaces = old signature.
-- forget it:       same INSERT with replaces = old signature, deleted = true.
--
-- time travel (DuckLake). /clear and /undo never need it: every version is a
-- row. It is for accidents — a DELETE, a bad UPDATE — and it is two statements,
-- because AT (VERSION => …) takes a literal, not a column or a subquery:
--   SELECT max(snapshot_id) FROM ducklake_snapshots('pad') WHERE NOT changes::VARCHAR LIKE '%delete%';
--   INSERT INTO pad.versions FROM pad.versions AT (VERSION => 37) WHERE console_id = 'human:alok';
-- (verified: delete a console's history, put it back from snapshot 37, pad.current is whole again.)
--
-- DATA_PATH is read on the first ATTACH and stored in the catalog; later
-- ATTACHes must match it or omit it. '~' is expanded by DuckDB.
