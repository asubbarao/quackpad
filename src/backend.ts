// Typed bridge to the Rust side. Outside Tauri (plain browser, UI tests) a
// small in-memory mock stands in so the editor can be exercised on its own.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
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

export interface Backend {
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
}

const tauriBackend: Backend = {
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
};

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
    __mock?: { runs: string[]; files: Record<string, string>; cancels: number; delayMs: number; target: string; lints: number };
  }
}

function mockBackend(): Backend {
  const state = (window.__mock = { runs: [] as string[], files: { page: "select 42 as answer;\n", startup: "-- startup\n" } as Record<string, string>, cancels: 0, delayMs: 0, target: "remote", lints: 0 });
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
  return {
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
      for (const m of sql.matchAll(/\bselec\b/g)) {
        out.push({ severity: "error", message: 'Parser Error: syntax error at or near "selec"', start: m.index!, end: m.index! + 5 });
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
    async on() {},
  };
}

export const backend: Backend = window.__TAURI_INTERNALS__ ? tauriBackend : mockBackend();
