-- Run on the selected service configured by setup.sql.
-- DUCKSTACK_SCAN_ROOT selects the input root; no listener is started here.
-- Two progressive directory levels. Excluded directories are removed before descent.
-- Every dispatch wave is array_agg -> CROSS JOIN UNNEST, even for one input.
WITH
inputs AS (
    SELECT coalesce(nullif(getenv('DUCKSTACK_SCAN_ROOT'), ''),
                    error('DUCKSTACK_SCAN_ROOT must name the selected input root')) AS path
),
root_sql AS (
    SELECT path AS input_key,
           format('SELECT path, is_dir(path) AS is_dir, is_file(path) AS is_file, file_extension(path) AS extension, CASE WHEN is_file(path) THEN file_size(path) END AS bytes, file_last_modified(path) AS modified FROM ls({}{}{}) WHERE NOT list_has_any(parse_path(path), [''node_modules'',''.git'',''__pycache__'',''.venv'',''dist'',''build''])', chr(39),
                  replace(path, chr(39), repeat(chr(39), 2)), chr(39)) AS sql
    FROM inputs
),
root_fired AS MATERIALIZED (
    SELECT array_agg(struct_pack(input_key := input_key, sql := sql,
        raw_response := http_post_form(format('http://127.0.0.1:{}/sql', getenv('DUCKSTACK_API_PORT')), MAP{}, MAP{'sql': sql}))
        ORDER BY input_key) AS arr
    FROM root_sql
),
root_receipts AS (
    SELECT item.input_key, item.sql, item.raw_response,
           from_json(item.raw_response, '{"status":"INTEGER","body":"VARCHAR","error":"VARCHAR"}') AS http
    FROM root_fired CROSS JOIN UNNEST(arr) WITH ORDINALITY AS receipt(item, position)
),
root_entries AS (
    SELECT entry.*
    FROM root_receipts
    CROSS JOIN UNNEST(CASE WHEN http.status = 200
        THEN from_json(http.body, '[{"path":"VARCHAR","is_dir":"BOOLEAN","is_file":"BOOLEAN","extension":"VARCHAR","bytes":"UBIGINT","modified":"VARCHAR"}]') ELSE [] END) AS entries(entry)
),
child_sql AS (
    SELECT path AS input_key,
           format('SELECT path, is_dir(path) AS is_dir, is_file(path) AS is_file, file_extension(path) AS extension, CASE WHEN is_file(path) THEN file_size(path) END AS bytes, file_last_modified(path) AS modified FROM ls({}{}{}) WHERE NOT list_has_any(parse_path(path), [''node_modules'',''.git'',''__pycache__'',''.venv'',''dist'',''build''])', chr(39),
                  replace(path, chr(39), repeat(chr(39), 2)), chr(39)) AS sql
    FROM root_entries WHERE is_dir
),
child_fired AS MATERIALIZED (
    SELECT array_agg(struct_pack(input_key := input_key, sql := sql,
        raw_response := http_post_form(format('http://127.0.0.1:{}/sql', getenv('DUCKSTACK_API_PORT')), MAP{}, MAP{'sql': sql}))
        ORDER BY input_key) AS arr
    FROM child_sql
),
child_receipts AS (
    SELECT item.input_key, item.sql, item.raw_response,
           from_json(item.raw_response, '{"status":"INTEGER","body":"VARCHAR","error":"VARCHAR"}') AS http
    FROM child_fired CROSS JOIN UNNEST(arr) WITH ORDINALITY AS receipt(item, position)
),
child_entries AS (
    SELECT entry.*
    FROM child_receipts
    CROSS JOIN UNNEST(CASE WHEN http.status = 200
        THEN from_json(http.body, '[{"path":"VARCHAR","is_dir":"BOOLEAN","is_file":"BOOLEAN","extension":"VARCHAR","bytes":"UBIGINT","modified":"VARCHAR"}]') ELSE [] END) AS entries(entry)
),
discovery_receipts AS (
    SELECT 'root' AS stage, * FROM root_receipts
    UNION ALL
    SELECT 'child' AS stage, * FROM child_receipts
),
files AS (
    SELECT * FROM root_entries WHERE is_file AND bytes > 0 AND bytes < 500000
    UNION ALL
    SELECT * FROM child_entries WHERE is_file AND bytes > 0 AND bytes < 500000
),
readers(extensions, template) AS (
    VALUES
        (['.txt','.sql','.py'], 'SELECT * FROM read_text({}{}{})'),
        (['.csv'], 'SELECT * FROM read_csv({}{}{}, auto_detect := true)'),
        (['.json','.jsonl'], 'SELECT * FROM read_json_objects({}{}{}, format := ''auto'', ignore_errors := false)'),
        (['.yaml','.yml'], 'SELECT * FROM read_yaml_objects({}{}{}, ignore_errors := false)'),
        (['.md','.markdown'], 'SELECT * FROM read_markdown({}{}{}, content_as_varchar := true, include_filepath := true)'),
        (['.html','.htm'], 'SELECT * FROM read_html_objects({}{}{}, filename := true, ignore_errors := false)')
),
reader_sql AS (
    SELECT path AS input_key,
           format(template, chr(39), replace(path, chr(39), repeat(chr(39), 2)), chr(39)) AS sql
    FROM files JOIN readers ON list_contains(extensions, extension)
),
reader_fired AS MATERIALIZED (
    SELECT array_agg(struct_pack(input_key := input_key, sql := sql,
        raw_response := http_post_form(format('http://127.0.0.1:{}/sql', getenv('DUCKSTACK_API_PORT')), MAP{}, MAP{'sql': sql}))
        ORDER BY input_key) AS arr
    FROM reader_sql
),
reader_receipts AS (
    SELECT item.input_key, item.sql, item.raw_response,
           from_json(item.raw_response, '{"status":"INTEGER","body":"VARCHAR","error":"VARCHAR"}') AS http
    FROM reader_fired CROSS JOIN UNNEST(arr) WITH ORDINALITY AS receipt(item, position)
),
line_sql AS (
    SELECT input_key,
           format('SELECT * FROM read_lines({}{}{})',
                  chr(39), replace(input_key, chr(39), repeat(chr(39), 2)), chr(39)) AS sql
    FROM reader_receipts WHERE http.status = 200
),
line_fired AS MATERIALIZED (
    SELECT array_agg(struct_pack(input_key := input_key, sql := sql,
        raw_response := http_post_form(format('http://127.0.0.1:{}/sql', getenv('DUCKSTACK_API_PORT')), MAP{}, MAP{'sql': sql}))
        ORDER BY input_key) AS arr
    FROM line_sql
),
line_receipts AS (
    SELECT item.input_key, item.sql, item.raw_response,
           from_json(item.raw_response, '{"status":"INTEGER","body":"VARCHAR","error":"VARCHAR"}') AS http
    FROM line_fired CROSS JOIN UNNEST(arr) WITH ORDINALITY AS receipt(item, position)
),
receipts AS (
    SELECT * FROM discovery_receipts
    UNION ALL SELECT 'reader' AS stage, * FROM reader_receipts
    UNION ALL SELECT 'lines' AS stage, * FROM line_receipts
)
-- Natural reader schemas stay in the body; failures remain rows with raw receipts.
-- One array row keeps every receipt even when the MCP applies its outer LIMIT.
SELECT array_agg(struct_pack(stage := stage, input_key := input_key, sql := sql,
    status := http.status, body := http.body, raw_response := raw_response)
    ORDER BY stage, input_key) AS arr
FROM receipts;
