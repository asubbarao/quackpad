# System MCP replacement under review

This directory is the review bundle for the replacement machine service. It
does not install or change launchd jobs, agent configuration, or existing data.

`setup.sql` loads the native `duckdb_mcp`, Quack, and Quackapi extensions in
one DuckDB process. The process opens a DuckLake catalog as its primary
database. Every interface sees the same committed tables. There is no MCP
sidecar, scratch database, or Quack attachment.

The exposed native tools are `query` and `execute`. This is the owner's trusted
local SQL service: file readers, shellfs, DDL, and DML are available. A default
100-row limit applies to a SELECT without an explicit outer limit. The limit
does not trim the messages inside an aggregated hour. SQL execution policy
and the calling application's approval prompts are separate settings.

`agent_stream` is a live view over zero-argument `read_conversations()`.
`user_messages_by_hour.sql` filters user messages of length 50–1000 and retains
their complete contents and provenance in timestamp order. The accompanying
agent_data change makes default discovery cover all supported providers found
on the machine; explicit provider/path arguments remain optional overrides.

## Review and verification

The build is pinned to upstream duckdb_mcp
`402711e533d4e18c7e32fadd1610e1d78eeccd02` and DuckDB `v1.5.5`.
Source patches and final verification evidence are retained with this bundle.
Runtime files and private conversation results go under ignored `.review/`.
The verification process copies extension artifacts into that isolated
directory and records their SHA-256 hashes before loading them.

The September 22 candidate passed all 39 real-service checks. The checked-in
[verification record](verification.json) contains synthetic request/results and
artifact hashes; private conversation contents stay in `.review/`. This is a
review candidate, not a claim that the machine's installed MCP or Quackpad app
has been replaced.

Run the actual service checks with the built artifacts:

```text
UV_CACHE_DIR=/private/tmp/quackpad-mcp-uv-cache uv run --with mcp==2.2.0 integrations/system_mcp/verify.py --extension /absolute/path/duckdb_mcp.duckdb_extension --agent-data-extension /absolute/path/agent_data.duckdb_extension --output integrations/system_mcp/.review/new-run
```

The checks use the MCP SDK and real SQL, rather than a mock backend. They
exercise nested JSON, automatic and explicit limits, DDL/DML, shellfs,
same-instance Quack reads, relational HTTP self-dispatch, conversation
aggregation, clean restart, and forced-termination recovery. Negative baseline
results distinguish defects in the shipped implementation from proposed fixes.

## Self-dispatch contract

Every wave generates SQL from input rows, aggregates HTTP calls into `arr`,
then uses `CROSS JOIN UNNEST(arr)`. The shape is identical for one statement or
many, including complete DDL/DML bodies. There is no endpoint cross join,
dispatch macro, client execution loop, or sidecar. Tests exercise 1, 2 and 257
statements, mixed bodies and nested self-dispatch; they do not establish
million-statement throughput or memory usage.

The native MCP publishes the [skill](skills/self-dispatch/SKILL.md) as a prompt
and resource alongside `declarative_ls.sql`, `declarative_discover.sql`, and
`declarative_pipeline.sql`. The SDK test discovers those resources, checks
their exact contents, fetches a workflow and executes it. These templates
scan two directory levels under `DUCKSTACK_SCAN_ROOT`, prune excluded
directories before the next request, dispatch natural-schema readers, and
then dispatch `read_lines` for successful reader inputs. They retain raw
errors. The final result is one array containing all receipts, so the MCP
outer row limit cannot hide work or errors beyond position 100.

## Source and build

Apply [the native patch](patches/duckdb_mcp-native.patch) to duckdb_mcp commit
`402711e533d4e18c7e32fadd1610e1d78eeccd02`. It changes native transport and SQL
handlers, introduces opt-in trusted local execution and a disclosed default
SELECT limit, and preserves nested JSON values including fixed-size arrays.
An OFFSET without LIMIT receives the default cap while retaining its offset.

Build against DuckDB v1.5.5 source with the patched extension checkout:

```text
cmake -G Ninja -S <duckdb-source> -B <build> -DCMAKE_BUILD_TYPE=Release -DDUCKDB_EXTENSION_CONFIGS=<duckdb_mcp-source>/extension_config.cmake -DBUILD_UNITTESTS=OFF -DBUILD_SHELL=OFF -DBUILD_MAIN_DUCKDB_LIBRARY=OFF -DENABLE_EXTENSION_AUTOLOADING=ON -DENABLE_EXTENSION_AUTOINSTALL=ON -DEXTENSION_STATIC_BUILD=OFF -DOVERRIDE_GIT_DESCRIBE=v1.5.5 -DDUCKDB_EXPLICIT_VERSION=v1.5.5
cmake --build <build> --target duckdb_mcp_loadable_extension -j4
```

The [agent_data patch](patches/agent_data-default-providers.patch) applies to
`ca2c0b85d1065aa58cea6211e6d1e982f340b3bf`. Its no-argument reader checks the
standard roots of all seven supported providers. The real-machine test
returned Claude and Codex; that does not claim seven providers have local
data. Both reviewed extensions are unsigned local builds used only in the
isolated verification process.

## Remaining work

This increment does not fix Quackpad's blank window, active-agent tail tabs,
or extension catalog completeness. It also does not migrate installed data,
telemetry, launchd jobs or agent-client configuration. The live catalog probe
found missing canonical extension rows and no GitHub documentation sources
for the six extensions inspected; catalog repair remains open.

Six Terra workers reviewed focused user-message evidence exported through
zero-argument `read_conversations()`. Their original Parquet records remain
private and unchanged. A derived ledger normalizes scalar/list agent
signatures and object/array results, preserving the original source-file
reference. UUID/model signatures are provenance labels, not cryptographic
signatures or proof that an implementation was delivered.

No successful check constitutes approval to install. Before cutover, review
the source patches, artifact hashes, destination paths, and exact launchd and
client configuration changes. Existing data must be preserved and rollback
must use the previous reviewed artifacts. A source edit or new build changes
the candidate being reviewed.

## Documentation checked

- [Native server functions](https://duckdb-mcp.readthedocs.io/en/latest/reference/server/)
- [Configuration](https://duckdb-mcp.readthedocs.io/en/latest/reference/configuration/)
- [Running the native server](https://duckdb-mcp.readthedocs.io/en/latest/guides/server-usage/)

The current source and tool schema call the `execute` SQL argument
`statement`; the documentation examples currently call it `sql`. The tests
use the schema exposed by the actual implementation. The trusted-local option
and default query limit belong to the review patch, not the upstream docs.
