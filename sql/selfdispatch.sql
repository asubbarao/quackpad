-- selfdispatch.sql — a duck calling itself over loopback through a quackapi /sql route.
-- Turns literal-only table functions (shellfs, git_read, parse_*, crawl…) into per-row calls, joined back.
-- Verified 2026-09-17 on DuckDB 1.5.5 / quackapi 398d42c: V1 V2 V3* V4 V5 V7 V9 pass; V6 and V8 show the two limits
-- (query() is SELECT-only; 500 bodies carry no error text — the text is on the server stderr).

LOAD quackapi; LOAD http_client; LOAD json; LOAD shellfs; LOAD tera; LOAD duck_tails;
CREATE ROUTE sql POST '/sql' FORMAT ndjson AS SELECT * FROM query($q);
SELECT * FROM quackapi_serve(29321, host := '127.0.0.1');
CREATE MACRO sd(q) AS http_post_form('http://127.0.0.1:29321/sql', MAP{}, MAP{'q': q});
CREATE MACRO sd_rows(r) AS list_filter(string_split(r->>'body', chr(10)), l -> l <> '');

-- V1: per-row bash (shellfs is literal-only; self-dispatch makes it per-row)
SELECT '--- V1 per-row shell' AS v;
WITH cmds AS (SELECT unnest(['echo alpha','sw_vers -productVersion','whoami']) AS cmd),
fired AS (SELECT array_agg(sd(format('SELECT * FROM read_csv(''{} |'', header=false, columns={{''out'':''VARCHAR''}})', cmd)) ORDER BY cmd) rs FROM cmds)
SELECT line->>'out' AS out FROM fired, UNNEST(rs) u(r), UNNEST(sd_rows(r)) v(line);

-- V2: per-row git_read (literal-only TVF) joined back onto git_tree
SELECT '--- V2 per-row git_read' AS v;
WITH files AS (SELECT file_path, git_uri FROM git_tree('/Users/aloksubbarao/Desktop/quackpad') WHERE kind='file' AND file_path LIKE 'sql/%'),
fired AS (SELECT file_path, sd(format('SELECT length(text) AS n FROM git_read(''{}'')', git_uri)) AS r FROM files)
SELECT file_path, (sd_rows(r)[1])->>'n' AS chars, r->>'status' AS status FROM fired;

-- V3: the shape Alok described: describe a table, build "select <cols> limit 4", fire it
SELECT '--- V3 describe -> select cols limit 4' AS v;
WITH cols AS (SELECT 'SELECT ' || string_agg(column_name || '::' || data_type, ', ') || ' FROM duckdb_settings() LIMIT 4' AS sql FROM (SELECT column_name, data_type FROM information_schema.columns WHERE table_name='duckdb_settings' LIMIT 3)),
fired AS (SELECT array_agg(sd(sql)) rs FROM cols)
SELECT line FROM fired, UNNEST(rs) u(r), UNNEST(sd_rows(r)) v(line);

-- V4: tera builds the body
SELECT '--- V4 tera-built bodies' AS v;
WITH params AS (SELECT unnest([2,3]) AS n),
fired AS (SELECT n, sd(tera_render('SELECT {{n}} AS n, list_sum([{% for i in range(end=n) %}{{i}}{% if not loop.last %},{% endif %}{% endfor %}]) AS s', {'n': n})) r FROM params)
SELECT n, (sd_rows(r)[1])->>'s' AS s FROM fired;

-- V5: writes through self, then read locally
SELECT '--- V5 write via self' AS v;
CREATE TABLE hits(i INT, hit_at TIMESTAMP);
SELECT count(*) AS posted FROM (SELECT sd(format('INSERT INTO hits VALUES ({}, now()) RETURNING i', i)) FROM range(5) t(i));
SELECT count(*) AS rows_in_hits FROM hits;

-- V6: DDL through self — query($q) is SELECT-only, so this 500s; DDL and writes get their own routes
SELECT '--- V6 route creates route' AS v;
SELECT sd('CREATE ROUTE hello GET ''/hello'' AS SELECT ''hi'' AS msg')->>'body' AS ddl;
SELECT r->>'status' s, r->>'body' b FROM (SELECT http_get('http://127.0.0.1:29321/hello') r);

-- V7: nested: /sql runs a query that itself self-dispatches
SELECT '--- V7 nested self-dispatch' AS v;
SELECT sd_rows(sd('SELECT http_post_form(''http://127.0.0.1:29321/sql'', MAP{}, MAP{''q'':''SELECT 7 AS inner''})->>''body'' AS b'))[1] AS outer_row;

-- V8: errors come back as data, not exceptions
SELECT '--- V8 error as a row' AS v;
SELECT r->>'status' AS status, left(r->>'body', 90) AS body FROM (SELECT sd('SELECT * FROM nope') r);

-- V9: fan-out 200 calls
SELECT '--- V9 fan-out 200' AS v;
.timer on
SELECT count(*) AS calls, sum((sd_rows(r)[1]->>'i')::INT) AS sum_i FROM (SELECT sd(format('SELECT {} AS i', i)) r FROM range(200) t(i));
.timer off
SELECT * FROM quackapi_stop(29321);
