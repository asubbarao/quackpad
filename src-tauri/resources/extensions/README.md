# Bundled agent_data reader

`agent_data.duckdb_extension` is a DuckDB 1.5.5 macOS arm64 build from
`asubbarao/agent_data_duckdb` at `ca2c0b85d1065aa58cea6211e6d1e982f340b3bf`,
with the reviewed default-provider patch in
[the separate native MCP review candidate](https://github.com/asubbarao/quackpad/pull/2) applied.
The zero-argument `read_conversations()` call discovers available Claude,
Codex and other supported provider roots. SHA-256:

`c622b75edb3b88b4f41d754e1af4fc722f088f036115bf1f934f2117a042466f`

Quackpad checks this hash before opening a separate, short-lived read-only
DuckDB connection with unsigned-extension loading enabled. That exception
does not change the editor workspace's signed-extension policy. The extension
is MIT licensed; see `LICENSE.agent_data`.
