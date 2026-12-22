# SQL sketches

Standalone SQL from the design phase. The app does not load these files; its
own storage is the Rust store in `core/src/store.rs`.

- `pad.sql`: the canvas modelled as DuckLake tables (tabs, page versions, runs,
  messages, saved queries), with time travel through DuckLake snapshots.
- `pad_walkthrough.sql`: exercises `pad.sql` end to end and checks the result.
- `selfdispatch.sql`: a DuckDB process calling itself over loopback through a
  Quackapi `/sql` route, which turns table functions that only accept literal
  arguments into per-row calls.

They need community extensions (`ducklake`, `quackapi`, `http_client`,
`shellfs`, `duck_tails`) and were last run on DuckDB 1.5.5.
