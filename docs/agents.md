# Agents, review and sharing

How agents work alongside a person in Quackpad. The short version is in the
[README](../README.md#agents); the agent interface needs the patched Quackapi
build described at the end of this page.

## The agent interface

Quackpad keeps its DuckDB sessions open for as long as its window is, so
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
[`integrations/quackpad_mcp`](../integrations/quackpad_mcp/README.md). Its 23 tools
cover status, canvases, optimistic saves, exact runs and cancellation, catalog,
history, rewrite proposals, revision-bound messages and instruction
acknowledgements. There is deliberately no agent approval tool: agents may
stage a proposal, while a human review remains a separate action in Quackpad.

## Pad links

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

## The Quackapi build this needs

The native control server requires a DuckDB 2.0.0-compatible Quackapi artifact
whose enqueue, ack, nack and renew scalar functions are declared `VOLATILE`.
An explicit `quackapi_path` in settings opts the app-owned workspace into
loading that local build, including an unsigned development build. Without a
configured path, DuckDB's signed-extension requirement remains in effect.
Quackpad checks `has_side_effects` before opening a socket and refuses to serve
if any queue mutation can be constant-folded. Until that fix is upstream, build
the artifact with
[`integrations/quackapi/queue-volatility.patch`](../integrations/quackapi/queue-volatility.patch);
[`integrations/quackapi/README.md`](../integrations/quackapi/README.md) identifies
the source revision and build boundary. An older or unpatched artifact is not a
supported fallback.

## Messages, review notes and the panels

Nested result cells (STRUCT, LIST, MAP, JSON) show their item count in the
grid. Double-click one, or select it and press Enter, to inspect formatted
JSON and copy the complete value. The grid keeps a bounded result payload; for
larger objects, use `UNNEST` to inspect one level at a time. A tested example
is in [examples/nested-json.sql](../examples/nested-json.sql).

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

## ShellFS and interactive commands

`shellfs` lets DuckDB readers consume stdout from a noninteractive command as
a relation. A read path must end in `|`, such as
`read_csv('seq 1 100 | grep 2 |')`. It is appropriate for commands that
deliberately emit CSV or other reader-compatible data. A command such as
`npx @posthog/wizard@latest mcp add` opens an interactive wizard, so it belongs
in Terminal; `read_csv()` cannot provide its prompts, input or terminal
control. Quackpad restores Homebrew, local and NVM Node paths for ShellFS
children, but it does not turn interactive commands into SQL relations.
