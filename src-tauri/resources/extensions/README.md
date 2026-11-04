# Bundled agent_data reader

`agent_data.duckdb_extension` is a macOS arm64 build verified on stable DuckDB
2.0.0. Its source is `asubbarao/agent_data_duckdb`, base commit `6de37d3`, with
the local changes in `~/worktrees/agent-data-quackpad-2`: Rust bindings pinned
to `1.20000.0` and an explicitly versioned stable C API entrypoint.
The `v1.5.6` metadata declares that C API's compatibility floor; it does not
pin the host engine to 1.5.6. The prior unstable 1.5.5 artifact could not load
on 2.0.0. The replacement was loaded and queried on the stable 2.0.0 host
against a bounded transcript fixture before packaging.
The zero-argument `read_conversations()` call discovers available Claude,
Codex and other supported provider roots. SHA-256:

`a8ef2d7d951ebe382d84368f2b457f329d31ae08874285c857716c41f8a8bbd2`

Quackpad checks this hash before opening a separate, short-lived read-only
DuckDB connection with unsigned-extension loading enabled. That exception
does not change the editor workspace's signed-extension policy. The extension
is MIT licensed; see `LICENSE.agent_data`.
