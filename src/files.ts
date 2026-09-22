// Tabs over a folder of .sql files.
//
// A tab is a file. The model is the file's text, saving writes the file, and a
// comment is you typing `--` into it — there is nothing else to a comment, and
// nothing mirrors the file anywhere. The pad rows (which tabs are open, what
// ran) are a record kept alongside, never the source of the text.
//
// One tab is not a file: the scratch tab, which is the app's own page. It is
// always first and cannot be closed, so there is somewhere to type before a
// folder is open.

import * as monaco from "monaco-editor";
import { backend, type FileEntry } from "./backend";

/** Not a path, and cannot collide with one. */
export const SCRATCH = "scratch:";

interface Tab {
  path: string;
  name: string;
  model: monaco.editor.ITextModel;
  viewState: monaco.editor.ICodeEditorViewState | null;
  /** The text as it is on disk, so "dirty" is a comparison and never a guess. */
  saved: string;
}

export interface TabsOptions {
  strip: HTMLElement;
  list: HTMLElement;
  editor: monaco.editor.IStandaloneCodeEditor;
  scratchText: string;
  onScratchChange: (text: string) => void;
  onActivate: (tab: { path: string; isScratch: boolean }) => void;
  onStatus: (text: string, kind?: "" | "error") => void;
}

export class Tabs {
  private tabs = new Map<string, Tab>();
  private order: string[] = [];
  private activePath = SCRATCH;
  private files: FileEntry[] = [];
  private folder: string | null = null;
  private filter = "";

  constructor(private o: TabsOptions) {
    const model = monaco.editor.createModel(o.scratchText, "sql", monaco.Uri.parse("file:///scratch.sql"));
    const scratch: Tab = { path: SCRATCH, name: "Scratch", model, viewState: null, saved: o.scratchText };
    this.tabs.set(SCRATCH, scratch);
    this.order.push(SCRATCH);
    model.onDidChangeContent(() => {
      scratch.saved = model.getValue();
      o.onScratchChange(scratch.saved);
    });
    this.render();
  }

  /** The tab the editor is showing. */
  active(): Tab {
    return this.tabs.get(this.activePath) ?? this.tabs.get(SCRATCH)!;
  }

  /** Absolute path of the active tab, or null when it is the scratch tab — a
   *  run from scratch belongs to no file, and is recorded that way. */
  activeFile(): string | null {
    return this.activePath === SCRATCH ? null : this.activePath;
  }

  openFolderPath(): string | null {
    return this.folder;
  }

  isDirty(path = this.activePath): boolean {
    const t = this.tabs.get(path);
    return !!t && t.path !== SCRATCH && t.model.getValue() !== t.saved;
  }

  dirtyPaths(): string[] {
    return this.order.filter((p) => this.isDirty(p));
  }

  async openFolder(path: string): Promise<void> {
    this.files = await backend.openFolder(path);
    this.folder = path;
    this.render();
    this.o.onStatus(`${this.files.length} .sql file${this.files.length === 1 ? "" : "s"} in ${path}`);
  }

  /** Re-reads the listing without disturbing the open tabs. */
  async refreshFolder(): Promise<void> {
    if (!this.folder) return;
    this.files = await backend.openFolder(this.folder);
    this.render();
  }

  async open(path: string): Promise<void> {
    if (this.tabs.has(path)) {
      this.activate(path);
      return;
    }
    let text: string;
    try {
      text = await backend.readFile(path);
    } catch (e) {
      this.o.onStatus(String(e), "error");
      return;
    }
    const model = monaco.editor.createModel(text, "sql", monaco.Uri.parse(`file://${encodeURI(path)}`));
    const name = path.split("/").pop() ?? path;
    this.tabs.set(path, { path, name, model, viewState: null, saved: text });
    this.order.push(path);
    model.onDidChangeContent(() => this.render());
    if (this.folder) void backend.tabOpened(path, this.folder);
    this.activate(path);
  }

  activate(path: string): void {
    if (!this.tabs.has(path)) return;
    const prev = this.tabs.get(this.activePath);
    if (prev) prev.viewState = this.o.editor.saveViewState();
    this.activePath = path;
    const tab = this.tabs.get(path)!;
    this.o.editor.setModel(tab.model);
    if (tab.viewState) this.o.editor.restoreViewState(tab.viewState);
    this.o.editor.focus();
    this.o.onActivate({ path, isScratch: path === SCRATCH });
    this.render();
  }

  /** Writes the active file. The scratch tab has no file; it saves itself as
   *  you type. */
  async save(path = this.activePath): Promise<void> {
    const tab = this.tabs.get(path);
    if (!tab || tab.path === SCRATCH) return;
    const text = tab.model.getValue();
    try {
      await backend.writeFile(tab.path, text);
      tab.saved = text;
      this.o.onStatus(`Saved ${tab.name}`);
      this.render();
    } catch (e) {
      this.o.onStatus(String(e), "error");
    }
  }

  async saveAll(): Promise<void> {
    for (const p of this.dirtyPaths()) await this.save(p);
  }

  /** Closing a tab with unsaved edits asks first: the file is never rewritten
   *  and never discarded behind your back. */
  close(path = this.activePath, force = false): boolean {
    const tab = this.tabs.get(path);
    if (!tab || tab.path === SCRATCH) return false;
    if (!force && this.isDirty(path) && !confirm(`${tab.name} has unsaved changes. Close it anyway?`)) {
      return false;
    }
    const i = this.order.indexOf(path);
    this.order.splice(i, 1);
    tab.model.dispose();
    this.tabs.delete(path);
    void backend.tabClosed(path);
    if (this.activePath === path) {
      this.activate(this.order[Math.min(i, this.order.length - 1)] ?? SCRATCH);
    } else {
      this.render();
    }
    return true;
  }

  next(step: number): void {
    const i = this.order.indexOf(this.activePath);
    this.activate(this.order[(i + step + this.order.length) % this.order.length]);
  }

  setFilter(text: string): void {
    this.filter = text.toLowerCase();
    this.render();
  }

  /** Remembers where the cursor is, per file, so reopening puts you back. */
  rememberCursor(): void {
    const path = this.activeFile();
    if (!path) return;
    const pos = this.o.editor.getPosition();
    if (pos) void backend.tabCursor(path, pos.lineNumber, pos.column);
  }

  private render(): void {
    const strip = this.o.strip;
    strip.replaceChildren(
      ...this.order.map((path) => {
        const tab = this.tabs.get(path)!;
        const el = document.createElement("button");
        el.className = "tab" + (path === this.activePath ? " active" : "") + (this.isDirty(path) ? " dirty" : "");
        el.title = path === SCRATCH ? "Scratch page" : path;
        el.type = "button";
        const label = document.createElement("span");
        label.textContent = tab.name;
        el.append(label);
        if (path !== SCRATCH) {
          const x = document.createElement("span");
          x.className = "close";
          x.textContent = "×";
          x.title = "Close (Cmd+W)";
          x.addEventListener("click", (e) => {
            e.stopPropagation();
            this.close(path);
          });
          el.append(x);
        }
        el.addEventListener("click", () => this.activate(path));
        return el;
      }),
    );
    strip.hidden = this.order.length < 2 && !this.folder;

    const list = this.o.list;
    const shown = this.filter ? this.files.filter((f) => f.rel.toLowerCase().includes(this.filter)) : this.files;
    list.replaceChildren(
      ...shown.map((f) => {
        const el = document.createElement("div");
        el.className = "file" + (this.tabs.has(f.path) ? " open" : "") + (f.path === this.activePath ? " active" : "");
        el.textContent = f.rel;
        el.title = f.path;
        el.addEventListener("click", () => void this.open(f.path));
        return el;
      }),
    );
  }
}
