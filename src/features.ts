export type FeatureStatus = "implemented" | "in progress" | "partial" | "planned";

export interface FeatureSource { path: string; lines: string; quote: string }
export interface FeatureRecord {
  feature: string;
  behavior: string;
  status: FeatureStatus;
  evidence: string;
  gap: string;
  sources?: FeatureSource[];
}

const PAD = "docs/sources/claude-working-pad.sql";
const source = (lines: string, quote: string): FeatureSource => ({ path: PAD, lines, quote });
const feature = (
  name: string, behavior: string, status: FeatureStatus, evidence: string, gap: string,
  sources?: FeatureSource[],
): FeatureRecord => ({ feature: name, behavior, status, evidence, gap, sources });
const saved = (
  id: string, lines: string, name: string, behavior: string, status: FeatureStatus,
  evidence: string, gap: string, quote: string,
): FeatureRecord => feature(`${id} · ${name}`, behavior, status, evidence, gap, [source(lines, quote)]);

// Every concrete request in the saved working pad has its own row. These are
// intentionally more granular than the platform capabilities below.
const savedPadRequirements: FeatureRecord[] = [
  saved("PAD-001", "38", "Read PDFs from Documents", "Read PDFs from ~/Documents/*.pdf through a guided SQL workflow.", "planned", "PDF functions can be indexed for completion.", "Guided setup and live PDF verification remain.", "do read from ~/Documents/*.pdf"),
  saved("PAD-002", "43", "Weighted extension install", "Weight `in` toward INSTALL <extension> and follow it with matching LOAD/autoload help.", "planned", "The extension index supplies real extension names.", "Weighted install and second-step load completion are absent.", "overweighted autocomplete for `in`-> INSTALL <firstext>"),
  saved("PAD-003", "47", "Select to pad end", "Shift+Cmd+Down extends selection to the bottom without focusing results.", "implemented", "Quackpad no longer overrides Monaco's native select-to-end command; browser coverage checks the exact selection.", "The packaged macOS menu path remains to be smoke tested.", "SHIFT + CMD + DOWN need to snapdown"),
  saved("PAD-004", "48-49", "Shared 9449 agent routes", "Run the local Quackapi control plane at the expected first port and give agents unique routes.", "in progress", "The native loopback service starts at 9449 with authenticated queues.", "Automatic per-agent route provisioning needs live verification.", "same port for 9449 ... uniqueid CREATE ROUTE"),
  saved("PAD-005", "50", "Available versus loaded extensions", "Distinguish available, installed, loaded and used extensions so DuckLake is never presented as active by autocomplete alone.", "partial", "The extension browser reads installed/loaded state from duckdb_extensions() on the selected target; native API returned both for json.", "Autocomplete still does not show loaded state or actual usage.", "ducklake not used, however, shows up in the autocomplete"),
  saved("PAD-006", "51", "Weighted autocomplete", "Rank completion using explicit, inspectable weights.", "partial", "Current completion uses SQL context and catalog kinds.", "Weights are not user-visible or configurable.", "we will want weighted autocomplete"),
  saved("PAD-007", "53", "Grounded JSON extension help", "Use local assistance to recommend verified capabilities such as json_schema or jsonata for a selected task.", "planned", "Local repair and the extension index exist as separate bounded features.", "Task recommendations are not joined to verified extension metadata.", "cmdK ... do x json ... json_schema/jsonata"),
  saved("PAD-008", "54", "Reach existing agent controls", "Address existing Claude, Codex and other supported remote-control sessions.", "partial", "MCP and revision-bound messages provide transport primitives.", "Live session discovery, delivery and reply capture remain.", "hit any remote controol, claude, code, etc"),
  saved("PAD-009", "55", "Identity-aware local routes", "Derive stable routes from authenticated user, agent type and working-directory context.", "planned", "The control plane already has authenticated requests and route introspection.", "Identity-derived CREATE ROUTE provisioning is not implemented.", "CREATE ROUTE <username/agent_type||hostfs select pwd()>"),
  saved("PAD-010", "61", "Incomplete-call recovery", "Keep an invalid lsr call visible and offer grounded repair/completion instead of losing text.", "partial", "Diagnostics remain visible and Cmd+L repairs the exact current line or selection.", "Incomplete table-function calls lack a dedicated completion fix.", "select * from lsr(pwd(),) --# autocorrect disappare"),
  saved("PAD-011", "62", "Inspectable table functions", "Make table functions such as ls discoverable with output columns and help.", "partial", "Catalog completion already indexes functions and signatures.", "Output-schema inspection is not yet a navigator action.", "from ls --# how can we see all of this"),
  saved("PAD-012", "63", "Table-function query expansion", "Expand a chosen table function into SELECT <columns> FROM ls(...).", "planned", "The catalog distinguishes function metadata.", "No explicit expansion action exists; Cmd+L remains local repair.", "SELECT <columns(*)> from ls()"),
  saved("PAD-013", "64", "Function navigator", "Browse functions and their result shapes before insertion.", "partial", "The extension browser groups indexed functions and overloads; a browser test opens h3 and checks its exact signature.", "Result-column shapes and editor insertion remain absent.", "what I need is a navigator"),
  saved("PAD-014", "65", "Image paste", "Paste images into a pad with durable provenance.", "partial", "Review notes store PNG/JPEG/WebP images with exact SQL/run evidence; restart and scope validation pass in Rust tests.", "Packaged paste verification remains; image-incapable agents must report attachments unread.", "cmdV and paste imgs here"),
  saved("PAD-015", "65", "Result paste as comment", "Paste copied result grids as safe SQL comment blocks.", "planned", "The result grid already copies TSV.", "Clipboard result detection and comment conversion are absent.", "copied the result ... surround in a commentblock"),
  saved("PAD-016", "68-71", "Full function detail", "Show overloads, parameters, defaults, descriptions and examples at the lsr reference level.", "partial", "The extension browser groups all indexed overloads, signatures, descriptions and examples and reads ext_catalog_clean notes when available.", "Default values and complete catalog coverage are not in the function index.", "lsr(path, depth, skip_permission_denied)"),
  saved("PAD-017", "71", "Tab-Tab INSTALL plus LOAD", "Complete a short extension prefix, then offer the matching LOAD as a second explicit step.", "planned", "Extension names are indexed.", "The two-step install/load interaction is not implemented.", "if I then tab twice, it autocomplete the load"),
  saved("PAD-018", "72", "Filesystem path completion", "Complete ~ paths and glob segments inside supported function arguments.", "planned", "HostFS/PDF signatures identify path-taking arguments.", "The editor does not enumerate paths or globs.", "path autofinding ... like in ipython"),
  saved("PAD-019", "74", "Inline PDF help", "Explain read_pdf versus read_pdf_words against the selected query.", "planned", "The saved pad gives concrete functions and globs.", "No PDF-specific inline guide is rendered.", "i dont know how to read the pdf ... need help"),
  saved("PAD-020", "77-79", "Curated query library", "Save highlighted SQL with notes and tags in DuckLake; removal from the pad is an explicit optional action.", "planned", "Exact selections and durable history provide provenance primitives.", "The curation modal/library is absent and must never delete automatically.", "highlight it ... leave notes ... saves it in ducklake"),
  saved("PAD-021", "81", "Chrome Bridge and Conduit relations", "Load and join browser/conduit relations such as chrome_windows and chrome_tabs.", "planned", "The desired relation shape is recorded.", "Setup, provenance and catalog navigation are not integrated.", "chromebridge, conduit ... chrome_windows join chrome_tabs"),
  saved("PAD-022", "82", "Save and share pads", "Share a durable pad by ID with explicit access and revision provenance.", "in progress", "Revocable latest and immutable-revision read grants expose only one pad through no-store Quackapi routes; editing and execution stay authenticated.", "Packaged Funnel publication and live revocation remain to be exercised.", "people will want to save and share them"),
  saved("PAD-023", "83", "Refer to previous cells", "Reference prior results or cells without copying them by hand.", "planned", "Runs already bind results to exact pad revisions.", "A stable previous-cell reference syntax is not defined.", "refer to prev cells"),
  saved("PAD-024", "85-86", "Contextual SQL explanation", "Explain unfamiliar LATERAL and query_table SQL against the exact selected source.", "partial", "The command palette drafts exact SQL requests and Cmd+L sends diagnostics/context.", "Grounded explanatory replies are not rendered in the pad.", "lateral query_table('data1') ... dont understand"),
  saved("PAD-025", "88", "Run-scope semantics — decision needed", "Resolve whether no selection runs the current statement or the whole page.", "planned", "Current AGENTS.md and browser tests require the whole page.", "The saved-pad request conflicts with the current contract; behavior stays unchanged pending a product decision.", "no selection = run the curr row stmt"),
  saved("PAD-026", "92-112", "Complete function reference", "Feed complete scalar/table function metadata into help and completion.", "partial", "The browser uses the same isolated function index as autocomplete, then reads target loaded-state and versioned ext_catalog/ext_catalog_clean metadata, with visible missing-catalog warnings.", "Catalog access on the selected target and reference completeness need live extension-specific checks.", "get the whole thing there super up the autocomplete"),
  saved("PAD-027", "113", "Autocomplete category controls", "Provide reliable popup control and direct categories for tables/views, extensions, pragmas and settings.", "partial", "Manual trigger and contextual ranking work.", "Category-specific commands and popup policy controls are absent.", "control over it ... tbls/views ... ext ... pragams, settings"),
  saved("PAD-028", "114", "Safe pad discard", "Treat a page as a durable pad and save/checkpoint before discard.", "partial", "Autosave tracks dirty and conflicting state.", "Done/checkpoint and save-before-discard controls are absent.", "this is a canvas ... save before discard"),
  saved("PAD-029", "115", "Assistant review and ticket draft", "Let local assistance review all pad queries and prepare later agent work without filing automatically.", "planned", "Line repair and failed-run follow-up are bounded precursors.", "Whole-pad review and ticket drafting are not implemented.", "ollama ... reviews all queries ... maybe file tix (later)") ,
  saved("PAD-030", "115", "Pad export", "Export a copy of the pad to an explicitly chosen format such as Parquet.", "planned", "DuckDB has Parquet support.", "The format remains a choice; no export action/schema exists.", "save this to a copy ... ./quackpad.parquet"),
  saved("PAD-031", "117", "Storage-neutral continuation", "Resume work consistently across memory, database or Parquet with DuckLake-backed history.", "in progress", "The history outbox and DuckLake snapshots preserve logical operations.", "Continuation UI and migration paths are absent.", "memory or real or parquet ... left off/continue"),
  saved("PAD-032", "118", "Extension namespace navigation", "Discover extension functions together, analogous to hostfs.ls, without requiring that exact syntax.", "partial", "Extensions opens a searchable, extension-scoped list of indexed functions and overloads; the browser test filters h3 by function name.", "Sticky extension-qualified autocomplete in the editor remains absent.", "hostfs. ... seing hostfs.ls ... all scalarfuncs"),
  saved("PAD-033", "124-128", "Two agent interactions", "Send selected text to an existing session or start/address a new Claude, Codex or CLI conversation.", "partial", "Cmd+K copies the stable pad ID; the command palette drafts revision-bound requests and MCP records messages.", "Live discovery, launch/resume and replies remain.", "highlighted a section ... existing agent ... spinup ... new chat"),
  saved("PAD-034", "126", "Selected SQL transformation", "Ask an agent to generalize, fix or transform the exact selection without autoexecuting it.", "partial", "Revision-bound message drafts preserve exact selected SQL.", "Returned changes need a proposal/apply review flow.", "make this same for all the tables in the infoschema ... fix this"),
  saved("PAD-035", "128", "Session truth from agent_data", "Use verified conversation records as evidence for per-session and subagent routes.", "partial", "An isolated native Quackpad queried zero-argument read_conversations() and found the four recent Claude/Codex root sessions; authenticated message retrieval returned 100 rows and 18 tool calls.", "Authenticated session delivery and release-bundle verification remain.", "agent_data() ... truth ... unique route for every session ... subagent"),
];

// Platform capabilities and original backlog items remain visible alongside the
// saved-pad ledger; several provide the implementation behind rows above.
const platformFeatures: FeatureRecord[] = [
  feature("System MCP and self-dispatch", "Serve native MCP, Quack and Quackapi from one DuckLake-backed process; dispatch relation-generated SQL through array_agg then CROSS JOIN UNNEST(arr).", "partial", "Draft PR #2 records 39 passing isolated real-service checks, SDK-discovered workflows, nested DDL/DML dispatch, complete receipts beyond 100, and clean/forced restart recovery.", "Review candidate only: installed service migration and catalog repair remain."),
  feature("EXT-002 · One Quackpad, many pads", "Show human and agent-created pads as tabs in one app; refresh without stealing focus and open an exact pad UUID.", "in progress", "Browser coverage opens an agent-created 100-statement pad by stable UUID; tab selection is persisted and opening 25 pads creates no database per tab.", "Packaged restart and handoff remain to be exercised."),
  feature("Persistent pad workspace", "Use one persistent DuckDB workspace with isolated pad connections, a shared memory budget and bounded concurrency.", "in progress", "Rust tests cover 25 lazy pads, same-name temp-table isolation, workspace-wide committed data and attachments, 4 GiB budget and restart loss of temp state.", "Packaged forced-termination and two-live-pad timing evidence remain."),
  feature("SQL file lifecycle", "Open, Save and Save As ordinary .sql files while preserving external changes and conflicting edits as revisions/recovery drafts.", "in progress", "The native backend uses atomic file replacement, periodic external-change revisions and durable conflict drafts.", "Native file-picker integration and packaged external-editor smoke testing remain."),
  feature("Revocable read links", "Resolve stable pad links, follow the latest saved revision or pin an immutable revision, and revoke reads immediately.", "in progress", "Store tests cover rename-stable identity, latest/pinned resolution, result omission, unrelated-field omission and revocation; public routes are unauthenticated read-only and no-store.", "Packaged Quackapi and Tailscale Funnel checks remain."),
  feature("Shared canvas", "Persist immutable revisions, preserve both sides of conflicts and guard stale results.", "partial", "Browser scenarios cover autosave races, conflicts, UTF-16 selection and cancellation.", "Packaged multi-client smoke testing remains.", [source("140", "the pad is live: this line came in through POST /pad/save")]),
  feature("Agent communication", "Keep revision-bound requests, --# acknowledgements and exact authorship.", "partial", "Installed Quackapi accepted a revision-2 request, returned it through authenticated /inbox, and recorded an exact message acknowledgement after revision 3 added the SQL. The UI test shows its seen checkmark.", "Another terminal can poll the inbox; automatic agent wake-up and reply delivery remain."),
  feature("Failed-run inbox", "Keep failed/unknown runs and draft linked follow-up without retrying.", "implemented", "The pane shows exact SQL, revision, target and requester.", "Native delivery of follow-up messages remains."),
  feature("Local Ollama line fix", "Cmd+L repairs selection/current line without execution and applies an unchanged response in one undo group.", "in progress", "Exact scope, diagnostics, stale-result, error and undo browser scenarios pass; prompts now include matching signatures, examples, documented/installed/loaded state and versioned ext_catalog_clean context or a visible warning.", "The grounded extension repair still needs packaged native UI verification."),
  feature("Source inventory", "Bind repository/ref/path/blob/span provenance into bounded review records.", "partial", "Inventory records exclusions, partial reads and unresolved records.", "Largest histories remain explicitly bounded."),
  feature("Human rewrite review", "Review original, replacement, exact diff, LOC delta, source and optional PR head.", "implemented", "Approval binds current hashes/revision and stale proposals are rejected.", "Approval does not merge or deploy."),
  feature("DuckLake history", "Keep durable operations and snapshot metadata for agent and human work.", "in progress", "Core tests cover transactional outbox, snapshot author/message and restart handling.", "Native history browsing still needs end-to-end verification."),
  feature("Native Quackapi control plane", "Serve authenticated loopback routes and durable queues from app-owned DuckDB.", "in progress", "Installed release on 2026-09-22 answered authenticated status and agent session requests; an agent created, read, revision-saved and focused a pad through queued routes.", "Concurrent multi-agent edits and forced-termination recovery still need packaged checks."),
  feature("Session-state execution", "Run each pad in its shared connection with workspace-wide attachments and exact run-ID cancellation.", "in progress", "Real-Quack execution passes; unit tests prove cross-pad attachment visibility, per-pad temp isolation, durable tables and unknown-on-restart handling.", "Packaged concurrent dispatch/reconnect smoke testing remains."),
  feature("Claude and Codex MCP tools", "Operate the same pads, runs, messages, focus and receipts from both clients.", "partial", "The async stdio adapter keeps human approval out of agent tools.", "Canonical client install and native use remain under verification."),
  feature("Agent session discovery and handoff", "Find an existing session and deliver exact selection/revision/request/acknowledgement.", "partial", "A copied-profile native run verified one show command creates/focuses a pad, updates the same ID at revision 2, rejects a stale revision, and retains Codex session metadata. Tabs show recorded client/chat ID; INF-1375 records only Claude.", "Missing chat IDs are marked unknown; choosing a live recipient and waking that chat remain."),
  feature("Agent conversation tail", "Open recently active Claude/Codex chats as read-only tabs without asking an agent to create a pad.", "in progress", "Installed release discovered 50 recent Claude/Codex sessions. Queries view hides unrelated wait calls, shows SQL tool arguments, and opens a chosen query without running it. The Agents pane defaults to 420 px, resizes by drag or keyboard, and preserves 640 px for the editor; browser tests pass.", "Transcript calls are not a server-side MCP query log; live click-through of the installed Queries view and native pane resizing remain."),
  feature("Nested result inspection", "Read full struct/list/map result values inline, copy valid JSON, and sort displayed rows by column.", "in progress", "All 45 browser checks pass, including automatic inline expansion, full-value copy, column sorting, and restoring a prior result on tab return. The installed release showed a one-row VARCHAR[] expanded with all three values immediately; switching to the 16-row profile pad and back restored it without rerunning SQL. Native header clicks sorted a three-row result in both directions. Opening the previously large agent.stream pad promptly marked its revision-92 run stale against revision 176. Saved history polls summaries and the default result limit is 1,000 rows.", "Large historical result rendering and long-run memory use need further measurement."),
  feature("Extension reference browser", "Search indexed extensions/functions and inspect signatures, examples, loaded state and catalog provenance.", "in progress", "Browser UI test filters h3; native API reads json installed/loaded state and visibly reports missing ext_catalog on the local target.", "The selected dev catalog was unavailable in this test, so a grounded extension-specific documentation example remains to be verified."),
  feature("Review notes and result evidence", "Record feedback on SQL or a run with selected result cells and pasted images; mark resolved or reopen.", "partial", "Rust tests preserve exact revisions, cells and images across edits/restart and reject forged or cross-pad evidence.", "Packaged UI and live agent feedback checks remain."),
  feature("Themeable pads", "Persist a named visual/workflow theme per pad.", "planned", "System light/dark appearance works.", "Named themes are absent."),
  feature("Commands as rows", "Render slash commands, SQL, outcomes and errors as inspectable pad rows.", "planned", "Immutable request/outcome records exist.", "The command-row model and renderer are absent."),
  feature("/mixtape", "Load supported extensions and insert grounded function docs as visible SQL comments.", "planned", "Extension/function indexes exist.", "Command receipts and inserted docs are absent."),
  feature("/create route", "Draft a reviewable identity-aware CREATE ROUTE statement.", "planned", "Native routes are introspected.", "The pad command and draft are absent."),
  feature("/spawnquackpad", "Create a session-associated themed Codebase AST, Crawler, Conduit, Routes or Build pad.", "planned", "Shared pads and focus handoff exist.", "Theme catalog and grounded extension checks are absent."),
  feature("/good and /clear", "Record useful outcomes or clear assistant state as visible rows.", "planned", "Durable message/history types exist.", "Commands and state transitions are absent."),
  feature("Extension provider workflows", "Use ai for extraction, flock for reduce/rerank and llm for cached provider review.", "in progress", "Provider sources and catalogs are being verified.", "Builds, models, fallbacks and raw envelopes are not verified together."),
  feature("Grounded assistant panel", "Explain, repair and suggest from diagnostics, catalog and loaded extensions.", "partial", "Line repair and agent messages provide bounded actions.", "A multi-turn grounded panel is absent."),
  feature("Prompt and model catalogs", "Browse supported prompts/providers/models before running a provider operation.", "in progress", "Relevant catalog capabilities are identified.", "Unavailable provider/model pairs are not rejected in-app."),
  feature("CLI conversations as results", "Return a cancellable CLI-agent reply as a recorded pad result.", "planned", "MCP/messages provide durable boundaries.", "Discovery, delivery and result rendering are absent."),
  feature("LLM judge and closure", "Preserve every model judgment, refusal, error and closure decision.", "partial", "Prior SQL workflows define the intended records.", "They are not connected to current providers in-app."),
  feature("Embeddings and semantic retrieval", "Find related SQL, instructions and prior work by meaning.", "planned", "Pad history and approved queries provide a provenance-rich corpus.", "Model/index lifecycle and retrieval quality remain unmeasured."),
  feature("FastAPI comparison", "Compare Quackapi/FastAPI with identical analytics, HTTP, streaming, auth and queue workloads.", "implemented", "All 240 bounded measured responses passed correctness gates.", "The run used 1.5.4 artifacts and is not a production forecast."),
  feature("Incremental repository approval", "Turn inventory evidence into small checked source rewrites with human approval.", "partial", "Proposals bind source, diff, revision, hashes, LOC delta and PR head.", "Most unresolved records still need review units."),
  feature("Capability reduction evidence", "Measure equivalent rewritten capabilities under one LOC rule.", "implemented", "Four bounded comparisons show 39.1%–78.8% application-owned reductions.", "Each rewrite still needs its own evidence."),
  feature("Native packaging and smoke tests", "Verify keys, targets, cancellation, autocomplete, agents and providers in one macOS artifact.", "in progress", "Frontend build/browser checks pass and native modules compile.", "The complete packaged checklist has not passed on one current artifact."),
  feature("EXT-001 · Missing dev startup target", "Diagnose startup when the expected dev connection/target is absent without silently substituting another service.", "in progress", "The board records the issue and current target state remains visible.", "Startup SQL and packaged connection state need a focused live reproduction."),
  feature("Terminal mode pad", "Open a terminal-mode pad in the same Quackpad, inherit the originating pad's cwd, show soft Tab-accepted suggestions, and submit explicit commands through a ShellFS command pipe as relations.", "planned", "Bounded research separates a relational ShellFS runner from the PTY runner required for interactive agent chats.", "No terminal runtime is implemented; both runner contracts and their cancellation behavior remain untested."),
];

export const features: FeatureRecord[] = [...platformFeatures, ...savedPadRequirements];

export function renderFeatureBoard(dialog: HTMLDialogElement, list: HTMLElement): void {
  list.replaceChildren(...features.map((record) => {
    const card = document.createElement("article");
    card.className = "feature-card";
    card.dataset.status = record.status;
    const title = document.createElement("h3");
    title.textContent = record.feature;
    const status = document.createElement("span");
    status.className = "feature-status";
    status.textContent = record.status;
    const behavior = document.createElement("p");
    behavior.textContent = record.behavior;
    const evidence = document.createElement("p");
    evidence.className = "feature-evidence";
    evidence.textContent = `Evidence: ${record.evidence}`;
    const gap = document.createElement("p");
    gap.className = "feature-gap";
    gap.textContent = `Gap: ${record.gap}`;
    card.append(title, status, behavior, evidence, gap);
    if (record.sources?.length) {
      const sources = document.createElement("div");
      sources.className = "feature-sources";
      sources.append(...record.sources.map((item) => {
        const row = document.createElement("p");
        row.textContent = `Source: ${item.path}:L${item.lines} — “${item.quote}”`;
        return row;
      }));
      card.append(sources);
    }
    return card;
  }));
  dialog.addEventListener("click", (event) => {
    if (event.target === dialog) dialog.close();
  });
}
