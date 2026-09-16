//! A local control surface so an agent can drive the running editor.
//!
//! Quackpad's whole point is that the DuckDB session stays open, so an agent
//! that opens its own connection is looking at a different database than the
//! person is: it would miss their ATTACHes, temp tables and SET VARIABLEs. This
//! server hands out the *same* session the editor uses, over HTTP on loopback.
//!
//! Access is a bearer token written next to the other app files in
//! `agent.json`, readable only by the user who is running the app. Anything
//! that can read that file could already read the startup SQL, so the token
//! guards against other machines and other users, not against the person at the
//! keyboard.

use std::io::Read;
use std::sync::mpsc::channel;

use quackpad_core::connect::{connect_sql, ConnectSpec};
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use crate::{AppState, Job};

/// Written to `agent.json` so a helper can find the running app.
#[derive(Serialize)]
struct Handshake {
    url: String,
    token: String,
    pid: u32,
    config_dir: String,
}

fn random_token() -> String {
    // /dev/urandom rather than a rng crate; a weak token here would be a real
    // hole, since holding it means running SQL in the person's session.
    let mut bytes = [0u8; 24];
    match std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes).map(|_| ())) {
        Ok(()) => bytes.iter().map(|b| format!("{b:02x}")).collect(),
        // Without randomness, refuse to guess: the caller turns this into a
        // server that never starts, which is safer than a predictable token.
        Err(_) => String::new(),
    }
}

/// Starts the control server. Returns the URL it listened on.
pub fn start(app: &AppHandle) -> Result<String, String> {
    let server = tiny_http::Server::http("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = server.server_addr().to_ip().ok_or("no port")?.port();
    let url = format!("http://127.0.0.1:{port}");
    let token = random_token();
    if token.is_empty() {
        return Err("no source of randomness for the agent token".into());
    }

    {
        let state = app.state::<AppState>();
        let path = state.path("agent.json");
        let handshake = Handshake {
            url: url.clone(),
            token: token.clone(),
            pid: std::process::id(),
            config_dir: state.dir.display().to_string(),
        };
        let text = serde_json::to_string_pretty(&handshake).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| e.to_string())?;
        // The token is a credential; keep it off other accounts on this Mac.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
    }

    let handle = app.clone();
    std::thread::Builder::new()
        .name("quackpad-agent".into())
        .spawn(move || {
            for mut request in server.incoming_requests() {
                let (status, body) = handle_request(&handle, &token, &mut request);
                let response = tiny_http::Response::from_string(body)
                    .with_status_code(status)
                    .with_header(
                        "Content-Type: application/json"
                            .parse::<tiny_http::Header>()
                            .expect("static header"),
                    );
                let _ = request.respond(response);
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(url)
}

fn authorized(token: &str, request: &tiny_http::Request) -> bool {
    request.headers().iter().any(|h| {
        h.field.equiv("Authorization") && h.value.as_str().trim() == format!("Bearer {token}")
    })
}

fn handle_request(app: &AppHandle, token: &str, request: &mut tiny_http::Request) -> (u16, String) {
    // Trim the query string; no endpoint takes one.
    let raw = request.url().to_string();
    let path = raw.split('?').next().unwrap_or("").to_string();
    let method = request.method().as_str().to_string();

    if path == "/health" {
        return (200, json!({"ok": true, "app": "quackpad"}).to_string());
    }
    if !authorized(token, request) {
        return (401, json!({"error": "bad or missing bearer token"}).to_string());
    }

    let mut body = String::new();
    if request.as_reader().read_to_string(&mut body).is_err() {
        return (400, json!({"error": "could not read body"}).to_string());
    }
    let body: Value = if body.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(&body) {
            Ok(v) => v,
            Err(e) => return (400, json!({"error": format!("bad json: {e}")}).to_string()),
        }
    };

    let result = match (method.as_str(), path.as_str()) {
        ("GET", "/status") => status(app),
        ("POST", "/run") => run(app, &body),
        ("GET", "/catalog") => catalog(app),
        ("POST", "/target") => target(app, &body),
        ("POST", "/cancel") => cancel(app),
        ("GET", "/page") => page(app),
        ("POST", "/page") => set_page(app, &body),
        ("POST", "/connect") => connect(app, &body),
        ("POST", "/reconnect") => reconnect(app),
        _ => Err(format!("no endpoint {method} {path}")),
    };
    match result {
        Ok(v) => (200, v.to_string()),
        Err(e) => (400, json!({"error": e}).to_string()),
    }
}

/// Sends a job to the session thread and waits for its answer.
fn ask<T, F>(app: &AppHandle, make: F) -> Result<T, String>
where
    F: FnOnce(std::sync::mpsc::Sender<T>) -> Job,
{
    let jobs = app.state::<AppState>().jobs()?;
    let (tx, rx) = channel();
    jobs.send(make(tx)).map_err(|e| e.to_string())?;
    rx.recv().map_err(|_| "session ended".to_string())
}

fn as_str<'a>(body: &'a Value, field: &str) -> Result<&'a str, String> {
    body.get(field).and_then(Value::as_str).ok_or_else(|| format!("{field} is required"))
}

fn status(app: &AppHandle) -> Result<Value, String> {
    let state = app.state::<AppState>();
    let cat = catalog(app)?;
    Ok(json!({
        "ok": true,
        "target": cat.get("target").cloned().unwrap_or(Value::Null),
        "targets": cat.get("targets").cloned().unwrap_or(Value::Null),
        "databases": cat.get("databases").cloned().unwrap_or(Value::Null),
        "table_count": cat.get("tables").and_then(Value::as_array).map(Vec::len).unwrap_or(0),
        "config_dir": state.dir.display().to_string(),
        "duckdb_version": quackpad_core::ext_index::duckdb_version(),
        "startup_ran": state.startup_report.lock().unwrap().is_some(),
    }))
}

fn run(app: &AppHandle, body: &Value) -> Result<Value, String> {
    let sql = as_str(body, "sql")?.to_string();
    let limit = body
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or_else(|| app.state::<AppState>().settings().row_limit);
    let response = ask(app, |tx| Job::Run(sql, limit, tx))?;
    serde_json::to_value(response).map_err(|e| e.to_string())
}

fn catalog(app: &AppHandle) -> Result<Value, String> {
    let cat = ask(app, Job::Catalog)?;
    serde_json::to_value(cat).map_err(|e| e.to_string())
}

fn target(app: &AppHandle, body: &Value) -> Result<Value, String> {
    let wanted = as_str(body, "target")?.to_string();
    ask(app, |tx| Job::SetTarget(wanted, tx))??;
    let _ = app.emit("agent-changed", "target");
    Ok(json!({"ok": true}))
}

fn cancel(app: &AppHandle) -> Result<Value, String> {
    if let Some(s) = app.state::<AppState>().session.lock().unwrap().as_ref() {
        s.interrupt.interrupt();
    }
    Ok(json!({"ok": true}))
}

fn page(app: &AppHandle) -> Result<Value, String> {
    let state = app.state::<AppState>();
    Ok(json!({"text": state.read_or("page.sql", crate::DEFAULT_PAGE)}))
}

/// Replaces the editor's page. The open window reloads it from the event, so
/// the person sees what the agent wrote rather than silently losing it on the
/// next autosave.
fn set_page(app: &AppHandle, body: &Value) -> Result<Value, String> {
    let text = as_str(body, "text")?.to_string();
    crate::write_text_file(&app.state::<AppState>(), "page.sql", &text)?;
    app.emit("page-replaced", text).map_err(|e| e.to_string())?;
    Ok(json!({"ok": true}))
}

/// Attaches a database in the live session and, unless asked not to, appends
/// the same statements to the startup SQL so the connection survives a restart.
fn connect(app: &AppHandle, body: &Value) -> Result<Value, String> {
    let spec: ConnectSpec = serde_json::from_value(body.clone()).map_err(|e| e.to_string())?;
    let persist = body.get("persist").and_then(Value::as_bool).unwrap_or(true);
    let statements = connect_sql(&spec)?;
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
    Ok(json!({"ok": true, "statements": statements, "persisted": persist}))
}

fn reconnect(app: &AppHandle) -> Result<Value, String> {
    let report = crate::start_session(&app.state::<AppState>())?;
    let _ = app.emit("session-ready", report.clone());
    serde_json::to_value(report).map_err(|e| e.to_string())
}
