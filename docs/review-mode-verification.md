# Review mode verification

Review notes store exact SQL revision/hash/range, completed-run metadata,
selected result cells and inline PNG/JPEG/WebP attachments. Human and agent
actions use the same store API. Adding or resolving feedback never submits SQL.

`Cmd+K` saves pending edits and copies the stable pad ID. Resolving that ID
through authenticated Quackpad access includes saved feedback. Revision links
filter notes to that revision; public read links exclude feedback and images.

Evidence recorded on 2026-09-21:

- Core feedback tests preserve SQL, cells, images and resolved state across
  edits/reopen; reject forged revisions, cross-pad runs, malformed ranges and SVG.
- Browser review workflow passes: paste an image, save selected result cells,
  edit SQL, retain the original evidence, resolve/reopen and copy the pad ID.
- The authenticated Quackapi route/auth/queue test passes with the explicitly
  selected local artifact and its `httpfs_timeout_retry` dependency.
- Python discovery tests pass; all three feedback MCP tools are registered.

Packaged app feedback/stdio and migration checks are still being completed.
The frontend browser uses a mock backend; it does not prove native clipboard
behavior or external model image comprehension. Unsaved note drafts survive tab
switches, but are not persisted across process termination. Save feedback before
closing the app. Images are limited to four per note, 2 MiB each and 4 MiB total.

This increment does not complete the separate requests for direct-only remote
`quack_query`, one-file workspace consolidation, extension navigation or
server-owned model assistance. Those remain explicitly pending.
