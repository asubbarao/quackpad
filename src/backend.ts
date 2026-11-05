// Typed bridge to the Rust side. Outside Tauri (plain browser, UI tests) a
// small in-memory mock stands in so the editor can be exercised on its own.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { splitStatements } from "./sqltext";

export interface ColumnInfo {
  name: string;
  type: string;
  numeric: boolean;
}

export interface ResultSet {
  columns: ColumnInfo[];
  rows: (string | null)[][];
  row_count: number;
  truncated: boolean;
}

export interface RunError {
  message: string;
  statement_index: number;
  start: number;
  end: number;
}

export interface RunResponse {
  target: string;
  statement_count: number;
  executed: number;
  result: ResultSet | null;
  error: RunError | null;
  interrupted: boolean;
  elapsed_ms: number;
}

export interface Diagnostic {
  severity: "error" | "warning";
  message: string;
  start: number;
  end: number;
}

export interface FunctionInfo {
  name: string;
  kind: string;
  params: string[];
  param_types: string[];
  return_type: string | null;
  varargs: string | null;
  description: string | null;
  examples: string[];
  database: string | null;
  schema: string | null;
  extension?: string | null;
}

export interface CatalogTable {
  database: string;
  schema: string;
  name: string;
  kind: string;
  columns: { name: string; type: string }[];
}

export interface Catalog {
  target: string;
  targets: string[];
  current_database: string;
  current_schema: string;
  databases: string[];
  tables: CatalogTable[];
  functions: FunctionInfo[];
  keywords: string[];
  types: string[];
  settings: string[];
  warnings: string[];
}

export interface ExtIndex {
  duckdb_version: string;
  extensions: string[];
  functions: FunctionInfo[];
  failures: { extension: string; error: string }[];
}

export interface IndexProgress {
  done: number;
  total: number;
  extension: string;
}

export interface AppInfo {
  config_dir: string;
  duckdb_version: string;
}

export type TextFile = "page" | "startup";

// ---------- canvases ----------
//
// Canvas runs and approvals name immutable stored revisions. Offsets are
// UTF-16 code units, matching Monaco and the Rust bridge.

export interface CanvasSummary {
  id: string;
  title: string;
  revision: number;
  updated_at: string;
}

export interface CanvasDetail {
  id: string;
  title: string;
  sql: string;
  revision: number;
  content_hash: string;
  author: string;
  updated_at: string;
  kind?: "agent" | "file";
  file_path?: string | null;
}

export interface SaveConflict {
  revision: number;
  sql: string;
}

export interface CanvasSaveResult {
  ok: boolean;
  revision: number;
  conflict?: SaveConflict;
}

export interface CanvasRun {
  /** The rows of this run were dropped under the unsaved canvas rule. */
  result_dropped?: boolean;
  id: string;
  canvas_id: string;
  revision: number;
  start: number | null;
  end: number | null;
  sql: string;
  target: string;
  result: ResultSet | null;
  error: RunError | null;
  elapsed_ms: number;
  created_at: string;
  diff_hash: string;
  state: "pending" | "running" | "succeeded" | "failed" | "cancelled" | "unknown";
  requested_by?: string;
}

export interface CanvasMessage {
  id: string;
  canvas_id: string;
  revision: number;
  content_hash: string;
  start_utf16: number | null;
  end_utf16: number | null;
  selection_sql: string | null;
  run_id: string | null;
  author: string;
  recipient: string | null;
  body: string;
  created_at: string;
}

export interface CanvasAcknowledgement {
  id: string;
  canvas_id: string;
  message_id: string | null;
  revision: number;
  content_hash: string;
  start_utf16: number;
  end_utf16: number;
  instruction_sql: string;
  actor: string;
  note: string;
  created_at: string;
}

export interface CanvasReview {
  id: string;
  canvas_id: string;
  revision: number;
  diff_hash: string;
  approved: boolean;
  approved_at: string;
  note: string | null;
  current: boolean;
}

export interface SourceProvenance {
  repo: string;
  ref: string;
  path: string;
  blob_hash: string;
  span_start: number;
  span_end: number;
}

export interface CanvasProposalApproval {
  id: string;
  proposal_id: string;
  diff_hash: string;
  replacement_revision: number;
  replacement_hash: string;
  pr_head_sha: string | null;
  reviewer: string;
  approved_at: string;
  current: boolean;
}

export interface CanvasProposal {
  id: string;
  canvas_id: string;
  source: SourceProvenance;
  original_sql: string;
  replacement_sql: string;
  replacement_revision: number;
  replacement_hash: string;
  diff_text: string;
  diff_hash: string;
  pr_url: string | null;
  head_sha: string | null;
  proposer: string;
  created_at: string;
  original_loc: number;
  replacement_loc: number;
  approvals: CanvasProposalApproval[];
}

export interface RepairSqlRequest {
  sql: string;
  before: string | null;
  diagnostics: string[];
  canvas_id: string | null;
  revision: number | null;
}

export interface Backend {
  choosePath(kind: "open" | "save" | "folder", defaultPath?: string): Promise<string | null>;
  padAction(request: Record<string, unknown>): Promise<any>;
  runSql(sql: string): Promise<RunResponse>;
  setTarget(target: string): Promise<void>;
  /** null when a newer lint request superseded this one. */
  lint(generation: number, sql: string): Promise<Diagnostic[] | null>;
  cancel(): Promise<void>;
  catalog(): Promise<Catalog>;
  reconnect(): Promise<RunResponse>;
  startupReport(): Promise<RunResponse | null>;
  loadText(name: TextFile): Promise<string>;
  saveText(name: TextFile, text: string): Promise<void>;
  appInfo(): Promise<AppInfo>;
  extIndex(): Promise<ExtIndex | null>;
  rebuildExtIndex(allCommunity: boolean): Promise<void>;
  on<T>(event: string, cb: (payload: T) => void): Promise<void>;
  repairSql(request: RepairSqlRequest): Promise<string>;

  canvasList(): Promise<CanvasSummary[]>;
  canvasCreate(title: string, sql: string): Promise<CanvasDetail>;
  canvasGet(id: string): Promise<CanvasDetail>;
  canvasSave(id: string, expectedRevision: number, sql: string): Promise<CanvasSaveResult>;
  canvasRun(id: string, revision: number, start?: number, end?: number): Promise<CanvasRun>;
  canvasCancel(runId: string): Promise<void>;
  canvasRuns(id: string): Promise<CanvasRun[]>;
  canvasRunGet(runId: string): Promise<CanvasRun>;
  canvasApprove(id: string, revision: number, diffHash: string): Promise<CanvasReview>;
  canvasReviews(id: string): Promise<CanvasReview[]>;
  canvasProposals(id: string): Promise<CanvasProposal[]>;
  canvasApproveProposal(proposalId: string, diffHash: string, headSha?: string): Promise<CanvasProposalApproval>;
  canvasMessages(id: string): Promise<CanvasMessage[]>;
  canvasSendMessage(id: string, revision: number, contentHash: string, startUtf16: number | undefined, endUtf16: number | undefined, runId: string | undefined, recipient: string, body: string): Promise<CanvasMessage>;
  canvasAcknowledgements(id: string): Promise<CanvasAcknowledgement[]>;
  canvasFocus(id: string): Promise<void>;
}

const tauriBackend: Backend = {
  choosePath: async (kind, defaultPath) => {
    if (kind === "save") return saveDialog({
      title: "Save SQL file as", defaultPath,
      filters: [{ name: "SQL files", extensions: ["sql"] }],
    });
    const selected = await openDialog({
      title: kind === "folder" ? "Choose working folder" : "Open SQL file",
      directory: kind === "folder", multiple: false, defaultPath,
      filters: kind === "folder" ? undefined : [{ name: "SQL files", extensions: ["sql"] }],
    });
    return typeof selected === "string" ? selected : null;
  },
  padAction: (request) => invoke("pad_action", { request }),
  runSql: (sql) => invoke("run_sql", { sql }),
  setTarget: (target) => invoke("set_target", { target }),
  lint: (generation, sql) => invoke("lint_sql", { generation, sql }),
  cancel: () => invoke("cancel"),
  catalog: () => invoke("get_catalog"),
  reconnect: () => invoke("reconnect"),
  startupReport: () => invoke("startup_report"),
  loadText: (name) => invoke("load_text", { name }),
  saveText: (name, text) => invoke("save_text", { name, text }),
  appInfo: () => invoke("app_info"),
  extIndex: () => invoke("get_ext_index"),
  rebuildExtIndex: (allCommunity) => invoke("rebuild_ext_index", { allCommunity }),
  on: async (event, cb) => {
    await listen(event, (e) => cb(e.payload as never));
  },
  repairSql: (request) => invoke("repair_sql", { request }),

  canvasList: () => invoke("canvas_list"),
  canvasCreate: (title, sql) => invoke("canvas_create", { title, sql }),
  canvasGet: (id) => invoke("canvas_get", { id }),
  canvasSave: (id, expectedRevision, sql) => invoke("canvas_save", { id, expectedRevision, sql }),
  canvasRun: (id, revision, start, end) => invoke("canvas_run", { id, revision, start, end }),
  canvasCancel: (runId) => invoke("canvas_cancel", { runId }),
  canvasRuns: (id) => invoke("canvas_runs", { id }),
  canvasRunGet: (runId) => invoke("canvas_run_get", { runId }),
  canvasApprove: (id, revision, diffHash) => invoke("canvas_approve", { id, revision, diffHash }),
  canvasReviews: (id) => invoke("canvas_reviews", { id }),
  canvasProposals: (id) => invoke("canvas_proposals", { id }),
  canvasApproveProposal: (proposalId, diffHash, headSha) => invoke("canvas_approve_proposal", { proposalId, diffHash, headSha }),
  canvasMessages: (id) => invoke("canvas_messages", { id }),
  canvasSendMessage: (id, revision, contentHash, startUtf16, endUtf16, runId, recipient, body) => invoke("canvas_send_message", { id, revision, contentHash, startUtf16, endUtf16, runId, recipient, body }),
  canvasAcknowledgements: (id) => invoke("canvas_acknowledgements", { id }),
  canvasFocus: (id) => invoke("canvas_focus", { id }),
};

interface MockCanvas {
  id: string;
  title: string;
  sql: string;
  revision: number;
  content_hash: string;
  author: string;
  updated_at: string;
}

interface MockState {
  agentSessions: any[];
  agentMessages: Record<string, any[]>;
  runs: string[];
  files: Record<string, string>;
  cancels: number;
  delayMs: number;
  saveDelayMs: number;
  runDelayMs: number;
  failNextSave: number;
  repairDelayMs: number;
  failNextRepair: number;
  repairReplacement: string | null;
  repairCalls: RepairSqlRequest[];
  target: string;
  lints: number;
  canvases: Record<string, MockCanvas>;
  canvasRevisions: Record<string, Record<number, string>>;
  canvasRevisionHashes: Record<string, Record<number, string>>;
  canvasRuns: Record<string, CanvasRun[]>;
  canvasReviews: Record<string, CanvasReview[]>;
  canvasProposals: Record<string, CanvasProposal[]>;
  canvasMessages: Record<string, CanvasMessage[]>;
  canvasAcknowledgements: Record<string, CanvasAcknowledgement[]>;
  canvasFocusCalls: string[];
  canvasSaveCalls: { id: string; revision: number; sql: string }[];
  remoteSave: (id: string, sql: string) => void;
  approve: (id: string, revision: number, diffHash: string) => Promise<CanvasReview>;
  approveProposal: (proposalId: string, diffHash: string, headSha?: string) => Promise<CanvasProposalApproval>;
  sendMessage: (id: string, revision: number, contentHash: string, startUtf16: number | undefined, endUtf16: number | undefined, runId: string | undefined, recipient: string, body: string) => Promise<CanvasMessage>;
  ackInstruction: (id: string, revision: number, contentHash: string, startUtf16: number, endUtf16: number, messageId: string | null, note: string, actor: string) => Promise<CanvasAcknowledgement>;
  nextId: number;
  emit: (event: string, payload: unknown) => void;
}

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
    __mock?: MockState;
  }
}

function hash(s: string): string {
  let h = 5381;
  for (let i = 0; i < s.length; i++) h = ((h << 5) + h + s.charCodeAt(i)) | 0;
  return (h >>> 0).toString(16);
}

function mockBackend(): Backend {
  const feedback: Record<string, any[]> = {};
  const listeners: Record<string, ((payload: any) => void)[]> = {};
  const state: MockState = (window.__mock = {
    agentSessions: [],
    agentMessages: {},
    runs: [] as string[],
    files: { page: "select 42 as answer;\n", startup: "-- startup\n" } as Record<string, string>,
    cancels: 0,
    delayMs: 0,
    saveDelayMs: 0,
    runDelayMs: 0,
    failNextSave: 0,
    repairDelayMs: 0,
    failNextRepair: 0,
    repairReplacement: null,
    repairCalls: [],
    target: "remote",
    lints: 0,
    canvases: {} as Record<string, MockCanvas>,
    canvasRevisions: {} as Record<string, Record<number, string>>,
    canvasRevisionHashes: {} as Record<string, Record<number, string>>,
    canvasRuns: {} as Record<string, CanvasRun[]>,
    canvasReviews: {} as Record<string, CanvasReview[]>,
    canvasProposals: {} as Record<string, CanvasProposal[]>,
    canvasMessages: {} as Record<string, CanvasMessage[]>,
    canvasAcknowledgements: {} as Record<string, CanvasAcknowledgement[]>,
    canvasFocusCalls: [] as string[],
    canvasSaveCalls: [],
    remoteSave: (_id: string, _sql: string) => { throw new Error("mock is not ready"); },
    approve: async (_id: string, _revision: number, _diffHash: string) => { throw new Error("mock is not ready"); },
    approveProposal: async (_proposalId: string, _diffHash: string, _headSha?: string) => { throw new Error("mock is not ready"); },
    sendMessage: async () => { throw new Error("mock is not ready"); },
    ackInstruction: async () => { throw new Error("mock is not ready"); },
    nextId: 1,
    emit: (event: string, payload: unknown) => {
      for (const cb of listeners[event] ?? []) cb(payload);
    },
  });
  const fn = (name: string, params: string[], types: string[], ret: string, description: string, extension?: string): FunctionInfo => ({
    name, kind: "scalar", params, param_types: types, return_type: ret, varargs: null, description,
    examples: [], database: "system", schema: "main", extension: extension ?? null,
  });
  const catalog: Catalog = {
    target: "remote",
    targets: ["local", "remote"],
    current_database: "memory",
    current_schema: "main",
    databases: ["memory", "remote"],
    tables: [
      { database: "memory", schema: "main", name: "events", kind: "table", columns: [
        { name: "event_id", type: "BIGINT" }, { name: "event_type", type: "VARCHAR" }, { name: "created_at", type: "TIMESTAMP" },
      ] },
      { database: "remote", schema: "sales", name: "orders", kind: "table", columns: [
        { name: "order_id", type: "BIGINT" }, { name: "amount", type: "DECIMAL(18,2)" },
      ] },
    ],
    functions: [
      fn("regexp_replace", ["string", "regex", "replacement"], ["VARCHAR", "VARCHAR", "VARCHAR"], "VARCHAR", "Replaces the matching part."),
      fn("regexp_replace", ["string", "regex", "replacement", "options"], ["VARCHAR", "VARCHAR", "VARCHAR", "VARCHAR"], "VARCHAR", "Replaces the matching part."),
      fn("date_trunc", ["part", "timestamp"], ["VARCHAR", "TIMESTAMP"], "TIMESTAMP", "Truncate to specified precision"),
      { ...fn("read_csv", ["col0", "header"], ["VARCHAR", "BOOLEAN"], "", "Read a CSV file"), kind: "table", return_type: null },
    ],
    keywords: ["select", "from", "where", "group", "order", "by", "join", "as", "on", "limit"],
    types: ["BIGINT", "VARCHAR", "TIMESTAMP"],
    settings: ["threads", "memory_limit"],
    warnings: [],
  };
  const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
  const api: Backend = {
    async runSql(sql) {
      state.runs.push(sql);
      if (state.delayMs) await sleep(state.delayMs);
      const spans = splitStatements(sql);
      const bad = spans.findIndex((s) => sql.slice(s.start, s.end).includes("boom"));
      if (bad >= 0) {
        return {
          target: state.target, statement_count: spans.length, executed: bad, result: null, interrupted: false, elapsed_ms: 1,
          error: { message: "Catalog Error: boom", statement_index: bad, start: spans[bad].start, end: spans[bad].end },
        };
      }
      if (sql.includes("nested_result")) {
        return {
          target: state.target, statement_count: spans.length, executed: spans.length, error: null, interrupted: false, elapsed_ms: 2,
          result: { columns: [{ name: "categories", type: "STRUCT[]", numeric: false }],
            rows: [[JSON.stringify([{ id: "basic_info", name: null, sections: [{ id: "about" }] }])]], row_count: 1, truncated: false },
        };
      }
      const rows = Array.from({ length: sql.includes("many") ? 5000 : 1 }, (_, i) => [sql, i % 3 === 0 ? null : String(i)]);
      return {
        target: state.target, statement_count: spans.length, executed: spans.length, error: null, interrupted: false, elapsed_ms: 2,
        result: { columns: [{ name: "sql", type: "VARCHAR", numeric: false }, { name: "n", type: "BIGINT", numeric: true }], rows, row_count: rows.length, truncated: false },
      };
    },
    async setTarget(t) { state.target = t; },
    async lint(_generation, sql) {
      state.lints++;
      const out: Diagnostic[] = [];
      for (const m of sql.matchAll(/\bnope\w*/g)) {
        out.push({ severity: "warning", message: `Binder Error: Referenced column "${m[0]}" not found`, start: m.index!, end: m.index! + m[0].length });
      }
      for (const m of sql.matchAll(/\b(?:selec|seect)\b/g)) {
        out.push({ severity: "error", message: `Parser Error: syntax error at or near "${m[0]}"`, start: m.index!, end: m.index! + m[0].length });
      }
      return out;
    },
    async cancel() { state.cancels++; },
    async catalog() { return { ...catalog, target: state.target }; },
    async reconnect() { return { target: state.target, statement_count: 0, executed: 0, result: null, error: null, interrupted: false, elapsed_ms: 0 }; },
    async startupReport() { return { target: state.target, statement_count: 0, executed: 0, result: null, error: null, interrupted: false, elapsed_ms: 0 }; },
    async loadText(name) { return state.files[name] ?? ""; },
    async saveText(name, text) { state.files[name] = text; },
    async appInfo() { return { config_dir: "(mock)", duckdb_version: "mock" }; },
    async extIndex() {
      return { duckdb_version: "mock", extensions: ["h3"], failures: [], functions: [
        fn("h3_latlng_to_cell", ["lat", "lng", "resolution"], ["DOUBLE", "DOUBLE", "INTEGER"], "UBIGINT", "Convert lat/lng to an H3 cell", "h3"),
      ] };
    },
    async rebuildExtIndex() {},
    async on(event, cb) {
      (listeners[event] ??= []).push(cb);
    },
    async repairSql(request) {
      state.repairCalls.push({ ...request, diagnostics: [...request.diagnostics] });
      if (state.repairDelayMs) await sleep(state.repairDelayMs);
      if (state.failNextRepair > 0) {
        state.failNextRepair--;
        throw new Error("Ollama is unavailable");
      }
      return state.repairReplacement ?? request.sql.replace(/\bseect\b/g, "select");
    },

    async choosePath() { return (state as any).nextSavePath ?? null; },
    async padAction(request) {
      const id = String(request.id ?? "");
      switch (request.action) {
        case "agent_sessions": return structuredClone(state.agentSessions ?? []);
        case "agent_session_messages": return { items: structuredClone(state.agentMessages?.[`${request.source}:${request.session_id}`] ?? []), has_earlier: false };
        case "extension_detail": return {extension:request.extension,target:"remote",status:{installed:true,loaded:false,installed_from:"community"},metadata:null,docs:[],warnings:["ext_catalog_clean is unavailable on remote"]};
        case "feedback_list": return structuredClone(feedback[id] ?? []);
        case "feedback_add": {
          const f=structuredClone(request.feedback) as any;
          const stored=state.canvasRevisions[f.canvas_id]?.[f.revision];
          if(stored==null||state.canvasRevisionHashes[f.canvas_id]?.[f.revision]!==f.content_hash) throw new Error("Feedback revision mismatch");
          const run=state.canvasRuns[f.canvas_id]?.find(r=>r.id===f.run_id);
          if(f.run_id&&(!run||run.revision!==f.revision)) throw new Error("Feedback run mismatch");
          const note={...f,id:`feedback-${state.nextId++}`,author:"human",resolved:false,
            sql:f.start_utf16==null?stored:stored.slice(f.start_utf16,f.end_utf16),
            run:run?{id:run.id,target:run.target,state:run.state,row_count:run.result?.row_count??null,
              truncated:run.result?.truncated??null,error:run.error?.message??null,
              cells:f.cells&&run.result?{columns:run.result.columns.slice(f.cells.c0,f.cells.c1+1),rows:run.result.rows.slice(f.cells.r0,f.cells.r1+1).map(row=>row.slice(f.cells.c0,f.cells.c1+1))}:null}:null};
          (feedback[f.canvas_id]??=[]).push(note);state.emit("canvas-changed",{id:f.canvas_id});return structuredClone(note);
        }
        case "feedback_resolve": {
          const note=feedback[id]?.find(f=>f.id===request.feedback_id);
          if(!note) throw new Error("Feedback not found");note.resolved=request.resolved;return {ok:true};
        }
        case "ui_load": return JSON.parse(localStorage.getItem("quackpad.tabs") ?? '{"tabs":[],"active":null}');
        case "ui_save": localStorage.setItem("quackpad.tabs", JSON.stringify(request.state)); return { ok: true };
        case "sync_files": return [];
        case "save_file": (state.canvases[id] as any).file_path=request.path; return {path:request.path,revision:state.canvases[id].revision};
        case "draft": return { ok: true };
        case "state": return {target: "local", cwd: null};
        case "rename": state.canvases[id].title=String(request.title); return state.canvases[id];
        case "share": return {url: `http://127.0.0.1:9449/s/${id}${request.revision ? `-r${request.revision}` : ""}`, token: id};
        case "resolve": {
          const raw=String(request.reference).replace("quackpad://pad/", "");
          const reference=raw.includes("/s/") ? raw.split("/s/")[1].split(/[/?#]/)[0] : raw;
          const c=state.canvases[reference]; if (!c) throw new Error(`Unknown canvas: ${reference}`); return {...c,feedback:structuredClone(feedback[reference]??[])};
        }
        case "revoke_share": return {revoked:true};
        case "configure": return request;
        case "catalog": return api.catalog();
        case "lint": return api.lint(0, String(request.sql));
        default: throw new Error(`Unsupported mock pad action: ${request.action}`);
      }
    },
    async canvasList() {
      return Object.values(state.canvases).map(({ id, title, revision, updated_at }) => ({ id, title, revision, updated_at }));
    },
    async canvasCreate(title, sql) {
      const id = `c${state.nextId++}`;
      const detail: MockCanvas = { id, title, sql, revision: 1, content_hash: hash(sql), author: "human", updated_at: new Date().toISOString() };
      state.canvases[id] = detail;
      state.canvasRevisions[id] = { 1: sql };
      state.canvasRevisionHashes[id] = { 1: detail.content_hash };
      state.canvasRuns[id] = [];
      state.canvasReviews[id] = [];
      state.canvasProposals[id] = [];
      state.canvasMessages[id] = [];
      state.canvasAcknowledgements[id] = [];
      state.emit("canvas-changed", { id });
      return { ...detail };
    },
    async canvasGet(id) {
      const c = state.canvases[id];
      if (!c) throw new Error(`Unknown canvas: ${id}`);
      return { ...c };
    },
    async canvasSave(id, expectedRevision, sql) {
      const c = state.canvases[id];
      if (!c) throw new Error(`Unknown canvas: ${id}`);
      state.canvasSaveCalls.push({ id, revision: expectedRevision, sql });
      if (state.saveDelayMs) await sleep(state.saveDelayMs);
      if (state.failNextSave > 0) {
        state.failNextSave--;
        throw new Error("Injected canvas save failure");
      }
      if (c.revision !== expectedRevision) {
        return { ok: false, revision: c.revision, conflict: { revision: c.revision, sql: c.sql } };
      }
      c.revision++;
      c.sql = sql;
      c.content_hash = hash(sql);
      c.updated_at = new Date().toISOString();
      state.canvasRevisions[id][c.revision] = sql;
      state.canvasRevisionHashes[id][c.revision] = c.content_hash;
      state.emit("canvas-changed", { id });
      return { ok: true, revision: c.revision };
    },
    async canvasRun(id, revision, start, end) {
      const c = state.canvases[id];
      if (!c) throw new Error(`Unknown canvas: ${id}`);
      const stored = state.canvasRevisions[id]?.[revision];
      if (stored == null) throw new Error(`Canvas ${id} has no revision ${revision}`);
      if ((start == null) !== (end == null)) throw new Error("Run selection needs both start and end");
      if (start != null && end != null && (!Number.isInteger(start) || !Number.isInteger(end) || start < 0 || end <= start || end > stored.length || splitsSurrogate(stored, start) || splitsSurrogate(stored, end))) {
        throw new Error(`Selection ${start}..${end} is outside revision ${revision}`);
      }
      const text = start != null && end != null ? stored.slice(start, end) : stored;
      const run: CanvasRun = {
        id: `r${state.nextId++}`,
        canvas_id: id,
        revision,
        start: start ?? null,
        end: end ?? null,
        sql: text,
        target: state.target,
        result: null,
        error: null,
        elapsed_ms: 0,
        created_at: new Date().toISOString(),
        diff_hash: hash(stored),
        state: "pending",
        requested_by: "human",
      };
      (state.canvasRuns[id] ??= []).push(run);
      void (async () => {
        await sleep(state.runDelayMs || state.delayMs);
        if (run.state === "cancelled") return;
        run.state = "running";
        const spans = splitStatements(text);
        const bad = spans.findIndex((s) => text.slice(s.start, s.end).includes("boom"));
        if (bad >= 0) {
          run.error = { message: "Catalog Error: boom", statement_index: bad, start: spans[bad].start, end: spans[bad].end };
          run.state = "failed";
        } else {
          const rows = Array.from({ length: text.includes("many") ? 5000 : 1 }, (_, i) => [text, i % 3 === 0 ? null : String(i)]);
          run.result = { columns: [{ name: "sql", type: "VARCHAR", numeric: false }, { name: "n", type: "BIGINT", numeric: true }], rows, row_count: rows.length, truncated: false };
          run.state = "succeeded";
        }
        run.elapsed_ms = 2;
        state.emit("canvas-changed", { id });
      })();
      return { ...run };
    },
    async canvasCancel(runId) {
      const run = Object.values(state.canvasRuns).flat().find((candidate) => candidate.id === runId);
      if (!run) throw new Error(`Unknown run: ${runId}`);
      if (run.state === "pending" || run.state === "running") {
        run.state = "cancelled";
        run.error = { message: "cancelled", statement_index: 0, start: 0, end: 0 };
      }
    },
    async canvasRuns(id) {
      return (state.canvasRuns[id] ?? []).map((run) => ({ ...run, result: null }));
    },
    async canvasRunGet(runId) {
      const run = Object.values(state.canvasRuns).flat().find((candidate) => candidate.id === runId);
      if (!run) throw new Error(`Unknown run: ${runId}`);
      return { ...run };
    },
    async canvasApprove(id, revision, diffHash) {
      const c = state.canvases[id];
      if (!c) throw new Error(`Unknown canvas: ${id}`);
      if (c.revision !== revision) throw new Error(`Canvas ${id} changed: expected revision ${revision}, current revision is ${c.revision}`);
      if (c.content_hash !== diffHash) throw new Error(`Canvas ${id} revision ${revision} hash does not match`);
      const review: CanvasReview = {
        id: `v${state.nextId++}`,
        canvas_id: id,
        revision,
        diff_hash: diffHash,
        approved: true,
        approved_at: new Date().toISOString(),
        note: null,
        current: true,
      };
      (state.canvasReviews[id] ??= []).push(review);
      return review;
    },
    async canvasReviews(id) {
      const c = state.canvases[id];
      return (state.canvasReviews[id] ?? []).map((r) => ({ ...r, current: !!c && r.revision === c.revision && r.diff_hash === c.content_hash }));
    },
    async canvasProposals(id) {
      const c = state.canvases[id];
      return (state.canvasProposals[id] ?? []).map((p) => ({
        ...p,
        approvals: p.approvals.map((a) => ({ ...a, current: !!c && p.replacement_revision === c.revision && p.replacement_hash === c.content_hash })),
      }));
    },
    async canvasApproveProposal(proposalId, diffHash, headSha) {
      const proposal = Object.values(state.canvasProposals).flat().find((p) => p.id === proposalId);
      if (!proposal) throw new Error(`Unknown proposal: ${proposalId}`);
      const c = state.canvases[proposal.canvas_id];
      if (proposal.diff_hash !== diffHash) throw new Error(`Review proposal ${proposalId} hash does not match`);
      if (headSha != null && proposal.head_sha !== headSha) throw new Error(`Review proposal ${proposalId} names ${proposal.head_sha}, not ${headSha}`);
      if (!c || c.revision !== proposal.replacement_revision || c.content_hash !== proposal.replacement_hash) throw new Error(`Canvas ${proposal.canvas_id} changed since this proposal`);
      const approval: CanvasProposalApproval = {
        id: `pa${state.nextId++}`, proposal_id: proposalId, diff_hash: diffHash,
        replacement_revision: proposal.replacement_revision, replacement_hash: proposal.replacement_hash,
        pr_head_sha: proposal.head_sha, reviewer: "human", approved_at: new Date().toISOString(), current: true,
      };
      proposal.approvals.push(approval);
      return approval;
    },
    async canvasMessages(id) {
      return (state.canvasMessages[id] ?? []).map((message) => ({ ...message }));
    },
    async canvasSendMessage(id, revision, contentHash, startUtf16, endUtf16, runId, recipient, body) {
      const stored = state.canvasRevisions[id]?.[revision];
      if (stored == null) throw new Error(`Canvas ${id} has no revision ${revision}`);
      if (state.canvasRevisionHashes[id]?.[revision] !== contentHash) throw new Error(`Canvas ${id} revision ${revision} hash does not match`);
      validateRange(stored, startUtf16, endUtf16);
      const run = runId ? state.canvasRuns[id]?.find((candidate) => candidate.id === runId) : undefined;
      if (runId && (!run || run.revision !== revision || run.diff_hash !== contentHash)) throw new Error(`Run ${runId} does not belong to canvas ${id} revision ${revision}`);
      if (!recipient.trim() || !body.trim()) throw new Error("Recipient and message are required");
      const message: CanvasMessage = {
        id: `m${state.nextId++}`, canvas_id: id, revision, content_hash: contentHash,
        start_utf16: startUtf16 ?? null, end_utf16: endUtf16 ?? null,
        selection_sql: startUtf16 == null ? null : stored.slice(startUtf16, endUtf16),
        run_id: runId ?? null, author: "human", recipient: recipient.trim(), body: body.trim(), created_at: new Date().toISOString(),
      };
      (state.canvasMessages[id] ??= []).push(message);
      state.emit("canvas-changed", { id });
      return { ...message };
    },
    async canvasAcknowledgements(id) {
      return (state.canvasAcknowledgements[id] ?? []).map((ack) => ({ ...ack }));
    },
    async canvasFocus(id) {
      state.canvasFocusCalls.push(id);
    },
  };
  state.remoteSave = (id, sql) => {
    const c = state.canvases[id];
    if (!c) throw new Error(`Unknown canvas: ${id}`);
    c.revision++;
    c.sql = sql;
    c.content_hash = hash(sql);
    c.updated_at = new Date().toISOString();
    state.canvasRevisions[id][c.revision] = sql;
    state.canvasRevisionHashes[id][c.revision] = c.content_hash;
    state.emit("canvas-changed", { id });
  };
  state.approve = (id, revision, diffHash) => api.canvasApprove(id, revision, diffHash);
  state.approveProposal = (proposalId, diffHash, headSha) => api.canvasApproveProposal(proposalId, diffHash, headSha);
  state.sendMessage = (id, revision, contentHash, startUtf16, endUtf16, runId, recipient, body) => api.canvasSendMessage(id, revision, contentHash, startUtf16, endUtf16, runId, recipient, body);
  state.ackInstruction = async (id, revision, contentHash, startUtf16, endUtf16, messageId, note, actor) => {
    const stored = state.canvasRevisions[id]?.[revision];
    if (stored == null) throw new Error(`Canvas ${id} has no revision ${revision}`);
    if (state.canvasRevisionHashes[id]?.[revision] !== contentHash) throw new Error(`Canvas ${id} revision ${revision} hash does not match`);
    validateRange(stored, startUtf16, endUtf16);
    const instruction = stored.slice(startUtf16, endUtf16);
    const message = messageId ? state.canvasMessages[id]?.find((candidate) => candidate.id === messageId) : undefined;
    if (messageId && (!message || message.revision !== revision || message.content_hash !== contentHash || message.start_utf16 !== startUtf16 || message.end_utf16 !== endUtf16)) {
      throw new Error(`Message ${messageId} does not name this source revision and range`);
    }
    if (!messageId && !instruction.split("\n").filter((line) => line.trim()).every((line) => /^\s*--#/.test(line))) throw new Error("An instruction acknowledgement must name --# lines");
    if (!actor.trim() || !note.trim()) throw new Error("Actor and acknowledgement note are required");
    const ack: CanvasAcknowledgement = {
      id: `a${state.nextId++}`, canvas_id: id, message_id: messageId, revision, content_hash: contentHash,
      start_utf16: startUtf16, end_utf16: endUtf16, instruction_sql: instruction,
      actor: actor.trim(), note: note.trim(), created_at: new Date().toISOString(),
    };
    (state.canvasAcknowledgements[id] ??= []).push(ack);
    state.emit("canvas-changed", { id });
    return { ...ack };
  };
  return api;
}

function validateRange(text: string, start?: number, end?: number): void {
  if ((start == null) !== (end == null)) throw new Error("Selection needs both start and end");
  if (start != null && end != null && (!Number.isInteger(start) || !Number.isInteger(end) || start < 0 || end <= start || end > text.length || splitsSurrogate(text, start) || splitsSurrogate(text, end))) {
    throw new Error(`Selection ${start}..${end} is outside the stored revision`);
  }
}

function splitsSurrogate(text: string, offset: number): boolean {
  const before = text.charCodeAt(offset - 1);
  const after = text.charCodeAt(offset);
  return before >= 0xd800 && before <= 0xdbff && after >= 0xdc00 && after <= 0xdfff;
}

export const backend: Backend = window.__TAURI_INTERNALS__ ? tauriBackend : mockBackend();
