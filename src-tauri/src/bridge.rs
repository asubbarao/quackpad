//! The bridge between everything outside the editor and the one DuckDB session
//! the person is looking at.
//!
//! An HTTP route runs on its own connection to the app's DuckDB instance, which
//! is not the editor's session: it cannot see their temp tables, their
//! `SET VARIABLE`s or their `USE`. So a route never executes anything in that
//! session. It writes down one durable job — on a quackapi queue, using the
//! `CREATE QUEUE` / `quackapi_enqueue` machinery the extension already ships —
//! and returns the id to poll. This module is the only thing that picks jobs up.
//!
//! Two queues, two threads. `quackpad_session` carries everything that has to
//! run in the editor session, one at a time, and blocks for as long as the
//! statement does. `quackpad_control` carries what must never wait behind it:
//! cancels, canvas metadata edits, review proposals, focus, and the submission
//! half of a canvas run — the half that answers with a run id, so the cancel
//! for that id is never queued behind the query it means to stop. Only the run
//! itself (`dispatch_run`) is session work. Its thread also renews the session
//! job's visibility lease, so a ten-minute query is not mistaken for a worker
//! that died.
//!
//! Both queues are created with `max_attempts = 1`, so a delivered command is
//! never delivered again: re-running a `CREATE TABLE`, an `ATTACH` or an
//! `INSERT` because the app died at the wrong moment is a worse answer than
//! telling the caller the outcome is unknown. Jobs a previous process left
//! behind are dead-lettered at startup for the same reason, canvas runs that
//! were in flight are turned into `unknown` by `Store::open`, and canvas runs
//! that never started are cancelled in `main`.
//!
//! Canvas runs keep their own durable record in the store's `run_requests`,
//! written *before* the job is queued — the enqueue opens its own connection,
//! so the two are not one transaction. A crash in between leaves a pending
//! request with no job, which the dispatcher reconciles when the queue drains;
//! the store's single-winner `claim_run` makes the duplicate harmless.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use duckdb::{params, Connection};
use quackpad_core::connect::ConnectSpec;
use quackpad_core::store::RunState;
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use crate::canvas;
use crate::{ask, AppState, Job, RunJob};

pub const SESSION_QUEUE: &str = "quackpad_session";
pub const CONTROL_QUEUE: &str = "quackpad_control";

/// How often the dispatcher looks for work while the app is busy. A DuckDB
/// query per tick is cheap, but not free, so an idle app slows down.
const BUSY_POLL: Duration = Duration::from_millis(20);
const IDLE_POLL: Duration = Duration::from_millis(100);
const BUSY_FOR: Duration = Duration::from_secs(2);
/// The control thread never blocks, so it can keep a steady beat.
const CONTROL_POLL: Duration = Duration::from_millis(50);
/// Comfortably inside the session queue's visibility timeout.
const RENEW_EVERY: Duration = Duration::from_secs(15);

/// The job the session thread is inside, and the delivery generation that
/// proves this process still owns it.
type Lease = (i64, i64);

/// Starts the two threads. Without a store there is nothing to dispatch;
/// without the agent interface there is no queue, and the dispatcher runs on
/// the store's pending runs alone so the window keeps working.
pub fn start(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    if state.store.is_none() {
        return Ok(());
    }
    let lease: Arc<Mutex<Option<Lease>>> = Arc::new(Mutex::new(None));
    let (session_conn, control_conn) = match &state.agent {
        Some(agent) => (Some(agent.connection()?), Some(agent.connection()?)),
        None => (None, None),
    };
    let handle = app.clone();
    let held = lease.clone();
    spawn("quackpad-dispatch", move || dispatch_loop(handle, session_conn, held))?;
    let handle = app.clone();
    spawn("quackpad-control", move || control_loop(handle, control_conn, lease))?;
    let handle = app.clone();
    spawn("quackpad-pads", move || pad_loop(handle))?;
    Ok(())
}

/// Choose at most one pending run per session group. A long query or a busy
/// group's backlog cannot block another pad or the control dispatcher.
fn pad_loop(app: AppHandle) {
    let (done, finished) = std::sync::mpsc::channel::<String>();
    let mut active = std::collections::HashSet::new();
    loop {
        for group in finished.try_iter() { active.remove(&group); }
        let state = app.state::<AppState>();
        if let Some(store) = &state.store {
            for run in store.list_pending_runs().unwrap_or_default() {
                if active.len() >= state.settings().max_concurrent_pads.max(1) { break; }
                let Ok(pad) = store.pad_state(&run.canvas_id) else { continue };
                if !active.insert(pad.session_group.clone()) { continue; }
                let handle=app.clone(); let done=done.clone();
                std::thread::spawn(move || {
                    if let Err(e)=canvas::execute(&handle,&run.id) { eprintln!("quackpad: run {}: {e}",run.id); }
                    let _=done.send(pad.session_group);
                });
            }
        }
        std::thread::sleep(CONTROL_POLL);
    }
}

fn spawn(name: &str, body: impl FnOnce() + Send + 'static) -> Result<(), String> {
    std::thread::Builder::new().name(name.into()).spawn(body).map(|_| ()).map_err(|e| e.to_string())
}

/// Claims session work and runs it, one at a time and in order.
fn dispatch_loop(app: AppHandle, queue: Option<Connection>, lease: Arc<Mutex<Option<Lease>>>) {
    let mut last_work = Instant::now();
    loop {
        if let Some(conn) = &queue {
            match dequeue(conn, SESSION_QUEUE) {
                Ok(Some(job)) => {
                    *lease.lock().unwrap() = Some((job.id, job.generation));
                    let result = perform(&app, &job);
                    *lease.lock().unwrap() = None;
                    record(conn, job.id, result);
                    ack(conn, SESSION_QUEUE, &job);
                    last_work = Instant::now();
                    continue;
                }
                Ok(None) => {}
                Err(e) => eprintln!("quackpad: session queue: {e}"),
            }
        }
        // A run that was persisted but never queued is still owed an answer.
        std::thread::sleep(if last_work.elapsed() < BUSY_FOR { BUSY_POLL } else { IDLE_POLL });
    }
}

/// Answers cancels while the dispatcher is blocked inside the query they mean,
/// and keeps that query's lease alive.
fn control_loop(app: AppHandle, queue: Option<Connection>, lease: Arc<Mutex<Option<Lease>>>) {
    let mut renewed = Instant::now();
    loop {
        if let Some(conn) = &queue {
        match dequeue(conn, CONTROL_QUEUE) {
            Ok(Some(job)) => {
                let result = perform(&app, &job);
                record(conn, job.id, result);
                ack(conn, CONTROL_QUEUE, &job);
            }
            Ok(None) => {}
            Err(e) => eprintln!("quackpad: control queue: {e}"),
        }
        if renewed.elapsed() >= RENEW_EVERY {
            if let Some((id, generation)) = *lease.lock().unwrap() {
                let sql = format!("SELECT quackapi_renew('{SESSION_QUEUE}', ?, ?)");
                let _ = conn.query_row(&sql, params![id, generation], |row| row.get::<_, bool>(0));
            }
            renewed = Instant::now();
        }
        }
        // Cancellation can arrive after claim but before DuckDB starts the
        // statement. Keep applying the recorded request while that exact run
        // is active; a one-shot interrupt in that gap can be lost.
        let state = app.state::<AppState>();
        let running = state.session.lock().unwrap().as_ref()
            .and_then(|session| session.current_run.lock().unwrap().clone());
        if let (Some(store), Some(id)) = (&state.store, running) {
            if store.get_run(&id).ok().flatten().is_some_and(|run| run.cancel_requested) {
                let _ = cancel(&app, Some(&id));
            }
        }
        std::thread::sleep(CONTROL_POLL);
    }
}

//===========================================================================
// The queue
//===========================================================================

struct Delivery {
    id: i64,
    generation: i64,
    kind: String,
    body: Value,
}

/// Claims the next job, if there is one. The queue name is a constant of this
/// binary, so it is written into the statement rather than bound.
///
/// The count comes first because `quackapi_dequeue` writes — it sweeps expired
/// leases before it claims — and an idle app polling several times a second
/// should not be committing transactions it has no work for. The predicate is
/// quackapi's own definition of queue depth: claimable now.
fn dequeue(conn: &Connection, queue: &str) -> Result<Option<Delivery>, String> {
    let depth: i64 = conn
        .query_row(
            "SELECT count(*) FROM quackapi_jobs WHERE queue = ?
             AND (status = 'pending' OR (status = 'running' AND visible_at <= now()::TIMESTAMP))",
            [queue],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if depth == 0 {
        return Ok(None);
    }
    let sql = format!("SELECT id, delivery_generation, payload FROM quackapi_dequeue('{queue}', 1)");
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let mut rows = stmt
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?)))
        .map_err(|e| e.to_string())?;
    let Some(row) = rows.next() else { return Ok(None) };
    let (id, generation, payload) = row.map_err(|e| e.to_string())?;
    let body: Value = serde_json::from_str(&payload).unwrap_or_else(|_| json!({}));
    let kind = body.get("kind").and_then(Value::as_str).unwrap_or_default().to_string();
    Ok(Some(Delivery { id, generation, kind, body }))
}

fn ack(conn: &Connection, queue: &str, job: &Delivery) {
    let sql = format!("SELECT quackapi_ack('{queue}', ?, ?)");
    if let Err(e) = conn.query_row(&sql, params![job.id, job.generation], |row| row.get::<_, bool>(0)) {
        eprintln!("quackpad: could not ack {}: {e}", job.id);
    }
}

/// The answer, for whoever is polling `/command/:request_id`.
fn record(conn: &Connection, request_id: i64, result: Result<Value, String>) {
    let (state, response, error) = match result {
        Ok(value) => ("done", Some(value.to_string()), None),
        Err(message) => ("failed", None, Some(message)),
    };
    let sql = "INSERT INTO command_results VALUES (?, ?, ?, ?, now())";
    if let Err(e) = conn.execute(sql, params![request_id, state, response, error]) {
        // The work is done; losing the receipt is bad, but not worth a retry
        // loop that would hold up the next command.
        eprintln!("quackpad: could not record the outcome of {request_id}: {e}");
    }
}

/// Hands a persisted run to the dispatcher. Best effort on purpose: the run is
/// already durable, and the pending-run reconciler picks it up regardless.
pub fn wake(state: &AppState, run_id: &str) {
    let Some(agent) = &state.agent else { return };
    let payload = json!({"kind": "dispatch_run", "run_id": run_id}).to_string();
    if let Err(e) = agent.enqueue(SESSION_QUEUE, &payload) {
        eprintln!("quackpad: could not queue run {run_id}: {e}");
    }
}

//===========================================================================
// The app's mirror of itself
//===========================================================================

/// Every mirror write goes through the agent's one state connection, so two
/// threads never update the same row at the same time, and `/status` and
/// `/page` can be answered while a query is running.
fn mirror(state: &AppState, set: &str, value: Option<&str>) {
    let Some(agent) = &state.agent else { return };
    let sql = format!("UPDATE app_state SET {set} = ?, updated_at = now()");
    if let Err(e) = agent.exec(&sql, params![value]) {
        eprintln!("quackpad: could not mirror {set}: {e}");
    }
}

pub fn mirror_page(state: &AppState, text: &str) {
    mirror(state, "page", Some(text));
}

pub fn mirror_target(state: &AppState, target: &str) {
    mirror(state, "target", Some(target));
}

pub fn mirror_current_run(state: &AppState, run_id: Option<&str>) {
    mirror(state, "current_run", run_id);
}

/// Called when a session finishes its startup SQL, so `/status` can say whether
/// the session is up and where statements go.
pub fn mirror_session(state: &AppState, target: &str) {
    let Some(agent) = &state.agent else { return };
    let sql = "UPDATE app_state
               SET target = ?, startup_ran = true, session_started_at = now(),
                   current_run = NULL, updated_at = now()";
    if let Err(e) = agent.exec(sql, params![target]) {
        eprintln!("quackpad: could not mirror the session: {e}");
    }
}

/// Records which canvas the person moved to, for whoever is polling `/focus`.
pub fn mirror_focus(state: &AppState, canvas_id: &str, by: &str) {
    let Some(agent) = &state.agent else { return };
    let sql = "INSERT OR REPLACE INTO canvas_focus VALUES (true, ?, ?, now())";
    if let Err(e) = agent.exec(sql, params![canvas_id, by]) {
        eprintln!("quackpad: could not record focus: {e}");
    }
}

//===========================================================================
// Doing what one command asked
//===========================================================================

pub fn as_str<'a>(body: &'a Value, field: &str) -> Result<&'a str, String> {
    body.get(field).and_then(Value::as_str).ok_or_else(|| format!("{field} is required"))
}

pub fn as_i64(body: &Value, field: &str) -> Result<i64, String> {
    body.get(field).and_then(Value::as_i64).ok_or_else(|| format!("{field} is required"))
}

fn owned(body: &Value, field: &str) -> Result<String, String> {
    as_str(body, field).map(str::to_string)
}

fn value<T: Serialize>(v: T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

/// Every command, both queues. Which thread gets here is decided by the queue
/// the route wrote to: anything that touches the session is on the session
/// queue, everything else is on the control queue.
fn perform(app: &AppHandle, job: &Delivery) -> Result<Value, String> {
    let state = app.state::<AppState>();
    let body = &job.body;
    match job.kind.as_str() {
        "sql" => {
            let sql = as_str(body, "sql")?.to_string();
            let limit = body
                .get("row_limit")
                .and_then(Value::as_u64)
                .map_or_else(|| state.settings().row_limit, |n| n as usize);
            // The id the route told the caller to cancel with.
            let run_id = format!("job-{}", job.id);
            mirror_current_run(&state, Some(&run_id));
            let response = ask(app, |tx| Job::Run(RunJob { sql, limit, run_id: Some(run_id), target: None }, tx));
            mirror_current_run(&state, None);
            value(response?)
        }
        // Submitting is a control command: it writes the request down, queues
        // the `dispatch_run` below on the session queue, and answers with the
        // pending run rather than waiting for a statement that may take
        // minutes. The run's own verdict is read from `/run/:run_id`.
        "canvas_run" => canvas::run_request(app, body).and_then(value),
        "dispatch_run" => Ok(json!({"scheduled":true})),
        "pad_action" => crate::pads::perform_as(app, body.get("request").ok_or("request is required")?.clone(), "agent"),
        // Proposing is not approving: this records what an agent would replace
        // and with what. Only the window can approve it.
        "propose" => canvas::propose(app, body).and_then(value),
        "message" | "ack_instruction" => crate::communication::command(app, &job.kind, body),
        // The window's commands are the implementation; nothing is duplicated
        // here beyond reading the fields out of the job.
        "canvas_create" => {
            let canvas=canvas::create(app, owned(body, "title")?, owned(body, "sql")?, "agent")?;
            state.store.as_ref().ok_or("store unavailable")?.configure_pad(&canvas.id,
                body.get("client").and_then(Value::as_str), body.get("session_id").and_then(Value::as_str),
                body.get("cwd").and_then(Value::as_str), None).map_err(|e|e.to_string())?;
            value(canvas)
        }
        "canvas_save" => canvas::save(
            app,
            owned(body, "canvas_id")?,
            as_i64(body, "expected_revision")?,
            owned(body, "sql")?,
            "agent",
        )
        .and_then(value),
        "catalog" => value(ask(app, Job::Catalog)?),
        "target" => {
            let wanted = as_str(body, "target")?.to_string();
            let label = ask(app, |tx| Job::SetTarget(wanted.clone(), tx))??;
            *state.last_target.lock().unwrap() = label.clone();
            crate::remember_target(&state, &wanted)?;
            mirror_target(&state, &label);
            let _ = app.emit("agent-changed", "target");
            Ok(json!({"ok": true, "target": label}))
        }
        "page" => {
            let text = as_str(body, "text")?.to_string();
            crate::write_text_file(&state, "page.sql", &text)?;
            mirror_page(&state, &text);
            // The open window reloads from this event, so the person sees what
            // the agent wrote rather than losing it on the next autosave.
            app.emit("page-replaced", text).map_err(|e| e.to_string())?;
            Ok(json!({"ok": true}))
        }
        "focus" => {
            let canvas_id = as_str(body, "canvas_id")?.to_string();
            if state.store.as_ref().ok_or("canvas store unavailable")?
                .get_canvas(&canvas_id).map_err(|e| e.to_string())?.is_none() {
                return Err(format!("canvas {canvas_id} was not found"));
            }
            mirror_focus(&state, &canvas_id, "agent");
            app.emit("canvas-focused", json!({"id": canvas_id})).map_err(|e| e.to_string())?;
            Ok(json!({"ok": true, "id": canvas_id}))
        }
        "connect" => connect(app, body),
        "reconnect" => {
            let report = crate::start_session(app)?;
            let _ = app.emit("session-ready", report.clone());
            value(report)
        }
        "cancel" => cancel(app, body.get("run_id").and_then(Value::as_str)),
        other => Err(format!("unknown command {other}")),
    }
}

/// The connection a `/connect` job describes. A route writes every declared
/// parameter, so an omitted one arrives as JSON null, which serde would rather
/// were missing; and the job's own `kind` is the command, so the database kind
/// arrives as `source_kind`.
fn connect_spec(body: &Value) -> Result<ConnectSpec, String> {
    let mut spec_json = body.clone();
    if let Some(map) = spec_json.as_object_mut() {
        map.retain(|_, v| !v.is_null());
        map.remove("kind");
        if let Some(kind) = map.remove("source_kind") {
            map.insert("kind".into(), kind);
        }
    }
    serde_json::from_value(spec_json).map_err(|e| e.to_string())
}

/// Attaches a database in the live session and, unless asked not to, appends
/// the same statements to the startup SQL so the connection survives a restart.
fn connect(app: &AppHandle, body: &Value) -> Result<Value, String> {
    let spec = connect_spec(body)?;
    let persist = body.get("persist").and_then(Value::as_bool).unwrap_or(true);
    let statements = quackpad_core::connect::connect_sql(&spec)?;
    let sql = statements.join(";\n") + ";";

    let response = ask(app, |tx| Job::Connect(sql.clone(), tx))?;
    if let Some(error) = &response.error {
        return Err(error.message.clone());
    }
    if persist {
        let state = app.state::<AppState>();
        let mut startup = state.read_or("startup.sql", crate::DEFAULT_STARTUP_SQL);
        if !startup.ends_with('\n') {
            startup.push('\n');
        }
        startup.push_str(&format!("\n-- added by an agent for {}\n{sql}\n", spec.name));
        crate::write_text_file(&state, "startup.sql", &startup)?;
    }
    // An attach changes what autocomplete and the sidebar should show.
    let _ = app.emit("agent-changed", "catalog");
    Ok(json!({"ok": true, "name": spec.name, "kind": spec.kind, "persisted": persist}))
}

/// Interrupts the session, but only the run the caller named. A cancel that
/// lost the race — the run it meant has already finished — must not kill
/// whatever started next. `None` is Cmd+.: whatever is in flight.
pub fn cancel(app: &AppHandle, run_id: Option<&str>) -> Result<Value, String> {
    let state = app.state::<AppState>();
    let current = {
        let session = state.session.lock().unwrap();
        let running = session.as_ref().ok_or("no session")?.current_run.lock().unwrap();
        running.clone()
    };
    // A canvas run is flagged where it lives first. One that has not been
    // claimed yet is cancelled outright there and never reaches the session.
    let named = run_id.map(str::to_string).or_else(|| current.clone());
    if let (Some(store), Some(id)) = (state.store.as_ref(), &named) {
        if store.request_cancel(id).is_ok_and(|run| run.state == RunState::Cancelled) {
            return Ok(json!({"cancelled": true, "run_id": id, "ran": false}));
        }
        if state.workspace.cancel(id) {
            return Ok(json!({"cancelled":true,"run_id":id}));
        }
    }
    let session = state.session.lock().unwrap();
    let session = session.as_ref().ok_or("no session")?;
    // Hold the identity lock through interrupt: the session cannot publish a
    // subsequent run between this comparison and the interrupt call.
    let running = session.current_run.lock().unwrap();
    if named.is_none() {
        return Ok(json!({"cancelled": false, "reason": "nothing is running"}));
    }
    if let Err(refusal) = may_interrupt(named.as_deref(), running.as_deref()) {
        return Ok(refusal);
    }
    session.interrupt.interrupt();
    Ok(json!({"cancelled": true, "run_id": *running}))
}

/// Whether an interrupt that named `asked` may stop what is `running`.
///
/// The interrupt handle stops the session, not a query: it has no way to name
/// one. So a cancel for a run that is not the one in flight — because it
/// finished, or never started — is refused rather than applied to whatever the
/// person started next. `None` is Cmd+.: stop what is running, whatever it is.
fn may_interrupt(asked: Option<&str>, running: Option<&str>) -> Result<(), Value> {
    match (asked, running) {
        (Some(asked), Some(running)) if asked != running => Err(
            json!({"cancelled": false, "reason": "that run is not the one in flight", "running": running}),
        ),
        (Some(_), None) => Err(json!({"cancelled": false, "reason": "nothing is running"})),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_interrupt_only_stops_the_run_it_named() {
        assert!(may_interrupt(Some("run-a"), Some("run-a")).is_ok());
        // Cmd+.: no name, so whatever is in flight — and nothing is not an error.
        assert!(may_interrupt(None, Some("run-a")).is_ok());
        assert!(may_interrupt(None, None).is_ok());

        let other = may_interrupt(Some("run-a"), Some("run-b")).unwrap_err();
        assert_eq!(other["cancelled"], json!(false));
        assert_eq!(other["running"], json!("run-b"));
        let gone = may_interrupt(Some("run-a"), None).unwrap_err();
        assert_eq!(gone["cancelled"], json!(false));
    }

    /// The payload the `/connect` route enqueues for
    /// `connect name=pg kind=postgres dsn=... read_only=true persist=false`.
    #[test]
    fn a_connect_job_keeps_the_command_and_the_database_kind_apart() {
        let body = json!({"kind": "connect", "requested_by": "agent", "name": "pg",
                          "source_kind": "postgres", "dsn": "host=127.0.0.1 dbname=postgres",
                          "token": null, "read_only": true, "persist": false});
        let spec = connect_spec(&body).unwrap();
        assert_eq!((spec.name.as_str(), spec.kind.as_str()), ("pg", "postgres"));
        assert!(spec.read_only && spec.token.is_none());
    }
}
