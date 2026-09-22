import * as monaco from "monaco-editor";
import EditorWorker from "monaco-editor/editor/editor.worker?worker";
import { format as formatSql } from "sql-formatter";
import { backend, type RunResponse } from "./backend";
import { CatalogStore, registerCompletion } from "./completion";
import { Tabs } from "./files";
import { ResultGrid } from "./grid";
import { SchemaTree } from "./schema";
import { mayChangeCatalog, quoteIdent, statementRegionAt, statementToRun, tableRefs, tokenize } from "./sqltext";
import "./styles.css";

self.MonacoEnvironment = { getWorker: () => new EditorWorker() };

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const statusLeft = $("status-left");
const statusRight = $("status-right");
const statusTarget = $("status-target");
const banner = $("banner");
const sidebar = $("sidebar");

const store = new CatalogStore();
store.fetchStats = (t) => backend.tableStats(t.database, t.schema, t.name, t.columns.map((c) => c.name));
registerCompletion(store);

const dark = window.matchMedia("(prefers-color-scheme: dark)");
const theme = () => (dark.matches ? "vs-dark" : "vs");
dark.addEventListener("change", () => monaco.editor.setTheme(theme()));

const startupModel = monaco.editor.createModel("", "sql", monaco.Uri.parse("file:///startup.sql"));
/** True while the editor is showing the startup SQL instead of a tab. */
let editingStartupSql = false;

const editor = monaco.editor.create($("editor"), {
  model: startupModel,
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
const grid = new ResultGrid($("results"));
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
  let range: monaco.Range;
  if (useSelection) {
    range = sel!;
  } else {
    // No selection: the statement under the cursor (snapping back to the
    // previous one on a blank line). Cmd+A first to run the whole page.
    const span = statementToRun(model.getValue(), model.getOffsetAt(editor.getPosition()!));
    if (!span) return;
    range = monaco.Range.fromPositions(model.getPositionAt(span.start), model.getPositionAt(span.end));
  }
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
    // Where it came from travels with the run, so pad.failures points at a file
    // and a line rather than at "the page".
    resp = await backend.runSql(text, {
      path: tabs.activeFile() ?? undefined,
      lineFrom: range.startLineNumber,
      lineTo: range.endLineNumber,
    });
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
    store.usage.record(text, store);
  }
  if (mayChangeCatalog(text)) void refreshCatalog();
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

async function lintPage() {
  // Runs and lints share the session; lint again once the run finishes.
  if (running) return;
  const model = editor.getModel();
  if (!model) return;
  const generation = ++lintGeneration;
  const text = model.getValue();
  let diagnostics;
  try {
    diagnostics = await backend.lint(generation, text);
  } catch (e) {
    console.warn("lint", e);
    return;
  }
  prefetchStats();
  if (!diagnostics || generation !== lintGeneration || model.getValue() !== text) return;
  monaco.editor.setModelMarkers(
    model,
    "lint",
    diagnostics.map((d) => {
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

/** Loads statistics for the tables in the statement being edited, so ranking has them when you type. */
function prefetchStats() {
  if (editingStartupSql || !editor.hasTextFocus()) return;
  const model = editor.getModel();
  if (!model) return;
  const text = model.getValue();
  const pos = editor.getPosition();
  if (!pos) return;
  const region = statementRegionAt(text, model.getOffsetAt(pos));
  for (const r of tableRefs(tokenize(text.slice(region.start, region.end)))) {
    const t = store.resolveTable(r.parts);
    if (t) store.statsFor(t);
  }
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
  if (running) await backend.cancel();
}

// ---------- catalog ----------

async function refreshCatalog() {
  try {
    const c = await backend.catalog();
    store.setCatalog(c);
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
// Why the pad's catalog did not come up, if it did not. When it is fine there
// is nothing to say about it, so nothing is said.
let padNote = "";

async function refreshPadStatus() {
  const status = await backend.padStatus();
  padNote = status ? "pad off" : "";
  if (status) showBanner(status, "error");
  updateRightStatus();
}

/** The open folder, by its last path segment — the one thing about it worth a
 *  permanent place in the status bar. */
function folderNote(): string {
  const f = tabs.openFolderPath();
  if (!f) return "";
  const name = f.replace(/\/+$/, "").split("/").pop() || f;
  const dirty = tabs.dirtyPaths().length;
  return dirty ? `${name} · ${dirty} unsaved` : name;
}

function updateRightStatus() {
  const c = store.catalog;
  const where = c ? `${c.current_database}.${c.current_schema}` : "";
  statusRight.textContent = [indexNote, padNote, folderNote(), where, duckdbVersion && `DuckDB ${duckdbVersion}`]
    .filter(Boolean)
    .join("  ·  ");
  if (c) {
    const kindName: Record<string, string> = { quack: "Quack", postgres: "Postgres", mysql: "MySQL" };
    const remotes = c.targets.length > 1;
    statusTarget.textContent =
      c.target_kind === "local" ? (remotes ? "local · CATALOG" : "local") : `${c.target} · PASSTHROUGH (${kindName[c.target_kind] ?? c.target_kind})`;
    statusTarget.className = c.target_kind === "local" ? "" : "remote";
    statusTarget.title = remotes
      ? "ATTACH: statements run locally and reach remotes through attached catalogs.\nPASSTHROUGH: statements are sent as-is to the remote engine.\nClick or Cmd+Shift+T to switch."
      : "Statements run in the local session. Attach a Quack, Postgres or MySQL database in the startup SQL (Cmd+,) to add PASSTHROUGH targets.";
  }
}

async function cycleTarget() {
  const c = store.catalog;
  if (!c || c.targets.length < 2) {
    setStatus("Nothing attached. Attach a Quack, Postgres or MySQL database in the startup SQL (Cmd+,).");
    return;
  }
  if (running) return;
  const names = c.targets.map((t) => t.name);
  const next = c.targets[(names.indexOf(c.target) + 1) % c.targets.length];
  try {
    await backend.setTarget(next.name);
    setStatus(next.kind === "local" ? "ATTACH mode: statements run in the local session" : `PASSTHROUGH mode: statements run on ${next.name}`);
  } catch (e) {
    setStatus(String(e), "error");
  }
  await refreshCatalog();
}

async function loadExtIndex() {
  const idx = await backend.extIndex();
  store.setExtIndex(idx);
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

// ---------- files & tabs ----------

let scratchSaveTimer = 0;

const tabs = new Tabs({
  strip: $("tabs"),
  list: $("file-list"),
  editor,
  scratchText: "",
  onScratchChange: (text) => {
    clearTimeout(scratchSaveTimer);
    scratchSaveTimer = window.setTimeout(() => void backend.saveText("page", text), 400);
  },
  onActivate: () => {
    // Run errors describe text that has since changed; lint takes over.
    const model = editor.getModel();
    if (model) monaco.editor.setModelMarkers(model, "run", []);
    scheduleLint();
    updateRightStatus();
  },
  onStatus: (text, kind) => setStatus(text, kind ?? ""),
});

editor.onDidChangeModelContent(() => {
  const model = editor.getModel();
  if (model && model !== startupModel) monaco.editor.setModelMarkers(model, "run", []);
  scheduleLint();
});
editor.onDidChangeCursorPosition(() => {
  clearTimeout(cursorTimer);
  cursorTimer = window.setTimeout(() => tabs.rememberCursor(), 600);
});

let cursorTimer = 0;

/** Cmd+O. A path, not a picker: typing or pasting one is faster than a dialog,
 *  and it is the same string the pad and every agent will see. */
async function promptOpenFolder() {
  const suggested = tabs.openFolderPath() ?? (await backend.currentFolder()) ?? "~/";
  const path = prompt("Open folder (every .sql file in it becomes a tab):", suggested);
  if (!path) return;
  try {
    await tabs.openFolder(path);
    if (sidebar.hidden) toggleSidebar();
  } catch (e) {
    setStatus(String(e), "error");
  }
}

/** Cmd+S. The startup SQL reconnects; a file is written; scratch saves itself. */
async function saveCurrent() {
  if (editingStartupSql) return saveStartupAndReconnect();
  if (tabs.activeFile()) return tabs.save();
  await backend.saveText("page", editor.getModel()!.getValue());
  setStatus("Saved");
}

/** Cmd+Shift+S: keep the statement you just ran, with a note. */
async function keepCurrent() {
  const model = editor.getModel()!;
  const sel = editor.getSelection();
  const text = sel && !sel.isEmpty()
    ? model.getValueInRange(sel)
    : (() => {
        const span = statementToRun(model.getValue(), model.getOffsetAt(editor.getPosition()!));
        return span ? model.getValue().slice(span.start, span.end) : "";
      })();
  if (!text.trim()) return;
  const note = prompt("Keep this statement. Why is it good?", "");
  if (note === null) return;
  await backend.keepQuery(tabs.activeFile(), text, note);
  setStatus("Kept");
}

function toggleStartupSql() {
  editingStartupSql = !editingStartupSql;
  if (editingStartupSql) {
    editor.setModel(startupModel);
    editingStartup.set(true);
    showBanner("Editing startup SQL. Cmd+S saves and reconnects · Esc or Cmd+, returns to your tabs.", "info");
  } else {
    editingStartup.set(false);
    hideBanner();
    tabs.activate(tabs.active().path);
  }
  editor.focus();
}

async function saveStartupAndReconnect() {
  await backend.saveText("startup", startupModel.getValue());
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
    if (!editingStartupSql) hideBanner();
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

// ---------- commands & keys ----------

const { KeyMod, KeyCode } = monaco;

editor.addAction({ id: "quackpad.run", label: "Run (selection, or the statement at the cursor)", keybindings: [KeyMod.CtrlCmd | KeyCode.Enter, KeyMod.WinCtrl | KeyCode.Enter], run: () => void run() });
editor.addAction({ id: "quackpad.cancel", label: "Cancel running query", keybindings: [KeyMod.CtrlCmd | KeyCode.Period], run: () => void cancel() });
editor.addAction({ id: "quackpad.sidebar", label: "Toggle schema sidebar", keybindings: [KeyMod.CtrlCmd | KeyCode.KeyB], run: () => toggleSidebar() });
editor.addAction({ id: "quackpad.startup", label: "Edit startup SQL", keybindings: [KeyMod.CtrlCmd | KeyCode.Comma], run: () => toggleStartupSql() });
editor.addAction({ id: "quackpad.save", label: "Save", keybindings: [KeyMod.CtrlCmd | KeyCode.KeyS], run: () => void saveCurrent() });
editor.addAction({ id: "quackpad.saveAll", label: "Save every changed file", keybindings: [KeyMod.CtrlCmd | KeyMod.Alt | KeyCode.KeyS], run: () => void tabs.saveAll() });
editor.addAction({ id: "quackpad.openFolder", label: "Open folder…", keybindings: [KeyMod.CtrlCmd | KeyCode.KeyO], run: () => void promptOpenFolder() });
editor.addAction({ id: "quackpad.refreshFolder", label: "Reread the folder", keybindings: [KeyMod.CtrlCmd | KeyMod.Shift | KeyCode.KeyO], run: () => void tabs.refreshFolder() });
editor.addAction({ id: "quackpad.closeTab", label: "Close tab", keybindings: [KeyMod.CtrlCmd | KeyCode.KeyW], run: () => { tabs.close(); } });
editor.addAction({ id: "quackpad.nextTab", label: "Next tab", keybindings: [KeyMod.CtrlCmd | KeyMod.Alt | KeyCode.RightArrow], run: () => tabs.next(1) });
editor.addAction({ id: "quackpad.prevTab", label: "Previous tab", keybindings: [KeyMod.CtrlCmd | KeyMod.Alt | KeyCode.LeftArrow], run: () => tabs.next(-1) });
editor.addAction({ id: "quackpad.keep", label: "Keep this statement", keybindings: [KeyMod.CtrlCmd | KeyMod.Shift | KeyCode.KeyS], run: () => void keepCurrent() });
editor.addAction({ id: "quackpad.reconnect", label: "Reconnect (rerun startup SQL)", keybindings: [KeyMod.CtrlCmd | KeyMod.Shift | KeyCode.KeyR], run: () => void reconnect() });
editor.addAction({ id: "quackpad.refresh", label: "Refresh schema", run: () => void refreshCatalog() });
store.onForced = () => editor.trigger("quackpad", "editor.action.triggerSuggest", {});
// Browser tests cannot press Ctrl+L / Ctrl+T (the browser owns those keys), so they run actions by id.
if (!window.__TAURI_INTERNALS__) {
  // Headless Chromium owns some of the editor's keys, and Cmd+O opens a
  // prompt(); the tests drive those through here instead.
  (window as unknown as { __quackpad: unknown }).__quackpad = {
    store,
    action: (id: string) => editor.getAction(id)?.run(),
    openFolder: (path: string) => tabs.openFolder(path),
    openFile: (path: string) => tabs.open(path),
    tabs,
  };
}
editor.addAction({ id: "quackpad.pickExtension", label: "Browse extensions (then their functions)", keybindings: [KeyMod.WinCtrl | KeyCode.KeyL], run: () => store.force({ kind: "extensions" }) });
editor.addAction({ id: "quackpad.pickTable", label: "Browse tables and views", keybindings: [KeyMod.WinCtrl | KeyCode.KeyT], run: () => store.force({ kind: "tables" }) });
editor.addAction({ id: "quackpad.pickSetting", label: "Browse settings and pragmas", keybindings: [KeyMod.WinCtrl | KeyCode.Semicolon], run: () => store.force({ kind: "settings" }) });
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
editor.addAction({ id: "quackpad.target", label: "Switch mode: CATALOG (local) / PASSTHROUGH (remote)", keybindings: [KeyMod.CtrlCmd | KeyMod.Shift | KeyCode.KeyT], run: () => void cycleTarget() });
statusTarget.addEventListener("click", () => void cycleTarget());
editor.addAction({ id: "quackpad.index", label: "Index extension functions (core + installed community)", run: () => void rebuildIndex(false) });
editor.addAction({ id: "quackpad.indexAll", label: "Index extension functions (core + ALL community — large download)", run: () => void rebuildIndex(true) });
editor.addAction({ id: "quackpad.focusGrid", label: "Focus results", keybindings: [KeyMod.CtrlCmd | KeyMod.Shift | KeyCode.DownArrow], run: () => grid.focusGrid() });
editor.addCommand(KeyMod.CtrlCmd | KeyMod.Shift | KeyCode.KeyP, () => editor.trigger("keyboard", "editor.action.quickCommand", null));
editor.addCommand(KeyCode.Escape, () => toggleStartupSql(), "quackpad.editingStartup && !suggestWidgetVisible && !parameterHintsVisible && !findWidgetVisible && !inSnippetMode && !editorHasMultipleSelections");

window.addEventListener("keydown", (e) => {
  const mod = e.metaKey || e.ctrlKey;
  if (!mod || editor.hasTextFocus()) return;
  const k = e.key.toLowerCase();
  if (k === "enter") { e.preventDefault(); void run(); }
  else if (k === ".") { e.preventDefault(); void cancel(); }
  else if (k === "b") { e.preventDefault(); toggleSidebar(); }
  else if (k === "t" && e.shiftKey) { e.preventDefault(); void cycleTarget(); }
  else if (k === "l" || (e.shiftKey && k === "arrowup")) { e.preventDefault(); editor.focus(); }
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

$("file-filter").addEventListener("input", (e) => tabs.setFilter((e.target as HTMLInputElement).value));

// ---------- startup ----------

async function boot() {
  const scratch = tabs.active().model;
  scratch.setValue(await backend.loadText("page"));
  startupModel.setValue(await backend.loadText("startup"));
  tabs.activate(tabs.active().path);
  editor.setPosition(scratch.getPositionAt(scratch.getValueLength()));
  // Reopen the folder from last time, so the app comes back where you left it.
  const folder = await backend.currentFolder();
  if (folder) {
    try {
      await tabs.openFolder(folder);
    } catch (e) {
      console.warn("folder", e);
    }
  }

  await backend.on<RunResponse | null>("session-ready", (report) => {
    reportStartup(report);
    void refreshCatalog();
    void refreshPadStatus();
  });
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
    await refreshPadStatus();
  } else {
    setStatus("Starting DuckDB…", "busy");
  }
}

void boot();
