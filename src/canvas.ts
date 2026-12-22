// Agent-first multi-canvas editing: tabs over server-stored SQL documents
// with revision-aware optimistic saves, a run history bound to the revision
// each run executed against, and an approval trail bound to a specific run's
// diff hash. See /private/tmp/quackpad-ui-contract.txt for the backend
// contract this drives.
//
// A canvas tab is not a file: there is no local disk copy, no folder. The
// model is the editor text; "dirty" is always a comparison against the text
// last confirmed saved to the backend, never a guess. A save conflict never
// overwrites either side automatically — both texts stay visible until the
// person picks one.

import * as monaco from "monaco-editor";
import { backend, type CanvasAcknowledgement, type CanvasMessage, type CanvasProposal, type CanvasReview, type CanvasRun, type CanvasSummary, type ResultSet, type SaveConflict } from "./backend";

interface Tab {
  id: string;
  title: string;
  model: monaco.editor.ITextModel;
  viewState: monaco.editor.ICodeEditorViewState | null;
  /** Text as last confirmed saved to the backend. */
  savedText: string;
  /** Revision matching savedText. */
  revision: number;
  contentHash: string;
  author: string;
  client: string | null;
  clientSessionId: string | null;
  saveTimer: number;
  saveTask: Promise<boolean> | null;
  conflict: SaveConflict | null;
  runs: CanvasRun[];
  reviews: CanvasReview[];
  proposals: CanvasProposal[];
  messages: CanvasMessage[];
  acknowledgements: CanvasAcknowledgement[];
  lastRunId: string | null;
  filePath: string | null;
}

interface MessageDraft {
  canvasId: string;
  revision: number;
  contentHash: string;
  start: number | undefined;
  end: number | undefined;
  selection: string | null;
  runId: string | undefined;
}

export interface RunOutcome {
  markers: monaco.editor.IMarkerData[];
  result: ResultSet | null;
  message: { text: string; kind: "info" | "error" | "ok" } | null;
  status: { text: string; kind: "" | "error" | "busy" };
  revealRange?: monaco.IRange;
}

export interface CanvasManagerOptions {
  strip: HTMLElement;
  newButton: HTMLElement;
  catalogToggle: HTMLElement;
  catalogEl: HTMLElement;
  conflictEl: HTMLElement;
  runsToggle: HTMLElement;
  runsPanel: HTMLElement;
  runsList: HTMLElement;
  proposalsList: HTMLElement;
  messagesList: HTMLElement;
  acknowledgementsList: HTMLElement;
  failedRunsList: HTMLElement;
  messageComposer: HTMLFormElement;
  messageDraft: HTMLElement;
  messageDraftMeta: HTMLElement;
  messageDraftSource: HTMLElement;
  messageRecipient: HTMLInputElement;
  messageBody: HTMLTextAreaElement;
  runsClose: HTMLElement;
  editor: monaco.editor.IStandaloneCodeEditor;
  /** Called after the shown model changes: null means "no canvas active" (the caller's own page/startup model is showing). */
  onActivate: (id: string | null) => void;
  onStatus: (text: string, kind?: "" | "error" | "busy") => void;
  onRunResult: (outcome: RunOutcome) => void;
  onDirtyChange: () => void;
}

const INSTRUCTION_RE = /^\s*--#/;
const POLL_MS = 4000;
/** A tab whose pad was neither saved nor brought up for this long belongs to an old session. */
const STALE_TAB_MS = 12 * 60 * 60 * 1000;
export function askText(title: string, placeholder: string, initial = ""): Promise<string | null> {
  return new Promise((resolve) => {
    const dialog=document.createElement("dialog");
    const form=document.createElement("form");form.method="dialog";
    const label=document.createElement("label");label.textContent=title;
    const input=document.createElement("input");input.placeholder=placeholder;input.value=initial;input.style.width="min(70vw,600px)";
    const ok=document.createElement("button");ok.textContent="Continue";ok.value="ok";
    const cancel=document.createElement("button");cancel.textContent="Cancel";cancel.value="cancel";
    label.append(document.createElement("br"),input);form.append(label,ok,cancel);dialog.append(form);document.body.append(dialog);
    dialog.addEventListener("close",()=>{resolve(dialog.returnValue==="ok"?input.value:null);dialog.remove();},{once:true});
    dialog.showModal();input.focus();input.select();
  });
}
const element = (tag: string, className: string, text?: string) => {
  const el = document.createElement(tag);
  el.className = className;
  if (text != null) el.textContent = text;
  return el;
};

export class CanvasManager {
  private tabs = new Map<string, Tab>();
  private order: string[] = [];
  private activeId: string | null = null;
  /** When the person or an agent last brought each open tab up (epoch ms). */
  private seen = new Map<string, number>();
  private catalog: CanvasSummary[] = [];
  private catalogOpen = false;
  private decorations: monaco.editor.IEditorDecorationsCollection;
  private running: { tab: Tab; id: string } | null = null;
  private messageDraft: MessageDraft | null = null;
  private displayedRun: CanvasRun | null = null;

  reviewRun(): CanvasRun | null {
    return this.displayedRun?.canvas_id === this.activeId ? this.displayedRun : null;
  }

  async reviewSelection() {
    const tab=this.activeTab(); const selection=this.o.editor.getSelection();
    if (!tab) throw new Error("Open a pad before adding feedback.");
    const text=tab.model.getValue();
    const range=selection && !selection.isEmpty() ? selection : tab.model.getFullModelRange();
    const start=tab.model.getOffsetAt(range.getStartPosition());
    const end=tab.model.getOffsetAt(range.getEndPosition());
    if (!(await this.saveNow()) || tab.model.getValue() !== text || this.activeId !== tab.id) {
      throw new Error("The pad changed while preparing feedback. Select the SQL again.");
    }
    const detail=await backend.canvasGet(tab.id);
    if (detail.sql !== text || this.activeId !== tab.id || tab.model.getValue() !== text) {
      throw new Error("The saved pad changed. Select the SQL again.");
    }
    return {canvas_id:tab.id,revision:detail.revision,content_hash:detail.content_hash,
      start_utf16:start < end ? start : null,end_utf16:start < end ? end : null,
      run_id:null,sql:text.slice(start,end)};
  }

  async copyReference(): Promise<void> {
    if (!this.activeId) {
      const model=this.o.editor.getModel();
      const text=model?.getValue()??"";
      const detail=await backend.canvasCreate("Scratch pad",text);
      await this.addTab(detail.id,detail.title,detail.sql,detail.revision,detail.content_hash,detail.author,detail.file_path??null);
      if(this.activeId || this.o.editor.getModel()!==model || model?.getValue()!==text) {
        throw new Error("A pad was saved, but the editor changed before copying. Copy the current pad again.");
      }
      this.activate(detail.id);
    }
    const snapshot=await this.reviewSelection();
    await navigator.clipboard.writeText(snapshot.canvas_id);
    this.o.onStatus("Pad ID copied. Agents can resolve its SQL and review feedback.");
  }

  constructor(private o: CanvasManagerOptions) {
    this.decorations = o.editor.createDecorationsCollection();
    o.newButton.addEventListener("click", () => void this.create());
    o.catalogToggle.addEventListener("click", () => void this.toggleCatalog());
    o.runsToggle.addEventListener("click", () => this.toggleRunsPanel());
    o.runsClose.addEventListener("click", () => this.toggleRunsPanel(false));
    o.messageComposer.addEventListener("submit", (event) => {
      event.preventDefault();
      void this.sendMessage();
    });
  }

  async init(): Promise<void> {
    await this.refreshCatalog();
    await backend.on<{ id: string }>("canvas-changed", (p) => void this.onCanvasChanged(p.id));
    await backend.on<{ id: string }>("canvas-focused", (p) => void this.onCanvasFocused(p.id));
    window.setInterval(() => void this.refreshCatalog(), POLL_MS);
    const saved = await backend.padAction({action: "ui_load"}).catch(() => ({tabs: [], active: null}));
    this.seen = new Map(Object.entries(saved.seen ?? {}));
    for (const id of saved.tabs ?? []) await this.open(id, false);
    if (saved.active) this.activate(saved.active, false);
    this.closeOldTabs();
    if (saved.tabs?.length) this.o.onStatus("Pads restored. Temporary tables, variables and connection-local settings were lost at restart.");
    window.setInterval(() => {
      void backend.padAction({action: "sync_files"}).then((ids: string[]) => {
        for (const id of ids) void this.onCanvasChanged(id);
      }).catch((error) => this.o.onStatus(String(error), "error"));
    }, POLL_MS);
  }

  private rememberTabs(): void {
    const seen = Object.fromEntries(this.order.flatMap((id) => this.seen.has(id) ? [[id, this.seen.get(id)]] : []));
    void backend.padAction({action: "ui_save", state: {tabs: this.order, active: this.activeId, seen}}).catch(console.error);
  }

  /**
   * Closes tabs nobody is working on: empty pads, and pads neither saved nor
   * brought up within STALE_TAB_MS. The active tab and unsaved edits stay.
   * Closing only drops the tab; the pad and its history remain under "Open pad".
   */
  private closeOldTabs(): void {
    const now = Date.now();
    for (const id of [...this.order]) {
      const tab = this.tabs.get(id)!;
      if (id === this.activeId || this.isDirty(id) || tab.conflict) continue;
      const saved = Date.parse(this.catalog.find((c) => c.id === id)?.updated_at ?? "");
      const stale = now - Math.max(saved, this.seen.get(id) ?? 0) > STALE_TAB_MS;
      if (tab.savedText.trim() === "" || stale) void this.close(id);
    }
  }

  async copyLink(pinned = false): Promise<void> {
    const tab = this.activeTab();
    if (!tab || !(await this.saveNow())) return;
    const grant = await backend.padAction({action: "share", id: tab.id, revision: pinned ? tab.revision : undefined});
    await navigator.clipboard.writeText(grant.url);
    localStorage.setItem(`quackpad.share.${tab.id}`, grant.token);
    this.o.onStatus(`${pinned ? "Revision" : "Pad"} read link copied. Anyone with this link can read it until revoked.`);
  }

  async revokeLink(): Promise<void> {
    const tab=this.activeTab(); if (!tab) return;
    const token=localStorage.getItem(`quackpad.share.${tab.id}`);
    if (!token) return;
    await backend.padAction({action:"revoke_share",token});
    this.o.onStatus("Last copied read link revoked.");
  }

  async openLink(reference?: string): Promise<void> {
    reference ??= await askText("Open pad link or ID", "Pad link or ID") ?? undefined;
    if (!reference) return;
    const resolved=await backend.padAction({action:"resolve",reference});
    const id=resolved.id ?? resolved.canvas_id;
    await this.open(id);
    const tab=this.tabs.get(id);
    if (tab && resolved.revision !== tab.revision) {
      // Immutable handoffs are an exact read-only snapshot, never silently the head.
      const dialog=document.createElement("dialog");
      const heading=element("h2","",`Saved revision ${resolved.revision}`);
      const source=element("pre","",resolved.sql);
      const close=element("button","","Close revision");close.onclick=()=>dialog.close();
      dialog.append(heading,source,close);document.body.append(dialog);dialog.showModal();
      dialog.addEventListener("close",()=>dialog.remove(),{once:true});
    }
  }

  async rename(): Promise<void> {
    const tab=this.activeTab();if(!tab)return;
    const title=await askText("Rename pad","Name",tab.title);if(!title)return;
    await backend.padAction({action:"rename",id:tab.id,title});
    tab.title=title;this.renderStrip();await this.refreshCatalog();
  }

  async openFile(): Promise<void> {
    const tab=this.activeTab();
    const state=tab ? await backend.padAction({action:"state",id:tab.id}) : null;
    const path=await backend.choosePath("open",tab?.filePath ?? state?.cwd ?? undefined);if(!path)return;
    const c=await backend.padAction({action:"open_file",path});await this.open(c.id);
  }

  async saveFile(saveAs=false): Promise<void> {
    const tab=this.activeTab();if(!tab)return;
    const path=saveAs || !tab.filePath ? await backend.choosePath("save",tab.filePath ?? `${tab.title.replace(/[\\/:]/g,"-")}.sql`) : tab.filePath;
    if(!path || !(await this.saveNow()))return;
    await backend.padAction({action:"save_file",id:tab.id,path});tab.filePath=path;this.o.onStatus(`Saved ${path}`);
  }

  async chooseWorkingFolder(): Promise<void> {
    const tab=this.activeTab();if(!tab)return;
    const state=await backend.padAction({action:"state",id:tab.id});
    const cwd=await backend.choosePath("folder",state.cwd ?? undefined);if(!cwd)return;
    await backend.padAction({action:"configure",id:tab.id,cwd});
    this.o.onStatus(`Working folder: ${cwd}`);
  }

  async save(): Promise<void> {
    const tab=this.activeTab();if(!tab)return;
    // Edits reach the store first, so cancelling the file dialog still keeps them.
    if(!(await this.saveNow()))return;
    await this.saveFile();
  }

  isActive(): boolean {
    return this.activeId !== null;
  }

  activeModel(): monaco.editor.ITextModel | null {
    return this.activeId ? this.tabs.get(this.activeId)!.model : null;
  }

  activeSnapshot(): { id: string; revision: number } | null {
    const tab = this.activeTab();
    return tab ? { id: tab.id, revision: tab.revision } : null;
  }

  isDirty(id: string | null = this.activeId): boolean {
    if (!id) return false;
    const t = this.tabs.get(id);
    return !!t && t.model.getValue() !== t.savedText;
  }

  // ---------- catalog (safe polling) ----------

  private async refreshCatalog(): Promise<void> {
    try {
      this.catalog = await backend.canvasList();
    } catch (e) {
      console.warn("canvas_list", e);
      return;
    }
    for (const summary of this.catalog) {
      const tab = this.tabs.get(summary.id);
      if (tab) tab.title = summary.title;
    }
    this.renderStrip();
    this.renderCatalog();
  }

  private async onCanvasChanged(id: string): Promise<void> {
    await this.refreshCatalog();
    const tab = this.tabs.get(id);
    if (!tab) return;
    if (this.isDirty(id)) {
      if (!tab.saveTask && id === this.activeId) this.o.onStatus("This canvas changed elsewhere. Your edits are unsaved and will conflict on save.", "");
    } else {
      try {
        const detail = await backend.canvasGet(id);
        // The person may have typed while canvas_get was in flight.
        if (!this.isDirty(id) && detail.revision > tab.revision) {
          tab.revision = detail.revision;
          tab.contentHash = detail.content_hash;
          tab.author = detail.author;
          tab.savedText = detail.sql;
          tab.title = detail.title;
          if (tab.model.getValue() !== detail.sql) tab.model.setValue(detail.sql);
          if (id === this.activeId) this.applyInstructionDecorations(tab.model);
        }
        this.renderStrip();
      } catch (e) {
        console.warn("canvas_get", e);
      }
    }
    try {
      await this.loadActivity(tab);
      const latestRun = [...tab.runs].reverse().find((run) => !["pending", "running"].includes(run.state));
      if (latestRun && latestRun.id !== tab.lastRunId) {
        tab.lastRunId = latestRun.id;
        if (id === this.activeId && !this.isDirty(id) && latestRun.revision === tab.revision) {
          await this.previewRun(id, latestRun.id);
        }
      }
      this.renderStrip();
      if (id === this.activeId) this.renderReview();
    } catch {
      // history refresh is best-effort
    }
  }

  private async onCanvasFocused(id: string): Promise<void> {
    // The bridge already recorded the authenticated requester. Opening the tab
    // must not immediately replace that provenance with a synthetic human focus.
    this.seen.set(id, Date.now());
    await this.open(id, false);
    this.closeOldTabs();
  }

  // ---------- open / activate ----------

  async create(): Promise<void> {
    const title = `Canvas ${this.catalog.length + this.order.length + 1}`;
    const detail = await backend.canvasCreate(title, "");
    await this.addTab(detail.id, detail.title, detail.sql, detail.revision, detail.content_hash, detail.author, detail.file_path ?? null);
    this.activate(detail.id);
    this.catalogOpen = false;
    this.o.catalogEl.hidden = true;
  }

  /** Bring a query found in an agent session into an editable pad without running it. */
  async createFromAgent(title: string, sql: string): Promise<void> {
    const detail = await backend.canvasCreate(title, sql);
    await this.addTab(detail.id, detail.title, detail.sql, detail.revision, detail.content_hash, detail.author, detail.file_path ?? null);
    this.activate(detail.id);
    this.catalogOpen = false;
    this.o.catalogEl.hidden = true;
  }

  async open(id: string, recordHumanFocus = true): Promise<void> {
    if (this.tabs.has(id)) {
      this.activate(id, recordHumanFocus);
      return;
    }
    let detail;
    try {
      detail = await backend.canvasGet(id);
    } catch (e) {
      this.o.onStatus(String(e), "error");
      return;
    }
    await this.addTab(detail.id, detail.title, detail.sql, detail.revision, detail.content_hash, detail.author, detail.file_path ?? null);
    this.activate(detail.id, recordHumanFocus);
  }

  private async addTab(id: string, title: string, sql: string, revision: number, contentHash: string, author: string, filePath: string | null): Promise<void> {
    const model = monaco.editor.createModel(sql, "sql", monaco.Uri.parse(`file:///canvas/${id}.sql`));
    const tab: Tab = { id, title, model, viewState: null, savedText: sql, revision, contentHash, author, client: null, clientSessionId: null, saveTimer: 0, saveTask: null, conflict: null, runs: [], reviews: [], proposals: [], messages: [], acknowledgements: [], lastRunId: null, filePath };
    this.tabs.set(id, tab);
    this.order.push(id);
    try {
      const state = await backend.padAction({ action: "state", id });
      tab.client = state.client ?? null;
      tab.clientSessionId = state.client_session_id ?? null;
    } catch { /* An older control surface may not expose origin metadata. */ }
    model.onDidChangeContent(() => {
      localStorage.setItem(`quackpad.draft.${id}`, JSON.stringify({sql:model.getValue(),revision:tab.revision}));
      monaco.editor.setModelMarkers(model, "run", []);
      this.applyInstructionDecorations(model);
      this.o.onDirtyChange();
      this.renderStrip();
      this.scheduleSave(tab);
    });
    const recovery=localStorage.getItem(`quackpad.draft.${id}`);
    if(recovery) {
      const draft=JSON.parse(recovery);
      if(draft.sql!==sql) {
        model.setValue(draft.sql);
        if(draft.revision!==revision) tab.conflict={revision,sql};
      }
    }
    try {
      await this.loadActivity(tab);
      tab.lastRunId = [...tab.runs].reverse().find((run) => run.state !== "pending" && run.state !== "running")?.id ?? null;
    } catch {
      // fine to start with no history
    }
  }

  private async loadActivity(tab: Tab): Promise<void> {
    [tab.runs, tab.reviews, tab.proposals, tab.messages, tab.acknowledgements] = await Promise.all([
      backend.canvasRuns(tab.id), backend.canvasReviews(tab.id), backend.canvasProposals(tab.id),
      backend.canvasMessages(tab.id), backend.canvasAcknowledgements(tab.id),
    ]);
  }

  activate(id: string, recordHumanFocus = true, previewLast = true): void {
    if (!this.tabs.has(id) || id === this.activeId) return;
    const prev = this.activeId ? this.tabs.get(this.activeId) : null;
    if (prev) prev.viewState = this.o.editor.saveViewState();
    this.activeId = id;
    this.displayedRun = null;
    if (this.messageDraft?.canvasId !== id) this.clearMessageDraft();
    const tab = this.tabs.get(id)!;
    this.o.editor.setModel(tab.model);
    if (tab.viewState) this.o.editor.restoreViewState(tab.viewState);
    this.applyInstructionDecorations(tab.model);
    this.o.editor.focus();
    this.o.onActivate(id);
    this.renderConflict();
    this.renderStrip();
    this.o.strip.querySelector(".tab.active")?.scrollIntoView({ block: "nearest", inline: "nearest" });
    this.renderReview();
    if (previewLast && tab.lastRunId) void this.previewRun(id, tab.lastRunId);
    if (recordHumanFocus) {
      this.seen.set(id, Date.now());
      void backend.canvasFocus(id);
    }
    this.rememberTabs();
  }

  /** Returns to whatever the caller shows when no canvas is active (its own page/startup). */
  deactivate(): void {
    if (!this.activeId) return;
    const tab = this.tabs.get(this.activeId);
    if (tab) tab.viewState = this.o.editor.saveViewState();
    this.activeId = null;
    this.displayedRun = null;
    this.decorations.clear();
    this.o.onActivate(null);
    this.renderConflict();
    this.renderStrip();
    this.renderReview();
  }

  async close(id: string): Promise<void> {
    const tab = this.tabs.get(id);
    if (!tab) return;
    if (this.isDirty(id) && !(await this.saveOnce(tab))) return;
    const i = this.order.indexOf(id);
    clearTimeout(tab.saveTimer);
    this.order.splice(i, 1);
    tab.model.dispose();
    this.tabs.delete(id);
    this.seen.delete(id);
    if (this.activeId === id) {
      const next = this.order[Math.min(i, this.order.length - 1)];
      if (next) this.activate(next);
      else this.deactivate();
    } else {
      this.renderStrip();
    }
    this.rememberTabs();
  }

  async saveNow(): Promise<boolean> {
    const tab = this.activeTab();
    if (!tab) return false;
    clearTimeout(tab.saveTimer);
    while (this.isDirty(tab.id) && !tab.conflict) {
      if (!(await this.saveOnce(tab))) break;
    }
    return !this.isDirty(tab.id) && !tab.conflict;
  }

  // ---------- save ----------

  private scheduleSave(tab: Tab, delay = 400): void {
    clearTimeout(tab.saveTimer);
    tab.saveTimer = window.setTimeout(() => void this.saveOnce(tab), delay);
  }

  private saveOnce(tab: Tab): Promise<boolean> {
    if (tab.saveTask) return tab.saveTask;
    tab.saveTask = this.performSave(tab).finally(() => {
      tab.saveTask = null;
    });
    return tab.saveTask;
  }

  private async performSave(tab: Tab): Promise<boolean> {
    const text = tab.model.getValue();
    if (text === tab.savedText) return true;
    try {
      const res = await backend.canvasSave(tab.id, tab.revision, text);
      if (res.ok) {
        tab.revision = res.revision;
        tab.savedText = text;
        if(tab.model.getValue()===text) localStorage.removeItem(`quackpad.draft.${tab.id}`);
        tab.conflict = null;
        const saved = await backend.canvasGet(tab.id);
        if (saved.revision === res.revision) {
          tab.contentHash = saved.content_hash;
          tab.author = saved.author;
        }
        if (tab.model.getValue() !== text) this.scheduleSave(tab, 0);
        return true;
      } else {
        tab.conflict = res.conflict ?? { revision: res.revision, sql: tab.savedText };
        return false;
      }
    } catch (e) {
      this.o.onStatus(String(e), "error");
      return false;
    } finally {
      this.renderStrip();
      if (tab.id === this.activeId) {
        this.renderConflict();
        this.renderReview();
      }
    }
  }

  /** Accept the server's new revision as the baseline and push local text on top. */
  async keepMine(): Promise<void> {
    const tab = this.activeTab();
    if (!tab?.conflict) return;
    tab.revision = tab.conflict.revision;
    tab.savedText = tab.conflict.sql;
    tab.conflict = null;
    this.renderConflict();
    await this.saveNow();
  }

  /** Explicitly discard local edits and load the server's text. Never automatic. */
  takeTheirs(): void {
    const tab = this.activeTab();
    if (!tab?.conflict) return;
    tab.savedText = tab.conflict.sql;
    tab.revision = tab.conflict.revision;
    tab.conflict = null;
    tab.model.setValue(tab.savedText);
    clearTimeout(tab.saveTimer);
    this.renderConflict();
    this.renderStrip();
  }

  private activeTab(): Tab | null {
    return this.activeId ? this.tabs.get(this.activeId)! : null;
  }

  // ---------- instructions & selection handoff ----------

  private applyInstructionDecorations(model: monaco.editor.ITextModel): void {
    const decos: monaco.editor.IModelDeltaDecoration[] = [];
    for (let line = 1; line <= model.getLineCount(); line++) {
      if (INSTRUCTION_RE.test(model.getLineContent(line))) {
        decos.push({ range: new monaco.Range(line, 1, line, 1), options: { isWholeLine: true, className: "instruction-line", linesDecorationsClassName: "instruction-gutter" } });
      }
    }
    this.decorations.set(decos);
  }

  /** Selection if any (extended upward over contiguous `--#` instruction lines directly above it), else the whole canvas. This is the instruction + selected-text handoff to canvas_run. */
  private runRange(model: monaco.editor.ITextModel): monaco.Range {
    const sel = this.o.editor.getSelection();
    const useSelection = !!sel && !sel.isEmpty();
    if (!useSelection) return model.getFullModelRange();
    let startLine = sel!.startLineNumber;
    while (startLine > 1 && INSTRUCTION_RE.test(model.getLineContent(startLine - 1))) startLine--;
    return startLine === sel!.startLineNumber ? sel! : new monaco.Range(startLine, 1, sel!.endLineNumber, sel!.endColumn);
  }

  /** Freeze the selected text and its stored revision into a visible request draft. */
  async draftSelection(): Promise<void> {
    const tab = this.activeTab();
    const selection = this.o.editor.getSelection();
    if (!tab || !selection || selection.isEmpty()) {
      this.o.onStatus("Select canvas text before drafting an agent request.", "");
      return;
    }
    if (!(await this.saveNow())) {
      this.o.onStatus("Save or resolve the conflict before drafting a request.", "error");
      return;
    }
    const detail = await backend.canvasGet(tab.id);
    if (detail.revision !== tab.revision || detail.sql !== tab.model.getValue()) {
      this.o.onStatus("The canvas changed while the request was being drafted. Select the text again.", "error");
      return;
    }
    tab.contentHash = detail.content_hash;
    const start = tab.model.getOffsetAt(selection.getStartPosition());
    const end = tab.model.getOffsetAt(selection.getEndPosition());
    this.setMessageDraft({ canvasId: tab.id, revision: tab.revision, contentHash: tab.contentHash, start, end, selection: tab.model.getValueInRange(selection), runId: undefined });
  }

  private setMessageDraft(draft: MessageDraft, suggestedBody?: string): void {
    this.messageDraft = draft;
    this.o.messageDraft.hidden = false;
    this.o.messageDraftMeta.textContent = `rev ${draft.revision} · ${draft.contentHash}${draft.runId ? ` · run ${draft.runId}` : ""} · UTF-16 ${draft.start}–${draft.end}`;
    this.o.messageDraftSource.textContent = draft.selection ?? "";
    if (suggestedBody != null) this.o.messageBody.value = suggestedBody;
    this.toggleRunsPanel(true);
    this.o.messageRecipient.focus();
  }

  private clearMessageDraft(): void {
    this.messageDraft = null;
    this.o.messageDraft.hidden = true;
    this.o.messageDraftMeta.textContent = "";
    this.o.messageDraftSource.textContent = "";
  }

  private async sendMessage(): Promise<void> {
    const tab = this.activeTab();
    if (!tab) return;
    let draft = this.messageDraft;
    if (!draft) {
      if (!(await this.saveNow())) return;
      const detail = await backend.canvasGet(tab.id);
      if (detail.revision !== tab.revision || detail.sql !== tab.model.getValue()) {
        this.o.onStatus("The canvas changed while the request was being drafted. Try again.", "error");
        return;
      }
      tab.contentHash = detail.content_hash;
      draft = { canvasId: tab.id, revision: tab.revision, contentHash: tab.contentHash, start: 0, end: detail.sql.length, selection: detail.sql, runId: undefined };
    }
    if (draft.canvasId !== tab.id) return;
    try {
      const message = await backend.canvasSendMessage(
        tab.id, draft.revision, draft.contentHash, draft.start, draft.end, draft.runId,
        this.o.messageRecipient.value, this.o.messageBody.value,
      );
      tab.messages.push(message);
      this.clearMessageDraft();
      this.o.messageBody.value = "";
      this.renderMessages();
      this.o.onStatus(`Request sent to ${message.recipient}.`, "");
    } catch (e) {
      this.o.onStatus(String(e), "error");
    }
  }

  // ---------- run ----------

  async run(): Promise<void> {
    const tab = this.activeTab();
    if (!tab || this.running) return;
    if (!(await this.saveNow())) {
      this.o.onStatus(tab.conflict ? "Resolve the save conflict before running." : "Save failed; this canvas was not run.", "error");
      return;
    }
    const model = tab.model;
    const range = this.runRange(model);
    const text = model.getValueInRange(range);
    if (!text.trim()) return;
    const base = model.getOffsetAt(range.getStartPosition());
    const start = base;
    const end = model.getOffsetAt(range.getEndPosition());

    this.o.onStatus("Running…  (Cmd+. to cancel)", "busy");
    let run: CanvasRun;
    try {
      run = await backend.canvasRun(tab.id, tab.revision, start, end);
      this.running = { tab, id: run.id };
      this.upsertRun(tab, run);
      this.renderReview();
      while (run.state === "pending" || run.state === "running") {
        await new Promise((resolve) => window.setTimeout(resolve, 200));
        run = (await backend.canvasRuns(tab.id)).find((candidate) => candidate.id === run.id) ?? run;
      }
      run = await backend.canvasRunGet(run.id);
    } catch (e) {
      this.o.onStatus(String(e), "error");
      this.running = null;
      return;
    }
    this.running = null;
    this.upsertRun(tab, run);
    tab.lastRunId = run.id;
    this.renderReview();
    if (tab.id === this.activeId) this.showRun(tab, run, model, base, range);
  }

  async cancelRun(): Promise<boolean> {
    if (!this.running) return false;
    const { id } = this.running;
    try {
      await backend.canvasCancel(id);
      this.o.onStatus(`Cancelling run ${id}…`, "busy");
    } catch (e) {
      this.o.onStatus(String(e), "error");
    }
    return true;
  }

  private upsertRun(tab: Tab, run: CanvasRun): void {
    const i = tab.runs.findIndex((candidate) => candidate.id === run.id);
    if (i < 0) tab.runs.push(run);
    else tab.runs[i] = run;
  }

  /** Show a run's result (fresh, or picked from history) with a stale-result guard. */
  private showRun(tab: Tab, run: CanvasRun, model: monaco.editor.ITextModel, base: number, revealRange?: monaco.IRange): void {
    this.displayedRun = null;
    const stale = run.revision !== tab.revision || this.isDirty(tab.id);
    const markers: monaco.editor.IMarkerData[] = [];
    let message: RunOutcome["message"] = null;
    let statusText: string;
    let statusKind: "" | "error" | "busy" = "";

    if (stale) {
      const text = `Run ${run.id} belongs to revision ${run.revision}; save and rerun the current canvas to view current results.`;
      this.o.onRunResult({ markers, result: null, message: { text, kind: "info" }, status: { text: `Stale result · rev ${run.revision}`, kind: "" } });
      return;
    }
    if (run.error) {
      const err = run.error;
      const startPos = model.getPositionAt(base + err.start);
      const endPos = model.getPositionAt(base + err.end);
      let range = monaco.Range.fromPositions(startPos, endPos);
      const line = /LINE (\d+):/.exec(err.message);
      if (line) {
        const ln = startPos.lineNumber + Number(line[1]) - 1;
        if (ln <= endPos.lineNumber) range = new monaco.Range(ln, ln === startPos.lineNumber ? startPos.column : 1, ln, model.getLineMaxColumn(ln));
      }
      markers.push({ severity: monaco.MarkerSeverity.Error, message: err.message, ...range });
      message = { text: err.message, kind: "error" };
      statusText = `Error · rev ${run.revision}`;
      statusKind = "error";
      revealRange = range;
    } else if (run.result_dropped) {
      message = { text: "This result is no longer kept: an unsaved canvas keeps its latest 5. Run it again, or save the canvas to a file to keep its results.", kind: "info" };
      statusText = `Result not kept · rev ${run.revision}`;
    } else if (run.result) {
      statusText = `${run.result.row_count.toLocaleString()} row${run.result.row_count === 1 ? "" : "s"} · rev ${run.revision}`;
    } else {
      message = { text: "OK", kind: "ok" };
      statusText = `OK · rev ${run.revision}`;
    }
    this.displayedRun = run;
    this.o.onRunResult({ markers, result: run.result, message, status: { text: statusText, kind: statusKind }, revealRange });
  }

  /** Preview an older run from history without re-running. */
  async previewRun(tabId: string, runId: string): Promise<void> {
    const tab = this.tabs.get(tabId);
    const run = tab?.runs.find((r) => r.id === runId);
    if (!tab || !run) return;
    if (tab.id !== this.activeId) this.activate(tab.id, true, false);
    // Stale history needs only its revision metadata. Avoid loading a potentially
    // enormous saved result that cannot be displayed for this pad revision.
    if (run.revision !== tab.revision || this.isDirty(tab.id)) {
      this.showRun(tab, run, tab.model, run.start ?? 0);
      return;
    }
    try {
      const full = await backend.canvasRunGet(runId);
      if (tab.id !== this.activeId) return;
      this.showRun(tab, full, tab.model, full.start ?? 0);
    } catch (e) {
      this.o.onStatus(String(e), "error");
    }
  }

  async approveRun(tabId: string, runId: string): Promise<void> {
    const tab = this.tabs.get(tabId);
    const run = tab?.runs.find((r) => r.id === runId);
    if (!tab || !run || run.state === "pending" || run.state === "running" || run.revision !== tab.revision || this.isDirty(tab.id)) return;
    try {
      const review = await backend.canvasApprove(tab.id, run.revision, run.diff_hash);
      tab.reviews.push(review);
    } catch (e) {
      this.o.onStatus(String(e), "error");
      return;
    }
    this.renderReview();
  }

  async approveProposal(proposalId: string): Promise<void> {
    const tab = this.activeTab();
    const proposal = tab?.proposals.find((p) => p.id === proposalId);
    if (!tab || !proposal || proposal.replacement_revision !== tab.revision) return;
    try {
      const approval = await backend.canvasApproveProposal(proposal.id, proposal.diff_hash, proposal.head_sha ?? undefined);
      proposal.approvals.push(approval);
      this.renderProposals();
    } catch (e) {
      this.o.onStatus(String(e), "error");
    }
  }

  // ---------- rendering ----------

  private renderStrip(): void {
    const strip = this.o.strip;
    strip.replaceChildren(
      ...this.order.map((id) => {
        const tab = this.tabs.get(id)!;
        const el = document.createElement("button");
        el.type = "button";
        el.className = "tab" + (id === this.activeId ? " active" : "") + (this.isDirty(id) ? " dirty" : "") + (tab.conflict ? " conflict" : "");
        el.setAttribute("aria-current", String(id === this.activeId));
        const origin = tab.client ? `${tab.client} · ${tab.clientSessionId ?? "chat unknown"}` : "human or unknown client";
        el.title = `${tab.title} · rev ${tab.revision}\nOrigin: ${origin}`;
        const label = document.createElement("span");
        label.textContent = tab.title;
        el.append(label);
        if (tab.client) {
          const source = document.createElement("span");
          source.className = "tab-origin";
          source.textContent = `${tab.client} · ${tab.clientSessionId ? tab.clientSessionId.slice(0, 8) : "chat unknown"}`;
          el.append(source);
        }
        const requests = tab.messages.filter((message) => message.recipient);
        const acknowledged = requests.filter((message) => tab.acknowledgements.some((ack) => ack.message_id === message.id));
        if (acknowledged.length) {
          const mark = document.createElement("span");
          mark.className = "tab-request-check";
          mark.textContent = "✓";
          mark.title = `${acknowledged.length} of ${requests.length} agent requests acknowledged`;
          el.append(mark);
        }
        const x = document.createElement("span");
        x.className = "close";
        x.textContent = "×";
        x.title = "Close tab";
        x.addEventListener("click", (e) => {
          e.stopPropagation();
          this.close(id);
        });
        el.append(x);
        el.addEventListener("click", () => this.activate(id));
        return el;
      }),
    );
  }

  private renderConflict(): void {
    const tab = this.activeTab();
    const el = this.o.conflictEl;
    if (!tab?.conflict) {
      el.hidden = true;
      el.replaceChildren();
      return;
    }
    el.hidden = false;
    el.replaceChildren();
    const text = document.createElement("span");
    text.textContent = `Save conflict: the canvas moved to revision ${tab.conflict.revision} elsewhere. Your edits are still here.`;
    const keep = document.createElement("button");
    keep.type = "button";
    keep.className = "keep-mine";
    keep.textContent = "Keep mine";
    keep.addEventListener("click", () => void this.keepMine());
    const view = document.createElement("button");
    view.type = "button";
    view.className = "view-theirs";
    view.textContent = "View theirs";
    const theirs = document.createElement("pre");
    theirs.className = "conflict-theirs";
    theirs.hidden = true;
    theirs.textContent = tab.conflict.sql;
    view.addEventListener("click", () => (theirs.hidden = !theirs.hidden));
    const take = document.createElement("button");
    take.type = "button";
    take.className = "take-theirs";
    take.textContent = "Take theirs";
    take.addEventListener("click", () => this.takeTheirs());
    el.append(text, keep, view, take, theirs);
  }

  private renderReview(): void {
    this.renderMessages();
    this.renderAcknowledgements();
    this.renderFailedRuns();
    this.renderProposals();
    this.renderRuns();
  }

  private renderMessages(): void {
    const tab = this.activeTab();
    if (!tab?.messages.length) {
      this.o.messagesList.replaceChildren(element("div", "runs-empty", tab ? "No messages yet." : "No canvas open."));
      return;
    }
    this.o.messagesList.replaceChildren(...[...tab.messages].reverse().map((message) => {
      const stale = this.isDirty(tab.id) || message.revision !== tab.revision || message.content_hash !== tab.contentHash;
      const acknowledgement = [...tab.acknowledgements].reverse().find((ack) => ack.message_id === message.id);
      const card = element("article", `canvas-message${stale ? " stale" : ""}`);
      card.dataset.messageId = message.id;
      card.append(
        element("div", "message-meta", `${message.author} → ${message.recipient ?? "all agents"} · rev ${message.revision} · ${message.content_hash} · ${stale ? "stale" : "current"} · ${acknowledgement ? `✓ Seen by ${acknowledgement.actor}` : "Awaiting agent"}`),
        element("div", "message-body", message.body),
      );
      if (acknowledgement) card.append(element("div", "message-ack", acknowledgement.note));
      if (message.selection_sql != null) card.append(element("pre", "message-source", message.selection_sql));
      return card;
    }));
  }

  private renderAcknowledgements(): void {
    const tab = this.activeTab();
    if (!tab?.acknowledgements.length) {
      this.o.acknowledgementsList.replaceChildren(element("div", "runs-empty", tab ? "No instructions acknowledged." : "No canvas open."));
      return;
    }
    this.o.acknowledgementsList.replaceChildren(...[...tab.acknowledgements].reverse().map((ack) => {
      const stale = this.isDirty(tab.id) || ack.revision !== tab.revision || ack.content_hash !== tab.contentHash;
      const card = element("article", `instruction-ack${stale ? " stale" : ""}`);
      card.dataset.ackId = ack.id;
      card.append(
        element("div", "ack-meta", `${ack.actor} · rev ${ack.revision} · ${ack.content_hash} · ${stale ? "stale" : "current"}`),
        element("div", "ack-note", ack.note),
        element("pre", "ack-source", ack.instruction_sql),
      );
      return card;
    }));
  }

  private renderFailedRuns(): void {
    const tab = this.activeTab();
    const failed = tab?.runs.filter((run) => run.state === "failed" || run.state === "unknown") ?? [];
    if (!tab || !failed.length) {
      this.o.failedRunsList.replaceChildren(element("div", "runs-empty", tab ? "No failed runs." : "No canvas open."));
      return;
    }
    this.o.failedRunsList.replaceChildren(...[...failed].reverse().map((run) => {
      const stale = this.isDirty(tab.id) || run.revision !== tab.revision || run.diff_hash !== tab.contentHash;
      const card = element("article", `failed-run${stale ? " stale" : ""}`);
      card.dataset.runId = run.id;
      card.append(
        element("div", "failed-run-meta", `rev ${run.revision} · ${run.diff_hash} · requested by ${run.requested_by ?? "unknown"} · ${run.target} · ${stale ? "stale" : "current"}`),
        element("div", "ack-note", run.error?.message ?? "Run outcome is unknown."),
        element("pre", "failed-run-sql", run.sql),
      );
      const button = element("button", "failed-run-draft", "Draft agent request") as HTMLButtonElement;
      button.type = "button";
      button.addEventListener("click", () => this.setMessageDraft({
        canvasId: tab.id,
        revision: run.revision,
        contentHash: run.diff_hash,
        start: run.start ?? 0,
        end: run.end ?? run.sql.length,
        selection: run.sql,
        runId: run.id,
      }, `Please investigate failed run ${run.id}: ${run.error?.message ?? "unknown outcome"}`));
      card.append(button);
      return card;
    }));
  }

  private renderProposals(): void {
    const list = this.o.proposalsList;
    const tab = this.activeTab();
    if (!tab?.proposals.length) {
      list.replaceChildren(element("div", "runs-empty", tab ? "No source rewrites proposed." : "No canvas open."));
      return;
    }
    list.replaceChildren(...[...tab.proposals].reverse().map((proposal) => {
      const stale = proposal.replacement_revision !== tab.revision;
      const approved = !stale && proposal.approvals.some((approval) => approval.current && approval.diff_hash === proposal.diff_hash);
      const card = element("article", `proposal${stale ? " stale" : ""}`);
      card.dataset.proposalId = proposal.id;
      const source = proposal.source;
      card.append(
        element("div", "proposal-source", `${source.repo}@${source.ref} · ${source.path} · bytes ${source.span_start}–${source.span_end}`),
        element("div", "proposal-meta", `rev ${proposal.replacement_revision} · ${proposal.original_loc} → ${proposal.replacement_loc} LOC (${proposal.replacement_loc - proposal.original_loc >= 0 ? "+" : ""}${proposal.replacement_loc - proposal.original_loc}) · ${source.blob_hash}`),
        element("div", "proposal-meta", `replacement ${proposal.replacement_hash} · diff ${proposal.diff_hash}`),
        element("div", "proposal-meta", `proposed by ${proposal.proposer} · ${new Date(proposal.created_at).toLocaleString()}`),
        element("h3", "proposal-label", "Original SQL"),
        element("pre", "proposal-code proposal-original", proposal.original_sql),
        element("h3", "proposal-label", "Replacement SQL"),
        element("pre", "proposal-code proposal-replacement", proposal.replacement_sql),
        element("h3", "proposal-label", "Exact diff"),
        element("pre", "proposal-code proposal-diff", proposal.diff_text),
      );
      if (proposal.pr_url) {
        const link = element("a", "proposal-pr", proposal.head_sha ? `PR at ${proposal.head_sha}` : "Open PR") as HTMLAnchorElement;
        link.href = proposal.pr_url;
        link.target = "_blank";
        link.rel = "noreferrer";
        card.append(link);
      }
      const button = element("button", "proposal-approve", approved ? "Rewrite approved" : stale ? "Stale proposal" : "Approve rewrite") as HTMLButtonElement;
      button.type = "button";
      button.disabled = approved || stale;
      button.addEventListener("click", () => void this.approveProposal(proposal.id));
      card.append(button);
      return card;
    }));
  }

  private renderRuns(): void {
    const list = this.o.runsList;
    const tab = this.activeTab();
    if (!tab) {
      list.replaceChildren();
      const empty = document.createElement("div");
      empty.className = "runs-empty";
      empty.textContent = "No canvas open.";
      list.append(empty);
      return;
    }
    const approved = new Set(tab.reviews.filter((r) => r.approved && r.current).map((r) => `${r.revision}:${r.diff_hash}`));
    list.replaceChildren(
      ...[...tab.runs].reverse().map((run) => {
          const row = document.createElement("div");
          const stale = run.revision !== tab.revision || this.isDirty(tab.id);
          const pending = run.state === "pending" || run.state === "running";
          row.className = "run-row" + (stale ? " stale" : "") + (run.id === tab.lastRunId ? " last" : "");
          row.dataset.runId = run.id;
          const summary = document.createElement("span");
          summary.className = "run-summary";
          const outcome = pending ? run.state : run.error ? "error" : run.state === "succeeded" ? "finished" : run.state;
          summary.textContent = `rev ${run.revision} · ${outcome} · ${new Date(run.created_at).toLocaleTimeString()}`;
          summary.addEventListener("click", () => this.previewRun(tab.id, run.id));
          row.append(summary);
          const isApproved = !stale && approved.has(`${run.revision}:${run.diff_hash}`);
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "run-approve";
          if (isApproved) {
            btn.textContent = "Revision approved";
            btn.disabled = true;
          } else if (pending) {
            btn.textContent = run.state;
            btn.disabled = true;
          } else if (stale) {
            btn.textContent = "stale";
            btn.disabled = true;
          } else {
            btn.textContent = "Approve revision";
            btn.addEventListener("click", (e) => {
              e.stopPropagation();
              void this.approveRun(tab.id, run.id);
            });
          }
          row.append(btn);
          return row;
        }),
    );
    if (!tab.runs.length) {
      const empty = document.createElement("div");
      empty.className = "runs-empty";
      empty.textContent = "No runs yet.";
      list.append(empty);
    }
  }

  private renderCatalog(): void {
    const el = this.o.catalogEl;
    if (!this.catalogOpen) {
      el.hidden = true;
      return;
    }
    el.hidden = false;
    const form = document.createElement("form");
    form.className = "canvas-open-form";
    const input = document.createElement("input");
    input.className = "canvas-id-input";
    input.placeholder = "Pad ID or link";
    input.setAttribute("aria-label", "Pad ID");
    input.autocomplete = "off";
    const submit = document.createElement("button");
    submit.type = "submit";
    submit.textContent = "Open pad";
    form.append(input, submit);
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      const id = input.value.trim();
      if (!id) return;
      void (id.includes("://") ? this.openLink(id) : this.open(id)).then(() => {
        if (this.tabs.has(id)) {
          this.catalogOpen = false;
          el.hidden = true;
        }
      });
    });

    el.replaceChildren(form,
      ...this.catalog.map((c) => {
        const row = document.createElement("div");
        row.className = "canvas-catalog-row" + (this.tabs.has(c.id) ? " open" : "");
        const label = document.createElement("button");
        label.type = "button";
        label.className = "canvas-catalog-open";
        label.textContent = `${c.title} (rev ${c.revision})`;
        label.title = c.id;
        label.addEventListener("click", () => {
          this.catalogOpen = false;
          el.hidden = true;
          void this.open(c.id);
        });
        const copy = document.createElement("button");
        copy.type = "button";
        copy.className = "canvas-copy-id";
        copy.textContent = "Copy ID";
        copy.title = `Copy ${c.id}`;
        copy.addEventListener("click", () => void navigator.clipboard.writeText(c.id));
        row.append(label, copy);
        return row;
      }),
    );
    if (!this.catalog.length) {
      const empty = document.createElement("div");
      empty.className = "canvas-catalog-row";
      empty.textContent = "No canvases yet.";
      el.append(empty);
    }
  }

  private async toggleCatalog(): Promise<void> {
    this.catalogOpen = !this.catalogOpen;
    if (this.catalogOpen) await this.refreshCatalog();
    else this.renderCatalog();
  }

  toggleRunsPanel(force?: boolean): void {
    const show = force ?? this.o.runsPanel.hidden;
    this.o.runsPanel.hidden = !show;
    if (show) this.renderReview();
  }
}
