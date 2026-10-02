---
name: self-dispatch
description: Execute SQL generated from relation rows on the selected DuckDB service through its Quackapi SQL route. Use for column-dependent reader calls, progressive discovery, and multi-wave work.
---

Statements are data. Generate a complete SQL body for each input row, aggregate
the HTTP calls into `arr`, then `CROSS JOIN UNNEST(arr)`. This is the same shape
for one statement or many. Do not introduce an `sd()` macro, session variables,
an endpoint cross join, a client loop, or a sidecar.

Run the query through the MCP connected to the selected service. Its `query`
and `execute` tools share the database instance. In this configured trusted
local mode both permit reads and writes; both accept exactly one SQL statement.
The `/sql` Quackapi route accepts a complete multi-statement body and returns
the last result. Do not use `query($sql)` as a general SQL executor: it accepts
a single SELECT, so it cannot replace that route for DDL/DML.

```sql
WITH inputs AS (
    SELECT range AS input_id, format('SELECT {} AS answer', range) AS sql
    FROM range(3)
),
fired AS MATERIALIZED (
    SELECT array_agg(struct_pack(
        input_id := input_id,
        sql := sql,
        response := http_post_form(
            format('http://127.0.0.1:{}/sql', getenv('DUCKSTACK_API_PORT')),
            MAP{}, MAP{'sql': sql}
        )
    ) ORDER BY input_id) AS arr
    FROM inputs
),
receipts AS (
    SELECT item, position
    FROM fired CROSS JOIN UNNEST(arr) WITH ORDINALITY AS receipt(item, position)
)
SELECT array_agg(item ORDER BY position) AS arr
FROM receipts;
```

`DUCKSTACK_API_PORT` is supplied to the service by its reviewed configuration;
it is read inside that same service. Never guess another process's port.
External clients use the explicitly selected HTTP URL or `quack_query` target.
They do not need an attachment or a separate persistent database.

Keep the source key, generated SQL, HTTP status, and complete raw body. A failed
request remains a receipt. Parse successful bodies into typed relations only
after checking status. Preserve the reader's natural schema; do not silently
drop failures. Materialize the aggregate CTE when several subsequent stages
consume it so dispatch is not evaluated again.

For paths in generated SQL, double embedded apostrophes with
`replace(path, chr(39), repeat(chr(39), 2))` before `format()`. Put the initial
scan through the same array barrier too. Prune directories before generating
the next wave. Keep required input values in the complete submitted body.

The native MCP applies an implicit outer `LIMIT 100` to SELECTs lacking one
and reports `applied_limit`. Explicit limits are preserved. A limit on output
receipts does not bound the work inside an aggregate: choose the input scope
deliberately. Return the complete receipt relation as one `array_agg` row when
all receipts must survive the MCP's outer cap. Do not drop work or errors after
the first hundred. No million-statement performance claim follows from small tests.

Native MCP resources under `duckstack://self-dispatch/` contain the executable
`declarative_ls.sql`, `declarative_discover.sql`, and `declarative_pipeline.sql`.
They cover two progressive directory levels, then natural-schema readers and
`read_lines`, returning one `arr` containing every stage's receipts. Their input is
`DUCKSTACK_SCAN_ROOT`; replace the input relation with the selected data source
for other work. They do not start listeners or install extensions.

For shellfs CSV pipes with a known schema, specify `auto_detect := false` and
the header, columns, delimiter, and quote options. CSV sniffing can otherwise
open a command pipe twice. Keep pipe SQL noninteractive.

Only the tested native build and setup contract support these statements.
Source examples, installed plugin text, and an agent's completion claim are
not proof that a different running service has the same capabilities.
