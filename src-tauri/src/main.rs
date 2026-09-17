#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent;

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use quackpad_core::catalog::{read_catalog, Catalog, FunctionInfo};
use quackpad_core::engine::{Engine, InterruptHandleRef, RunResponse};
use quackpad_core::ext_index::{self, ExtIndex, ExtRef};
use quackpad_core::lint::{lint, Diagnostic, LintCache};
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
}

impl Default for Settings {
    fn default() -> Self {
        Self { row_limit: 100_000, community_extensions: vec![], index_parallelism: 8, target: "auto".into() }
    }
}

enum Job {
    /// Runs the startup SQL locally, then selects the run target.
    Startup(String, String, Sender<RunResponse>),
    Run(String, usize, Sender<RunResponse>),
    /// Attaching always happens in the local session, whatever the run target
    /// is. An ATTACH is what creates the local handle to a server, so sending
    /// one through a passthrough wrapper would attach it on the far side.
    Connect(String, Sender<RunResponse>),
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

/// Starts a fresh DuckDB session on its own thread and runs the startup SQL.
fn start_session(state: &AppState) -> Result<RunResponse, String> {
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
                    Job::Startup(sql, wanted, reply) => {
                        engine.set_target(Target::Local);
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
                        let _ = reply.send(report);
                    }
                    Job::Run(sql, limit, reply) => {
                        let _ = reply.send(engine.run(&sql, limit));
                    }
                    Job::Connect(sql, reply) => {
                        let previous = engine.target().clone();
                        engine.set_target(Target::Local);
                        let report = engine.run(&sql, 1);
                        engine.set_target(previous);
                        let _ = reply.send(report);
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
    // any in-flight job finishes.
    let old = state.session.lock().unwrap().replace(Session { jobs: tx.clone(), interrupt, lint_gen });
    if let Some(old) = old {
        old.interrupt.interrupt();
    }

    let startup = state.read_or("startup.sql", DEFAULT_STARTUP_SQL);
    let (rtx, rrx) = channel();
    tx.send(Job::Startup(startup, state.settings().target, rtx)).map_err(|e| e.to_string())?;
    let report = rrx.recv().map_err(|e| e.to_string())?;
    *state.startup_report.lock().unwrap() = Some(report.clone());
    Ok(report)
}

#[tauri::command]
async fn run_sql(state: State<'_, AppState>, sql: String) -> Result<RunResponse, String> {
    let jobs = state.jobs()?;
    let limit = state.settings().row_limit;
    let (tx, rx) = channel();
    jobs.send(Job::Run(sql, limit, tx)).map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || rx.recv().map_err(|_| "session ended".to_string()))
        .await
        .map_err(|e| e.to_string())?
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
    tauri::async_runtime::spawn_blocking(move || start_session(&app.state::<AppState>()))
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
            });
            // The control server is how an agent reaches this session. Failing
            // to start it must not stop the editor from opening.
            match agent::start(app.handle()) {
                Ok(url) => eprintln!("quackpad agent listening on {url}"),
                Err(e) => eprintln!("quackpad agent did not start: {e}"),
            }
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let state = handle.state::<AppState>();
                let report = start_session(&state);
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
            load_text,
            save_text,
            app_info,
            get_ext_index,
            rebuild_ext_index
        ])
        .run(tauri::generate_context!())
        .expect("error while running Quackpad");
}
