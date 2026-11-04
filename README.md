# Quackpad

Quackpad is a native macOS SQL canvas for a person and their agents. Everyone
works against the same durable pads and app-owned DuckDB workspace:
edits create immutable revisions, executions name the exact revision and
target, and messages stay attached to the SQL range they describe.

Each new pad gets its own DuckDB connection when it first executes, so temp
tables, variables and connection-local settings do not collide between pads.
People and agents working on the same pad share that connection. Attachments,
loaded extensions and committed tables belong to the common persistent
`workspace.duckdb`. The workspace has one shared 4 GiB SQL memory budget by
default and runs at most two pads concurrently; opening tabs allocates neither
a database nor a fixed memory reservation.

The current implementation is being verified as a complete native workflow.
[The feature board](docs/FEATURES.md) records what is demonstrable in this
checkout and the remaining gap for each feature. The local Ollama provider has
been exercised through Quackapi, while the complete Cmd+L flow in the packaged
native UI and the authenticated agent path still need end-to-end verification.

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
- **Results grid**: renders only the rows on screen, sorts the displayed rows
  when a column header is clicked, and copies a selection as TSV with Cmd+C.
  Small one-row JSON, list and struct results expand within the grid on arrival;
  larger nested cells expand within their row on Enter or double-click. Results
  show the first 1,000 rows by default (configurable). Saved run history loads
  summaries until a result is opened.
- A pad's DuckDB connection stays open, so `USE`, `SET`, temp tables and
  variables persist between its runs. Attachments and committed tables are
  workspace-wide.
- **Shared canvases** retain every revision, conflicting edits, exact executed
  selections, results, errors, cancellation state and source-backed rewrite
  proposals.
- **Canvas collaboration** binds messages and `--#` instruction
  acknowledgements to a stored revision, content hash and UTF-16 range. An
  acknowledgement records agent work; it is never human approval.

## Keys

| Key | Action |
| --- | --- |
| Cmd+Enter (also Ctrl+Enter) | Run selection, or the whole page |
| Ctrl/Cmd+- · Ctrl/Cmd++ · Ctrl/Cmd+0 | Decrease, increase, or reset editor text size; remembered across launches. |
| Cmd+. | Cancel the running query |
| Cmd+Shift+F | Format selection, or the whole page |
| Cmd+B | Toggle schema sidebar (double-click inserts a name) |
| Cmd+, | Edit startup SQL (Cmd+S saves and reconnects, Esc returns) |
| Cmd+Shift+R | Reconnect (fresh session, reruns startup SQL) |
| Cmd+Shift+T | Switch where statements run: Quack server ↔ local session (also: click the badge in the status bar) |
| Cmd+Shift+P | Command palette (refresh schema, rebuild extension index, …) |
| Cmd+Shift+Down | Extend the editor selection to the bottom |
| Cmd+Shift+L | Return focus to the editor |
| Cmd+L | Repair the selection or current line with local Ollama; never runs SQL. The provider path is verified through Quackapi; packaged native UI verification remains. |
| Cmd+K | Save pending edits and copy the stable pad ID; authenticated agents resolve its SQL and review feedback. |
| Cmd+R | Flush pending edits and copy a revocable read link to the latest saved revision. |
| Cmd+O | Open an ordinary `.sql` file as a durable pad. |
| Cmd+S | Save the pad revision, and its backing file when it has one. |
| Cmd+Shift+S | Save a pad to a new `.sql` file. |

## Reviewing SQL and results

Nested result cells (STRUCT, LIST, MAP, JSON) show their item count in the
grid. Double-click one, or select it and press Enter, to inspect formatted
JSON and copy the complete value. The grid keeps a bounded result payload; for
larger objects, use `UNNEST` to inspect one level at a time. A tested example
for the account-profile JSON is in [examples/account-profile.sql](examples/account-profile.sql).

The **Agents** panel discovers recent root conversations from the app's
`agent_data` `read_conversations()` reader, with no provider or home-directory
arguments. It opens the four most recent sessions as read-only chat tabs and
refreshes their messages when new events appear, checking every ten seconds
while the panel is open. The default **Queries** view shows SQL arguments
from recorded query tools and offers **Open query in pad**, which creates an
editable pad without executing SQL. **All tools** includes the other transcript
calls; **Conversation** shows the complete loaded page. Older
sessions remain selectable in the directory. The panel reports a missing
reader rather than silently showing an empty Codex list. The macOS bundle
includes a hash-checked `agent_data` build verified on DuckDB 2.0.0. A development
build can override it with `settings.json` → `agent_data_path`.

Agents can run `scripts/quackpad show 'SELECT 1'` to create and focus a pad in
one command; it prints the stable pad ID and saved revision. Pass that ID and
revision to `show <sql> <id> <revision>` to update and focus the same pad.
`QUACKPAD_CLIENT` and `QUACKPAD_SESSION_ID` record which agent chat created it
when known. The lower-level `create`, `canvas`, `save-canvas`, and `focus`
commands remain available. `request <id> <recipient>
<body>` sends a revision-bound note. `inbox` lists recent
revision-bound requests addressed to agents, and `messages <id>` reads one
pad's conversation. Tabs show the originating client and a session-ID prefix
when recorded; hover for the full ID. A request gets a checkmark only when an
agent acknowledges that exact message, with its note beside the request. This
is a durable local inbox; an agent must read or poll it to act on a request.

The **Extensions** panel searches the same function index as autocomplete and
groups signatures, descriptions and examples by extension. Selecting one
checks installed/loaded state on the selected pad target and reads
`ext_catalog` / `ext_catalog_clean` for versioned documentation. Missing
catalog access appears as a warning. Successful documentation reads are
cached in the app configuration directory with their provenance.

The **Review** button opens a feedback panel beside the editor. Select SQL and
choose “Note on selected SQL”, or run a query and choose “Note on displayed
result”. Selected grid cells are copied from the recorded run. Paste notes or
PNG/JPEG/WebP screenshots into the feedback composer (up to four, 2 MiB each,
4 MiB combined).
SQL editor paste behavior is unchanged. Notes retain their exact revision,
run target, row count/truncation, error and selected cells after later edits.
Mark notes resolved or reopen them without executing SQL. A draft stays bound
to its original pad even when another tab is selected; save or discard it before
starting another note.

Authenticated `POST /pad` actions `feedback_list`, `feedback_add`, and
`feedback_resolve` expose the same data through the CLI/API. Resolving a local
pad ID includes its feedback and image data URLs; resolving an immutable
revision includes only that revision's feedback. Public read links do not
include feedback attachments. The optional MCP provides `quackpad_feedback`
and `quackpad_add_feedback`; image-incapable clients must report images unread.

For example, `scripts/quackpad resolve <pad-id>` submits a lookup; use
`scripts/quackpad command <request_id>` to retrieve its response.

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

Quackpad packages **stable DuckDB 2.0.0**, with JSON and Parquet built in, as
`Contents/Frameworks/libduckdb.dylib`. The server must use the same release.
The Rust bindings are pinned to `1.20000.0`; their `bundled` feature is disabled
because that crate's bundled source identifies itself as a development build.

## Driving it from an agent

Quackpad keeps one DuckDB session open for as long as its window is, so
everything you have attached, `SET` or created stays live. An agent that opened
its own DuckDB connection would see none of that. The app therefore starts its
own authenticated Quackapi server on `127.0.0.1`, beginning at port 9449, and
writes the selected URL and a bearer token to `agent.json`. It never borrows or
silently substitutes another localhost service.

Routes that need the live editor session enqueue work for that session. Canvas
writes and cancellation use a separate control queue, so they remain available
while a query is running. A mutation returns a command ID, not a synchronous
success result: poll the command, and for an accepted run poll its distinct run
ID. If a response is lost, inspect command, run and canvas history before any
retry because the operation may already have taken effect.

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

Claude and Codex can use the same stdio adapter in
[`integrations/quackpad_mcp`](integrations/quackpad_mcp/README.md). Its 20 tools
cover status, canvases, optimistic saves, exact runs and cancellation, catalog,
history, rewrite proposals, revision-bound messages and instruction
acknowledgements. There is deliberately no agent approval tool: agents may
stage a proposal, while a human review remains a separate action in Quackpad.

### Pad links

Cmd+R creates a random, revocable read capability. Its default URL follows the
pad's latest saved revision; “Copy revision link” creates an immutable handoff.
The unauthenticated Quackapi routes expose only the pad title, SQL and revision
metadata. Results are a separate explicit grant. Reading never executes SQL,
and editing or executing still requires the private token from `agent.json`.
Responses are `no-store`, so revocation is checked on the next request.

The local link works on the Mac. To publish it through Tailscale Funnel, proxy
the exact port recorded in `agent.json`, set `settings.json` →
`"public_base_url"` to the resulting `https://…` origin, and leave Quackpad
running. There is no cloud replica. Quackscale remains an option for private
network transport and Quackhole for DuckDB transport; neither changes the pad
UUID or revision hash.

### Required Quackapi artifact

The native control server requires a DuckDB 2.0.0-compatible Quackapi artifact
whose enqueue, ack, nack and renew scalar functions are declared `VOLATILE`.
An explicit `quackapi_path` in settings opts the app-owned workspace into
loading that local build, including an unsigned development build. Without a
configured path, DuckDB's signed-extension requirement remains in effect.
Quackpad checks `has_side_effects` before opening a socket and refuses to serve
if any queue mutation can be constant-folded. Until that fix is upstream, build
the artifact with
[`integrations/quackapi/queue-volatility.patch`](integrations/quackapi/queue-volatility.patch);
[`integrations/quackapi/README.md`](integrations/quackapi/README.md) identifies
the source revision and build boundary. An older or unpatched artifact is not a
supported fallback.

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
cp "$(brew --prefix duckdb)/lib/libduckdb.dylib" src-tauri/resources/libduckdb.dylib
install_name_tool -id @rpath/libduckdb.dylib src-tauri/resources/libduckdb.dylib
codesign --force --sign - src-tauri/resources/libduckdb.dylib
DUCKDB_LIB_DIR="$PWD/src-tauri/resources" npm run tauri build
```

Verify the source library reports exactly `v2.0.0` before packaging it. The app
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
  {
    "row_limit": 1000,
    "memory_limit": "4GiB",
    "max_concurrent_pads": 2,
    "public_base_url": "https://your-device.your-tailnet.ts.net",
    "community_extensions": ["h3", "prql"],
    "index_parallelism": 8,
    "target": "auto",
    "quackapi_path": "/path/to/quackapi.duckdb_extension",
    "ducklake_path": "/path/to/ducklake.duckdb_extension",
    "ollama_url": "http://127.0.0.1:11434",
    "ollama_model": "qwen2.5-coder:1.5b"
  }
  ```
- `store.duckdb`: canvases, immutable revisions, exact runs, messages,
  acknowledgements, proposals and a durable history outbox
- `workspace.duckdb`: committed scratch tables shared by pads; temporary state
  remains connection-local and is intentionally lost at restart
- `agent.json`: current loopback URL and bearer token, written as a private
  owner-only file; on startup failure it records the error instead of a dead URL
- `extension-index-v1.5.5.json`: cached extension function index
- `extension-assistance-v1.json`: last usable `ext_catalog_clean` documentation
  context, including source/version provenance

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

## ShellFS and interactive commands

`shellfs` lets DuckDB readers consume stdout from a noninteractive command as
a relation. A read path must end in `|`, such as
`read_csv('seq 1 100 | grep 2 |')`. It is appropriate for commands that
deliberately emit CSV or other reader-compatible data. A command such as
`npx @posthog/wizard@latest mcp add` opens an interactive wizard, so it belongs
in Terminal; `read_csv()` cannot provide its prompts, input or terminal
control. Quackpad restores Homebrew, local and NVM Node paths for ShellFS
children, but it does not turn interactive commands into SQL relations.

## Layout

- `core/`: Rust library. Statement splitting, running, catalog reading and the
  extension index; `cargo test -p quackpad-core` runs its tests.
- `src-tauri/`: the Tauri app (DuckDB session thread, commands, file storage).
- `src/`: the frontend (Monaco editor, completion, results grid, schema tree).
  `npm run build && npm run test:ui` runs the browser tests against a mock backend.
- `integrations/quackpad_mcp/`: the shared Claude/Codex MCP adapter.
- `integrations/quackapi/`: the required queue-volatility patch and artifact
  boundary.
- `skills/quackpad/`: the canvas operating contract used by agents.
- `docs/FEATURES.md`: the feature board generated from `src/features.ts`.
- `docs/terminal-mode-research.md`: bounded research and a proposed split
  between relational ShellFS commands and PTY-backed interactive agent chats.
- `docs/sources/claude-working-pad.sql`: the byte-exact saved-pad source used
  for the granular feature rows; `docs/pad-requirements.md` classifies every
  user request, pasted reference, incomplete note and Claude provenance block.
