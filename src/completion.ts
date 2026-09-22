import * as monaco from "monaco-editor";
import type { Catalog, CatalogTable, ColumnStats, ExtIndex, FunctionInfo, TableStats } from "./backend";
import {
  cursorContext,
  enclosingCall,
  inLiteralOrComment,
  quoteIdent,
  statementRegionAt,
  tableRefs,
  tokenize,
} from "./sqltext";
import { clauseOf, tableKey, Usage, type Clause } from "./usage";

type Kind = monaco.languages.CompletionItemKind;
type Dialect = "duckdb" | "postgres" | "mysql";

/** A one-shot narrowing of the next suggestion list (⌃L, ⌃T, ⌃; or `ext.`). */
export type Forced = { kind: "extension"; name: string } | { kind: "extensions" } | { kind: "tables" } | { kind: "settings" };

export interface ExtState {
  /** In the engine's own list: a core extension, or an installed community one. */
  known: boolean;
  installed: boolean;
  loaded: boolean;
}

/** Statement that makes an extension's functions callable, or "" when it already is. */
export function loadStatement(name: string, st: ExtState): string {
  if (st.loaded) return "";
  if (st.installed) return `LOAD ${name};`;
  return st.known ? `INSTALL ${name}; LOAD ${name};` : `INSTALL ${name} FROM community; LOAD ${name};`;
}

/** Catalog data indexed for fast lookup by the completion providers. */
export class CatalogStore {
  catalog: Catalog | null = null;
  extIndex: ExtIndex | null = null;
  usage = new Usage();
  /** Set by the app: loads statistics for one table. */
  fetchStats: ((t: CatalogTable) => Promise<TableStats>) | null = null;
  private tablesByName = new Map<string, CatalogTable[]>();
  private funcs = new Map<string, FunctionInfo[]>();
  private stats = new Map<string, TableStats | "pending" | "failed">();
  /** Extension name → function names, from the index (live functions carry no extension). */
  private byExtension = new Map<string, Set<string>>();
  reserved = new Set<string>();
  forced: Forced | null = null;
  /** Set by the app: re-open the suggestion list after `forced` changes. */
  onForced: (() => void) | null = null;

  /** Narrow the next suggestion list and open it. */
  force(f: Forced) {
    this.forced = f;
    this.onForced?.();
  }

  extState(name: string): ExtState {
    const e = this.catalog?.extensions.find((x) => x.name.toLowerCase() === name.toLowerCase());
    return e ? { known: true, installed: e.installed, loaded: e.loaded } : { known: false, installed: false, loaded: false };
  }

  /** Every extension name the session or the index knows, lowercase. */
  extensionNames(): Set<string> {
    const out = new Set<string>();
    for (const e of this.catalog?.extensions ?? []) out.add(e.name.toLowerCase());
    for (const e of this.extIndex?.extensions ?? []) out.add(e.toLowerCase());
    for (const k of this.byExtension.keys()) out.add(k);
    return out;
  }

  /** Overload lists of one extension's functions (index-known names, live overloads when loaded). */
  functionsOf(ext: string): FunctionInfo[][] {
    const names = this.byExtension.get(ext.toLowerCase()) ?? new Set();
    const out: FunctionInfo[][] = [];
    for (const n of names) {
      const list = this.funcs.get(n);
      if (list) out.push(list);
    }
    return out;
  }

  setCatalog(c: Catalog) {
    this.catalog = c;
    this.stats.clear();
    this.rebuild();
  }

  setExtIndex(i: ExtIndex | null) {
    this.extIndex = i;
    this.rebuild();
  }

  dialect(): Dialect {
    const k = this.catalog?.target_kind;
    return k === "postgres" ? "postgres" : k === "mysql" ? "mysql" : "duckdb";
  }

  /** Schemas whose functions can be called without qualification. */
  visibleSchemas(): Set<string> {
    const s = new Set(["main", "pg_catalog", "public"]);
    if (this.catalog?.current_schema) s.add(this.catalog.current_schema);
    return s;
  }

  private rebuild() {
    this.tablesByName.clear();
    this.funcs.clear();
    this.byExtension.clear();
    for (const f of this.extIndex?.functions ?? []) {
      if (f.extension) {
        const k = f.extension.toLowerCase();
        if (!this.byExtension.has(k)) this.byExtension.set(k, new Set());
        this.byExtension.get(k)!.add(f.name.toLowerCase());
      }
    }
    const c = this.catalog;
    if (c) {
      for (const t of c.tables) push(this.tablesByName, t.name.toLowerCase(), t);
      for (const f of c.functions) push(this.funcs, f.name.toLowerCase(), f);
      this.reserved = new Set(c.keywords.map((k) => k.toLowerCase()));
    }
    // Index entries only apply to DuckDB and only fill in names the session lacks.
    if (this.dialect() !== "duckdb") return;
    for (const f of this.extIndex?.functions ?? []) {
      const key = f.name.toLowerCase();
      const live = this.funcs.get(key);
      if (live && live.some((x) => !x.extension)) continue;
      push(this.funcs, key, f);
    }
  }

  functions(): Map<string, FunctionInfo[]> {
    return this.funcs;
  }

  overloads(name: string): FunctionInfo[] {
    return this.funcs.get(name.toLowerCase()) ?? [];
  }

  tables(): CatalogTable[] {
    return this.catalog?.tables ?? [];
  }

  /** Cached statistics; starts a background load the first time a table is asked for. */
  statsFor(t: CatalogTable): TableStats | undefined {
    const key = tableKey(t);
    const s = this.stats.get(key);
    if (s && s !== "pending" && s !== "failed") return s;
    if (!s && t.kind === "table" && this.fetchStats) {
      this.stats.set(key, "pending");
      this.fetchStats(t).then(
        (st) => this.stats.set(key, st),
        () => this.stats.set(key, "failed"),
      );
    }
    return undefined;
  }

  /** Resolves a possibly-qualified table name against the current db/schema. */
  resolveTable(parts: string[]): CatalogTable | undefined {
    const c = this.catalog;
    if (!c || !parts.length) return undefined;
    const name = parts[parts.length - 1].toLowerCase();
    const candidates = this.tablesByName.get(name) ?? [];
    const eq = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
    if (parts.length === 3) {
      return candidates.find((t) => eq(t.database, parts[0]) && eq(t.schema, parts[1]));
    }
    if (parts.length === 2) {
      return (
        candidates.find((t) => eq(t.database, c.current_database) && eq(t.schema, parts[0])) ??
        candidates.find((t) => eq(t.database, parts[0]) && ["main", "public"].includes(t.schema)) ??
        candidates.find((t) => eq(t.schema, parts[0]))
      );
    }
    return (
      candidates.find((t) => eq(t.database, c.current_database) && eq(t.schema, c.current_schema)) ??
      candidates.find((t) => eq(t.schema, "main") && eq(t.database, "temp")) ??
      candidates.find((t) => eq(t.database, c.current_database)) ??
      candidates[0]
    );
  }

  /** Shortest name that resolves to `t` from the current database/schema. */
  displayName(t: CatalogTable): string {
    const c = this.catalog!;
    const q = (s: string) => quoteIdent(s, this.reserved);
    if (t.database === c.current_database && t.schema === c.current_schema) return q(t.name);
    // MySQL and passthrough Postgres have no usable database level.
    if (t.database === c.current_database || this.dialect() !== "duckdb") return `${q(t.schema)}.${q(t.name)}`;
    return `${q(t.database)}.${q(t.schema)}.${q(t.name)}`;
  }
}

function push<K, V>(m: Map<K, V[]>, k: K, v: V) {
  const list = m.get(k);
  if (list) list.push(v);
  else m.set(k, [v]);
}

// ---------- signatures ----------

export function signatureLabel(f: FunctionInfo): { label: string; params: [number, number][] } {
  let label = `${f.name}(`;
  const params: [number, number][] = [];
  const names = f.params.length ? f.params : f.param_types.map((_, i) => `arg${i + 1}`);
  names.forEach((p, i) => {
    if (i) label += ", ";
    const type = f.param_types[i];
    const shown = /^col\d+$/.test(p) && type ? type : p;
    const text = type && type !== "ANY" && type !== shown ? `${shown} ${type}` : shown;
    params.push([label.length, label.length + text.length]);
    label += text;
  });
  if (f.varargs) {
    if (names.length) label += ", ";
    const text = `${f.varargs}...`;
    params.push([label.length, label.length + text.length]);
    label += text;
  }
  label += ")";
  if (f.return_type) label += ` → ${f.return_type}`;
  return { label, params };
}

function uniqueOverloads(list: FunctionInfo[]): FunctionInfo[] {
  const seen = new Set<string>();
  return list.filter((f) => {
    const key = `${f.params.join(",")}|${f.param_types.join(",")}|${f.varargs ?? ""}|${f.return_type ?? ""}`;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

const KIND_LABEL: Record<string, string> = {
  scalar: "scalar function",
  aggregate: "aggregate",
  table: "table function",
  table_macro: "table macro",
  macro: "macro",
  pragma: "pragma",
  window: "window function",
};

function functionFacts(list: FunctionInfo[]): string {
  const f = list[0];
  const kinds = [...new Set(list.map((x) => KIND_LABEL[x.kind] ?? x.kind))].join(", ");
  const where = f.extension ? `extension **${f.extension}**` : f.schema && !["main", "pg_catalog"].includes(f.schema) ? `schema \`${f.schema}\`` : "";
  const overloads = uniqueOverloads(list).length;
  return [kinds, where, overloads > 1 ? `${overloads} overloads` : ""].filter(Boolean).join(" · ");
}

function functionDoc(list: FunctionInfo[]): monaco.IMarkdownString {
  const overloads = uniqueOverloads(list);
  const shown = overloads.slice(0, 8).map((f) => "    " + signatureLabel(f).label);
  const more = overloads.length > 8 ? `\n\n…and ${overloads.length - 8} more overloads` : "";
  const f = list[0];
  const parts = [`_${functionFacts(list)}_`, shown.join("\n") + more];
  if (f.extension) parts.push(`Run \`LOAD ${f.extension}\` first if it is not loaded.`);
  const description = list.find((x) => x.description)?.description;
  if (description) parts.push(description);
  const examples = [...new Set(list.flatMap((x) => x.examples))].slice(0, 3);
  if (examples.length) parts.push("```sql\n" + examples.join("\n") + "\n```");
  return { value: parts.join("\n\n") };
}

function matchCase(word: string, prefix: string, defaultUpper = false): string {
  if (!prefix) return defaultUpper ? word.toUpperCase() : word.toLowerCase();
  return prefix === prefix.toUpperCase() && /[A-Z]/.test(prefix) ? word.toUpperCase() : word.toLowerCase();
}

// ---------- ranking ----------

const TEMPORAL = /^(date|time|timestamp|timestamptz|timestamp with time zone|timestamp without time zone|datetime|interval)/i;
const NUMERIC = /^(tinyint|smallint|int|integer|bigint|hugeint|u\w*int|decimal|numeric|real|float|double|money)/i;
const FLOATING = /^(real|float|double)/i;
const BOOLEAN = /^(bool|boolean|bit)\b/i;
const TEXT = /^(varchar|text|char|character|string|json)/i;

function isKeyLike(name: string): boolean {
  return /^(id|uuid|key)$/i.test(name) || /(_id|_key|_uuid|_code)$/i.test(name);
}

function singular(name: string): string {
  const n = name.toLowerCase();
  if (n.endsWith("ies")) return n.slice(0, -3) + "y";
  if (n.endsWith("ses") || n.endsWith("xes")) return n.slice(0, -2);
  if (n.endsWith("s") && !n.endsWith("ss")) return n.slice(0, -1);
  return n;
}

/** Higher is better. Uses column type, engine statistics and your history. */
export function columnScore(
  col: { name: string; type: string },
  table: CatalogTable,
  clause: Clause,
  stats: TableStats | undefined,
  usage: Usage,
): number {
  const s: ColumnStats | undefined = stats?.columns.find((c) => c.name === col.name);
  const rows = stats?.rows ?? table.rows ?? null;
  const distinct = s?.distinct ?? null;
  const ratio = distinct !== null && rows ? distinct / Math.max(rows, 1) : null;
  const categorical = distinct !== null && (distinct <= 50 || (ratio !== null && ratio <= 0.01 && distinct <= 5000));
  const unique = ratio !== null && ratio >= 0.9;
  const temporal = TEMPORAL.test(col.type);
  const numeric = NUMERIC.test(col.type);
  let score = 0;
  switch (clause) {
    case "where":
    case "having":
      if (temporal) score += 3;
      if (categorical) score += 2.5;
      if (BOOLEAN.test(col.type)) score += 2;
      if (isKeyLike(col.name)) score += 1;
      if (unique && TEXT.test(col.type) && !isKeyLike(col.name)) score -= 2;
      break;
    case "group":
      if (categorical) score += 3;
      if (temporal) score += 2;
      if (unique) score -= 3;
      if (FLOATING.test(col.type)) score -= 2;
      break;
    case "order":
      if (temporal) score += 3;
      if (numeric) score += 1;
      break;
    case "on":
      if (isKeyLike(col.name)) score += 4;
      if (unique) score += 1;
      if (FLOATING.test(col.type) || BOOLEAN.test(col.type)) score -= 3;
      break;
    default:
      break;
  }
  const key = tableKey(table);
  const inClause = usage.count(key, col.name, clause);
  const anywhere = usage.total(key, col.name);
  score += Math.min(4, Math.log2(1 + inClause) * 1.5) + Math.min(1, anywhere * 0.25);
  return score;
}

function sortKey(group: number, score: number, label: string): string {
  // Lower sorts first: group, then higher score, then name.
  const inv = String(Math.max(0, Math.min(999, Math.round(500 - score * 20)))).padStart(3, "0");
  return `${group}_${inv}_${label.toLowerCase()}`;
}

function statsDetail(col: { name: string; type: string }, stats: TableStats | undefined): string {
  const s = stats?.columns.find((c) => c.name === col.name);
  if (!s || s.distinct === null) return col.type;
  const d = s.distinct >= 1000 ? `${Math.round(s.distinct / 100) / 10}k` : String(Math.round(s.distinct));
  return `${col.type} · ~${d} distinct`;
}

function statsDoc(col: { name: string; type: string }, table: CatalogTable, stats: TableStats | undefined): string {
  const s = stats?.columns.find((c) => c.name === col.name);
  const lines = [`\`${table.schema}.${table.name}.${col.name}\` ${col.type}`];
  if (s) {
    if (s.distinct !== null) lines.push(`about ${Math.round(s.distinct).toLocaleString()} distinct values`);
    if (s.min !== null || s.max !== null) lines.push(`range ${s.min ?? "?"} … ${s.max ?? "?"}`);
    if (s.has_nulls !== null) lines.push(s.has_nulls ? "has NULLs" : "no NULLs");
  }
  const rows = stats?.rows ?? table.rows;
  if (rows !== null && rows !== undefined) lines.push(`table has ~${Math.round(rows).toLocaleString()} rows`);
  return lines.join("  \n");
}

// ---------- joins ----------

interface Bound {
  table: CatalogTable;
  alias: string;
}

interface JoinCond {
  text: string;
  strength: number;
}

/** Likely join conditions between two tables, strongest first. */
export function joinConditions(a: Bound, b: Bound, q: (s: string) => string): JoinCond[] {
  const out: JoinCond[] = [];
  const cols = (t: CatalogTable) => new Map(t.columns.map((c) => [c.name.toLowerCase(), c.name]));
  const ac = cols(a.table);
  const bc = cols(b.table);
  // The table being joined is always written first: `c.id = o.customer_id`.
  const cond = (aCol: string, bCol: string, strength: number) =>
    out.push({ text: `${q(a.alias)}.${q(aCol)} = ${q(b.alias)}.${q(bCol)}`, strength });
  const bases = (t: CatalogTable) => new Set([singular(t.name), t.name.toLowerCase()]);
  const aId = ac.get("id");
  const bId = bc.get("id");
  if (bId) for (const base of bases(b.table)) { const fk = ac.get(`${base}_id`); if (fk) cond(fk, bId, 10); }
  if (aId) for (const base of bases(a.table)) { const fk = bc.get(`${base}_id`); if (fk) cond(aId, fk, 10); }
  for (const [lower, name] of ac) {
    const other = bc.get(lower);
    if (!other || lower === "id") continue;
    cond(name, other, isKeyLike(lower) ? 8 : 2);
  }
  const seen = new Set<string>();
  return out
    .filter((c) => (seen.has(c.text) ? false : (seen.add(c.text), true)))
    .sort((x, y) => y.strength - x.strength);
}

function makeAlias(name: string, taken: Set<string>): string {
  const words = name.toLowerCase().split(/[^a-z0-9]+/).filter(Boolean);
  let base = words.map((w) => w[0]).join("") || "t";
  if (/^\d/.test(base)) base = "t" + base;
  let alias = base;
  for (let i = 2; taken.has(alias); i++) alias = `${base}${i}`;
  return alias;
}

// ---------- providers ----------

const TABLE_CONTEXTS = new Set(["from", "join", "update", "into", "table", "describe", "summarize"]);

export function registerCompletion(store: CatalogStore): monaco.IDisposable[] {
  const K = monaco.languages.CompletionItemKind;
  const Snippet = monaco.languages.CompletionItemInsertTextRule.InsertAsSnippet;

  const namespaceCommand = monaco.editor.registerCommand("quackpad.namespace", (_accessor, name: string) => {
    store.force({ kind: "extension", name });
  });

  const completion = monaco.languages.registerCompletionItemProvider("sql", {
    triggerCharacters: [".", '"', ":"],
    provideCompletionItems(model, position) {
      const c = store.catalog;
      if (!c) return { suggestions: [] };
      const text = model.getValue();
      const offset = model.getOffsetAt(position);
      const region = statementRegionAt(text, offset);
      const stmt = text.slice(region.start, region.end);
      const local = offset - region.start;
      const tokens = tokenize(stmt);
      if (inLiteralOrComment(tokens, local)) return { suggestions: [] };

      const ctx = cursorContext(tokens, local);
      const word = model.getWordUntilPosition(position);
      const startCol = ctx.prefix.length && stmt[local - ctx.prefix.length - 1] === '"' ? word.startColumn - 1 : word.startColumn;
      const range = new monaco.Range(position.lineNumber, startCol, position.lineNumber, word.endColumn);
      const q = (s: string) => quoteIdent(s, store.reserved);
      const out: monaco.languages.CompletionItem[] = [];
      const add = (label: string, kind: Kind, sort: string, extra: Partial<monaco.languages.CompletionItem> = {}) =>
        out.push({ label, kind, insertText: label, range, sortText: sort, ...extra });
      const clause = clauseOf(ctx.keyword);
      const dialect = store.dialect();

      // Picking a function from an extension that is not loaded also inserts
      // the INSTALL/LOAD line above the statement, once.
      const loadEdits = (f: FunctionInfo): Partial<monaco.languages.CompletionItem> => {
        if (!f.extension) return {};
        const st = store.extState(f.extension);
        const load = loadStatement(f.extension, st);
        if (!load || new RegExp(`\\bLOAD\\s+${f.extension}\\b`, "i").test(text)) return {};
        const at = model.getPositionAt(region.start);
        return {
          additionalTextEdits: [{ range: new monaco.Range(at.lineNumber, 1, at.lineNumber, 1), text: load + "\n" }],
          detail: st.installed ? `adds LOAD ${f.extension}` : `adds INSTALL + LOAD ${f.extension}`,
        };
      };
      const addExtensionFunctions = (ext: string, at: monaco.IRange, typed = "") => {
        const lists = store.functionsOf(ext);
        for (const list of lists) {
          // Monaco filters by the text between the range start and the cursor,
          // so when the range swallows `ext.` the filter text must start with it.
          addFunction(add, K, list[0].name, list, sortKey(0, 0, list[0].name), { ...loadEdits(list[0]), range: at, filterText: typed + list[0].name });
        }
        if (!lists.length) {
          add(ext, K.Module, "0", { insertText: "", detail: "no indexed functions — Cmd+Shift+P → Index extension functions", range: at });
        }
      };

      const refs = tableRefs(tokens);
      const bound: Bound[] = [];
      for (const r of refs) {
        const t = store.resolveTable(r.parts);
        if (t) bound.push({ table: t, alias: r.alias ?? t.name });
      }

      const forced = store.forced;
      store.forced = null;
      if (forced) {
        if (forced.kind === "extensions") {
          for (const name of [...store.extensionNames()].sort()) {
            const st = store.extState(name);
            const n = store.functionsOf(name).length;
            const state = st.loaded ? "loaded" : st.installed ? "installed" : st.known ? "core · not installed" : "community · not installed";
            add(name, K.Module, sortKey(st.loaded ? 0 : st.installed ? 1 : 2, 0, name), {
              label: { label: name, description: `${state}${n ? ` · ${n} functions` : ""}` },
              insertText: "",
              detail: "⏎ shows this extension's functions",
              command: { id: "quackpad.namespace", title: "Browse extension", arguments: [name] },
            });
          }
        } else if (forced.kind === "extension") {
          addExtensionFunctions(forced.name, range);
        } else if (forced.kind === "tables") {
          for (const t of c.tables) {
            add(store.displayName(t), t.kind === "view" ? K.Interface : K.Struct, sortKey(0, 0, t.name), {
              detail: `${t.kind} ${t.database}.${t.schema}${t.rows != null ? ` · ~${Math.round(t.rows).toLocaleString()} rows` : ""}`,
              filterText: t.name,
            });
          }
        } else {
          for (const s of c.settings) add(s, K.Property, sortKey(0, 0, s));
        }
        return { suggestions: dedupe(out) };
      }

      // `hostfs.` — an extension name as the qualifier narrows the list to that
      // extension and the name is replaced by the function picked.
      if (ctx.qualifier.length === 1 && dialect === "duckdb") {
        const ext = ctx.qualifier[0].toLowerCase();
        const shadowed =
          bound.some((b) => b.alias.toLowerCase() === ext) ||
          c.databases.some((d) => d.toLowerCase() === ext) ||
          c.tables.some((t) => t.schema.toLowerCase() === ext || t.name.toLowerCase() === ext);
        const qualStart = local - ctx.prefix.length - 1 - ctx.qualifier[0].length;
        if (!shadowed && store.extensionNames().has(ext) && stmt.slice(qualStart, qualStart + ext.length).toLowerCase() === ext) {
          const from = model.getPositionAt(region.start + qualStart);
          const wide = new monaco.Range(from.lineNumber, from.column, position.lineNumber, word.endColumn);
          addExtensionFunctions(ext, wide, ctx.qualifier[0] + ".");
          return { suggestions: dedupe(out) };
        }
      }

      if (ctx.afterCast) {
        for (const t of c.types) add(t, K.TypeParameter, sortKey(0, 0, t));
        return { suggestions: out };
      }

      if (ctx.qualifier.length) {
        const qual = ctx.qualifier;
        const lower = qual.map((s) => s.toLowerCase());
        const byAlias = qual.length === 1 ? bound.find((b) => b.alias.toLowerCase() === lower[0]) : undefined;
        const table = byAlias?.table ?? store.resolveTable(qual);
        if (table) {
          const stats = store.statsFor(table);
          for (const col of table.columns) {
            const score = columnScore(col, table, clause, stats, store.usage);
            add(q(col.name), K.Field, sortKey(0, score, col.name), {
              detail: statsDetail(col, stats),
              documentation: { value: statsDoc(col, table, stats) },
              filterText: col.name,
            });
          }
          if (clause === "select" && dialect === "duckdb") {
            add("*", K.Snippet, "0_000", { detail: "all columns of " + table.name });
            add("* EXCLUDE (…)", K.Snippet, "0_001", {
              insertText: "* EXCLUDE (${1})",
              insertTextRules: Snippet,
              filterText: "* exclude",
              detail: "all columns except some",
            });
          }
        }
        // database. → schemas (and tables in its default schema); schema. → tables
        if (qual.length === 1) {
          const dbTables = c.tables.filter((t) => t.database.toLowerCase() === lower[0]);
          const schemas = new Set(dbTables.map((t) => t.schema));
          for (const s of schemas) add(q(s), K.Module, sortKey(1, 0, s), { detail: `schema in ${qual[0]}` });
          for (const t of dbTables.filter((t) => ["main", "public"].includes(t.schema))) {
            add(q(t.name), K.Struct, sortKey(2, 0, t.name), { detail: `${t.kind} ${t.database}.${t.schema}` });
          }
          const inSchema = c.tables.filter(
            (t) => (t.database === c.current_database || dialect !== "duckdb") && t.schema.toLowerCase() === lower[0],
          );
          for (const t of inSchema) add(q(t.name), K.Struct, sortKey(1, 0, t.name), { detail: `${t.kind} ${t.schema}` });
        } else if (qual.length === 2) {
          const inSchema = c.tables.filter((t) => t.database.toLowerCase() === lower[0] && t.schema.toLowerCase() === lower[1]);
          for (const t of inSchema) add(q(t.name), K.Struct, sortKey(1, 0, t.name), { detail: `${t.kind} ${t.database}.${t.schema}` });
        }
        // schema-qualified functions (e.g. macros in another schema)
        for (const [, list] of store.functions()) {
          const f = list[0];
          if (f.schema && f.schema.toLowerCase() === lower[lower.length - 1] && !store.visibleSchemas().has(f.schema)) {
            addFunction(add, K, f.name, list, sortKey(3, 0, f.name));
          }
        }
        return { suggestions: dedupe(out) };
      }

      if (ctx.keyword === "set" || ctx.keyword === "pragma") {
        for (const s of c.settings) add(s, K.Property, sortKey(0, 0, s));
      }
      if (ctx.keyword === "use") {
        for (const d of c.databases) add(q(d), K.Module, sortKey(0, 0, d));
        return { suggestions: out };
      }

      const wantTables = TABLE_CONTEXTS.has(ctx.keyword);

      // SELECT list shortcuts (DuckDB star expressions).
      const atExpressionStart = ["select", ",", "distinct", "("].includes(ctx.prevToken);
      if (clause === "select" && atExpressionStart && dialect === "duckdb") {
        const mc = (s: string) => matchCase(s, ctx.prefix, true);
        const snippets: [string, string, string, string][] = [
          ["*", "*", "all columns", ""],
          [`${mc("columns")}(*)`, `${mc("columns")}(*)`, "every column as one expression, e.g. max(COLUMNS(*))", "columns"],
          [`${mc("columns")}('regex')`, `${mc("columns")}('\${1:pattern}')`, "columns whose name matches a regular expression", "columns"],
          [`${mc("columns")}(c -> …)`, `${mc("columns")}(c -> c ${mc("like")} '%\${1}%')`, "columns chosen by a lambda on the name", "columns"],
          [`* ${mc("exclude")} (…)`, `* ${mc("exclude")} (\${1:col})`, "all columns except some", "exclude"],
          [`* ${mc("replace")} (… ${mc("as")} …)`, `* ${mc("replace")} (\${1:expr} ${mc("as")} \${2:col})`, "all columns, with some replaced", "replace"],
          [`* ${mc("rename")} (… ${mc("as")} …)`, `* ${mc("rename")} (\${1:old} ${mc("as")} \${2:new})`, "all columns, with some renamed", "rename"],
          [`* ${mc("like")} '…'`, `* ${mc("like")} '\${1:%pattern%}'`, "columns whose name matches a LIKE pattern", "like"],
        ];
        snippets.forEach(([label, insert, detail, filter], i) =>
          add(label, K.Snippet, `0_${String(i).padStart(3, "0")}`, {
            insertText: insert,
            insertTextRules: Snippet,
            detail,
            filterText: filter ? `${filter} ${label}` : label,
          }),
        );
      }

      // JOIN: tables that relate to what is already in FROM, with the ON clause.
      if (ctx.keyword === "join" && bound.length && ctx.prevToken === "join") {
        const taken = new Set(bound.map((b) => b.alias.toLowerCase()));
        const already = new Set(bound.map((b) => tableKey(b.table)));
        for (const t of store.tables()) {
          if (already.has(tableKey(t))) continue;
          const alias = makeAlias(t.name, taken);
          const candidate: Bound = { table: t, alias };
          let best: JoinCond | undefined;
          for (const b of bound) {
            const conds = joinConditions(candidate, b, q);
            if (conds[0] && (!best || conds[0].strength > best.strength)) best = conds[0];
          }
          if (!best || best.strength < 8) continue;
          const name = store.displayName(t);
          const on = matchCase("on", ctx.prefix);
          add(`${name} ${alias} ${on} ${best.text}`, K.Reference, sortKey(0, best.strength, t.name), {
            insertText: `${name} ${alias} ${on} ${best.text}`,
            filterText: t.name,
            detail: "join with condition",
            documentation: { value: t.columns.map((col) => `${col.name} ${col.type}`).join("  \n") },
          });
        }
      }

      // ON: whole conditions between the newest table and the earlier ones.
      if (clause === "on" && bound.length >= 2 && ["on", "and", "("].includes(ctx.prevToken)) {
        const newest = bound[bound.length - 1];
        for (const b of bound.slice(0, -1)) {
          for (const cond of joinConditions(newest, b, q)) {
            add(cond.text, K.Operator, sortKey(0, cond.strength, cond.text), { detail: "join condition", filterText: cond.text });
          }
        }
      }

      // Columns of tables referenced in this statement.
      const seenCols = new Map<string, number>();
      for (const b of bound) {
        const stats = store.statsFor(b.table);
        for (const col of b.table.columns) {
          const lowerName = col.name.toLowerCase();
          const score = columnScore(col, b.table, clause, stats, store.usage);
          if ((seenCols.get(lowerName) ?? -Infinity) >= score) continue;
          seenCols.set(lowerName, score);
          const ambiguous = bound.filter((x) => x.table.columns.some((cc) => cc.name.toLowerCase() === lowerName)).length > 1;
          const label = ambiguous ? `${q(b.alias)}.${q(col.name)}` : q(col.name);
          add(label, K.Field, sortKey(wantTables ? 5 : 1, score, col.name), {
            detail: `${statsDetail(col, stats)} · ${b.alias}`,
            documentation: { value: statsDoc(col, b.table, stats) },
            filterText: col.name,
          });
        }
      }

      for (const t of c.tables) {
        add(store.displayName(t), t.kind === "view" ? K.Interface : K.Struct, sortKey(wantTables ? 1 : 4, 0, t.name), {
          detail: `${t.kind} ${t.database}.${t.schema}${t.rows !== null && t.rows !== undefined ? ` · ~${Math.round(t.rows).toLocaleString()} rows` : ""}`,
          filterText: t.name,
          documentation: { value: t.columns.map((col) => `${col.name} ${col.type}`).join("  \n") },
        });
      }
      if (wantTables) {
        for (const d of c.databases) add(q(d), K.Module, sortKey(2, 0, d), { detail: "database" });
      }
      const visible = store.visibleSchemas();
      for (const [, list] of store.functions()) {
        const f = list[0];
        if (f.schema && !visible.has(f.schema)) continue;
        const tableFn = list.some((x) => x.kind === "table" || x.kind === "table_macro");
        const group = wantTables ? (tableFn ? 2 : 6) : tableFn ? 3 : 2;
        const aggBoost = clause === "select" && list.some((x) => x.kind === "aggregate") ? 1 : 0;
        // Loaded first, then installed-but-not-loaded, then index-only.
        const st = f.extension ? store.extState(f.extension) : null;
        const tier = !st || st.loaded ? 0 : st.installed ? 1 : 2;
        addFunction(add, K, f.name, list, sortKey(group, aggBoost - tier * 2, f.name), loadEdits(f));
      }
      for (const k of c.keywords) add(matchCase(k, ctx.prefix), K.Keyword, sortKey(7, 0, k), { filterText: k });
      return { suggestions: dedupe(out) };
    },
  });

  const signatures = monaco.languages.registerSignatureHelpProvider("sql", {
    signatureHelpTriggerCharacters: ["(", ","],
    signatureHelpRetriggerCharacters: [","],
    provideSignatureHelp(model, position) {
      const text = model.getValue();
      const offset = model.getOffsetAt(position);
      const region = statementRegionAt(text, offset);
      const stmt = text.slice(region.start, region.end);
      const tokens = tokenize(stmt);
      const local = offset - region.start;
      if (inLiteralOrComment(tokens, local)) return null;
      const call = enclosingCall(tokens, local);
      if (!call) return null;
      const all = store.overloads(call.name);
      const list = uniqueOverloads(all);
      if (!list.length) return null;
      const facts = functionFacts(all);
      const description = all.find((x) => x.description)?.description ?? "";
      const examples = [...new Set(all.flatMap((x) => x.examples))].slice(0, 2);
      const doc = [facts && `_${facts}_`, description, examples.length ? "```sql\n" + examples.join("\n") + "\n```" : ""]
        .filter(Boolean)
        .join("\n\n");
      const sigs = list.slice(0, 30).map((f) => {
        const { label, params } = signatureLabel(f);
        return {
          label,
          documentation: { value: doc },
          parameters: params.map((p, i) => ({
            label: p,
            documentation: f.param_types[i] && f.param_types[i] !== "ANY" ? f.param_types[i] : undefined,
          })),
        };
      });
      const fits = (f: FunctionInfo) => !!f.varargs || f.params.length > call.argIndex || f.param_types.length > call.argIndex;
      const active = Math.max(0, list.slice(0, 30).findIndex(fits));
      const f = list[active];
      const count = Math.max(f.params.length, f.param_types.length);
      const activeParameter = f.varargs && call.argIndex >= count ? count : call.argIndex;
      return {
        value: { signatures: sigs, activeSignature: active, activeParameter },
        dispose() {},
      };
    },
  });

  return [completion, signatures, namespaceCommand];

  // ---------- helpers bound to monaco ----------
  function addFunction(
    add: (label: string, kind: Kind, sort: string, extra?: Partial<monaco.languages.CompletionItem>) => void,
    Kinds: typeof monaco.languages.CompletionItemKind,
    name: string,
    list: FunctionInfo[],
    sort: string,
    extra: Partial<monaco.languages.CompletionItem> = {},
  ) {
    const f = list[0];
    const takesArgs = list.some((x) => x.params.length || x.param_types.length || x.varargs);
    const sig = signatureLabel(f).label;
    let description = f.extension ? f.extension : (KIND_LABEL[f.kind] ?? f.kind);
    if (f.extension) {
      const st = store.extState(f.extension);
      if (!st.loaded) description += st.installed ? " · installed" : " · not installed";
    }
    add(name, Kinds.Function, sort, {
      label: { label: name, detail: sig.slice(name.length), description },
      insertText: takesArgs ? `${name}($0)` : `${name}()`,
      insertTextRules: Snippet,
      documentation: functionDoc(list),
      command: takesArgs ? { id: "editor.action.triggerParameterHints", title: "Show parameters" } : undefined,
      filterText: name,
      ...extra,
    });
  }
}

function dedupe(items: monaco.languages.CompletionItem[]): monaco.languages.CompletionItem[] {
  const seen = new Set<string>();
  return items.filter((i) => {
    const label = typeof i.label === "string" ? i.label : i.label.label;
    const key = `${label}|${i.kind}`;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}
