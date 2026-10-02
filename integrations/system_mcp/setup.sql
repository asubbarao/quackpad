-- One DuckDB instance owns the lake and serves all three interfaces.
-- Start with a ducklake:<catalog> database, never a scratch.duckdb sidecar.
-- Required environment: DUCKSTACK_EXTENSION_DIRECTORY, DUCKSTACK_QUACK_PORT,
-- DUCKSTACK_API_PORT, DUCKSTACK_MCP_PORT, DUCKSTACK_CONTRACT_DIRECTORY, QUACK_TOKEN.
-- This file loads already provisioned artifacts; it never installs extensions.
SET GLOBAL extension_directory = getenv('DUCKSTACK_EXTENSION_DIRECTORY');
SET GLOBAL memory_limit = coalesce(nullif(getenv('DUCKSTACK_MEMORY_LIMIT'), ''), '24GiB');
SET GLOBAL threads = 4;
SET GLOBAL TimeZone = 'UTC';
SET enable_progress_bar = false;

LOAD quack;
LOAD quackapi;
LOAD duckdb_mcp;
LOAD agent_data;
LOAD shellfs;
LOAD http_client;
LOAD fts;
LOAD vss;
LOAD hostfs;
LOAD read_lines;
LOAD markdown;
LOAD yaml;
LOAD webbed;
LOAD duck_tails;

-- The source remains live and lossless. Consumers choose role/time/length filters.
CREATE OR REPLACE VIEW agent_stream AS FROM read_conversations();

SELECT listen_uri, listen_url FROM quack_serve(
    'quack:127.0.0.1:' || getenv('DUCKSTACK_QUACK_PORT'),
    token := getenv('QUACK_TOKEN')
);
-- A scalar HTTP call accepts SQL generated from each input row. This one route
-- executes the complete body on the same instance, including DDL/DML and multiple
-- statements. DuckDB query() alone accepts one SELECT, so it is not the executor.
CREATE OR REPLACE ROUTE sql POST '/sql' AS
    SELECT * FROM quack_query(
        format('quack:127.0.0.1:{}', getenv('DUCKSTACK_QUACK_PORT')),
        $sql, token := getenv('QUACK_TOKEN')
    );
CREATE OR REPLACE ROUTE health GET '/health' AS
    SELECT 'ok' AS status, current_database() AS database, version() AS duckdb;

SELECT * FROM quackapi_serve(
    getenv('DUCKSTACK_API_PORT')::INTEGER,
    host := '127.0.0.1', worker_threads := 4, threads := '4',
    preserve_insertion_order := true, access_log := false, health_routes := false
);

-- Publish the tested SQL and skill through the same native MCP. New agents can
-- discover the contract via resources/list and prompts/list rather than guess.
SELECT mcp_publish_resource(
    format('duckstack://self-dispatch/{}', parse_filename(filename)), content,
    CASE WHEN ends_with(filename, '.sql') THEN 'text/x-sql' ELSE 'text/markdown' END,
    'Verified relational self-dispatch contract and executable workflows'
)
FROM read_text([
    format('{}/declarative_ls.sql', getenv('DUCKSTACK_CONTRACT_DIRECTORY')),
    format('{}/declarative_discover.sql', getenv('DUCKSTACK_CONTRACT_DIRECTORY')),
    format('{}/declarative_pipeline.sql', getenv('DUCKSTACK_CONTRACT_DIRECTORY')),
    format('{}/skills/self-dispatch/SKILL.md', getenv('DUCKSTACK_CONTRACT_DIRECTORY'))
]);
SELECT mcp_register_prompt_template('self-dispatch',
    'Generate SQL per input row, array_agg into arr, then CROSS JOIN UNNEST(arr)', content)
FROM read_text(format('{}/skills/self-dispatch/SKILL.md', getenv('DUCKSTACK_CONTRACT_DIRECTORY')));

-- Local machine-owned agents can read files, use shellfs, and issue DDL/DML.
-- No read-only Quack gateway and no per-agent database. Both tools run here.
-- The patched native handler applies LIMIT 100 only when a SELECT has no
-- outer limit, and reports that fact. Explicit limits remain unchanged.
-- Client-side trust prompts are a separate agent-client setting.
SELECT mcp_server_start(
    'http', '127.0.0.1', getenv('DUCKSTACK_MCP_PORT')::INTEGER,
    '{"builtin_tools":false,"enable_query_tool":true,"enable_execute_tool":true,
      "trusted_local_sql":true,"default_query_limit":100,
      "execute_allow_ddl":true,"execute_allow_dml":true,
      "execute_allow_load":true,"execute_allow_attach":true,"execute_allow_set":true,
      "default_result_format":"json","background":false}'
);
