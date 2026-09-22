# Quackpad rewrite: source requirements and verification

Sources read directly: Claude Desktop **Tabularis GitHub discrepancy**, project
**duckdb-quack-community-extensions-ducklake-duckstack**, including its
**Quackpad backlog** artifact; current user instructions; repository code. The
Desktop conversation was read through its UI. The installed `agent_data` reader
did not provide that Desktop conversation; SQL retrieval is not claimed.

## Current verification boundary

| Capability | Required result | Current evidence and remaining requirement |
| --- | --- | --- |
| Shared canvas | Human and agents open, edit, focus and run the same revision; conflicting edits remain visible. | Core revision/conflict behavior and browser race, UTF-16 selection, stale-result and cancellation scenarios pass. Packaged native multi-client smoke testing remains. |
| Agent communication | Revision-bound messages, failed-run follow-up and explicit `--#` acknowledgements. | Immutable message/ack store validation and browser collaboration behavior exist. Cmd+K saves and copies the stable pad ID; authenticated resolution includes review feedback. Message drafting remains in the command palette. |
| Quackapi | Quackpad starts its own authenticated loopback Quackapi and uses native routes and durable queues. | The implementation binds `127.0.0.1`, starting at 9449, and writes a private `agent.json`. Native live verification remains. The DuckDB 1.5.5 artifact must include `integrations/quackapi/queue-volatility.patch`; the listener refuses queue mutations that are not `VOLATILE`. |
| Session execution | Preserve attachments, variables and temp tables; capture exact target; cancel by run ID. | Core real-Quack execution passes. Commands and runs have separate poll identities and uncertain writes are never blindly replayed. Packaged app dispatch still needs live verification. |
| History | Immutable revisions, exact executed selection, results/errors, provenance and recovery without replaying uncertain writes. | Authoritative mutations enqueue described history events in the same transaction. Full core verification passed 57/57 with the DuckLake extension path set; all three DuckLake tests ran. App-level history presentation remains in integration. |
| Storage | DuckLake snapshots per logical operation with author/message while preserving the primary store. | The store has a durable outbox and DuckLake writer with snapshot metadata and restart coverage. Complete native write-path integration and UI inspection remain. |
| Human review | Original source, proposed replacement, exact diff and checks; later edits invalidate approval. | Proposal/hash tests pass and agent tooling can stage but cannot approve proposals. UI review and external merge/publication remain separate. |
| Repo coverage | Personal `asubbarao` repositories active from 2026-03-19 through 2026-09-19, including forks, branch tips, historical SQL, dirty and untracked files. | Fresh authenticated owner metadata selected all 35 active repositories from 46 total: 11 forks and 19 private. Every selected local origin was verified as `asubbarao`. The bounded run recorded 84,736 source records across 338 refs: 41,820 branch-tip, 42,913 historical, 2 explicit history residuals and 1 dirty record; no untracked record was present. Outcomes were 3,922 extracted, 290 partial, 77,845 unresolved and 2,679 excluded, with zero validation errors. Raw output is local and gitignored. |
| Reduction | Target 30–80% fewer application-owned lines per equivalent rewritten capability with behavior preserved. | The fresh comparison measured 39.1% reduction for analytics/auth/validation, 53.8% outbound HTTP, 71.4% streaming and 78.8% durable queue. These exclude dependencies and are not total-system reductions. Per-rewrite SQL review still requires its own before/after evidence. |
| Packaging | Canonical Claude/Codex skill and MCP operations over the same running app. | The stdio adapter exposes 17 tools, including revision-bound messages and acknowledgements. All mutations are asynchronous; command outcome and run outcome are polled separately. There is no agent approval tool. Native end-to-end verification remains. |
| Comparison | Fresh FastAPI and Quackapi workloads with identical outputs, meaningful features, artifact identity and resources. | The bounded run passed every correctness gate and validated all 240 measured responses with zero errors. It compared DuckDB 1.5.4 artifacts; it does not verify the native app's separate patched 1.5.5 Quackapi artifact. |
| Local model edit | Repair the exact selection or current line without executing SQL and retain one-step undo. | Cmd+L sends exact scope, bounded preceding context and nearby diagnostics; auto-apply requires unchanged model/version/range text and forms one Monaco undo group. Browser scenarios pass and the native provider has been exercised through Quackapi. The complete Cmd+L flow in the packaged native UI remains unverified. |

The inventory's repository selection is complete for the stated owner and date
window, while content processing is deliberately bounded. `community-extensions`
scanned the newest 1,000 of 2,261 commits, leaving 1,261 explicit historical
residuals. `duckdb` read 2,500 of 34,370 nonexcluded branch-tip blobs and scanned
the newest 1,000 of 12,311 commits, leaving 31,870 exact path/SHA/ref records
without content and 11,311 older commits unscanned. Unresolved and partial
records remain traceable review input; they are not counted as parsed SQL.

Current `AGENTS.md` defines Cmd+Enter as selection, otherwise whole page. It
supersedes the older backlog's cursor-statement behavior.

## LLM and agent scope still required

The user explicitly linked `flock`, `llm`, `open_prompt`, `ai`, `infera`,
`quackformers`, and `duckdb_turbovec`. Claims about them must be verified against
current source and the actual loaded build. In particular, the earlier claim
that `llm` is cloud-batch-only is not accepted as current fact.

- Cmd+L is the local Ollama repair command: exact selection or current line,
  no execution, stale-edit protection and one undo. The provider path is
  verified through Quackapi; packaged native UI verification remains.
- Cmd+K flushes pending saves and copies the stable pad ID. Authenticated
  resolve includes SQL and saved review feedback. The command palette retains
  revision-bound agent message drafts with an explicit recipient.
- A broader local assistant side panel remains required. Structured extension
  suggestions must join to the actual extension index and never invent names.
- `/mixtape ext1 ext2` must load supported extensions and insert grounded
  function documentation as comments, showing executed SQL and outcomes.
- `/create route` must produce a reviewable Quackapi `CREATE ROUTE` statement.
- `/spawnquackpad <theme>` must create a session-associated Codebase AST,
  Crawler, Conduit, Routes or Build canvas grounded in available extensions.
- Sending a selection to an existing agent session must preserve exact
  selection, canvas revision, recipient, message and acknowledgement. A
  recipient label alone is not proof of delivery.
- CLI conversations as query results, when supported, must return replies to
  the canvas; long calls must be cancellable and recorded.
- `--#` instructions remain visible. Acknowledgement records agent, revision,
  exact derived text and note; it never grants human approval.
- Interactive completion and extraction (`ai` was the proposed default),
  prompt/model catalogs and reduce/rerank (`flock`), cached/provider batch
  review (`llm`) and explicit fallbacks remain to be validated and integrated.
- Embeddings and retrieval across agent history and approved queries remain
  planned. Compare in-process `quackformers`/ONNX `infera` with external
  providers using supported models and measured retrieval quality. `turbovec`
  is a capacity option, not a prerequisite before measuring the corpus.
- Preserve raw requests/results, per-model judgments, missing responses,
  refusals and errors. A parsed answer is not the complete provider envelope.

The closure judge workflow, duckdb-llm-waves, agent-stream and pgEdge-era SQL
remain evidence of intended capabilities. They are not runtime dependencies or
implementations to copy forward.

## Comparison evidence

The final bounded benchmark used concurrency 4 and 40 requests per workload mix
for each implementation. FastAPI ran before Quackapi in each mix, so the sample
has no repeated-trial confidence interval and is not a production forecast.
Pure analytics was effectively even; Quackapi was faster in the 50% and 70%
local-HTTP mixes. Both implementations matched independent correctness oracles,
authentication and malformed-body cases, connection reuse, three-event SSE and
durable queue restart/generation-fencing behavior. See
[`benchmarks/fresh/RESULTS.md`](../benchmarks/fresh/RESULTS.md) for measurements,
artifact hashes and known gaps.

## Completion evidence

Each review unit must carry source repository/ref/path/blob/span, the complete
replacement, behavior checks, before/after LOC under the same counting rule,
the extension capability removing the old code and explicit unverified limits.
Approval binds to the exact replacement and diff hash and, when published, PR
head SHA. Neither an agent acknowledgement, an agent-generated proposal nor a
passing mock proves the human reviewed the change or that the packaged native
application works.
