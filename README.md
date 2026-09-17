# Quackpad

A small native macOS SQL editor for DuckDB. One page, one keystroke to run,
autocomplete that knows your tables, columns and functions.

- **Cmd+Enter** runs the selection, or the statement under the cursor when
  nothing is selected (on a blank line: the previous one). Cmd+A then Cmd+Enter
  runs the whole page: all statements in order, the last one's rows shown, an
  error stops the run and is underlined on the failing statement.
- **Autocomplete** for tables, views, columns (`alias.` works), databases,
  schemas, types (after `::`), settings (after `SET`) and functions, with
  parameter hints (name + type for every overload, plus kind, description and
  examples) as you type arguments. Function data comes from
  `duckdb_functions()`, so macros and loaded extensions show up automatically.
- **Ranking that follows the clause you are in**, using the engine's own
  statistics (DuckDB `stats()`: approximate distinct counts, min/max, nulls;
  Postgres `pg_stats`; MySQL index cardinality) plus the columns you have
  actually used before:
  - `WHERE`: time columns and low-cardinality (categorical) columns first,
    unique free-text columns last;
  - `GROUP BY`: categorical and time columns first, near-unique columns last;
  - `ORDER BY`: time, then numeric columns;
  - `JOIN`: tables related to the ones already in `FROM`, inserted with their
    `ON` clause (`customers c ON c.id = o.customer_id`, from `<table>_id` / `id`
    and shared key-column names);
  - `ON`: whole join conditions.
  Column suggestions show the distinct count; the details pane shows range,
  nulls and table size. Statistics load in the background for the tables in the
  statement you are editing.
- **SELECT shortcuts** (DuckDB): `*`, `COLUMNS(*)`, `COLUMNS('regex')`,
  `COLUMNS(c -> …)`, `* EXCLUDE (…)`, `* REPLACE (…)`, `* RENAME (…)`,
  `* LIKE '…'`, and `alias.*` / `alias.* EXCLUDE (…)`.
- **Extension functions that are not loaded** are offered too, ranked below
  loaded ones (loaded › installed › not installed, and the label says which).
  Picking one from an extension that is not loaded also inserts the
  `INSTALL …; LOAD …;` line above the statement. On first launch Quackpad
  indexes every core extension plus the community extensions you already have
  installed (see "Extension index").
- **Browse by kind**: type an extension name and a dot (`hostfs.`) to see only
  that extension's functions — the name is replaced by the function you pick.
  ⌃L lists extensions (pick one → its functions), ⌃T tables and views,
  ⌃; settings and pragmas.
- **Live linting** from DuckDB's own parser and binder: syntax errors (red) and
  unknown tables/columns, wrong function arguments or bad casts (yellow) are
  underlined as you type, with DuckDB's message on hover. Statements are only
  prepared (or `EXPLAIN`ed on a Quack server), never executed. Objects created
  earlier on the page don't count as missing. `SET`/`ATTACH`/`LOAD`/`COPY`
  and other statements with side effects are not checked.
- **Formatting**: Cmd+Shift+F formats the selection or the whole page
  (sql-formatter, DuckDB dialect, keyword case preserved).
- **Results grid**: renders only the rows on screen, range-selects with click/shift-click
  or arrow keys, Cmd+C copies TSV, Enter or double-click opens a cell
  (JSON is pretty-printed). Results are capped at 100,000 rows (configurable).
- The DuckDB session stays open, so `ATTACH`, `USE`, `SET`, temp tables and
  variables persist between runs.

## Keys

| Key | Action |
| --- | --- |
| Cmd+Enter (also Ctrl+Enter) | Run selection, or the statement at the cursor (Cmd+A first for the whole page) |
| Cmd+. | Cancel the running query |
| Cmd+Shift+F | Format selection, or the whole page |
| Cmd+B | Toggle schema sidebar (double-click inserts a name) |
| Cmd+, | Edit startup SQL (Cmd+S saves and reconnects, Esc returns) |
| Cmd+Shift+R | Reconnect (fresh session, reruns startup SQL) |
| Cmd+Shift+T | Cycle CATALOG (local) / PASSTHROUGH (each attached remote); also: click the badge |
| ⌃L / ⌃T / ⌃; | Browse extensions (then one extension's functions) / tables and views / settings |
| Cmd+Shift+P | Command palette (refresh schema, rebuild extension index, …) |
| Cmd+Shift+Down / Cmd+L | Focus results / back to the editor |

## Remote databases: catalog and passthrough modes

Attach Quack, Postgres or MySQL databases in the startup SQL (Cmd+,):

```sql
INSTALL quack; LOAD quack;
CREATE SECRET (TYPE quack, TOKEN 'your-token');
ATTACH 'quack:localhost' AS remote;

INSTALL postgres; LOAD postgres;
ATTACH 'host=localhost dbname=app user=me' AS pg (TYPE postgres);
```

The startup SQL always runs in the local session. The `ATTACH` is setup, not a
mode: it makes a named local handle, and the two modes differ only in how a
query then reaches the data through it. The status-bar badge shows the current
mode; clicking it or Cmd+Shift+T switches between them.

- **CATALOG** (`local · CATALOG`): statements run in the local DuckDB session and
  reach remotes through their attached catalogs (`remote.schema.table`,
  `pg.public.orders`). DuckDB parses and plans, pushing filters and projections
  down, and you can join local files with remote tables. The sidebar and
  autocomplete list the remote tables under the attached name; for Quack they
  are read from the server, because a Quack catalog does not list its tables
  locally.
- **PASSTHROUGH** (`remote · PASSTHROUGH (Quack)`): statements are handed whole to
  the remote engine — `quack_query_by_name` for Quack, `postgres_query` /
  `postgres_execute` for Postgres, `mysql_query` / `mysql_execute` for MySQL —
  so you write that engine's SQL. Autocomplete, the sidebar, statistics and
  linting all use the remote's own catalog (Postgres functions come from
  `pg_proc`, keywords from `pg_get_keywords()`, and so on).

A Quack database starts in PASSTHROUGH mode: in DuckDB 1.5.5, scans through a
Quack ATTACH lose the schema name (the client sends `SELECT … FROM orders` for
`remote.sales.orders`) and allow only one remote table per query ("Multiple
streaming scans … not supported"). Passthrough has neither problem.
`settings.json` → `"target"` picks the mode at launch: `"auto"` (first Quack
database, else catalog mode), `"local"`, or an attached name.

The wrappers take an *attached database name*, so passthrough needs the
`ATTACH` too. (`quack_query` takes a URI and token instead and needs no
`ATTACH`, but then every statement repeats the token and there is no session to
read a catalog from.) This is also why an `ATTACH` is never itself wrapped: the
wrapper's first argument is what the `ATTACH` creates.

Tested against real servers (Quack 1.5.5, Postgres 16, MariaDB):

- Quack passthrough: tables in any schema, multi-table joins, server macros,
  `SET`/`SET VARIABLE`/temp tables/`USE` persisting between runs, errors with the
  server's `LINE n` pointer.
- Postgres passthrough: Postgres-only syntax (`~`, `::float8`), DDL through
  `postgres_execute`, `ERROR: … HINT: …` messages, lint via server-side PREPARE.
- MySQL passthrough: DML through `mysql_execute`, `Unknown column …` located in
  the editor.
- Catalog mode lists all three without their system schemas.

Cancel (Cmd+.) on a remote only takes effect when the server returns its next
batch of rows, which can take several seconds.

Quackpad bundles **DuckDB 1.5.5** (with JSON and Parquet built in), so a Quack
server should be on 1.5.x as well.

## Driving it from an agent: the pad

When Quackpad starts, its own DuckDB session loads `quackapi`, attaches the pad
catalog (`~/.duck/pad.ducklake`, a DuckLake), creates the routes in
`sql/pad_routes.sql`, and serves them on `http://127.0.0.1:9449`. There is no
other server: the pad is this session. The status bar shows `pad :9449`.

Everything the person does lands as rows: each page save is a `pad.versions`
row, each Cmd+Enter a `pad.runs` row (with the error, if it failed). An agent
reads and writes those through the routes; when it saves a new version of the
page, the open editor shows it within a second.

```bash
curl -s localhost:9449/pad/consoles                      # open consoles
curl -s localhost:9449/pad/page/human:$USER              # the page as it is now
curl -s localhost:9449/pad/work/human:$USER              # --# lines not yet ticked
curl -s localhost:9449/pad/failures/human:$USER          # runs that failed
curl -s -X POST localhost:9449/sql -H 'content-type: application/json' \
     -d '{"q":"SELECT sql, error FROM pad.runs ORDER BY started_at DESC LIMIT 5"}'
curl -s -X POST localhost:9449/pad/save -H 'content-type: application/json' \
     -d '{"console_id":"human:'$USER'","page":"select 1;","reason":"agent","saved_by":"claude:<session>"}'
```

`/sql` answers one SELECT as NDJSON (also the target for self-dispatch, see
`sql/selfdispatch.sql`). Writes are the `/pad/*` POST routes; each is one
prepared statement. The full list, with parameters, is `sql/pad_routes.sql`;
`GET /openapi.json` and `/docs` describe them too.

Set `"pad_port": 0` in `settings.json` to turn the pad off, or another port to
move it. The session's memory limit while the pad serves is
`"pad_memory_limit"` (default `"16GB"`). If `quackapi` or `ducklake` is not installed, the editor still opens
and the banner says why the pad did not start.

## Build (macOS)

Prerequisites, once:

```bash
xcode-select --install                       # if not already installed
curl https://sh.rustup.rs -sSf | sh          # Rust
brew install node                            # Node 20+
```

Then, in this folder:

```bash
npm install
npm run tauri build
```

The first build compiles DuckDB from source and takes several minutes. The app
ends up in `src-tauri/target/release/bundle/macos/Quackpad.app` (drag it to
/Applications). A `.dmg` is produced next to it under `bundle/dmg/`.

For development with hot reload: `npm run tauri dev`.

The app is not code-signed. If macOS refuses to open it, right-click → Open
once, or run `xattr -dr com.apple.quarantine /Applications/Quackpad.app`.

## Files

Everything lives in `~/Library/Application Support/dev.quackpad.app/`:

- `page.sql`: the page (saved automatically)
- `startup.sql`: startup SQL
- `settings.json`: optional, e.g.
  ```json
  { "row_limit": 100000, "community_extensions": ["h3", "prql"], "index_parallelism": 8, "target": "auto" }
  ```
- column usage for ranking is kept in the app's local storage
- `extension-index-v1.5.5.json`: cached extension function index

## Extension index

Autocomplete can only list functions that exist in the session. To also offer
functions from extensions you have not loaded, Quackpad installs each
extension into DuckDB's normal extension directory (`~/.duckdb/extensions`),
loads it in a separate short-lived process, and records the functions it adds.

- Built automatically on first launch: all core extensions, plus community
  extensions already installed on this Mac, plus any listed in
  `settings.json` → `community_extensions`.
- Cmd+Shift+P → "Index extension functions (core + ALL community)" indexes
  every published community extension. That downloads several hundred
  extensions, so it takes a while and uses a fair amount of disk.
- Suggestions from the index are labelled with the extension name. Run
  `LOAD <name>` before using a community extension (core ones autoload).

## Layout

- `core/`: Rust library. Statement splitting, running, catalog reading and the
  extension index; `cargo test -p quackpad-core` runs its tests.
- `src-tauri/`: the Tauri app (DuckDB session thread, commands, file storage).
- `src/`: the frontend (Monaco editor, completion, results grid, schema tree).
  `npm run build && npm run test:ui` runs the browser tests against a mock backend.
