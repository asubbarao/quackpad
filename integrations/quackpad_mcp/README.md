# Quackpad MCP

This stdio adapter gives Claude and Codex access to the running app's shared
canvases and live DuckDB session. It opens no DuckDB connection and never
substitutes another localhost service. The app owns an authenticated Quackapi
listener on `127.0.0.1`, starting at port 9449, and publishes its exact URL in
`agent.json`.

Start with Python 3.10+ and uv:

```console
uv run --project /absolute/path/to/quackpad/integrations/quackpad_mcp quackpad-mcp
```

Use that command and its arguments as a stdio MCP server in either host.
`QUACKPAD_DIR` optionally selects the application's configuration directory;
otherwise the adapter reads the macOS Quackpad directory. The app must be
running and its `agent.json` must be owned by you with mode 0600.

Read `quackpad_status` and `quackpad_read` before edits or execution. Saves name
the expected revision. Runs name the exact revision, content hash and target.
Mutation tools return a command ID: use `quackpad_command` to inspect its
outcome, then `quackpad_run_status` with the distinct run ID returned by an
accepted run. A missing response is not evidence that an operation failed;
inspect command, run and canvas history before retrying.

## Tools

The adapter exposes 23 tools:

| Tool | Result |
| --- | --- |
| `quackpad_status` | Selected app, live target and active run. |
| `quackpad_canvases` | Current shared canvases and revisions. |
| `quackpad_read` | Exact SQL, revision and content hash for one canvas. |
| `quackpad_create` | Queue creation of a named pad with optional client/session provenance, without executing it. |
| `quackpad_resolve` | Resolve a pad ID with SQL and saved review feedback; public capabilities retain their limited payload. |
| `quackpad_feedback` | Retrieve exact SQL/run evidence, selected cells and image data URLs. |
| `quackpad_add_feedback` | Record a note against a supplied revision/hash without executing SQL. |
| `quackpad_resolve_feedback` | Resolve or reopen a note belonging to the supplied pad. |
| `quackpad_share` | Create a revocable latest or immutable-revision read link. |
| `quackpad_revoke_share` | Revoke one read capability immediately. |
| `quackpad_save` | Queue an optimistic save against `expected_revision`; conflicts remain visible. |
| `quackpad_focus` | Ask the native window to focus a canvas. |
| `quackpad_run` | Queue an exact saved revision, optional UTF-16 selection and named target. |
| `quackpad_command` | Poll an asynchronous command by request ID. |
| `quackpad_run_status` | Poll the immutable snapshot and result for a run ID. |
| `quackpad_cancel` | Request cancellation of one exact run. |
| `quackpad_history` | Read revision-bound runs and human review records. |
| `quackpad_catalog` | Queue a catalog read in the live editor session. |
| `quackpad_propose` | Stage a source-backed replacement and exact diff for human review. |
| `quackpad_proposals` | Read proposals, provenance and current review state. |
| `quackpad_messages` | Read revision-bound messages and instruction acknowledgements. |
| `quackpad_message` | Leave a message against exact stored SQL, optionally linked to a run. |
| `quackpad_ack_instruction` | Acknowledge an exact message or stored `--#` instruction with a durable note. |

There is no agent approval tool. `quackpad_propose` records review material;
only the human-facing Quackpad workflow can record approval. An agent
acknowledgement records who handled an instruction and what they did, and does
not approve SQL, a diff, a merge or publication.

## Native dependency

The app's session and control queues require enqueue, ack, nack and renew to be
declared `VOLATILE`. The native app refuses to start the listener when an
artifact reports any of these mutations without side effects. Until the change
lands upstream, build Quackapi for the DuckDB version the app uses (2.0.0) with
[`../quackapi/queue-volatility.patch`](../quackapi/queue-volatility.patch); see
[`../quackapi/README.md`](../quackapi/README.md) for the pinned source revision.
The editor and stored canvases can still open if the listener fails, but MCP
cannot connect.

The adapter uses the maintained 1.x official MCP SDK API, pinned below version
2. The transport discovers the app on each call, rejects redirects and proxies,
and sends its token only to an explicit 127.0.0.1 port.
