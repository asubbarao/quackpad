# Quackpad

A small native macOS SQL editor for DuckDB. One page, one keystroke to run,
autocomplete that knows your tables, columns and functions.

- **Cmd+Enter** runs the selection, or the whole page when nothing is selected.
  All statements run in order and the last one's rows are shown. An error stops
  the run and is underlined on the failing statement.
- **Autocomplete** for tables, views, columns (`alias.` works), databases,
  schemas, types (after `::`), settings (after `SET`) and functions, with
  parameter hints (name + type for every overload) as you type arguments.
  Function data comes from `duckdb_functions()`, so macros and loaded
  extensions show up automatically.
- **Extension functions that are not loaded** are offered too. On first launch
  Quackpad indexes every core extension plus the community extensions you
  already have installed (see "Extension index").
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
| Cmd+Enter (also Ctrl+Enter) | Run selection, or the whole page |
| Cmd+. | Cancel the running query |
| Cmd+Shift+F | Format selection, or the whole page |
| Cmd+B | Toggle schema sidebar (double-click inserts a name) |
| Cmd+, | Edit startup SQL (Cmd+S saves and reconnects, Esc returns) |
| Cmd+Shift+R | Reconnect (fresh session, reruns startup SQL) |
| Cmd+Shift+T | Switch where statements run: Quack server ↔ local session (also: click the badge in the status bar) |
| Cmd+Shift+P | Command palette (refresh schema, rebuild extension index, …) |
| Cmd+Shift+Down / Cmd+L | Focus results / back to the editor |

## Working on a Quack server

Attach the server in the startup SQL (Cmd+,):

```sql
INSTALL quack; LOAD quack;
CREATE SECRET (TYPE quack, TOKEN 'your-token');
ATTACH 'quack:localhost' AS remote;
```

The startup SQL always runs in the local session. Once a Quack database is
attached, Quackpad **sends every statement to that server** with
`quack_query_by_name('remote', …)` instead of querying through the attached
catalog, and autocomplete and the sidebar read the **server's** catalog: all of
its databases and schemas, its macros, and the functions of extensions loaded
on the server. The status bar badge shows where statements run; click it or
press Cmd+Shift+T to switch between the server and the local session.

Why not query through the ATTACH: in DuckDB 1.5.5, scans through a Quack
ATTACH fail for tables outside the `main` schema ("Table with name … does not
exist") and for any query that reads more than one remote table ("Multiple
streaming scans … not supported"). The same statements work when run on the
server via `quack_query`.

Tested against a real Quack server:

- tables in any schema, joins across tables, and server macros all work;
- `SET`, `SET VARIABLE`, temp tables and `USE` persist between runs (one
  server session per Quackpad session);
- tables created on the server show up on the next schema refresh;
- errors come back with the server's `LINE n` pointer and are underlined in
  the right place.

Cancel (Cmd+.) works but only takes effect when the server returns its next
batch of rows, which can take several seconds.

`settings.json` → `"target"` picks the target at launch: `"auto"` (the first
Quack-attached database, else local; the default), `"local"`, or a database
name. Switching with Cmd+Shift+T saves the choice there.

Quackpad bundles **DuckDB 1.5.5** (with JSON and Parquet built in), so the
server should be on 1.5.x as well.

## Driving it from an agent

Quackpad keeps one DuckDB session open for as long as its window is, so
everything you have attached, `SET` or created stays live. An agent that opened
its own DuckDB connection would see none of that, so the app serves **its own
session** over HTTP on loopback and writes the port and a bearer token to
`agent.json` beside the other files.

```bash
scripts/quackpad status                       # where statements run, what is attached
scripts/quackpad run 'select count(*) from events'
scripts/quackpad catalog                      # databases, schemas, tables, columns, functions
scripts/quackpad set-page 'select 1'          # the open window updates
scripts/quackpad connect name=dev kind=quack dsn=quack:localhost:9494 token="$(cat ~/.duck/token)"
```

`connect` builds the `ATTACH` (and, for Quack, a scoped secret), runs it in the
live session, and appends it to `startup.sql` so it survives the next launch.
Kinds are `quack`, `postgres`, `mysql`, `sqlite` and `duckdb`; add `read_only=true`
or `persist=false` as needed.

## Catalog mode and passthrough mode

There are two ways a statement can reach an attached database.

Both start from the same `ATTACH`, which is setup rather than a mode: it makes
a named local handle, and the two modes differ only in how a query then reaches
the data through it.

**Catalog mode** (the `local` target) runs the statement as typed and reaches
the database through its catalog — `pg.public.orders`. DuckDB does the parsing
and planning, pushing filters and projections down. This is the normal way to
use DuckDB and the right one for Postgres, MySQL, SQLite and DuckDB files.

**Passthrough mode** (target = a database name) hands each statement whole to
the server that owns the data, wrapped in that engine's own execution function
(`quack_query_by_name`, `postgres_query`, `mysql_query`), so the *server's*
parser, planner and session see it. Use it when the SQL is written for that
engine rather than for DuckDB. Quack has no choice: scans through a Quack
`ATTACH` do not handle non-`main` schemas and allow only one remote table per
query, so a Quack database is picked automatically at launch.

The wrappers Quackpad uses take an *attached database name*, so passthrough
needs the ATTACH too. (`quack_query` takes a URI and token instead and needs no
ATTACH, but then every statement repeats the token and there is no session to
read a catalog from.) This is why an ATTACH can never itself be wrapped: the
wrapper's first argument is what the ATTACH creates.

Cmd+Shift+T, the status bar badge, or `scripts/quackpad target <name|local>`
switches between them.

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
