import type { Catalog, CatalogTable } from "./backend";

/** Collapsible database → schema → table → column tree with a filter box. */
export class SchemaTree {
  private open = new Set<string>();
  private catalog: Catalog | null = null;

  constructor(
    private root: HTMLElement,
    private filter: HTMLInputElement,
    private insert: (text: string) => void,
    private qualified: (t: CatalogTable) => string,
    private quote: (s: string) => string,
  ) {
    filter.addEventListener("input", () => this.render());
    filter.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        filter.value = "";
        this.render();
      }
    });
    root.addEventListener("click", (e) => {
      const row = (e.target as HTMLElement).closest<HTMLElement>("[data-key]");
      if (!row || !row.dataset.key) return;
      const key = row.dataset.key;
      if (this.open.has(key)) this.open.delete(key);
      else this.open.add(key);
      this.render();
    });
    root.addEventListener("dblclick", (e) => {
      const row = (e.target as HTMLElement).closest<HTMLElement>("[data-insert]");
      if (row?.dataset.insert) this.insert(row.dataset.insert);
    });
  }

  set(catalog: Catalog) {
    this.catalog = catalog;
    if (!this.open.size) this.open.add(`db:${catalog.current_database}`);
    this.render();
  }

  render() {
    const c = this.catalog;
    if (!c) return;
    const needle = this.filter.value.trim().toLowerCase();
    const matches = (t: CatalogTable) =>
      !needle || t.name.toLowerCase().includes(needle) || t.columns.some((col) => col.name.toLowerCase().includes(needle));
    const byDb = new Map<string, Map<string, CatalogTable[]>>();
    for (const d of c.databases) byDb.set(d, new Map());
    for (const t of c.tables) {
      if (!matches(t)) continue;
      const schemas = byDb.get(t.database) ?? new Map<string, CatalogTable[]>();
      byDb.set(t.database, schemas);
      const list = schemas.get(t.schema) ?? [];
      list.push(t);
      schemas.set(t.schema, list);
    }

    const frag = document.createDocumentFragment();
    const row = (depth: number, label: string, cls: string, attrs: Record<string, string>, detail = "") => {
      const div = document.createElement("div");
      div.className = `tree-row ${cls}`;
      div.style.paddingLeft = `${8 + depth * 14}px`;
      const name = document.createElement("span");
      name.className = "tree-name";
      name.textContent = label;
      div.append(name);
      if (detail) {
        const d = document.createElement("span");
        d.className = "tree-detail";
        d.textContent = detail;
        div.append(d);
      }
      for (const [k, v] of Object.entries(attrs)) div.dataset[k] = v;
      frag.append(div);
    };
    const isOpen = (k: string) => !!needle || this.open.has(k);

    for (const [db, schemas] of byDb) {
      if (needle && !schemas.size) continue;
      const dbKey = `db:${db}`;
      const current = db === c.current_database ? " (current)" : "";
      row(0, db + current, `db ${isOpen(dbKey) ? "open" : ""}`, { key: dbKey, insert: this.quote(db) });
      if (!isOpen(dbKey)) continue;
      for (const [schema, tables] of [...schemas].sort()) {
        const sKey = `${dbKey}/${schema}`;
        row(1, schema, `schema ${isOpen(sKey) ? "open" : ""}`, { key: sKey, insert: this.quote(schema) }, String(tables.length));
        if (!isOpen(sKey)) continue;
        for (const t of tables) {
          const tKey = `${sKey}/${t.name}`;
          const colMatch = !!needle && t.columns.some((col) => col.name.toLowerCase().includes(needle));
          const tOpen = this.open.has(tKey) || colMatch;
          row(2, t.name, `${t.kind} ${tOpen ? "open" : ""}`, { key: tKey, insert: this.qualified(t) }, t.kind === "view" ? "view" : "");
          if (!tOpen) continue;
          for (const col of t.columns) {
            row(3, col.name, "column", { insert: this.quote(col.name) }, col.type);
          }
        }
      }
    }
    if (!frag.childNodes.length) {
      const empty = document.createElement("div");
      empty.className = "tree-empty";
      empty.textContent = needle ? "No matches" : "No tables";
      frag.append(empty);
    }
    this.root.replaceChildren(frag);
  }
}
