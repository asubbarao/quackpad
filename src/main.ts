import * as monaco from "monaco-editor";
import EditorWorker from "monaco-editor/editor/editor.worker?worker";
import { format as formatSql } from "sql-formatter";
import { backend, type RepairSqlRequest, type RunResponse, type TextFile } from "./backend";
import { CanvasManager, type RunOutcome } from "./canvas";
import { AgentSessions } from "./agent-sessions";
import { ExtensionBrowser } from "./extension-browser";
import { CatalogStore, registerCompletion } from "./completion";
import { ResultGrid } from "./grid";
import { FeedbackPanel } from "./feedback";
import { SchemaTree } from "./schema";
import { renderFeatureBoard } from "./features";
import { mayChangeCatalog, quoteIdent } from "./sqltext";
import "./styles.css";

self.MonacoEnvironment = { getWorker: () => new EditorWorker() };

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const statusLeft = $("status-left");
const statusRight = $("status-right");
const statusTarget = $("status-target");
const banner = $("banner");
const sidebar = $("sidebar");
const repairNotice = $("repair-notice");
const featureBoard = $<HTMLDialogElement>("feature-board");

const store = new CatalogStore();
registerCompletion(store);

const dark = window.matchMedia("(prefers-color-scheme: dark)");
const theme = () => (dark.matches ? "vs-dark" : "vs");
dark.addEventListener("change", () => monaco.editor.setTheme(theme()));

const models: Record<TextFile, monaco.editor.ITextModel> = {
  page: monaco.editor.createModel("", "sql", monaco.Uri.parse("file:///page.sql")),
  startup: monaco.editor.createModel("", "sql", monaco.Uri.parse("file:///startup.sql")),
};
const viewStates: Partial<Record<TextFile, monaco.editor.ICodeEditorViewState | null>> = {};
let current: TextFile = "page";

const editor = monaco.editor.create($("editor"), {
  model: models.page,
  theme: theme(),
  automaticLayout: true,
  fontFamily: "'SF Mono', Menlo, Monaco, 'JetBrains Mono', monospace",
  fontSize: 13,
  lineHeight: 20,
  minimap: { enabled: false },
  scrollBeyondLastLine: false,
  wordBasedSuggestions: "off",
  quickSuggestions: { other: true, comments: false, strings: false },
  suggestOnTriggerCharacters: true,
  acceptSuggestionOnEnter: "on",
  tabCompletion: "on",
  suggest: { showWords: false, preview: false, selectionMode: "whenQuickSuggestion", filterGraceful: true },
  parameterHints: { enabled: true, cycle: true },
  renderLineHighlight: "line",
  fixedOverflowWidgets: true,
  padding: { top: 8 },
  tabSize: 4,
  insertSpaces: true,
  stickyScroll: { enabled: false },
});

const editingStartup = editor.createContextKey<boolean>("quackpad.editingStartup", false);
// Handle both physical Ctrl and Cmd before Monaco consumes editor keystrokes.
const savedFontSize = Number(localStorageGet("quackpad.fontSize"));
let fontSize = savedFontSize >= 8 && savedFontSize <= 40 ? savedFontSize : 13;
function setFontSize(size: number) {
  fontSize = Math.max(8, Math.min(40, size));
  editor.updateOptions({ fontSize, lineHeight: Math.round(fontSize * 20 / 13) });
  localStorageSet("quackpad.fontSize", String(fontSize));
}
setFontSize(fontSize);
window.addEventListener("keydown", (event) => {
  if (!(event.ctrlKey || event.metaKey) || event.altKey) return;
  const smaller = event.key === "-" || event.code === "NumpadSubtract";
  const larger = event.key === "+" || event.key === "=" || event.code === "NumpadAdd";
  const reset = event.key === "0";
  if (!smaller && !larger && !reset) return;
  event.preventDefault();
  event.stopImmediatePropagation();
  // Over the results, the keys size the results; anywhere else, the editor.
  if ($("results").contains(document.activeElement)) grid.zoom(reset ? 0 : smaller ? -1 : 1);
  else setFontSize(reset ? 13 : fontSize + (smaller ? -1 : 1));
}, true);
const grid = new ResultGrid($("results"));

function applyRunOutcome(outcome: RunOutcome) {
  const model = canvasManager.activeModel();
  if (model) monaco.editor.setModelMarkers(model, "run", outcome.markers);
  if (outcome.result) grid.setResult(outcome.result);
  else if (outcome.message) grid.showMessage(outcome.message.text, outcome.message.kind);
  setStatus(outcome.status.text, outcome.status.kind);
  if (outcome.revealRange) editor.revealRangeInCenterIfOutsideViewport(outcome.revealRange);
}

const canvasManager = new CanvasManager({
  strip: $("canvas-strip"),
  newButton: $("canvas-new"),
  catalogToggle: $("canvas-catalog-toggle"),
  catalogEl: $("canvas-catalog"),
  conflictEl: $("canvas-conflict"),
  runsToggle: $("status-runs"),
  runsPanel: $("runs-panel"),
  runsList: $("runs-list"),
  proposalsList: $("proposals-list"),
  messagesList: $("messages-list"),
  acknowledgementsList: $("acknowledgements-list"),
  failedRunsList: $("failed-runs-list"),
  messageComposer: $<HTMLFormElement>("message-composer"),
  messageDraft: $("message-draft"),
  messageDraftMeta: $("message-draft-meta"),
  messageDraftSource: $("message-draft-source"),
  messageRecipient: $<HTMLInputElement>("message-recipient"),
  messageBody: $<HTMLTextAreaElement>("message-body"),
  runsClose: $("runs-close"),
  editor,
  onActivate: (id) => {
    feedbackPanel?.activate();
    if (id) {
      hideBanner();
      grid.showMessage("Cmd+Enter runs the selection, or the whole page when nothing is selected.");
    } else {
      editor.setModel(models[current]);
      const vs = viewStates[current];
      if (vs) editor.restoreViewState(vs);
    }
    scheduleLint(0);
  },
  onStatus: (text, kind) => setStatus(text, kind || ""),
  onRunResult: applyRunOutcome,
  onDirtyChange: () => scheduleLint(),
});

const feedbackPanel = new FeedbackPanel(canvasManager, grid);
new AgentSessions((title, sql) => canvasManager.createFromAgent(title, sql));
const extensionBrowser = new ExtensionBrowser(store, () => canvasManager.activeSnapshot()?.id ?? null);

renderFeatureBoard(featureBoard, $("feature-board-list"));
const showFeatureBoard = () => {
  if (!featureBoard.open) featureBoard.showModal();
};
$("status-features").addEventListener("click", showFeatureBoard);
$("feature-board-close").addEventListener("click", () => featureBoard.close());

const tree = new SchemaTree(
  $("schema-tree"),
  $<HTMLInputElement>("schema-filter"),
  (text) => {
    editor.focus();
    editor.trigger("schema", "type", { text });
  },
  (t) => store.displayName(t),
  (s) => quoteIdent(s, store.reserved),
);

// ---------- running ----------

let running = false;
let runStarted = 0;
let runTimer = 0;
const runDecorations = editor.createDecorationsCollection();

function setStatus(text: string, kind: "" | "error" | "busy" = "") {
  statusLeft.textContent = text;
  statusLeft.className = kind;
}

function describe(r: RunResponse): string {
  const stmts = r.statement_count === 1 ? "1 statement" : `${r.statement_count} statements`;
  const ms = r.elapsed_ms < 1000 ? `${Math.round(r.elapsed_ms)} ms` : `${(r.elapsed_ms / 1000).toFixed(2)} s`;
  if (!r.result || !r.result.columns.length) return `${stmts} · ${ms}`;
  const n = r.result.row_count.toLocaleString();
  const rows = r.result.truncated ? `first ${n} rows (limit)` : `${n} row${r.result.row_count === 1 ? "" : "s"}`;
  return `${rows} · ${stmts} · ${ms}`;
}

async function run() {
  if (running) return;
  const model = editor.getModel()!;
  const sel = editor.getSelection();
  const useSelection = !!sel && !sel.isEmpty();
  const range = useSelection ? sel! : model.getFullModelRange();
  const text = model.getValueInRange(range);
  if (!text.trim()) return;
  const base = model.getOffsetAt(range.getStartPosition());

  monaco.editor.setModelMarkers(model, "run", []);
  runDecorations.set([{ range, options: { className: "run-flash", isWholeLine: false } }]);
  setTimeout(() => runDecorations.clear(), 350);

  running = true;
  document.body.classList.add("running");
  runStarted = performance.now();
  const tick = () => setStatus(`Running… ${((performance.now() - runStarted) / 1000).toFixed(1)} s  (Cmd+. to cancel)`, "busy");
  tick();
  runTimer = window.setInterval(tick, 100);

  let resp: RunResponse;
  try {
    resp = await backend.runSql(text);
  } catch (e) {
    finishRun();
    setStatus(String(e), "error");
    grid.showMessage(String(e), "error");
    return;
  }
  finishRun();

  if (resp.error) {
    const err = resp.error;
    const start = model.getPositionAt(base + err.start);
    const end = model.getPositionAt(base + err.end);
    let markerRange = monaco.Range.fromPositions(start, end);
    const line = /LINE (\d+):/.exec(err.message);
    if (line) {
      const ln = start.lineNumber + Number(line[1]) - 1;
      if (ln <= end.lineNumber) {
        markerRange = new monaco.Range(ln, ln === start.lineNumber ? start.column : 1, ln, model.getLineMaxColumn(ln));
      }
    }
    monaco.editor.setModelMarkers(model, "run", [{
      severity: monaco.MarkerSeverity.Error,
      message: err.message,
      ...markerRange,
    }]);
    const where = resp.statement_count > 1 ? `Statement ${err.statement_index + 1} of ${resp.statement_count} (line ${start.lineNumber}): ` : "";
    grid.showMessage(resp.interrupted ? "Cancelled." : where + err.message, resp.interrupted ? "info" : "error");
    setStatus(resp.interrupted ? `Cancelled · ${describe(resp)}` : `Error · ${describe(resp)}`, resp.interrupted ? "" : "error");
    if (!resp.interrupted) editor.revealRangeInCenterIfOutsideViewport(markerRange);
  } else {
    if (resp.result) grid.setResult(resp.result);
    else grid.showMessage("OK", "ok");
    setStatus(describe(resp));
  }
  if (mayChangeCatalog(text)) void refreshCatalog();
}

async function runActive() {
  if (canvasManager.isActive()) {
    await canvasManager.run();
    return;
  }
  await run();
}

function finishRun() {
  running = false;
  document.body.classList.remove("running");
  clearInterval(runTimer);
  scheduleLint(0);
}

// ---------- lint ----------

let lintTimer = 0;
let lintGeneration = 0;

function scheduleLint(delay = 500) {
  clearTimeout(lintTimer);
  lintTimer = window.setTimeout(() => void lintPage(), delay);
}

function currentModel(): monaco.editor.ITextModel {
  return canvasManager.activeModel() ?? models.page;
}

async function lintPage() {
  // Runs and lints share the session; lint again once the run finishes.
  if (running) return;
  const model = currentModel();
  const generation = ++lintGeneration;
  const text = model.getValue();
  let diagnostics;
  try {
    const pad=canvasManager.activeSnapshot();
    diagnostics = pad ? await backend.padAction({action:"lint",id:pad.id,sql:text}) : await backend.lint(generation, text);
  } catch (e) {
    console.warn("lint", e);
    return;
  }
  if (!diagnostics || generation !== lintGeneration || model.getValue() !== text) return;
  monaco.editor.setModelMarkers(
    model,
    "lint",
    diagnostics.map((d: {start:number;end:number;severity:string;message:string}) => {
      const start = model.getPositionAt(d.start);
      const end = model.getPositionAt(Math.max(d.end, d.start + 1));
      return {
        severity: d.severity === "error" ? monaco.MarkerSeverity.Error : monaco.MarkerSeverity.Warning,
        message: d.message,
        source: "DuckDB",
        startLineNumber: start.lineNumber,
        startColumn: start.column,
        endLineNumber: end.lineNumber,
        endColumn: end.column,
      };
    }),
  );
}

// ---------- format ----------

function formatText(text: string): string {
  return formatSql(text, { language: "duckdb", keywordCase: "preserve", tabWidth: 4, linesBetweenQueries: 1 });
}

function formatEdit(range: monaco.IRange, text: string, suffix: string): monaco.languages.TextEdit[] {
  try {
    return [{ range, text: formatText(text) + suffix }];
  } catch (e) {
    // The formatter's grammar is narrower than DuckDB's; leave the text alone.
    setStatus(`Could not format: ${String(e).split("\n")[0]}`, "error");
    return [];
  }
}

monaco.languages.registerDocumentFormattingEditProvider("sql", {
  provideDocumentFormattingEdits: (model) => formatEdit(model.getFullModelRange(), model.getValue(), "\n"),
});
monaco.languages.registerDocumentRangeFormattingEditProvider("sql", {
  provideDocumentRangeFormattingEdits: (model, range) => formatEdit(range, model.getValueInRange(range), ""),
});

async function cancel() {
  if (await canvasManager.cancelRun()) return;
  if (running) await backend.cancel();
}

// ---------- catalog ----------

async function refreshCatalog() {
  try {
    const pad=canvasManager.activeSnapshot();
    const c = pad ? await backend.padAction({action:"catalog",id:pad.id}) : await backend.catalog();
    store.setCatalog(c);
    extensionBrowser.render();
    tree.set(c);
    updateRightStatus();
    scheduleLint(0);
    if (c.warnings.length) console.warn("catalog warnings", c.warnings);
  } catch (e) {
    console.error("catalog", e);
  }
}

let duckdbVersion = "";
let indexNote = "";
function updateRightStatus() {
  const c = store.catalog;
  const where = c ? `${c.current_database}.${c.current_schema}` : "";
  statusRight.textContent = [indexNote, where, duckdbVersion && `DuckDB ${duckdbVersion}`].filter(Boolean).join("  ·  ");
  if (c) {
    statusTarget.textContent = c.target === "local" ? "local" : `on ${c.target} (Quack)`;
    statusTarget.className = c.target === "local" ? "" : "remote";
    statusTarget.title = c.targets.length > 1 ? "Where statements run. Click or Cmd+Shift+T to switch." : "Where statements run. Attach a Quack server in the startup SQL to add one.";
  }
}

async function cycleTarget() {
  const c = store.catalog;
  if (!c || c.targets.length < 2) {
    setStatus("No Quack server attached. Add one to the startup SQL (Cmd+,).");
    return;
  }
  if (running) return;
  const next = c.targets[(c.targets.indexOf(c.target) + 1) % c.targets.length];
  try {
    const pad=canvasManager.activeSnapshot();
    if(pad) await backend.padAction({action:"configure",id:pad.id,target:next});
    else await backend.setTarget(next);
    setStatus(next === "local" ? "Statements now run in the local session" : `Statements now run on ${next}`);
  } catch (e) {
    setStatus(String(e), "error");
  }
  await refreshCatalog();
}

async function loadExtIndex() {
  const idx = await backend.extIndex();
  store.setExtIndex(idx);
  extensionBrowser.render();
  indexNote = idx ? `${idx.functions.length} extension functions indexed` : "extension index: none (Cmd+Shift+P → Index)";
  updateRightStatus();
  return idx;
}

async function rebuildIndex(allCommunity: boolean) {
  try {
    await backend.rebuildExtIndex(allCommunity);
    indexNote = "indexing extensions…";
    updateRightStatus();
  } catch (e) {
    showBanner(String(e), "error");
  }
}

// ---------- files ----------

let saveTimer = 0;
models.page.onDidChangeContent(() => {
  // Run errors describe text that has since changed; lint takes over.
  monaco.editor.setModelMarkers(models.page, "run", []);
  scheduleLint();
  clearTimeout(saveTimer);
  saveTimer = window.setTimeout(() => void backend.saveText("page", models.page.getValue()), 400);
});

function switchTo(file: TextFile) {
  const hadCanvas = canvasManager.isActive();
  if (hadCanvas) canvasManager.deactivate();
  else if (file === current) return;
  viewStates[current] = editor.saveViewState();
  current = file;
  editingStartup.set(file === "startup");
  editor.setModel(models[file]);
  const vs = viewStates[file];
  if (vs) editor.restoreViewState(vs);
  editor.focus();
  if (file === "startup") {
    showBanner("Editing startup SQL. Cmd+S saves and reconnects · Esc or Cmd+, returns to the page.", "info");
  } else {
    hideBanner();
  }
}

async function saveStartupAndReconnect() {
  await backend.saveText("startup", models.startup.getValue());
  await reconnect();
}

async function reconnect() {
  setStatus("Reconnecting…", "busy");
  try {
    const report = await backend.reconnect();
    reportStartup(report);
  } catch (e) {
    setStatus(String(e), "error");
  }
  await refreshCatalog();
}

function reportStartup(report: RunResponse | null) {
  if (!report) return;
  if (report.error) {
    showBanner(`Startup SQL failed at statement ${report.error.statement_index + 1}: ${report.error.message}  (Cmd+, to edit)`, "error");
    setStatus("Connected with startup errors", "error");
  } else {
    if (current === "page") hideBanner();
    const where = report.target === "local" ? "local session" : `${report.target} (Quack)`;
    setStatus(`Connected · running on ${where}`);
  }
}

function showBanner(text: string, kind: "info" | "error") {
  banner.textContent = text;
  banner.className = kind;
  banner.hidden = false;
}

function hideBanner() {
  banner.hidden = true;
}

// ---------- local repair ----------

interface RepairSnapshot {
  model: monaco.editor.ITextModel;
  range: monaco.Range;
  version: number;
  original: string;
}

let repairing = false;

function showRepairNotice(message: string, kind: "info" | "error" | "stale", replacement?: string, apply?: () => void) {
  repairNotice.hidden = false;
  repairNotice.className = kind;
  const text = document.createElement("span");
  text.textContent = message;
  const children: Node[] = [text];
  if (replacement != null) {
    const code = document.createElement("pre");
    code.textContent = replacement;
    children.push(code);
  }
  if (apply) {
    const button = document.createElement("button");
    button.type = "button";
    button.textContent = "Apply suggestion";
    button.addEventListener("click", apply);
    children.push(button);
  }
  const dismiss = document.createElement("button");
  dismiss.type = "button";
  dismiss.className = "repair-dismiss";
  dismiss.textContent = "Dismiss";
  dismiss.addEventListener("click", () => {
    repairNotice.hidden = true;
    editor.focus();
  });
  children.push(dismiss);
  repairNotice.replaceChildren(...children);
}

function applyRepair(snapshot: RepairSnapshot, replacement: string): boolean {
  if (snapshot.model.isDisposed() || editor.getModel() !== snapshot.model || snapshot.model.getValueInRange(snapshot.range) !== snapshot.original) {
    showRepairNotice("The repair target changed. Select it and ask again.", "error", replacement);
    return false;
  }
  editor.pushUndoStop();
  const applied = editor.executeEdits("ollama-repair", [{ range: snapshot.range, text: replacement, forceMoveMarkers: true }]);
  editor.pushUndoStop();
  if (!applied) {
    showRepairNotice("The editor could not apply this repair.", "error", replacement);
    return false;
  }
  repairNotice.hidden = true;
  setStatus("Applied local Ollama repair · Cmd+Z to undo");
  editor.focus();
  return true;
}

async function repairSql(): Promise<void> {
  if (repairing) {
    showRepairNotice("A local Ollama repair is already running.", "info");
    return;
  }
  const model = editor.getModel();
  const position = editor.getPosition();
  if (!model || !position) return;
  const selected = editor.getSelection();
  const range = selected && !selected.isEmpty()
    ? monaco.Range.lift(selected)
    : new monaco.Range(position.lineNumber, 1, position.lineNumber, model.getLineMaxColumn(position.lineNumber));
  const original = model.getValueInRange(range);
  if (!original.length) {
    showRepairNotice("The current repair target is empty.", "error");
    return;
  }
  const snapshot: RepairSnapshot = { model, range, version: model.getVersionId(), original };
  const start = model.getOffsetAt(range.getStartPosition());
  const canvas = canvasManager.activeModel() === model ? canvasManager.activeSnapshot() : null;
  const request: RepairSqlRequest = {
    sql: original,
    before: model.getValue().slice(Math.max(0, start - 800), start) || null,
    diagnostics: monaco.editor.getModelMarkers({ resource: model.uri })
      .filter((marker) => marker.endLineNumber >= range.startLineNumber - 2 && marker.startLineNumber <= range.endLineNumber + 2)
      .map((marker) => marker.message),
    canvas_id: canvas?.id ?? null,
    revision: canvas?.revision ?? null,
  };
  repairing = true;
  setStatus("Local Ollama is repairing the selected SQL…", "busy");
  showRepairNotice("Local Ollama is repairing the selected SQL. Nothing will run.", "info");
  let replacement: string;
  try {
    replacement = await backend.repairSql(request);
    if (!replacement.length) throw new Error("Ollama returned an empty repair");
  } catch (error) {
    repairing = false;
    showRepairNotice(String(error), "error");
    setStatus("Local Ollama repair failed", "error");
    return;
  }
  repairing = false;
  if (replacement === original) {
    showRepairNotice("Local Ollama suggested no change.", "info", replacement);
    setStatus("Local Ollama suggested no change");
    return;
  }
  const unchanged = editor.getModel() === model && model.getVersionId() === snapshot.version && model.getValueInRange(range) === original;
  if (unchanged) {
    applyRepair(snapshot, replacement);
  } else {
    showRepairNotice("The editor changed while Ollama was working. Review this stale suggestion before applying it.", "stale", replacement, () => applyRepair(snapshot, replacement));
    setStatus("Stale Ollama suggestion · review before applying");
  }
}

// ---------- commands & keys ----------

const { KeyMod, KeyCode } = monaco;

editor.addAction({ id: "quackpad.run", label: "Run (selection or whole page)", keybindings: [KeyMod.CtrlCmd | KeyCode.Enter, KeyMod.WinCtrl | KeyCode.Enter], run: () => void runActive() });
editor.addAction({ id: "quackpad.newCanvas", label: "New canvas", keybindings: [KeyMod.CtrlCmd | KeyMod.Shift | KeyCode.KeyN], run: () => void canvasManager.create() });
editor.addAction({ id: "quackpad.toggleRuns", label: "Toggle run history panel", keybindings: [KeyMod.CtrlCmd | KeyMod.Shift | KeyCode.KeyH], run: () => canvasManager.toggleRunsPanel() });
editor.addAction({ id: "quackpad.cancel", label: "Cancel running query", keybindings: [KeyMod.CtrlCmd | KeyCode.Period], run: () => void cancel() });
editor.addAction({ id: "quackpad.sidebar", label: "Toggle schema sidebar", keybindings: [KeyMod.CtrlCmd | KeyCode.KeyB], run: () => toggleSidebar() });
editor.addAction({ id: "quackpad.startup", label: "Edit startup SQL", keybindings: [KeyMod.CtrlCmd | KeyCode.Comma], run: () => switchTo(current === "startup" ? "page" : "startup") });
editor.addAction({
  id: "quackpad.save",
  label: "Save",
  keybindings: [KeyMod.CtrlCmd | KeyCode.KeyS],
  run: () => {
    if (canvasManager.isActive()) return void canvasManager.save().catch(e=>setStatus(String(e),"error"));
    return void (current === "startup" ? saveStartupAndReconnect() : backend.saveText("page", models.page.getValue()));
  },
});
editor.addAction({ id: "quackpad.reconnect", label: "Reconnect (rerun startup SQL)", keybindings: [KeyMod.CtrlCmd | KeyMod.Shift | KeyCode.KeyR], run: () => void reconnect() });
const padAction = (action: () => Promise<void>) => action().catch(e=>setStatus(String(e),"error"));
editor.addAction({id:"quackpad.copyLink",label:"Copy pad link",keybindings:[KeyMod.CtrlCmd|KeyCode.KeyR],run:()=>padAction(()=>canvasManager.copyLink())});
editor.addAction({id:"quackpad.copyRevisionLink",label:"Copy revision link",run:()=>padAction(()=>canvasManager.copyLink(true))});
editor.addAction({id:"quackpad.revokeLink",label:"Revoke last copied read link",run:()=>padAction(()=>canvasManager.revokeLink())});
editor.addAction({id:"quackpad.openLink",label:"Open Link",run:()=>padAction(()=>canvasManager.openLink())});
editor.addAction({id:"quackpad.rename",label:"Rename pad",run:()=>padAction(()=>canvasManager.rename())});
editor.addAction({id:"quackpad.openFile",label:"Open SQL file",keybindings:[KeyMod.CtrlCmd|KeyCode.KeyO],run:()=>padAction(()=>canvasManager.openFile())});
editor.addAction({id:"quackpad.saveAs",label:"Save SQL file as",keybindings:[KeyMod.CtrlCmd|KeyMod.Shift|KeyCode.KeyS],run:()=>padAction(()=>canvasManager.saveFile(true))});
editor.addAction({id:"quackpad.workingFolder",label:"Choose working folder",run:()=>padAction(()=>canvasManager.chooseWorkingFolder())});
editor.addAction({ id: "quackpad.refresh", label: "Refresh schema", run: () => void refreshCatalog() });
editor.addAction({
  id: "quackpad.format",
  label: "Format SQL (selection or page)",
  keybindings: [KeyMod.CtrlCmd | KeyMod.Shift | KeyCode.KeyF],
  run: (ed) => {
    const sel = ed.getSelection();
    const action = sel && !sel.isEmpty() ? "editor.action.formatSelection" : "editor.action.formatDocument";
    return ed.getAction(action)?.run();
  },
});
editor.addAction({ id: "quackpad.target", label: "Switch where statements run (local / Quack server)", keybindings: [KeyMod.CtrlCmd | KeyMod.Shift | KeyCode.KeyT], run: () => void cycleTarget() });
editor.addAction({ id: "quackpad.copyReference", label: "Copy pad reference", keybindings: [KeyMod.CtrlCmd | KeyCode.KeyK], run: () => padAction(() => canvasManager.copyReference()) });
editor.addAction({ id: "quackpad.agentRequest", label: "Draft agent request from selection", run: () => void canvasManager.draftSelection() });
editor.addAction({ id: "quackpad.reviewMode", label: "Toggle Review mode", run: () => feedbackPanel.toggle() });
editor.addAction({ id: "quackpad.repairSql", label: "Repair selection or current line with local Ollama", keybindings: [KeyMod.CtrlCmd | KeyCode.KeyL], run: () => void repairSql() });
editor.addAction({ id: "quackpad.features", label: "Show feature board", run: showFeatureBoard });
statusTarget.addEventListener("click", () => void cycleTarget());
editor.addAction({ id: "quackpad.index", label: "Index extension functions (core + installed community)", run: () => void rebuildIndex(false) });
editor.addAction({ id: "quackpad.indexAll", label: "Index extension functions (core + ALL community — large download)", run: () => void rebuildIndex(true) });
// Leave Cmd+Shift+Down to Monaco's native select-to-end command. Results can
// still be reached by clicking them or through keyboard focus navigation.
editor.addCommand(KeyMod.CtrlCmd | KeyMod.Shift | KeyCode.KeyP, () => editor.trigger("keyboard", "editor.action.quickCommand", null));
editor.addCommand(KeyCode.Escape, () => switchTo("page"), "quackpad.editingStartup && !suggestWidgetVisible && !parameterHintsVisible && !findWidgetVisible && !inSnippetMode && !editorHasMultipleSelections");

window.addEventListener("keydown", (e) => {
  const mod = e.metaKey || e.ctrlKey;
  if (!mod || editor.hasTextFocus()) return;
  const k = e.key.toLowerCase();
  if (k === "enter") { e.preventDefault(); void runActive(); }
  else if (k === ".") { e.preventDefault(); void cancel(); }
  else if (k === "b") { e.preventDefault(); toggleSidebar(); }
  else if (k === "t" && e.shiftKey) { e.preventDefault(); void cycleTarget(); }
  else if (k === "l" && !e.shiftKey) { e.preventDefault(); editor.focus(); void repairSql(); }
  else if ((k === "l" && e.shiftKey) || (e.shiftKey && k === "arrowup")) { e.preventDefault(); editor.focus(); }
});

function toggleSidebar() {
  sidebar.hidden = !sidebar.hidden;
  if (!sidebar.hidden) $("schema-filter").focus();
  else editor.focus();
}

// Drag the splitter to resize editor vs. results.
{
  const split = $("splitter");
  const main = document.querySelector("main")!;
  const saved = Number(localStorageGet("quackpad.split"));
  if (saved > 0.1 && saved < 0.9) main.style.setProperty("--split", String(saved));
  split.addEventListener("mousedown", (e) => {
    e.preventDefault();
    const rect = main.getBoundingClientRect();
    const move = (ev: MouseEvent) => {
      const f = Math.min(0.85, Math.max(0.15, (ev.clientY - rect.top) / rect.height));
      main.style.setProperty("--split", String(f));
    };
    const up = () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
      localStorageSet("quackpad.split", main.style.getPropertyValue("--split"));
    };
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
  });
}

function localStorageGet(k: string): string | null {
  try {
    return localStorage.getItem(k);
  } catch {
    return null;
  }
}

function localStorageSet(k: string, v: string) {
  try {
    localStorage.setItem(k, v);
  } catch {
    // Storage unavailable; the split just won't persist.
  }
}

// ---------- startup ----------

async function boot() {
  models.page.setValue(await backend.loadText("page"));
  models.startup.setValue(await backend.loadText("startup"));
  editor.focus();
  editor.setPosition(models.page.getPositionAt(models.page.getValueLength()));
  await canvasManager.init();

  await backend.on<RunResponse | null>("session-ready", (report) => {
    reportStartup(report);
    void refreshCatalog();
  });
  // An agent can drive this same session through the control server. Reflect
  // what it does here, or the next autosave would quietly undo its edit.
  await backend.on<string>("page-replaced", (text) => {
    if (models.page.getValue() !== text) models.page.setValue(text);
  });
  await backend.on<string>("agent-changed", () => void refreshCatalog());
  await backend.on<{ done: number; total: number; extension: string }>("index-progress", (p) => {
    indexNote = `indexing extensions ${p.done}/${p.total}`;
    updateRightStatus();
  });
  await backend.on("index-done", () => void loadExtIndex().then((idx) => {
    if (idx?.failures.length) console.warn("extensions that failed to index", idx.failures);
  }));
  await backend.on<string>("index-failed", (e) => showBanner(`Extension indexing failed: ${e}`, "error"));

  const info = await backend.appInfo();
  duckdbVersion = info.duckdb_version;
  const idx = await loadExtIndex();
  if (!idx) void rebuildIndex(false);

  // The session may already be up if it started before the listener attached.
  const report = await backend.startupReport();
  if (report) {
    reportStartup(report);
    await refreshCatalog();
  } else {
    setStatus("Starting DuckDB…", "busy");
  }
}

void boot();
