-- pad_mcp.sql — the pad, published over duckdb_mcp.
--
-- Run after pad.sql, in the same process. There is no private HTTP API and no
-- routes: every agent that speaks MCP gets the same folder you have open, the
-- same run history, and the same saved statements. Nothing here is Claude-
-- specific — it is an MCP server.
--
-- Every tool below reads pad.files, so all of them follow you: open a different
-- folder (one CREATE OR REPLACE VIEW, see pad.sql) and the agents are looking at
-- the new one on their next call, with nothing re-published.
--
-- NOT YET VERIFIED against a live duckdb_mcp. What to check on the Mac, where
-- the extension is already installed:
--   * mcp_publish_tool's five arguments are (name, description, sql, params
--     json-schema, required json-array) and $name binds inside the sql
--   * whether a tool's SQL may reference a VIEW (pad.files) and not just a table
--   * mcp_server_start('stdio') vs an http transport, and which one the app wants
--     (stdio means one client per process; http would let the editor and an agent
--     share this session)
-- Until those are confirmed this file is a proposal, not a contract.

LOAD duckdb_mcp;

-- ── reading the folder ───────────────────────────────────────────────────────

-- What is in the open folder. The first call an agent should make.
PRAGMA mcp_publish_tool(
    'pad_files',
    'List the .sql files in the folder the pad has open: path, size, line count, mtime.',
    'SELECT path, size, len(string_split(content, chr(10))) AS lines, last_modified
     FROM pad.files ORDER BY path',
    '{}',
    '[]'
);

-- One file, whole. Line-numbered, because every other tool here answers in line
-- numbers and an agent that gets a bare blob has to count.
PRAGMA mcp_publish_tool(
    'pad_read',
    'Read one file from the open folder, with line numbers.',
    'SELECT generate_subscripts(string_split(content, chr(10)), 1) AS line_no,
            unnest(string_split(content, chr(10))) AS line
     FROM pad.files WHERE path = $path',
    '{"path": {"type": "string", "description": "Absolute path, as pad_files returns it"}}',
    '["path"]'
);

-- Search the folder. Regex over every line of every file, answered as
-- path + line number + the line, which is what you act on.
PRAGMA mcp_publish_tool(
    'pad_grep',
    'Search every file in the open folder for a regular expression. Answers path, line number and the matching line.',
    'SELECT path, line_no, line FROM (
        SELECT path,
               generate_subscripts(string_split(content, chr(10)), 1) AS line_no,
               unnest(string_split(content, chr(10))) AS line
        FROM pad.files
     ) WHERE regexp_matches(line, $pattern) ORDER BY path, line_no',
    '{"pattern": {"type": "string", "description": "RE2 regular expression"}}',
    '["pattern"]'
);

-- ── what the human is doing ──────────────────────────────────────────────────

-- Which files are open and where the cursor is. This is how an agent knows what
-- you are actually looking at rather than guessing from the folder.
PRAGMA mcp_publish_tool(
    'pad_open_tabs',
    'The files currently open in the pad, in tab order, with the cursor position and whether the file is missing from disk.',
    'SELECT name, path, position, cursor_line, cursor_col, pinned, missing
     FROM pad.open ORDER BY position',
    '{}',
    '[]'
);

-- ── what ran ─────────────────────────────────────────────────────────────────

-- Failures, newest first. A file plus a line range plus the message: enough to
-- fix it without re-running anything.
PRAGMA mcp_publish_tool(
    'pad_failures',
    'Statements that failed, newest first: which file, which lines, and the error.',
    'SELECT path, line_from, line_to, sql, target, ran_by, started_at, error
     FROM pad.failures LIMIT 50',
    '{}',
    '[]'
);

-- Coverage: which files in the folder have ever been exercised, and how they went.
PRAGMA mcp_publish_tool(
    'pad_file_runs',
    'Per file in the open folder: how many statements have run from it, how many failed, and the last error.',
    'SELECT path, runs, failed, last_run_at, last_error
     FROM pad.file_runs ORDER BY runs DESC, path',
    '{}',
    '[]'
);

-- The statements someone decided were worth keeping.
PRAGMA mcp_publish_tool(
    'pad_good',
    'Saved statements: the SQL, why it was kept, the file it came from, and whether a human or an agent vouched for it.',
    'SELECT sql, note, tags, path, saved_by, saved_by_human, saved_at FROM pad.good',
    '{}',
    '[]'
);

-- ── the escape hatch ─────────────────────────────────────────────────────────

-- Anything else. query() refuses everything that is not a single SELECT, so this
-- is a read, whatever is sent. It is also how an agent reaches the rest of the
-- session — attached databases, temp tables, the catalog — not just the pad.
PRAGMA mcp_publish_tool(
    'pad_query',
    'Run one SELECT against the pad''s own DuckDB session. Refuses anything that is not a single SELECT.',
    'SELECT * FROM query($q)',
    '{"q": {"type": "string", "description": "A single SELECT statement"}}',
    '["q"]'
);

-- ── serve ────────────────────────────────────────────────────────────────────
-- stdio: one client, spawned per agent, which is what an editor-side MCP config
-- expects. If the pad and an agent need to share this one session at the same
-- time, this is the line that has to change.
PRAGMA mcp_server_start('stdio');

-- ── what is deliberately not here ────────────────────────────────────────────
-- No write tools. An agent that wants a file changed changes the file — it has
-- a filesystem — and pad.files shows it on the next call. Publishing a
-- write-the-file tool would put a second, worse path to the same thing behind an
-- interface only this process understands.
--
-- pad.runs and pad.good_queries are written by whoever ran or kept the statement,
-- with the INSERTs in pad.sql's writer contract. An agent running its own SQL
-- writes its own run rows, tagged ran_by = 'claude:<session>', so the failure
-- list is everyone's failures and not just yours.
