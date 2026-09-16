import * as monaco from "monaco-editor";
import type { Catalog, CatalogTable, ExtIndex, FunctionInfo } from "./backend";
import {
  cursorContext,
  enclosingCall,
  inLiteralOrComment,
  quoteIdent,
  statementRegionAt,
  tableRefs,
  tokenize,
} from "./sqltext";

type Kind = monaco.languages.CompletionItemKind;

/** Catalog data indexed for fast lookup by the completion providers. */
export class CatalogStore {
  catalog: Catalog | null = null;
  extIndex: ExtIndex | null = null;
  private tablesByName = new Map<string, CatalogTable[]>();
  private funcs = new Map<string, FunctionInfo[]>();
  reserved = new Set<string>();

  setCatalog(c: Catalog) {
    this.catalog = c;
    this.rebuild();
  }

  setExtIndex(i: ExtIndex | null) {
    this.extIndex = i;
    this.rebuild();
  }

  private rebuild() {
    this.tablesByName.clear();
    this.funcs.clear();
    const c = this.catalog;
    if (c) {
      for (const t of c.tables) push(this.tablesByName, t.name.toLowerCase(), t);
      for (const f of c.functions) push(this.funcs, f.name.toLowerCase(), f);
      this.reserved = new Set(c.keywords.map((k) => k.toLowerCase()));
    }
    // Index entries only fill in names the live session does not have.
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
        candidates.find((t) => eq(t.database, parts[0]) && eq(t.schema, "main")) ??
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
    if (t.database === c.current_database) return `${q(t.schema)}.${q(t.name)}`;
    return `${q(t.database)}.${q(t.schema)}.${q(t.name)}`;
  }
}

function push<K, V>(m: Map<K, V[]>, k: K, v: V) {
  const list = m.get(k);
  if (list) list.push(v);
  else m.set(k, [v]);
}

export function signatureLabel(f: FunctionInfo): { label: string; params: [number, number][] } {
  let label = `${f.name}(`;
  const params: [number, number][] = [];
  const names = f.params.length ? f.params : f.param_types.map((_, i) => `arg${i + 1}`);
  names.forEach((p, i) => {
    if (i) label += ", ";
    const type = f.param_types[i];
    const text = type && type !== "ANY" && type !== p ? `${p} ${type}` : p;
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

function functionDoc(list: FunctionInfo[]): monaco.IMarkdownString {
  const overloads = uniqueOverloads(list);
  const shown = overloads.slice(0, 8).map((f) => "    " + signatureLabel(f).label);
  const more = overloads.length > 8 ? `\n\n…and ${overloads.length - 8} more overloads` : "";
  const f = list[0];
  const parts = [shown.join("\n") + more];
  if (f.extension) parts.push(`_From extension **${f.extension}** — run \`LOAD ${f.extension}\` if it is not loaded._`);
  if (f.description) parts.push(f.description);
  const examples = [...new Set(list.flatMap((x) => x.examples))].slice(0, 3);
  if (examples.length) parts.push("```sql\n" + examples.join("\n") + "\n```");
  return { value: parts.join("\n\n") };
}

function matchCase(word: string, prefix: string): string {
  return prefix && prefix === prefix.toUpperCase() && /[A-Z]/.test(prefix) ? word.toUpperCase() : word.toLowerCase();
}

const TABLE_CONTEXTS = new Set(["from", "join", "update", "into", "table", "describe", "summarize"]);

export function registerCompletion(store: CatalogStore): monaco.IDisposable[] {
  const K = monaco.languages.CompletionItemKind;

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
        out.push({ label, kind, insertText: label, range, sortText: `${sort}_${label.toLowerCase()}`, ...extra });

      const refs = tableRefs(tokens);

      if (ctx.afterCast) {
        for (const t of c.types) add(t, K.TypeParameter, "0");
        return { suggestions: out };
      }

      if (ctx.qualifier.length) {
        const qual = ctx.qualifier;
        const lower = qual.map((s) => s.toLowerCase());
        // alias.column or table.column
        const ref = refs.find((r) => r.alias && r.alias.toLowerCase() === lower[0] && qual.length === 1);
        const table = ref ? store.resolveTable(ref.parts) : store.resolveTable(qual);
        if (table) {
          for (const col of table.columns) add(q(col.name), K.Field, "0", { detail: col.type, filterText: col.name });
        }
        // database. → schemas (and tables in its main schema); schema. → tables
        if (qual.length === 1) {
          const dbTables = c.tables.filter((t) => t.database.toLowerCase() === lower[0]);
          const schemas = new Set(dbTables.map((t) => t.schema));
          for (const s of schemas) add(q(s), K.Module, "1", { detail: `schema in ${qual[0]}` });
          for (const t of dbTables.filter((t) => t.schema === "main")) add(q(t.name), K.Struct, "2", { detail: `${t.kind} ${t.database}.main` });
          const inSchema = c.tables.filter((t) => t.database === c.current_database && t.schema.toLowerCase() === lower[0]);
          for (const t of inSchema) add(q(t.name), K.Struct, "1", { detail: `${t.kind} ${t.schema}` });
        } else if (qual.length === 2) {
          const inSchema = c.tables.filter((t) => t.database.toLowerCase() === lower[0] && t.schema.toLowerCase() === lower[1]);
          for (const t of inSchema) add(q(t.name), K.Struct, "1", { detail: `${t.kind} ${t.database}.${t.schema}` });
        }
        // schema-qualified functions (e.g. macros in another schema)
        for (const [, list] of store.functions()) {
          const f = list[0];
          if (f.schema && f.schema.toLowerCase() === lower[lower.length - 1] && f.schema !== "main") {
            addFunction(add, K, f.name, list, "3");
          }
        }
        return { suggestions: dedupe(out) };
      }

      if (ctx.keyword === "set" || ctx.keyword === "pragma") {
        for (const s of c.settings) add(s, K.Property, "0");
      }
      if (ctx.keyword === "use") {
        for (const d of c.databases) add(q(d), K.Module, "0");
        return { suggestions: out };
      }

      const wantTables = TABLE_CONTEXTS.has(ctx.keyword);
      // Columns of tables referenced in this statement.
      const seenCols = new Set<string>();
      for (const r of refs) {
        const t = store.resolveTable(r.parts);
        if (!t) continue;
        for (const col of t.columns) {
          const key = col.name.toLowerCase();
          const detail = `${col.type} · ${r.alias ?? t.name}`;
          if (seenCols.has(key)) continue;
          seenCols.add(key);
          add(q(col.name), K.Field, wantTables ? "5" : "0", { detail, filterText: col.name });
        }
      }
      for (const t of c.tables) {
        add(store.displayName(t), t.kind === "view" ? K.Interface : K.Struct, wantTables ? "0" : "4", {
          detail: `${t.kind} ${t.database}.${t.schema}`,
          filterText: t.name,
          documentation: { value: t.columns.map((col) => `${col.name} ${col.type}`).join("  \n") },
        });
      }
      if (wantTables) {
        for (const d of c.databases) add(q(d), K.Module, "2", { detail: "database" });
      }
      for (const [, list] of store.functions()) {
        const f = list[0];
        if (f.schema && f.schema !== "main" && f.schema !== "pg_catalog") continue;
        const tableFn = list.some((x) => x.kind === "table" || x.kind === "table_macro");
        const sort = wantTables ? (tableFn ? "1" : "6") : tableFn ? "3" : f.extension ? "3" : "2";
        addFunction(add, K, f.name, list, sort);
      }
      for (const k of c.keywords) add(matchCase(k, ctx.prefix), K.Keyword, "7", { filterText: k });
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
      const list = uniqueOverloads(store.overloads(call.name));
      if (!list.length) return null;
      const sigs = list.slice(0, 30).map((f) => {
        const { label, params } = signatureLabel(f);
        return {
          label,
          documentation: f.extension ? `${f.description ?? ""} (extension ${f.extension})` : (f.description ?? undefined),
          parameters: params.map((p) => ({ label: p })),
        };
      });
      const fits = (f: FunctionInfo) => !!f.varargs || f.params.length > call.argIndex || f.param_types.length > call.argIndex;
      const active = Math.max(0, list.slice(0, 30).findIndex(fits));
      const f = list[active];
      const activeParameter = f.varargs && call.argIndex >= f.params.length ? f.params.length : call.argIndex;
      return {
        value: { signatures: sigs, activeSignature: active, activeParameter },
        dispose() {},
      };
    },
  });

  return [completion, signatures];
}

function addFunction(
  add: (label: string, kind: Kind, sort: string, extra?: Partial<monaco.languages.CompletionItem>) => void,
  K: typeof monaco.languages.CompletionItemKind,
  name: string,
  list: FunctionInfo[],
  sort: string,
) {
  const f = list[0];
  const takesArgs = list.some((x) => x.params.length || x.param_types.length || x.varargs);
  const sig = signatureLabel(f).label;
  add(name, K.Function, sort, {
    label: { label: name, detail: sig.slice(name.length), description: f.extension ? `${f.extension}` : f.kind },
    insertText: takesArgs ? `${name}($0)` : `${name}()`,
    insertTextRules: monaco.languages.CompletionItemInsertTextRule.InsertAsSnippet,
    documentation: functionDoc(list),
    command: takesArgs ? { id: "editor.action.triggerParameterHints", title: "Show parameters" } : undefined,
    filterText: name,
  });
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
