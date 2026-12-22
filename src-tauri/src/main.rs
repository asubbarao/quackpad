#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent;
mod bridge;
mod canvas;
mod communication;
mod assistant;
mod workspace;
mod pads;
mod agent_sessions;
mod extension_browser;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use quackpad_core::catalog::{read_catalog, Catalog, FunctionInfo};
use quackpad_core::engine::{Engine, InterruptHandleRef, RunError, RunResponse};
use quackpad_core::ext_index::{self, ExtIndex, ExtRef};
use quackpad_core::lint::{lint, Diagnostic, LintCache};
use quackpad_core::source::{passthrough_func, remote_databases, sql_string, Target};
use quackpad_core::store::Store;
use serde::{Deserialize, Serialize};
use tauri::{path::BaseDirectory, AppHandle, Emitter, Manager, State};

use agent::AgentStatus;

const DEFAULT_STARTUP_SQL: &str = "\
-- Runs locally every time Quackpad starts or reconnects (Cmd+Shift+R).
-- Save with Cmd+S. Errors here are shown but do not block the editor.
--
-- To work on a Quack server, attach it here. Quackpad then sends every
-- statement to that server (via quack_query_by_name), and autocomplete
-- reads the server's catalog. Cmd+Shift+T switches between the server and
-- the local session.
--
-- LOAD quack;
-- CREATE SECRET (TYPE quack, TOKEN 'your-token');
-- ATTACH 'quack:localhost' AS remote;
";

const DEFAULT_PAGE: &str = "select 42 as answer;\n";
const INDEX_CHILD_TIMEOUT: Duration = Duration::from_secs(180);
/// The app's own database: canvases, their runs and approvals, the command
/// queues and the routes that serve them. One owner — `Store` — because DuckDB
/// locks the file and a second open of the same path is a different database.
const STORE_FILE: &str = "store.duckdb";

/// Finder-launched macOS apps do not receive the user's shell initialization,
/// so a Node installed through NVM is invisible to ShellFS's `popen()`. Keep
/// the inherited path first and append only existing executable directories.
fn restore_user_command_path() {
    let mut paths: Vec<PathBuf> = std::env::var_os("PATH")
        .as_deref()
        .map(std::env::split_paths)
        .map(Iterator::collect)
        .unwrap_or_default();
    let mut candidates = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        candidates.push(home.join(".local/bin"));
        let nvm = home.join(".nvm/versions/node");
        if let Ok(entries) = std::fs::read_dir(nvm) {
            let mut nodes: Vec<PathBuf> = entries.flatten().map(|entry| entry.path().join("bin")).collect();
            nodes.sort();
            candidates.extend(nodes);
        }
    }
    for candidate in candidates {
        if candidate.join("npx").is_file() && !paths.iter().any(|path| path == &candidate) {
            paths.push(candidate);
        }
    }
    if let Ok(path) = std::env::join_paths(paths) {
        std::env::set_var("PATH", path);
    }
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    row_limit: usize,
    /// Extra community extensions to index besides the installed ones.
    community_extensions: Vec<String>,
    index_parallelism: usize,
    /// "auto" (first Quack-attached database, else local), "local", or a name.
    target: String,
    /// SQL workspace budget shared by all pad connections, excluding Ollama.
    memory_limit: String,
    max_concurrent_pads: usize,
    public_base_url: Option<String>,
    /// A quackapi build to load by path, when it is not in `~/.duckdb/extensions`.
    quackapi_path: Option<String>,
    /// Optional reviewed agent_data build. Otherwise use the installed extension.
    agent_data_path: Option<String>,
    /// Pins the agent interface's port instead of taking the first free one.
    agent_port: Option<u16>,
    ducklake_path: Option<String>,
    ollama_url: String,
    ollama_model: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            row_limit: 1_000,
            community_extensions: vec![],
            index_parallelism: 8,
            target: "auto".into(),
            memory_limit: "4GiB".into(),
            max_concurrent_pads: 2,
            public_base_url: None,
            quackapi_path: None,
            agent_data_path: None,
            agent_port: None,
            ducklake_path: None,
            ollama_url: "http://127.0.0.1:11434".into(),
            ollama_model: "qwen2.5-coder:1.5b".into(),
        }
    }
}

impl Settings {
    fn load(dir: &Path) -> Self {
        read_json(&dir.join("settings.json")).unwrap_or_default()
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn read_or(dir: &Path, name: &str, default: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_else(|_| default.to_string())
}

/// One statement batch, plus the two things a run is answerable for: the
/// identity a cancel can name, and the target it was submitted against.
pub struct RunJob {
    pub sql: String,
    pub limit: usize,
    pub run_id: Option<String>,
    /// Applied inside the same operation that runs the statements, so a target
    /// change racing with a queued run cannot send it somewhere else.
    pub target: Option<String>,
}

pub enum Job {
    /// Runs the startup SQL locally, then selects the run target.
    Startup(String, String, Sender<RunResponse>),
    Run(RunJob, Sender<RunResponse>),
    /// Attaching always happens in the local session, whatever the run target
    /// is. An ATTACH is what creates the local handle to a server, so sending
    /// one through a passthrough wrapper would attach it on the far side.
    Connect(String, Sender<RunResponse>),
    Catalog(Sender<Catalog>),
    /// Replies with the label of the target that ended up selected.
    SetTarget(String, Sender<Result<String, String>>),
    /// Lint request tagged with its generation; stale ones are skipped.
    Lint(u64, String, Sender<Option<Vec<Diagnostic>>>),
}

/// Picks where statements run. `local` is attach mode; naming a database is
/// passthrough mode, which only databases with an execution function can do.
fn resolve_target(engine: &Engine, wanted: &str) -> Result<Target, String> {
    // A Quack URI is a direct execution target; it needs no attached catalog.
    // Authentication comes from the session's scoped Quack secret.
    if wanted.starts_with("quack:") {
        engine.connection().execute_batch("LOAD quack").map_err(|e| e.to_string())?;
        return Ok(Target::Remote { db: wanted.to_string(), func: "quack_query".into() });
    }
    let remotes = remote_databases(engine.connection());
    match wanted {
        "local" => Ok(Target::Local),
        // Quack ATTACH scans are broken, so a Quack database has to default to
        // passthrough. Postgres and MySQL read fine through their catalogs, so
        // they stay in attach mode until someone asks for passthrough by name.
        "auto" | "" => {
            Ok(remotes.iter().find(|(_, t)| t == "quack").map_or(Target::Local, |(db, _)| Target::quack(db)))
        }
        name => match remotes.iter().find(|(db, _)| db == name) {
            Some((db, kind)) => passthrough_func(kind)
                .map(|func| Target::Remote { db: db.clone(), func: func.to_string() })
                .ok_or_else(|| format!("{name} cannot run statements itself; use local")),
            // Nothing is attached for the name (pads saved before the ATTACH
            // went away still say `dev`): a Quack server the session holds a
            // scoped secret for is what that name meant, so run there directly.
            None => match quack_secret_scope(engine) {
                Some(uri) => Ok(Target::Remote { db: uri, func: "quack_query".into() }),
                None => Err(format!("{name} is not an attached database that can run statements")),
            },
        },
    }
}

/// The URI a scoped Quack secret in this session covers, if there is one.
fn quack_secret_scope(engine: &Engine) -> Option<String> {
    engine.connection().execute_batch("LOAD quack").ok()?;
    let rows = quackpad_core::source::string_rows(
        engine.connection(),
        &Target::Local,
        "SELECT unnest(scope) FROM duckdb_secrets() WHERE type = 'quack' ORDER BY 1",
    )
    .ok()?;
    rows.into_iter()
        .filter_map(|r| r.first().cloned().flatten())
        .find(|s| s.starts_with("quack:"))
}

/// Adds a note that belongs to no statement, unless the run already failed.
fn note(report: &mut RunResponse, message: String) {
    if report.error.is_none() {
        report.error = Some(RunError { message, statement_index: report.statement_count, start: 0, end: 0 });
    }
}

/// The answer for a run that was never executed, so the caller gets a verdict
/// rather than silence.
fn refused(engine: &Engine, message: String) -> RunResponse {
    let mut response = RunResponse {
        target: engine.target().label(),
        statement_count: 0,
        executed: 0,
        result: None,
        error: None,
        interrupted: false,
        elapsed_ms: 0.0,
    };
    note(&mut response, message);
    response
}

pub struct Session {
    jobs: Sender<Job>,
    interrupt: InterruptHandleRef,
    /// Newest lint generation the editor asked for.
    lint_gen: Arc<AtomicU64>,
    /// The run the session is inside, if any. Published by the worker around
    /// the statement itself, so a cancel can tell "stop this run" from "stop
    /// whatever is running".
    current_run: Arc<Mutex<Option<String>>>,
}

pub struct AppState {
    workspace: workspace::Workspace,
    agent_data_bundled_path: Option<PathBuf>,
    dir: PathBuf,
    session: Mutex<Option<Session>>,
    startup_report: Mutex<Option<RunResponse>>,
    indexing: Mutex<bool>,
    /// The app's metadata database. Absent when it could not be opened: the
    /// editor still works, the canvases do not.
    store: Option<Store>,
    /// The control surface, and what to say when there isn't one.
    agent: Option<agent::Agent>,
    agent_status: AgentStatus,
    /// The label statements last went to, captured into every canvas run.
    last_target: Mutex<String>,
}

impl AppState {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn settings(&self) -> Settings {
        Settings::load(&self.dir)
    }

    fn read_or(&self, name: &str, default: &str) -> String {
        read_or(&self.dir, name, default)
    }

    fn jobs(&self) -> Result<Sender<Job>, String> {
        let session = self.session.lock().unwrap();
        session.as_ref().map(|s| s.jobs.clone()).ok_or_else(|| "no session".to_string())
    }
}

/// Sends a job to the session thread and waits for its answer. Blocks for as
/// long as the statement does; only call this off the UI and async threads.
fn ask<T, F: FnOnce(Sender<T>) -> Job>(app: &AppHandle, make: F) -> Result<T, String> {
    let jobs = app.state::<AppState>().jobs()?;
    let (tx, rx) = channel();
    jobs.send(make(tx)).map_err(|e| e.to_string())?;
    rx.recv().map_err(|_| "session ended".to_string())
}

/// The same handoff for a `#[tauri::command]`, off the async runtime.
async fn ask_async<T, F>(app: &AppHandle, make: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(Sender<T>) -> Job + Send + 'static,
{
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || ask(&app, make)).await.map_err(|e| e.to_string())?
}

/// Starts a fresh DuckDB session on its own thread and runs the startup SQL.
fn start_session(app: &AppHandle) -> Result<RunResponse, String> {
    let state = app.state::<AppState>();
    let settings = state.settings();
    let mut engine = Engine::from_connection(state.workspace.connection()?);
    let interrupt = InterruptHandleRef(engine.interrupt_handle());
    let lint_gen = Arc::new(AtomicU64::new(0));
    let latest_lint = lint_gen.clone();
    let current_run = Arc::new(Mutex::new(None::<String>));
    let running = current_run.clone();
    let memory_limit = settings.memory_limit.clone();
    let (tx, rx) = channel::<Job>();
    std::thread::Builder::new()
        .name("duckdb-session".into())
        .spawn(move || {
            let mut lint_cache = LintCache::default();
            for job in rx {
                // Anything but a lint may change what the catalog contains.
                if !matches!(job, Job::Lint(..) | Job::Catalog(_)) {
                    lint_cache.clear();
                }
                match job {
                    Job::Startup(sql, wanted, reply) => {
                        engine.set_target(Target::Local);
                        let limited = engine
                            .connection()
                            .execute_batch(&format!("SET memory_limit = {}", sql_string(&memory_limit)))
                            .map_err(|e| format!("memory_limit {memory_limit}: {e}"));
                        let mut report = engine.run(&sql, 100);
                        if let Err(e) = limited {
                            note(&mut report, e);
                        }
                        match resolve_target(&engine, &wanted) {
                            Ok(t) => engine.set_target(t),
                            Err(e) => note(&mut report, format!("run target: {e}; using local")),
                        }
                        report.target = engine.target().label();
                        let _ = reply.send(report);
                    }
                    Job::Run(job, reply) => {
                        let previous = engine.target().clone();
                        let asked = job.target.as_deref().map(|t| resolve_target(&engine, t));
                        let response = match asked {
                            // The run named a target that is not there any
                            // more; somewhere else is a different answer.
                            Some(Err(e)) => refused(&engine, e),
                            resolved => {
                                if let Some(Ok(t)) = resolved {
                                    engine.set_target(t);
                                }
                                // The identity is published around the
                                // statement only: a cancel arriving before or
                                // after this window has nothing of that name
                                // to stop, which is correct.
                                *running.lock().unwrap() = job.run_id.clone();
                                let response = engine.run(&job.sql, job.limit);
                                *running.lock().unwrap() = None;
                                engine.set_target(previous);
                                response
                            }
                        };
                        let _ = reply.send(response);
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
                        let resolved = resolve_target(&engine, &wanted);
                        let _ = reply.send(resolved.map(|t| {
                            engine.set_target(t);
                            engine.target().label()
                        }));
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
    let session = Session { jobs: tx.clone(), interrupt, lint_gen, current_run };
    if let Some(old) = state.session.lock().unwrap().replace(session) {
        old.interrupt.interrupt();
    }
    let (rtx, rrx) = channel();
    let startup = state.read_or("startup.sql", DEFAULT_STARTUP_SQL);
    tx.send(Job::Startup(startup, settings.target, rtx)).map_err(|e| e.to_string())?;
    let report = rrx.recv().map_err(|e| e.to_string())?;
    *state.startup_report.lock().unwrap() = Some(report.clone());
    *state.last_target.lock().unwrap() = report.target.clone();
    bridge::mirror_session(&state, &report.target);
    Ok(report)
}

/// Remembers the choice for the next launch. The resolved label is what runs
/// are recorded against; this is the wish ("auto") the person expressed.
fn remember_target(state: &AppState, target: &str) -> Result<(), String> {
    let path = state.path("settings.json");
    let mut settings: serde_json::Value = read_json(&path).unwrap_or_else(|| serde_json::json!({}));
    settings["target"] = serde_json::Value::String(target.to_string());
    let text = serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| e.to_string())
}

/// Write-then-rename so a crash mid-save never leaves a truncated page.
fn write_text_file(state: &AppState, file: &str, text: &str) -> Result<(), String> {
    let tmp = state.path(&format!("{file}.tmp"));
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, state.path(file)).map_err(|e| e.to_string())
}

//===========================================================================
// The window's commands
//===========================================================================

#[tauri::command]
async fn run_sql(app: AppHandle, sql: String) -> Result<RunResponse, String> {
    let limit = app.state::<AppState>().settings().row_limit;
    ask_async(&app, move |tx| Job::Run(RunJob { sql, limit, run_id: None, target: None }, tx)).await
}

#[tauri::command]
async fn set_target(app: AppHandle, target: String) -> Result<(), String> {
    let wanted = target.clone();
    let label = ask_async(&app, move |tx| Job::SetTarget(wanted, tx)).await??;
    let state = app.state::<AppState>();
    *state.last_target.lock().unwrap() = label.clone();
    bridge::mirror_target(&state, &label);
    remember_target(&state, &target)
}

/// Returns None when a newer lint request superseded this one.
#[tauri::command]
async fn lint_sql(app: AppHandle, generation: u64, sql: String) -> Result<Option<Vec<Diagnostic>>, String> {
    {
        let state = app.state::<AppState>();
        let session = state.session.lock().unwrap();
        session.as_ref().ok_or("no session")?.lint_gen.fetch_max(generation, Ordering::SeqCst);
    }
    ask_async(&app, move |tx| Job::Lint(generation, sql, tx)).await
}

/// Cmd+.: stop whatever is running now, without naming it. Same path as an
/// agent's `/cancel`, so a canvas run is recorded as cancelled rather than as
/// a statement that happened to fail with an interrupt.
#[tauri::command]
fn cancel(app: AppHandle) {
    let _ = bridge::cancel(&app, None);
}

#[tauri::command]
async fn get_catalog(app: AppHandle) -> Result<Catalog, String> {
    ask_async(&app, Job::Catalog).await
}

#[tauri::command]
async fn reconnect(app: AppHandle) -> Result<RunResponse, String> {
    tauri::async_runtime::spawn_blocking(move || start_session(&app)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn startup_report(state: State<'_, AppState>) -> Option<RunResponse> {
    state.startup_report.lock().unwrap().clone()
}

/// What the app can say about its control surface, failure included.
#[tauri::command]
fn agent_status(state: State<'_, AppState>) -> AgentStatus {
    state.agent_status.clone()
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
fn save_text(app: AppHandle, name: String, text: String) -> Result<(), String> {
    let state = app.state::<AppState>();
    match name.as_str() {
        "page" => {
            write_text_file(&state, "page.sql", &text)?;
            bridge::mirror_page(&state, &text);
            Ok(())
        }
        "startup" => write_text_file(&state, "startup.sql", &text),
        _ => Err(format!("unknown file {name}")),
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

//===========================================================================
// The extension index
//===========================================================================

fn index_file(state: &AppState) -> PathBuf {
    state.path(&format!("extension-index-{}.json", ext_index::duckdb_version()))
}

#[tauri::command]
fn get_ext_index(state: State<'_, AppState>) -> Option<ExtIndex> {
    read_json(&index_file(&state))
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

/// Each extension is indexed in a child process, so a third-party extension
/// that crashes on load cannot take the editor down with it.
fn index_in_child(exe: &Path, ext: &ExtRef) -> Result<Vec<FunctionInfo>, String> {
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

fn remove_files(a: &Path, b: &Path) {
    let _ = std::fs::remove_file(a);
    let _ = std::fs::remove_file(b);
}

/// Where the app's state lives: the OS config directory, unless
/// `QUACKPAD_CONFIG_DIR` explicitly names another one.
///
/// The override is for booting a throwaway app beside someone's real one — a
/// smoke test that opened the usual directory would take the lock on their
/// store and rewrite their `agent.json`. Only an absolute path is honoured,
/// and an unusable one stops the app rather than quietly falling back to the
/// directory the override existed to stay out of.
fn config_dir(default: PathBuf, named: Option<OsString>) -> std::io::Result<PathBuf> {
    let Some(named) = named.filter(|value| !value.is_empty()) else {
        return Ok(default);
    };
    let dir = PathBuf::from(named);
    if dir.is_absolute() {
        Ok(dir)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("QUACKPAD_CONFIG_DIR must be an absolute path, not {}", dir.display()),
        ))
    }
}

/// An explicit local quackapi_path is the user's opt-in to a locally compiled
/// control extension. The bundled/default extension path remains signed-only.
fn store_config(settings: &Settings) -> duckdb::Result<duckdb::Config> {
    let mut config = duckdb::Config::default().max_memory(&settings.memory_limit)?;
    if let Ok(path) = std::env::var("QUACKPAD_EXTENSION_DIR") {
        config = config.with("extension_directory", path)?;
    }
    if settings.quackapi_path.as_deref().is_some_and(|path| !path.trim().is_empty())
        || (cfg!(debug_assertions)
            && std::env::var("QUACKPAD_ALLOW_UNSIGNED_EXTENSIONS").as_deref() == Ok("1"))
    {
        config.allow_unsigned_extensions()
    } else {
        Ok(config)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--index-extension") {
        std::process::exit(ext_index::child_main(&args[2..]));
    }

    restore_user_command_path();

    let profile_dir = std::env::var_os("QUACKPAD_CONFIG_DIR").map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Application Support/dev.quackpad.app")));
    if let Some(dir) = profile_dir {
        let path = dir.join(STORE_FILE);
        if path.is_file() {
            if let Err(error) = duckdb::Connection::open(&path) {
                if error.to_string().contains("Could not set lock") {
                    eprintln!("quackpad: this test profile is already open; use its existing window");
                    return;
                }
            }
        }
    }

    let mut builder = tauri::Builder::default();
    // The normal app owns one store/workspace. A second launch should bring
    // that window forward before it reaches the DuckDB file locks.
    // Isolated test profiles use QUACKPAD_CONFIG_DIR and may coexist with the
    // person's normal app, so they deliberately bypass the global singleton.
    if std::env::var_os("QUACKPAD_CONFIG_DIR").is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") { let _ = window.set_focus(); }
        }));
    }
    builder
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let dir = config_dir(app.path().app_config_dir()?, std::env::var_os("QUACKPAD_CONFIG_DIR"))?;
            std::fs::create_dir_all(&dir)?;
            let settings = Settings::load(&dir);

            // The store owns the database file. The agent interface, the
            // command queues and the routes are further connections to that
            // same instance, never a second open of the path.
            let mut history = quackpad_core::HistoryConfig::for_store(&dir.join(STORE_FILE));
            history.extension_path = settings.ducklake_path.as_ref().map(PathBuf::from);
            let store = Store::open_with_history(&dir.join(STORE_FILE), store_config(&settings)?, history)
                .inspect_err(|e| eprintln!("quackpad: could not open {STORE_FILE}: {e}"))
                .ok();
            // A run this process did not accept is not run on its behalf.
            // `Store::open` has already turned what was in flight into
            // `unknown`; what never started is closed here.
            if let Some(store) = &store {
                for run in store.list_pending_runs().unwrap_or_default() {
                    let _ = store.request_cancel(&run.id);
                }
            }
            // Failing to serve the control surface must not stop the editor
            // opening, and must not take the canvases with it: they live in the
            // store, which is already open.
            let started = store
                .as_ref()
                .ok_or_else(|| format!("{STORE_FILE} is not open"))
                .and_then(|store| agent::start(&dir, &settings, store));
            let (agent, agent_status) = match started {
                Ok(agent) => {
                    let status = agent.status();
                    (Some(agent), status)
                }
                Err(e) => (None, agent::report_failure(&dir, &e)),
            };

            app.manage(AppState {
                workspace: workspace::Workspace::open(&dir.join("workspace.duckdb"), store_config(&settings)?, settings.max_concurrent_pads)?,
                agent_data_bundled_path: app.path().resolve("resources/extensions/agent_data.duckdb_extension", BaseDirectory::Resource).ok(),
                last_target: Mutex::new(settings.target.clone()),
                dir,
                session: Mutex::new(None),
                startup_report: Mutex::new(None),
                indexing: Mutex::new(false),
                store,
                agent,
                agent_status,
            });
            if let Err(e) = bridge::start(app.handle()) {
                eprintln!("quackpad: the dispatcher did not start: {e}");
            }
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
            set_target,
            cancel,
            get_catalog,
            reconnect,
            startup_report,
            agent_status,
            load_text,
            save_text,
            app_info,
            get_ext_index,
            assistant::repair_sql,
            pads::pad_action,
            communication::canvas_messages,
            communication::canvas_send_message,
            communication::canvas_acknowledgements,
            rebuild_ext_index,
            canvas::canvas_list,
            canvas::canvas_create,
            canvas::canvas_get,
            canvas::canvas_save,
            canvas::canvas_run,
            canvas::canvas_cancel,
            canvas::canvas_runs,
            canvas::canvas_run_get,
            canvas::canvas_approve,
            canvas::canvas_reviews,
            canvas::canvas_proposals,
            canvas::canvas_approve_proposal,
            canvas::canvas_focus
        ])
        .run(tauri::generate_context!())
        .expect("error while running Quackpad");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_directory_is_overridden_only_when_one_is_named() {
        let theirs = PathBuf::from("/Users/someone/Library/Application Support/quackpad");
        assert_eq!(config_dir(theirs.clone(), None).unwrap(), theirs);
        // An empty variable is not a request to put the app state in "".
        assert_eq!(config_dir(theirs.clone(), Some(OsString::new())).unwrap(), theirs);
        let mine = PathBuf::from("/tmp/quackpad-smoke");
        assert_eq!(config_dir(theirs.clone(), Some(mine.clone().into())).unwrap(), mine);
        // Relative would resolve against whatever directory the app was
        // launched from, which is not a place anyone chose.
        assert!(config_dir(theirs, Some(OsString::from("quackpad-smoke"))).is_err());
    }
}
