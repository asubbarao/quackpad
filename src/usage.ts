// Remembers which columns you use in which clause, so completion can rank the
// ones you actually filter, join and group by. Kept per machine in
// localStorage; losing it only resets the ranking.

import type { CatalogStore } from "./completion";
import { identValue, splitStatements, tableRefs, tokenize, type Token } from "./sqltext";

export type Clause = "select" | "where" | "on" | "group" | "order" | "having" | "other";

const KEY = "quackpad.usage.v1";
const MAX_ENTRIES = 5000;

export function clauseOf(keyword: string): Clause {
  switch (keyword) {
    case "select":
    case "where":
    case "on":
    case "group":
    case "order":
    case "having":
      return keyword;
    case "qualify":
      return "where";
    case "using":
      return "on";
    default:
      return "other";
  }
}

export function tableKey(t: { database: string; schema: string; name: string }): string {
  return `${t.database}.${t.schema}.${t.name}`.toLowerCase();
}

export class Usage {
  private counts: Record<string, number> = {};

  constructor() {
    try {
      const raw = localStorage.getItem(KEY);
      if (raw) this.counts = JSON.parse(raw);
    } catch {
      this.counts = {};
    }
  }

  count(table: string, column: string, clause: Clause): number {
    return this.counts[`${table}|${column.toLowerCase()}|${clause}`] ?? 0;
  }

  total(table: string, column: string): number {
    const prefix = `${table}|${column.toLowerCase()}|`;
    let n = 0;
    for (const [k, v] of Object.entries(this.counts)) if (k.startsWith(prefix)) n += v;
    return n;
  }

  /** Records column usage from SQL that just ran successfully. */
  record(sql: string, store: CatalogStore) {
    const tokens = tokenize(sql);
    for (const span of splitStatements(sql, tokens)) {
      const stmt = tokens.filter((t) => t.start >= span.start && t.end <= span.end && t.type !== "comment");
      this.recordStatement(stmt, store);
    }
    this.save();
  }

  private recordStatement(code: Token[], store: CatalogStore) {
    const refs = tableRefs(code);
    const tables = refs
      .map((r) => ({ ref: r, table: store.resolveTable(r.parts) }))
      .filter((x): x is { ref: typeof x.ref; table: NonNullable<typeof x.table> } => !!x.table);
    if (!tables.length) return;
    let clause: Clause = "other";
    for (let i = 0; i < code.length; i++) {
      const t = code[i];
      if (t.type === "word") {
        const w = t.text.toLowerCase();
        if (w === "by") continue;
        const c = clauseOf(w);
        if (c !== "other" || ["from", "join", "limit", "window"].includes(w)) {
          clause = c;
          continue;
        }
      }
      if (t.type !== "word" && t.type !== "qident") continue;
      const name = identValue(t).toLowerCase();
      // alias.column or bare column
      const qualified = code[i - 1]?.text === "." ? code[i - 2] : undefined;
      const candidates = qualified
        ? tables.filter((x) => (x.ref.alias ?? x.table.name).toLowerCase() === identValue(qualified).toLowerCase())
        : tables;
      for (const { table } of candidates) {
        if (table.columns.some((c) => c.name.toLowerCase() === name)) {
          const k = `${tableKey(table)}|${name}|${clause}`;
          this.counts[k] = (this.counts[k] ?? 0) + 1;
        }
      }
    }
  }

  private save() {
    const entries = Object.entries(this.counts);
    if (entries.length > MAX_ENTRIES) {
      entries.sort((a, b) => b[1] - a[1]);
      this.counts = Object.fromEntries(entries.slice(0, MAX_ENTRIES));
    }
    try {
      localStorage.setItem(KEY, JSON.stringify(this.counts));
    } catch {
      // Storage unavailable: ranking just won't learn across restarts.
    }
  }
}
