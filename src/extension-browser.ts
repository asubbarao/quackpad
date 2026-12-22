import { backend, type FunctionInfo } from "./backend";
import { CatalogStore, signatureLabel } from "./completion";

type Detail = {
  extension: string;
  target: string;
  status: { installed: boolean; loaded: boolean; installed_from?: string } | null;
  metadata: { version?: string; description?: string; source?: string; ref?: string; fetched_at?: string } | null;
  docs: { kind: string; content: string; version?: string; source?: string }[];
  warnings: string[];
};
const el = (tag: string, text: string, className = "") => { const node = document.createElement(tag); node.textContent = text; node.className = className; return node; };

export class ExtensionBrowser {
  private panel = document.getElementById("extension-browser-panel")!;
  private toggle = document.getElementById("extension-browser-toggle")!;
  private search = document.getElementById("extension-browser-search") as HTMLInputElement;
  private list = document.getElementById("extension-browser-list")!;
  private detail = document.getElementById("extension-browser-detail")!;
  private status = document.getElementById("extension-browser-status")!;
  private selected: string | null = null;

  constructor(private catalog: CatalogStore, private padId: () => string | null) {
    this.toggle.addEventListener("click", () => this.show(this.panel.hidden));
    document.getElementById("extension-browser-close")!.addEventListener("click", () => this.show(false));
    this.search.addEventListener("input", () => this.render());
  }

  show(visible: boolean) {
    this.panel.hidden = !visible;
    this.toggle.setAttribute("aria-pressed", String(visible));
    if (visible) { this.render(); this.search.focus(); }
  }

  render() {
    if (this.panel.hidden) return;
    const byExtension = new Map<string, FunctionInfo[]>();
    for (const f of this.catalog.extIndex?.functions ?? []) {
      if (!f.extension) continue;
      const list = byExtension.get(f.extension) ?? [];
      list.push(f); byExtension.set(f.extension, list);
    }
    for (const f of this.catalog.catalog?.functions ?? []) {
      if (!f.extension) continue;
      const list = byExtension.get(f.extension) ?? [];
      if (!list.some(x => signatureLabel(x).label === signatureLabel(f).label)) list.push(f);
      byExtension.set(f.extension, list);
    }
    for (const name of this.catalog.extIndex?.extensions ?? []) if (!byExtension.has(name)) byExtension.set(name, []);
    const q = this.search.value.trim().toLowerCase();
    const matches = [...byExtension].filter(([name, functions]) =>
      !q || name.toLowerCase().includes(q) || functions.some(f => f.name.toLowerCase().includes(q)))
      .sort(([a], [b]) => a.localeCompare(b));
    this.status.textContent = this.catalog.extIndex
      ? `${byExtension.size} indexed extensions · ${matches.length} shown · DuckDB ${this.catalog.extIndex.duckdb_version}`
      : "Extension index unavailable. Run Index extension functions from the command palette.";
    this.list.replaceChildren();
    for (const [name, functions] of matches) {
      const button = el("button", `${name} · ${new Set(functions.map(f => f.name)).size} functions`);
      button.setAttribute("type", "button");
      button.className = "extension-browser-choice";
      button.setAttribute("aria-pressed", String(name === this.selected));
      button.addEventListener("click", () => void this.select(name, functions));
      this.list.append(button);
    }
  }

  private async select(name: string, functions: FunctionInfo[]) {
    this.selected = name;
    this.render();
    this.detail.replaceChildren(el("h2", name), el("p", "Reading loaded state and catalog documentation…"));
    let reference: Detail | null = null;
    let fetchError: string | null = null;
    try { reference = await backend.padAction({ action: "extension_detail", id: this.padId() ?? "", extension: name }); }
    catch (error) { fetchError = String(error); }
    if (this.selected !== name) return;
    this.detail.replaceChildren(el("h2", name));
    if (fetchError) this.detail.append(el("p", fetchError, "extension-browser-warning"));
    if (reference) {
      const state = reference.status;
      this.detail.append(el("p", `Target: ${reference.target} · ${state ? state.loaded ? "loaded" : state.installed ? "installed, not loaded" : "not installed" : "loaded state unknown"}`));
      if (reference.metadata) {
        const m = reference.metadata;
        if (m.description) this.detail.append(el("p", m.description));
        this.detail.append(el("p", `Catalog: ${m.version || "version unknown"} · ${m.fetched_at || "fetch time unknown"}`));
        if (m.source?.startsWith("https://")) {
          const link = el("a", m.source); (link as HTMLAnchorElement).href = m.source; (link as HTMLAnchorElement).rel = "noopener noreferrer";
          this.detail.append(link);
        }
      }
      for (const warning of reference.warnings) this.detail.append(el("p", warning, "extension-browser-warning"));
    }
    const unique = new Map<string, FunctionInfo[]>();
    for (const f of functions) { const list = unique.get(f.name) ?? []; list.push(f); unique.set(f.name, list); }
    for (const [functionName, overloads] of [...unique].sort(([a], [b]) => a.localeCompare(b))) {
      const card = el("article", "", "extension-browser-function");
      card.append(el("h3", functionName));
      for (const f of overloads) {
        card.append(el("pre", signatureLabel(f).label));
        if (f.description) card.append(el("p", f.description));
        for (const example of f.examples) card.append(el("pre", example, "extension-browser-example"));
      }
      this.detail.append(card);
    }
    if (reference?.docs?.length) {
      this.detail.append(el("h3", "Documented examples and notes"));
      for (const doc of reference.docs) {
        this.detail.append(el("pre", doc.content, "extension-browser-doc"));
        if (doc.source) this.detail.append(el("small", `${doc.source} · ${doc.version || "version unknown"}`));
      }
    }
  }
}
