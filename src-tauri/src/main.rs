#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use quackpad_core::catalog::{read_catalog, Catalog, FunctionInfo};
use quackpad_core::engine::{Engine, InterruptHandleRef, RunResponse};
use quackpad_core::ext_index::{self, ExtIndex, ExtRef};
use quackpad_core::lint::{lint, Diagnostic, LintCache};
use quackpad_core::pad::{self, Pad, PadConfig};
use quackpad_core::source::{resolve_target, Target};
use quackpad_core::stats::{table_stats, TableStats};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

const DEFAULT_STARTUP_SQL: &str = "\
-- Runs locally every time Quackpad starts or reconnects (Cmd+Shift+R).
-- Save with Cmd+S. Errors here are shown but do not block the editor.
--
-- Attach remote databases here. Each one gets two modes (Cmd+Shift+T):
--   CATALOG mode      statements run locally and reach the remote through
--                     the attached catalog (remote.schema.table)
--   PASSTHROUGH mode  statements are sent as-is to the remote engine
--                     (quack_query_by_name / postgres_query / mysql_query),
--                     and autocomplete and linting use the remote's catalog
-- A Quack database starts in PASSTHROUGH mode.
--
-- INSTALL quack; LOAD quack;
-- CREATE SECRET (TYPE quack, TOKEN 'your-token');
-- ATTACH 'quack:localhost' AS remote;
--
-- INSTALL postgres; LOAD postgres;
-- ATTACH 'host=localhost dbname=app user=me' AS pg (TYPE postgres, READ_ONLY);
";

const DEFAULT_PAGE: &str = "select 42 as answer;\n";
const INDEX_CHILD_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Settings {
    row_limit: usize,
    /// Extra community extensions to index besides the installed ones.
    community_extensions: Vec<String>,
    index_parallelism: usize,
    /// "auto" (first Quack-attached database, else local), "local", or a
    /// database name.
    target: String,
    /// The folder the pad has open. Every .sql file in it is a tab.
    folder: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            row_limit: 100_000,
            community_extensions: vec![],
            index_parallelism: 8,
            target: "auto".into(),
            folder: None,
        }
    }
}

enum Job {
    /// Brings the pad up (if configured), runs the startup SQL locally, then
    /// selects the run target.
    Startup(Option<PadConfig>, String, String, Sender<(RunResponse, Option<Pad>, Option<String>)>),
    /// Stops the pad's listener and detaches its catalog so the next session
    /// can take both.
    Stop(Sender<()>),
    Run(String, usize, Sender<RunResponse>),
    Catalog(Sender<Catalog>),
    SetTarget(String, Sender<Result<(), String>>),
    /// Lint request tagged with its generation; stale ones are skipped.
    Lint(u64, String, Sender<Option<Vec<Diagnostic>>>),
    Stats(StatsRequest, Sender<Result<TableStats, String>>),
}

struct StatsRequest {
    database: String,
    schema: String,
    table: String,
    columns: Vec<String>,
}

struct Session {
    jobs: Sender<Job>,
    interrupt: InterruptHandleRef,
    /// Newest lint generation the editor asked for.
    lint_gen: Arc<AtomicU64>,
}

struct AppState {
    dir: PathBuf,
    session: Mutex<Option<Session>>,
    startup_report: Mutex<Option<RunResponse>>,
    indexing: Mutex<bool>,
    pad: Mutex<Option<Sender<PadJob>>>,
    pad_status: Mutex<Option<String>>,
}

impl AppState {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn settings(&self) -> Settings {
        std::fs::read_to_string(self.path("settings.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Merges one key into settings.json, so a key this build does not know
    /// about survives being written by one that does.
    fn set_setting(&self, key: &str, value: serde_json::Value) -> Result<String, String> {
        let mut settings: serde_json::Value = std::fs::read_to_string(self.path("settings.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        settings[key] = value;
        let text = serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())?;
        std::fs::write(self.path("settings.json"), &text).map_err(|e| e.to_string())?;
        Ok(text)
    }

    fn read_or(&self, name: &str, default: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_else(|_| default.to_string())
    }

    fn jobs(&self) -> Result<Sender<Job>, String> {
        self.session
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.jobs.clone())
            .ok_or_else(|| "no session".to_string())
    }
}

/// Starts a fresh DuckDB session on its own thread, brings the pad up, and
/// runs the startup SQL.
fn start_session(app: &AppHandle) -> Result<RunResponse, String> {
    let state = app.state::<AppState>();
    let mut engine = Engine::open_in_memory().map_err(|e| e.to_string())?;
    let interrupt = InterruptHandleRef(engine.interrupt_handle());
    let lint_gen = Arc::new(AtomicU64::new(0));
    let latest_lint = lint_gen.clone();
    let (tx, rx) = channel::<Job>();
    std::thread::Builder::new()
        .name("duckdb-session".into())
        .spawn(move || {
            let mut lint_cache = LintCache::default();
            for job in rx {
                // Anything but a lint may change what the catalog contains.
                if !matches!(job, Job::Lint(..) | Job::Catalog(_) | Job::Stats(..)) {
                    lint_cache.clear();
                }
                match job {
                    Job::Startup(pad_cfg, sql, wanted, reply) => {
                        engine.set_target(Target::Local);
                        // The pad comes up before the person's startup SQL so a
                        // mistake there cannot take the agents' door down with it.
                        let (pad, pad_status) = match pad_cfg {
                            None => (None, None),
                            Some(cfg) => {
                                let up = engine.run(&pad::setup_sql(&cfg), 10);
                                match up.error {
                                    Some(e) => {
                                        // pad.sql is one transaction; don't leave it open
                                        let _ = engine.run("ROLLBACK", 1);
                                        (None, Some(format!("pad did not start: {}", e.message)))
                                    }
                                    None => match engine.connection().try_clone() {
                                        // Nothing to report when it is fine: the
                                        // status line is for why it is not.
                                        Ok(conn) => (Some(Pad::new(conn, &who())), None),
                                        Err(e) => (None, Some(format!("pad did not start: {e}"))),
                                    },
                                }
                            }
                        };
                        let mut report = engine.run(&sql, 100);
                        match resolve_target(engine.connection(), &wanted) {
                            Ok(t) => engine.set_target(t),
                            Err(e) if report.error.is_none() => {
                                report.error = Some(quackpad_core::engine::RunError {
                                    message: format!("run target: {e}; using local"),
                                    statement_index: report.statement_count,
                                    start: 0,
                                    end: 0,
                                });
                            }
                            Err(_) => {}
                        }
                        report.target = engine.target().label();
                        let _ = reply.send((report, pad, pad_status));
                    }
                    Job::Stop(reply) => {
                        engine.set_target(Target::Local);
                        let _ = engine.run(pad::STOP_SQL, 1);
                        let _ = reply.send(());
                    }
                    Job::Run(sql, limit, reply) => {
                        let _ = reply.send(engine.run(&sql, limit));
                    }
                    Job::Catalog(reply) => {
                        let _ = reply.send(read_catalog(engine.connection(), engine.target()));
                    }
                    Job::SetTarget(wanted, reply) => {
                        let r = resolve_target(engine.connection(), &wanted).map(|t| engine.set_target(t));
                        let _ = reply.send(r);
                    }
                    Job::Stats(req, reply) => {
                        let r = table_stats(
                            engine.connection(),
                            engine.target(),
                            &req.database,
                            &req.schema,
                            &req.table,
                            &req.columns,
                        );
                        let _ = reply.send(r);
                    }
                    Job::Lint(generation, sql, reply) => {
                        let result = (generation >= latest_lint.load(Ordering::SeqCst))
                            .then(|| lint(engine.connection(), engine.target(), &sql, &mut lint_cache));
                        let _ = reply.send(result);
                    }
                }
            }
        })
        .map_err(|e| e.to_string())?;

    // Replacing the old session drops its sender, which ends its thread once
    // any in-flight job finishes. Its pad has to let go of the port and the
    // catalog first, or the new session cannot take them.
    let old = state.session.lock().unwrap().replace(Session { jobs: tx.clone(), interrupt, lint_gen });
    state.pad.lock().unwrap().take();
    if let Some(old) = old {
        old.interrupt.interrupt();
        let (stx, srx) = channel();
        if old.jobs.send(Job::Stop(stx)).is_ok() {
            let _ = srx.recv_timeout(Duration::from_secs(10));
        }
    }

    let settings = state.settings();
    let pad_cfg = Some(pad_config(settings.folder.clone()));
    let startup = state.read_or("startup.sql", DEFAULT_STARTUP_SQL);
    let (rtx, rrx) = channel();
    tx.send(Job::Startup(pad_cfg, startup, settings.target, rtx)).map_err(|e| e.to_string())?;
    let (report, pad, pad_status) = rrx.recv().map_err(|e| e.to_string())?;
    if let Some(msg) = &pad_status {
        eprintln!("quackpad: {msg}");
    }
    *state.pad_status.lock().unwrap() = pad_status;
    if let Some(pad) = pad {
        *state.pad.lock().unwrap() = Some(start_pad_thread(pad));
    }
    let _ = &app;
    *state.startup_report.lock().unwrap() = Some(report.clone());
    Ok(report)
}

/// How this session signs the rows it writes: `human:<user>`, matching the
/// `claude:<session>` an agent uses.
fn who() -> String {
    format!("human:{}", std::env::var("USER").unwrap_or_else(|_| "me".into()))
}

fn pad_config(folder: Option<String>) -> PadConfig {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    let duck = PathBuf::from(&home).join(".duck");
    let _ = std::fs::create_dir_all(&duck);
    PadConfig {
        catalog_path: duck.join("pad.ducklake").display().to_string(),
        data_path: format!("{}/", duck.join("pad_data").display()),
        folder,
    }
}


/// Everything the app tells the pad about. All of it is a row; none of it is a
/// file, because the files are on disk and the pad reads them there.
enum PadJob {
    OpenFolder(String),
    OpenTab { path: String, folder: String },
    CloseTab(String),
    Cursor { path: String, line: i32, col: i32 },
    Run { path: Option<String>, line_from: Option<i32>, line_to: Option<i32>, sql: String, resp: RunResponse },
    Keep { path: Option<String>, sql: String, note: String },
}

/// Owns the pad connection on its own thread, so a long query in the editor
/// never blocks a tab from being recorded, and a slow catalog write never
/// blocks the editor.
fn start_pad_thread(pad: Pad) -> Sender<PadJob> {
    let (tx, rx) = channel::<PadJob>();
    std::thread::Builder::new()
        .name("pad".into())
        .spawn(move || {
            // The run most recently recorded, so Ctrl+S can tie a kept
            // statement to the run that proved it.
            let mut last_run: Option<String> = None;
            fn say(what: &str, e: impl std::fmt::Display) {
                eprintln!("quackpad: pad {what} failed: {e}");
            }
            while let Ok(job) = rx.recv() {
                match job {
                    PadJob::OpenFolder(f) => {
                        if let Err(e) = pad.open_folder(&f) {
                            say("open folder", e);
                        }
                    }
                    PadJob::OpenTab { path, folder } => {
                        if let Err(e) = pad.open_tab(&path, &folder) {
                            say("open tab", e);
                        }
                    }
                    PadJob::CloseTab(path) => {
                        if let Err(e) = pad.close_tab(&path) {
                            say("close tab", e);
                        }
                    }
                    PadJob::Cursor { path, line, col } => {
                        if let Err(e) = pad.set_cursor(&path, line, col) {
                            say("cursor", e);
                        }
                    }
                    PadJob::Run { path, line_from, line_to, sql, resp } => {
                        match pad.record_run(path.as_deref(), line_from, line_to, &sql, &resp) {
                            Ok(id) => last_run = Some(id),
                            Err(e) => say("run", e),
                        }
                    }
                    PadJob::Keep { path, sql, note } => {
                        if let Err(e) =
                            pad.keep(path.as_deref(), last_run.as_deref(), &sql, &note, "[]")
                        {
                            say("keep", e);
                        }
                    }
                }
            }
        })
        .expect("spawn pad thread");
    tx
}

fn pad_send(state: &AppState, job: PadJob) {
    if let Some(tx) = state.pad.lock().unwrap().as_ref() {
        let _ = tx.send(job);
    }
}

#[tauri::command]
fn pad_status(state: State<'_, AppState>) -> Option<String> {
    state.pad_status.lock().unwrap().clone()
}

#[tauri::command]
async fn run_sql(
    state: State<'_, AppState>,
    sql: String,
    path: Option<String>,
    line_from: Option<i32>,
    line_to: Option<i32>,
) -> Result<RunResponse, String> {
    let jobs = state.jobs()?;
    let limit = state.settings().row_limit;
    let (tx, rx) = channel();
    jobs.send(Job::Run(sql.clone(), limit, tx)).map_err(|e| e.to_string())?;
    let resp = tauri::async_runtime::spawn_blocking(move || rx.recv().map_err(|_| "session ended".to_string()))
        .await
        .map_err(|e| e.to_string())??;
    pad_send(&state, PadJob::Run { path, line_from, line_to, sql, resp: resp.clone() });
    Ok(resp)
}

#[tauri::command]
async fn set_target(state: State<'_, AppState>, target: String) -> Result<(), String> {
    let jobs = state.jobs()?;
    let (tx, rx) = channel();
    jobs.send(Job::SetTarget(target.clone(), tx)).map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || rx.recv().map_err(|_| "session ended".to_string()))
        .await
        .map_err(|e| e.to_string())???;
    // Remember the choice for the next launch.
    let mut settings: serde_json::Value = std::fs::read_to_string(state.path("settings.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    settings["target"] = serde_json::Value::String(target);
    let text = serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())?;
    std::fs::write(state.path("settings.json"), text).map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_table_stats(
    state: State<'_, AppState>,
    database: String,
    schema: String,
    table: String,
    columns: Vec<String>,
) -> Result<TableStats, String> {
    let jobs = state.jobs()?;
    let (tx, rx) = channel();
    jobs.send(Job::Stats(StatsRequest { database, schema, table, columns }, tx)).map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || rx.recv().map_err(|_| "session ended".to_string()))
        .await
        .map_err(|e| e.to_string())??
}

/// Returns None when a newer lint request superseded this one.
#[tauri::command]
async fn lint_sql(state: State<'_, AppState>, generation: u64, sql: String) -> Result<Option<Vec<Diagnostic>>, String> {
    let (jobs, lint_gen) = {
        let session = state.session.lock().unwrap();
        let s = session.as_ref().ok_or("no session")?;
        (s.jobs.clone(), s.lint_gen.clone())
    };
    lint_gen.fetch_max(generation, Ordering::SeqCst);
    let (tx, rx) = channel();
    jobs.send(Job::Lint(generation, sql, tx)).map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || rx.recv().map_err(|_| "session ended".to_string()))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn cancel(state: State<'_, AppState>) {
    if let Some(s) = state.session.lock().unwrap().as_ref() {
        s.interrupt.interrupt();
    }
}

#[tauri::command]
async fn get_catalog(state: State<'_, AppState>) -> Result<Catalog, String> {
    let jobs = state.jobs()?;
    let (tx, rx) = channel();
    jobs.send(Job::Catalog(tx)).map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || rx.recv().map_err(|_| "session ended".to_string()))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn reconnect(app: AppHandle) -> Result<RunResponse, String> {
    tauri::async_runtime::spawn_blocking(move || start_session(&app))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn startup_report(state: State<'_, AppState>) -> Option<RunResponse> {
    state.startup_report.lock().unwrap().clone()
}

#[tauri::command]
fn load_text(state: State<'_, AppState>, name: String) -> Result<String, String> {
    match name.as_str() {
        "page" => Ok(state.read_or("page.sql", DEFAULT_PAGE)),
        "startup" => Ok(state.read_or("startup.sql", DEFAULT_STARTUP_SQL)),
        _ => Err(format!("unknown file {name}")),
    }
}

#[tauri::command]
fn save_text(state: State<'_, AppState>, name: String, text: String) -> Result<(), String> {
    let file = match name.as_str() {
        "page" => "page.sql",
        "startup" => "startup.sql",
        _ => return Err(format!("unknown file {name}")),
    };
    write_text_file(&state, file, &text)
}

/// Write-then-rename so a crash mid-save never leaves a truncated page.
fn write_text_file(state: &AppState, file: &str, text: &str) -> Result<(), String> {
    let tmp = state.path(&format!("{file}.tmp"));
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, state.path(file)).map_err(|e| e.to_string())
}

/// One .sql file in the open folder.
#[derive(Serialize)]
struct FileEntry {
    /// Absolute path: what every other command and every pad row uses as the key.
    path: String,
    /// What the tab is labelled with.
    name: String,
    /// Path relative to the folder, so the tree can nest without re-deriving it.
    rel: String,
    size: u64,
}

/// Directories that are never someone's SQL: walking into them is how a folder
/// of nine files turns into a tree of nine thousand.
const SKIP_DIRS: [&str; 8] =
    [".git", "node_modules", ".venv", "target", "dist", "__pycache__", ".mypy_cache", ".next"];

fn walk_sql(dir: &Path, root: &Path, out: &mut Vec<FileEntry>, depth: usize) {
    if depth > 12 || out.len() > 5_000 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') && name != "." {
            continue;
        }
        if path.is_dir() {
            if !SKIP_DIRS.contains(&name.as_str()) {
                walk_sql(&path, root, out, depth + 1);
            }
        } else if path.extension().is_some_and(|e| e == "sql") {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let rel = path.strip_prefix(root).unwrap_or(&path).display().to_string();
            out.push(FileEntry { path: path.display().to_string(), name, rel, size });
        }
    }
}

/// Opens a folder: every .sql file in it becomes something you can put in a tab.
/// Also points the pad's own `pad.files` view at it, so anything reading the
/// catalog is looking at the same folder you are.
#[tauri::command]
fn open_folder(state: State<'_, AppState>, path: String) -> Result<Vec<FileEntry>, String> {
    let root = PathBuf::from(shellexpand_home(&path));
    if !root.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }
    let mut out = Vec::new();
    walk_sql(&root, &root, &mut out, 0);
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    let folder = root.display().to_string();
    pad_send(&state, PadJob::OpenFolder(folder.clone()));
    state.set_setting("folder", serde_json::Value::String(folder))?;
    Ok(out)
}

/// The folder open at the moment, if any — so the app reopens where you left off.
#[tauri::command]
fn current_folder(state: State<'_, AppState>) -> Option<String> {
    state.settings().folder
}

#[tauri::command]
fn read_file(path: String) -> Result<String, String> {
    std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))
}

/// Write-then-rename, so a crash mid-save never leaves a truncated file. This is
/// the only thing that writes a person's file, and it writes exactly what the
/// editor holds.
#[tauri::command]
fn write_file(path: String, text: String) -> Result<(), String> {
    let target = PathBuf::from(&path);
    let tmp = target.with_extension("sql.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("{path}: {e}"))?;
    std::fs::rename(&tmp, &target).map_err(|e| format!("{path}: {e}"))
}

/// A tab was opened, closed, or the cursor moved. Fire and forget: the pad rows
/// are a record, and nothing in the editor waits on them.
#[tauri::command]
fn tab_opened(state: State<'_, AppState>, path: String, folder: String) {
    pad_send(&state, PadJob::OpenTab { path, folder });
}

#[tauri::command]
fn tab_closed(state: State<'_, AppState>, path: String) {
    pad_send(&state, PadJob::CloseTab(path));
}

#[tauri::command]
fn tab_cursor(state: State<'_, AppState>, path: String, line: i32, col: i32) {
    pad_send(&state, PadJob::Cursor { path, line, col });
}

/// Ctrl+S on a statement: keep it, tied to the run that proved it.
#[tauri::command]
fn keep_query(state: State<'_, AppState>, path: Option<String>, sql: String, note: String) {
    pad_send(&state, PadJob::Keep { path, sql, note });
}

fn shellexpand_home(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => match std::env::var("HOME") {
            Ok(home) => format!("{home}/{rest}"),
            Err(_) => p.to_string(),
        },
        None => p.to_string(),
    }
}

#[derive(Serialize)]
struct AppInfo {
    config_dir: String,
    duckdb_version: String,
}

#[tauri::command]
fn app_info(state: State<'_, AppState>) -> AppInfo {
    AppInfo { config_dir: state.dir.display().to_string(), duckdb_version: ext_index::duckdb_version() }
}

fn index_file(state: &AppState) -> PathBuf {
    state.path(&format!("extension-index-{}.json", ext_index::duckdb_version()))
}

#[tauri::command]
fn get_ext_index(state: State<'_, AppState>) -> Option<ExtIndex> {
    std::fs::read_to_string(index_file(&state)).ok().and_then(|s| serde_json::from_str(&s).ok())
}

#[derive(Serialize, Clone)]
struct IndexProgress {
    done: usize,
    total: usize,
    extension: String,
}

#[tauri::command]
fn rebuild_ext_index(app: AppHandle, all_community: bool) -> Result<(), String> {
    {
        let state = app.state::<AppState>();
        let mut busy = state.indexing.lock().unwrap();
        if *busy {
            return Err("extension indexing is already running".into());
        }
        *busy = true;
    }
    std::thread::spawn(move || {
        let state = app.state::<AppState>();
        let result = build_index(&app, &state, all_community);
        *state.indexing.lock().unwrap() = false;
        let _ = match result {
            Ok(idx) => app.emit("index-done", idx),
            Err(e) => app.emit("index-failed", e),
        };
    });
    Ok(())
}

fn build_index(app: &AppHandle, state: &AppState, all_community: bool) -> Result<ExtIndex, String> {
    let settings = state.settings();
    let mut exts = ext_index::core_extensions()?;
    let community = if all_community {
        ext_index::all_community_extensions()?
    } else {
        let mut c = ext_index::installed_community_extensions()?;
        for name in &settings.community_extensions {
            c.push(ExtRef { name: name.clone(), repo: Some("community".into()) });
        }
        c
    };
    for c in community {
        if !exts.iter().any(|e| e.name == c.name) {
            exts.push(c);
        }
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let idx = ext_index::build_index(
        exts,
        settings.index_parallelism,
        |ext| index_in_child(&exe, ext),
        |done, total, name| {
            let _ = app.emit("index-progress", IndexProgress { done, total, extension: name.to_string() });
        },
    );
    let json = serde_json::to_string(&idx).map_err(|e| e.to_string())?;
    std::fs::write(index_file(state), json).map_err(|e| e.to_string())?;
    Ok(idx)
}

fn index_in_child(exe: &std::path::Path, ext: &ExtRef) -> Result<Vec<FunctionInfo>, String> {
    let mut cmd = Command::new(exe);
    cmd.arg("--index-extension").arg(&ext.name);
    if let Some(repo) = &ext.repo {
        cmd.arg(repo);
    }
    let out_path = std::env::temp_dir().join(format!("quackpad-index-{}-{}.json", std::process::id(), ext.name));
    let err_path = out_path.with_extension("err");
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&out_path).map_err(|e| e.to_string())?)
        .stderr(std::fs::File::create(&err_path).map_err(|e| e.to_string())?)
        .spawn()
        .map_err(|e| e.to_string())?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if started.elapsed() > INDEX_CHILD_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            remove_files(&out_path, &err_path);
            return Err("timed out".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    remove_files(&out_path, &err_path);
    if status.success() {
        serde_json::from_str(stdout.trim()).map_err(|e| format!("bad output: {e}"))
    } else if stderr.trim().is_empty() {
        Err(format!("exited with {status}"))
    } else {
        Err(stderr.trim().to_string())
    }
}

fn remove_files(a: &std::path::Path, b: &std::path::Path) {
    let _ = std::fs::remove_file(a);
    let _ = std::fs::remove_file(b);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--index-extension") {
        std::process::exit(ext_index::child_main(&args[2..]));
    }

    tauri::Builder::default()
        .setup(|app| {
            let dir = app.path().app_config_dir()?;
            std::fs::create_dir_all(&dir)?;
            app.manage(AppState {
                dir,
                session: Mutex::new(None),
                startup_report: Mutex::new(None),
                indexing: Mutex::new(false),
                pad: Mutex::new(None),
                pad_status: Mutex::new(None),
            });
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let report = start_session(&handle);
                let _ = handle.emit("session-ready", report.ok());
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            run_sql,
            lint_sql,
            get_table_stats,
            set_target,
            cancel,
            get_catalog,
            reconnect,
            startup_report,
            pad_status,
            load_text,
            save_text,
            app_info,
            get_ext_index,
            rebuild_ext_index,
            open_folder,
            current_folder,
            read_file,
            write_file,
            tab_opened,
            tab_closed,
            tab_cursor,
            keep_query
        ])
        .run(tauri::generate_context!())
        .expect("error while running Quackpad");
}
