# Quackpad

A native macOS SQL editor for [DuckDB](https://duckdb.org) that a person and
their AI agents work in together. You write SQL in pads; agents can read the
same pads, run SQL in the same live session, leave notes on exact lines and
propose rewrites that you review.

> **Status: experimental and no longer developed.** Quackpad is published as
> it was when work stopped. The editor, results grid, autocomplete, linting and
> pad storage are covered by tests (66 Rust tests, 55 browser tests). The agent
> features work in part and depend on an extension build you have to make
> yourself (see [Agents](#agents)). [docs/FEATURES.md](docs/FEATURES.md) lists
> every feature with what was demonstrated and what is missing. Issues and
> pull requests are not being watched; fork freely.

## What is interesting in here

- **Autocomplete that knows extensions you have not loaded.** On first launch
  Quackpad loads every core DuckDB extension in a throwaway child process and
  records the functions it adds, so `st_area` is offered, labelled `spatial`,
  before you have ever run `LOAD spatial`. Completion also covers tables,
  columns (`alias.` works), schemas, types after `::`, settings after `SET`,
  and shows parameter names and types for every overload.
- **Linting by DuckDB itself, without running anything.** Statements are only
  prepared, so syntax errors and unknown tables, columns or casts are
  underlined as you type with DuckDB's own message. Statements with side
  effects (`SET`, `ATTACH`, `LOAD`, `COPY`) are never checked.
- **Pads with full history.** Every edit is an immutable revision. Every run
  records the exact revision, selection, target, result and error. Each pad
  gets its own DuckDB connection, so temp tables and variables do not collide,
  while attachments and committed tables are shared.
- **A results grid for nested data.** Only rows on screen are rendered. STRUCT,
  LIST, MAP and JSON cells open in place, and a selection copies as TSV.
- **Passthrough to a remote server.** Attach a Quack server (DuckDB's `quack`
  extension) and Quackpad sends each statement to it whole, and reads the
  server's catalog for autocomplete. Details in [docs/remote-servers.md](docs/remote-servers.md).
- **Agents share your session instead of opening their own.** The app serves
  its live DuckDB session on loopback behind a token. A shell script and an
  MCP server (for Claude and Codex) sit on top. Agents can stage a rewrite but
  cannot approve one; approval is a separate human action.
- **Review notes.** Attach a note, selected result cells or a pasted screenshot
  to an exact piece of SQL. The note keeps pointing at that revision after
  later edits.
- **Agents panel.** Reads recent Claude and Codex conversations from disk and
  shows the SQL they ran, with "Open query in pad".
- **Local model repair.** Cmd+L sends the selection or current line to a local
  [Ollama](https://ollama.com) model and applies the fix as one undo step. It
  never runs SQL.

## Install

Quackpad runs on macOS 12 or later. The bundled Agents-panel reader is built
for Apple Silicon only.

If the [Releases](../../releases) page has a build, download the `.dmg` and
drag Quackpad to Applications. The app is not code-signed, so the first time
either right-click it and choose Open, or run:

```bash
xattr -dr com.apple.quarantine /Applications/Quackpad.app
```

### Build from source

You need the Xcode command line tools, [Rust](https://rustup.rs) and Node 20
or later.

```bash
xcode-select --install
```

```bash
curl https://sh.rustup.rs -sSf | sh
```

```bash
brew install node
```

Then, in this folder:

```bash
npm install
```

```bash
npm run tauri build
```

The build downloads DuckDB 2.0.0's library (see `scripts/fetch-libduckdb.mjs`)
and leaves the app in `target/release/bundle/macos/Quackpad.app`, with a
`.dmg` under `target/release/bundle/dmg/`. For hot reload while changing the
code, use `npm run tauri dev`.

## Using it

Type SQL and press Cmd+Enter. With a selection, the selection runs; without
one, the whole page runs. Statements run in order, the last result is shown,
and an error stops the run and is underlined on the statement that failed.

To connect to other databases, put the `ATTACH` statements in the startup SQL
(Cmd+,). It runs every time a session starts:

```sql
ATTACH 'dbname=shop host=localhost' AS shop (TYPE postgres, READ_ONLY);
ATTACH '/data/warehouse.duckdb' AS warehouse;
```

[examples/nested-json.sql](examples/nested-json.sql) is a pad to try the
nested-data grid with.

### Keys

| Key | Action |
| --- | --- |
| Cmd+Enter | Run the selection, or the whole page |
| Cmd+. | Cancel the running query |
| Cmd+Shift+F | Format the selection, or the whole page |
| Cmd+B | Show or hide the schema sidebar (double-click inserts a name) |
| Cmd+Shift+P | Command palette |
| Cmd+Shift+N | New pad |
| Cmd+O | Open a `.sql` file as a pad |
| Cmd+S | Save the pad, and its file when it has one |
| Cmd+Shift+S | Save the pad to a new `.sql` file |
| Cmd+Shift+H | Show or hide the run history |
| Cmd+, | Edit the startup SQL (Cmd+S saves and reconnects, Esc returns) |
| Cmd+Shift+R | Reconnect: a fresh session that reruns the startup SQL |
| Cmd+Shift+T | Switch where statements run: remote server or local session |
| Cmd+L | Repair the selection or current line with a local Ollama model |
| Cmd+K | Save and copy the pad's ID, for handing to an agent |
| Cmd+R | Save and copy a read-only link to the pad |
| Cmd+- / Cmd++ / Cmd+0 | Smaller, larger or default editor text |
| Cmd+Shift+L | Return focus to the editor |

The buttons at the top right open the **Review**, **Agents** and
**Extensions** panels. **Features** in the status bar shows the feature board.

### Extension index

To offer functions from extensions that are not loaded, Quackpad installs each
extension into DuckDB's usual directory (`~/.duckdb/extensions`), loads it in
a separate short-lived process and records the functions it adds. A crashing
extension therefore cannot take the editor down.

- On first launch it indexes all core extensions, the community extensions
  already installed on the Mac, and any listed under `community_extensions`
  in `settings.json`.
- Cmd+Shift+P, then "Index extension functions (core + ALL community)" indexes
  every published community extension. That is several hundred downloads.
- Run `LOAD <name>` before using a function from a community extension. Core
  extensions load themselves.

## Agents

The app serves its own session over HTTP on `127.0.0.1` (from port 9449) and
writes the address and a random token to `agent.json`, readable only by you.
`scripts/quackpad` wraps it:

```bash
scripts/quackpad status
```

```bash
scripts/quackpad run 'select count(*) from events'
```

```bash
scripts/quackpad show 'select 42 as answer'
```

There is also an MCP server for Claude and Codex in
[integrations/quackpad_mcp](integrations/quackpad_mcp/README.md), and a skill
describing how an agent should behave in
[skills/quackpad](skills/quackpad/SKILL.md).

**This part needs extra setup.** The HTTP server is the Quackapi DuckDB
extension, and Quackpad refuses to start it unless Quackapi's queue
functions are marked as having side effects. The published extension did not
do that when this was written, so you have to build Quackapi with
[the included patch](integrations/quackapi/README.md) and point
`quackapi_path` in `settings.json` at the result. Without it the editor works
normally and the agent interface stays off.

[docs/agents.md](docs/agents.md) has the full description: commands, read
links, messages and review.

## Files and settings

Everything lives in `~/Library/Application Support/dev.quackpad.app/`:

| File | What it holds |
| --- | --- |
| `startup.sql` | SQL run at the start of every session |
| `settings.json` | Optional settings, below |
| `store.duckdb` | Pads, revisions, runs, messages, review notes, proposals |
| `workspace.duckdb` | Tables you create without naming a database |
| `agent.json` | Address and token of the agent interface, or why it failed to start |
| `extension-index-v2.0.0.json` | The cached extension function index |

All settings are optional. These are the defaults, with placeholders where the
default is "not set":

```json
{
  "row_limit": 1000,
  "memory_limit": "4GiB",
  "max_concurrent_pads": 2,
  "target": "auto",
  "community_extensions": [],
  "index_parallelism": 8,
  "ollama_url": "http://127.0.0.1:11434",
  "ollama_model": "qwen2.5-coder:1.5b",
  "quackapi_path": "/path/to/quackapi.duckdb_extension",
  "ducklake_path": "/path/to/ducklake.duckdb_extension",
  "agent_data_path": "/path/to/agent_data.duckdb_extension",
  "agent_port": 9449,
  "public_base_url": "https://your-device.your-tailnet.ts.net"
}
```

`row_limit` is how many rows of a result are shown. `memory_limit` is one
budget shared by all pads. `target` chooses where statements run at launch:
`"auto"` (the first attached Quack server, otherwise local), `"local"`, or the
name of an attached database.

## Working on the code

| Folder | Contents |
| --- | --- |
| `core/` | Rust library: statement splitting, running, catalog, linting, extension index, the pad store |
| `src-tauri/` | The Tauri app: session threads, commands, the agent interface |
| `src/` | The frontend: Monaco editor, completion, results grid, panels |
| `integrations/quackpad_mcp/` | MCP server for Claude and Codex |
| `integrations/quackapi/` | The Quackapi patch the agent interface needs |
| `scripts/quackpad` | Shell client for the agent interface |
| `skills/quackpad/` | Agent skill |
| `sql/` | Standalone SQL sketches from the design phase |
| `docs/` | Feature board and longer notes |

Core tests link against DuckDB 2.0.0's shared library. Download and unpack it
(on Linux the archive is `duckdb-shared-libs-linux-amd64.tar.gz`):

```bash
mkdir -p /tmp/libduckdb && curl -fsSL https://install.duckdb.org/v2.0.0/duckdb-shared-libs-osx-universal.tar.gz | tar -xz -C /tmp/libduckdb
```

```bash
DUCKDB_LIB_DIR=/tmp/libduckdb DYLD_LIBRARY_PATH=/tmp/libduckdb cargo test -p quackpad-core
```

(On Linux use `LD_LIBRARY_PATH`.) Tests that need the `quack` or `ducklake`
extension skip themselves when it is not installed.

The browser tests drive the real frontend against a stand-in backend:

```bash
npm run build && npx playwright install chromium && npm run test:ui
```

The DuckDB version is pinned in three places that must agree: the `duckdb`
crate in `core/Cargo.toml` and `src-tauri/Cargo.toml`, and `DUCKDB_VERSION` in
`scripts/fetch-libduckdb.mjs`.

## License

[MIT](LICENSE). The bundled `agent_data` extension is also MIT; see
`src-tauri/resources/extensions/LICENSE.agent_data`.
