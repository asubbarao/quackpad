---
name: quackpad
description: Collaborate on revision-bound SQL canvases in the running Quackpad app through its 17 MCP tools, preserving the human's live session, messages, source provenance and review boundary.
---

Use the Quackpad MCP tools for the canvas the person sees. A separate DuckDB
connection does not share their temp tables, variables, attachments or target.

1. Read `quackpad_status`, then find the canvas with `quackpad_canvases` and
   `quackpad_read`. Keep its SQL, revision and content hash together. Treat
   `--#` comments as the human's instructions about the accompanying query.
2. Create a named canvas or save with its `expected_revision`. Poll the command
   result. On a conflict, reread and reconcile both versions; do not force-save
   over the human's work. Use `quackpad_focus` to open the canvas for review.
3. For an authorized run, name the exact saved revision, content hash and
   selected target. Selection offsets are UTF-16 code units. Do not silently
   choose another Quack server or run the query on a new local connection.
4. Poll the command and run IDs. Report the observed outcome, including partial
   multi-statement failure. Inspect an unknown outcome before requesting any
   rerun: it may already have changed data. Cancel only by that run's ID.

Use `quackpad_catalog` for the live session's schema and function signatures.
Read `quackpad_history` when revising a failed query. Keep original source
provenance and proposed replacements visible in the canvas.

For collaboration, read `quackpad_messages` before acting. Use
`quackpad_message` to address a request to an exact stored revision, UTF-16
selection and optional run. A recipient is an address label until the intended
agent records an acknowledgement. Use `quackpad_ack_instruction` only after
handling either that exact message or a complete stored `--#` instruction. The
app derives the acknowledged SQL from the immutable revision; do not submit a
different text with the same offsets.

`quackpad_propose` may stage an exact source-to-replacement diff, and
`quackpad_proposals` may read its review state. The MCP intentionally has no
approval operation. Human approval binds an exact revision and diff; a later
edit is unapproved. An agent acknowledgement is not approval, and this skill
does not authorize merges or publication.

The app owns the loopback Quackapi server discovered through its private
`agent.json`; it starts at port 9449 when available. If discovery reports that
the agent interface is down, report that state. Do not fall back to another
port, Quack service or fresh DuckDB. Queue mutations require the patched
`VOLATILE` Quackapi artifact documented in
[`../../integrations/quackapi/README.md`](../../integrations/quackapi/README.md).

The same skill content serves Claude and Codex. Configure the stdio adapter
described in [the MCP setup](../../integrations/quackpad_mcp/README.md).
