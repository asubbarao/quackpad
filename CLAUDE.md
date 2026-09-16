# Quackpad: notes for the agent building this on macOS

Read README.md first for what the app does.

## State at handoff

- `core/` (Rust): 20 tests pass on Linux, including `quack_target_runs_on_the_server`,
  which starts a real Quack server in-process. That test skips itself if the
  `quack` extension is not installed.
- `src/` (frontend): `npm run build` and 15 browser tests (`npm run test:ui`,
  mock backend) pass.
- `src-tauri/src/main.rs` has **never been compiled**. Expect to fix compile
  errors there first. Keep the design; fix the code.
- `core/Cargo.toml` enables `json` and `parquet` on the `duckdb` crate. The
  core tests passed with plain `bundled`; the json/parquet build was not
  finished before handoff. `catalog_has_tables_columns_functions` asserts
  `json_extract` exists, so it checks that the feature actually took effect.

## Tasks, in order

1. Put this folder in a private GitHub repo:
   `gh repo create quackpad --private --source . --remote origin --push`
2. Toolchain: Rust (rustup), Node 20+, Xcode command line tools.
3. Core tests:
   ```bash
   duckdb -c "INSTALL quack"      # needs the DuckDB 1.5.5 CLI; or: python3 -c "import duckdb; duckdb.connect().execute('INSTALL quack')" with duckdb==1.5.5
   cargo test -p quackpad-core -- --nocapture
   ```
   Confirm the Quack test ran (no "quack extension not installed; skipping").
4. Frontend: `npm install && npm run build && npx playwright install chromium && npm run test:ui`
5. App: `npm run tauri build`. Fix `main.rs` until it builds. The app lands in
   `src-tauri/target/release/bundle/macos/Quackpad.app`.
6. Smoke test the built app by hand (the browser tests cannot cover these):
   - Cmd+Enter with and without a selection; Cmd+Z / Cmd+Shift+Z, Cmd+C/V/X,
     Cmd+A inside the editor (Tauri's default macOS menu owns those keys; the
     editor must still receive them).
   - Cmd+C in the results grid copies TSV (grid handles it, not the menu).
   - Cmd+. cancels `select count(*) from range(10000000000)`.
   - Startup SQL (Cmd+,) with a local Quack server, then a join across two
     tables in a non-`main` schema, with the status badge showing the server.
   - First-launch extension index finishes (status bar) and a function from a
     core extension that isn't loaded (e.g. `st_area` from spatial) shows up in
     autocomplete labelled with its extension.
7. Commit fixes with clear messages and push.

## Driving the app as an agent (`scripts/quackpad`)

The editor keeps one DuckDB session open for as long as its window is, so an
agent that opens its own DuckDB connection sees a different database than the
person does: none of their ATTACHes, temp tables or SET VARIABLEs. The app
therefore serves its *own* session over HTTP on loopback, and writes the port
and a bearer token to `agent.json` in the config directory when it starts.

```bash
scripts/quackpad status
scripts/quackpad run 'select count(*) from dev.main.events'
scripts/quackpad connect name=dev kind=quack dsn=quack:localhost:9494 token="$(cat ~/.duck/token)"
scripts/quackpad set-page 'select 1'      # the open window updates
```

`connect` builds the ATTACH (and, for Quack, the scoped secret) from
`core/src/connect.rs`, runs it in the live session and appends it to
`startup.sql`, so the connection survives the next launch. Pass `persist=false`
for a connection that should not.

Endpoints are in `src-tauri/src/agent.rs`: `/status`, `/run`, `/catalog`,
`/target`, `/page` (GET and POST), `/connect`, `/cancel`, `/reconnect`, and an
unauthenticated `/health`.

## Design constraints (do not undo)

- Statements to a Quack server go through `quack_query_by_name`, never through
  the ATTACH-ed catalog: in DuckDB 1.5.5 scans through a Quack ATTACH drop the
  schema name and allow only one remote scan per query. See
  `core/src/source.rs`.
- Catalog SQL returns only VARCHAR columns and must not depend on the json
  extension (lists are packed with chr(30)/chr(31)).
- Extension indexing runs each extension in a child process
  (`quackpad --index-extension <name> [repo]`) so a crashing third-party
  extension cannot take the editor down.
- Linting (`core/src/lint.rs`) must never execute user SQL: local statements
  are only prepared, Quack statements are wrapped in EXPLAIN, and statements
  with bind-time side effects are skipped.
- Attaching runs in the local session whatever the run target is (`Job::Connect`).
  An ATTACH is what creates the local handle to a server, so wrapping one in
  `quack_query_by_name` attaches it on the far side instead — which is a real
  side effect on someone else's server, not just a no-op.
- The control server binds 127.0.0.1 only and its token comes from
  /dev/urandom; `agent.json` is written 0600. Holding that token means running
  SQL in the person's session, so neither of those is optional.
- Cmd+Enter semantics: selection if any, otherwise the whole page; all
  statements run in order, the last result is shown, errors stop the run.

## Local Quack server for testing

```python
import duckdb
con = duckdb.connect("srv.duckdb")
con.execute("LOAD quack")
con.execute("CALL quack_serve('quack:localhost', token = 'secret-token')")
input("serving on :9494, Enter to stop")
```

Startup SQL in the app:

```sql
LOAD quack;
CREATE SECRET (TYPE quack, TOKEN 'secret-token');
ATTACH 'quack:localhost' AS remote;
```
