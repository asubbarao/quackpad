//! A local control surface so an agent can drive the running editor.
//!
//! Quackpad's point is that the DuckDB session stays open, so an agent that
//! opens its own connection is looking at a different database than the person
//! is: none of their ATTACHes, temp tables or SET VARIABLEs. The app therefore
//! serves HTTP on loopback, and anything that has to happen in *their* session
//! is handed to the session thread through `bridge.rs` rather than run here.
//!
//! The server is the quackapi extension, loaded into the DuckDB instance
//! `Store` opened for the app's metadata — not a second one. The store owns the
//! file; quackapi is served from a connection cloned off it, because reopening
//! the same path would be a competing instance with a different configuration
//! and DuckDB would refuse the lock anyway. So canvases, runs, approvals and
//! the command queues are one database, reachable unqualified from `main`, and
//! a route can answer `/status` while a query is running.
//!
//! Routes are `CREATE ROUTE` and queues are `CREATE QUEUE`, so the interface is
//! SQL that can be read (`quackapi_routes()`, `quackapi_queues()`) rather than
//! handlers compiled into the binary. Access is a bearer token in `agent.json`,
//! written 0600: holding it means running SQL in the person's session.
//!
//! When any of this fails the editor still opens and the canvases still work —
//! they live in the store, which is open either way. There is no fallback to a
//! different server: a control surface that silently became something else is
//! how an agent ends up talking to a session nobody is looking at. The failure
//! goes to `agent.json` and to the `agent_status` command.

use std::io::Read;
use std::path::Path;
use std::sync::Mutex;

use duckdb::{params, Connection, Params};
use quackpad_core::ext_index;
use quackpad_core::store::Store;
use serde::Serialize;

use crate::bridge::{CONTROL_QUEUE, SESSION_QUEUE};
use crate::{read_or, Settings, DEFAULT_PAGE, STORE_FILE};

/// Ports tried in order when `settings.json` does not pin one. Never 0:
/// quackapi rejects it, and a port the kernel picked cannot be named in the
/// `quackapi_serve` call that has to appear in the DDL.
const FIRST_PORT: u16 = 9449;
const PORT_CANDIDATES: u16 = 64;

/// The app's own tables, beside the store's and quackapi's `quackapi_jobs`.
/// Created before any route, because quackapi validates handler SQL at
/// CREATE ROUTE time. `app_state` is the app's mirror of itself — exactly one
/// row, written by the app and read by the routes, so `/status` and `/page`
/// are answerable while a query is running.
const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS app_state (
    pid BIGINT, config_dir VARCHAR, duckdb_version VARCHAR, target VARCHAR,
    startup_ran BOOLEAN, page VARCHAR, current_run VARCHAR,
    session_started_at TIMESTAMPTZ, updated_at TIMESTAMPTZ);
CREATE TABLE IF NOT EXISTS canvas_focus (
    singleton BOOLEAN PRIMARY KEY DEFAULT true CHECK (singleton),
    canvas_id VARCHAR, focused_by VARCHAR, focused_at TIMESTAMPTZ);
-- What a queued command came to. The queue owns delivery; this owns the answer.
CREATE TABLE IF NOT EXISTS command_results (
    request_id BIGINT PRIMARY KEY, state VARCHAR, response VARCHAR,
    error VARCHAR, finished_at TIMESTAMPTZ);
";

/// Written to `agent.json` so a helper can find the running app — or find out
/// why there is nothing to find.
#[derive(Serialize)]
struct Handshake<'a> {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<&'a str>,
    pid: u32,
    config_dir: String,
    api: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'a str>,
}

/// What the app can say about its control surface, failure included.
#[derive(Serialize, Clone, Default)]
pub struct AgentStatus {
    pub ok: bool,
    pub url: Option<String>,
    pub port: Option<u16>,
    pub extension_version: Option<String>,
    pub store: Option<String>,
    pub error: Option<String>,
    pub hint: Option<String>,
}

/// The app-owned DuckDB instance that serves the control surface.
pub struct Agent {
    url: String,
    port: u16,
    version: String,
    store: String,
    /// Kept for the life of the app: dropping the last connection would take
    /// the instance, and with it the HTTP server, down.
    root: Mutex<Connection>,
    /// The one connection that writes the mirror tables and enqueues, so two
    /// threads never update the same row at the same time.
    state: Mutex<Connection>,
}

impl Agent {
    pub fn status(&self) -> AgentStatus {
        AgentStatus {
            ok: true,
            url: Some(self.url.clone()),
            port: Some(self.port),
            extension_version: Some(self.version.clone()),
            store: Some(self.store.clone()),
            ..Default::default()
        }
    }

    /// A new connection to the control instance. Every caller gets its own: a
    /// DuckDB connection is not shareable, and the whole design depends on
    /// nothing queueing behind the session's long-running query.
    pub fn connection(&self) -> Result<Connection, String> {
        self.root.lock().unwrap().try_clone().map_err(|e| e.to_string())
    }

    pub fn exec<P: Params>(&self, sql: &str, args: P) -> Result<(), String> {
        self.state.lock().unwrap().execute(sql, args).map(|_| ()).map_err(|e| e.to_string())
    }

    /// Writes one durable job. The queue opens its own connection internally,
    /// so this is never part of a transaction the caller is in.
    pub fn enqueue(&self, queue: &str, payload: &str) -> Result<i64, String> {
        let sql = format!("SELECT quackapi_enqueue('{queue}', ?)");
        self.state.lock().unwrap().query_row(&sql, [payload], |row| row.get(0)).map_err(|e| e.to_string())
    }
}

/// Starts the control surface. On success the server is listening, the queues
/// and routes exist, and `agent.json` names the endpoint and its token.
pub fn start(dir: &Path, settings: &Settings, store: &Store) -> Result<Agent, String> {
    let token = random_hex(24);
    if token.is_empty() {
        return Err("no source of randomness for the agent token".into());
    }
    // Another connection to the instance the store owns, so routes read the
    // canvases the app writes.
    let root = store.try_clone_connection().map_err(|e| e.to_string())?;
    load_quackapi(&root, settings.quackapi_path.as_deref())?;
    let version = extension_version(&root)?;
    require_capabilities(&root)?;

    root.execute_batch(SCHEMA_SQL).map_err(|e| format!("app tables: {e}"))?;
    create_queues(&root)?;
    let page = read_or(dir, "page.sql", DEFAULT_PAGE);
    root.execute("DELETE FROM app_state", []).map_err(|e| e.to_string())?;
    root.execute(
        "INSERT INTO app_state VALUES (?, ?, ?, NULL, false, ?, NULL, NULL, now())",
        params![std::process::id() as i64, dir.display().to_string(), ext_index::duckdb_version(), page],
    )
    .map_err(|e| e.to_string())?;

    install_auth(&root, &token)?;
    for statement in routes() {
        // One statement per call: CREATE ROUTE takes everything after AS as the
        // handler, so a batch would swallow the next route.
        root.execute_batch(&statement).map_err(|e| format!("{e}\nin: {}", first_line(&statement)))?;
    }
    let port = serve(&root, settings)?;
    let url = format!("http://127.0.0.1:{port}");

    // From here the socket is open. Anything that fails now has to close it
    // before these connections go out of scope: dropping the last connection
    // to the instance while it is still listening leaves a port that answers
    // for an app that gave up on booting.
    let started = (|| -> Result<Connection, String> {
        check_auth(&root, port, &token)?;
        let state = root.try_clone().map_err(|e| e.to_string())?;
        write_handshake(dir, Handshake {
            ok: true,
            url: Some(&url),
            token: Some(&token),
            pid: std::process::id(),
            config_dir: dir.display().to_string(),
            api: "quackapi",
            error: None,
            hint: None,
        })?;
        Ok(state)
    })();
    let state = match started {
        Ok(state) => state,
        Err(e) => {
            stop_listening(&root, port);
            discard_handshake(dir);
            return Err(e);
        }
    };

    eprintln!("quackpad agent listening on {url} (quackapi {version})");
    Ok(Agent {
        store: dir.join(STORE_FILE).display().to_string(),
        url,
        port,
        version,
        state: Mutex::new(state),
        root: Mutex::new(root),
    })
}

/// Closes the socket `serve` opened. Best effort, and said out loud when it
/// fails: the alternative to trying is a listener nothing owns.
fn stop_listening(conn: &Connection, port: u16) {
    for sql in [format!("SELECT quackapi_stop({port})"), "SELECT quackapi_stop()".to_string()] {
        if conn.execute_batch(&sql).is_ok() {
            return;
        }
    }
    eprintln!("quackpad: the agent interface on {port} could not be stopped after a failed start");
}

/// The two queues, and the reconciliation that has to happen before either is
/// served again.
///
/// `max_attempts = 1` is the whole delivery policy: a command that reached the
/// session once is never handed out again. Anything a previous process left
/// open is dead-lettered rather than retried — the app cannot know whether a
/// `CREATE TABLE` or an `INSERT` took effect, and guessing is worse than
/// saying so.
fn create_queues(conn: &Connection) -> Result<(), String> {
    for (queue, timeout) in [(SESSION_QUEUE, "60s"), (CONTROL_QUEUE, "30s")] {
        let ddl = format!(
            "CREATE OR REPLACE QUEUE {queue} \
             WITH (max_attempts=1, visibility_timeout='{timeout}', backoff_base_seconds=0)"
        );
        conn.execute_batch(&ddl).map_err(|e| format!("could not create the {queue} queue: {e}"))?;
    }
    let closed = conn
        .execute(
            "UPDATE quackapi_jobs SET status = 'dead', visible_at = now()::TIMESTAMP,
                    updated_at = now()::TIMESTAMP, last_error = coalesce(last_error,
                        'the app stopped before this command was answered; it is never replayed')
             WHERE queue IN (?, ?) AND status IN ('pending', 'running')",
            params![SESSION_QUEUE, CONTROL_QUEUE],
        )
        .map_err(|e| e.to_string())?;
    if closed > 0 {
        eprintln!("quackpad: closed {closed} command(s) left by a previous run; none were replayed");
    }
    Ok(())
}

/// Records a failure where the person can see it: `agent.json` says what went
/// wrong instead of naming a port that is not there.
pub fn report_failure(dir: &Path, error: &str) -> AgentStatus {
    let hint = hint_for(error);
    let _ = write_handshake(dir, Handshake {
        ok: false,
        url: None,
        token: None,
        pid: std::process::id(),
        config_dir: dir.display().to_string(),
        api: "quackapi",
        error: Some(error),
        hint: Some(&hint),
    });
    eprintln!("quackpad agent did not start: {error}\n{hint}");
    AgentStatus {
        ok: false,
        error: Some(error.to_string()),
        hint: Some(hint),
        store: Some(dir.join(STORE_FILE).display().to_string()),
        ..Default::default()
    }
}

/// What is actually wrong, in the terms the person would have to act in.
fn hint_for(error: &str) -> String {
    let e = error.to_lowercase();
    if e.contains("curl_httpfs") || e.contains("httpfs_timeout_retry") {
        "quackapi serves through curl_httpfs and httpfs_timeout_retry; one of them is missing for this DuckDB build."
    } else if e.contains("signature") || e.contains("unsigned") {
        "That quackapi build is unsigned, and the store's DuckDB instance does not allow unsigned extensions."
    } else if e.contains("abi") || e.contains("version") {
        "That quackapi build targets a different DuckDB than the one Quackpad bundles (2.0.0)."
    } else if e.contains("too old") || e.contains("queue") || e.contains("auth") {
        "This quackapi predates the CREATE QUEUE / CREATE AUTH features the routes are built on; \
         without them they would be unauthenticated or undeliverable."
    } else if e.contains("quackapi") {
        "No usable quackapi build was found for this DuckDB. settings.json can name one: \
         { \"quackapi_path\": \"/path/to/quackapi.duckdb_extension\" }."
    } else if e.contains("address") || e.contains("in use") || e.contains("bind") {
        "Every candidate port was taken. Pin a free one: { \"agent_port\": 9600 }."
    } else if e.contains("lock") || e.contains(STORE_FILE) {
        "Another process is holding store.duckdb. Only one Quackpad window can own the store."
    } else {
        "The editor and the canvases still work; only the agent interface is down."
    }
    .to_string()
}

/// Loads the extension by name, or from the build `settings.json` names.
fn load_quackapi(conn: &Connection, path: Option<&str>) -> Result<(), String> {
    let statement = match path {
        Some(p) if !p.trim().is_empty() => format!("LOAD {}", lit(p)),
        _ => "LOAD quackapi".to_string(),
    };
    conn.execute_batch(&statement).map_err(|e| format!("could not load quackapi: {e}"))
}

fn extension_version(conn: &Connection) -> Result<String, String> {
    let sql = "SELECT coalesce(extension_version, 'unknown') FROM duckdb_extensions()
               WHERE extension_name = 'quackapi'";
    conn.query_row(sql, [], |row| row.get::<_, String>(0))
        .map_err(|e| format!("quackapi loaded but did not register itself: {e}"))
}

/// The routes need `CREATE ROUTE ... REQUIRE`, `CREATE AUTH` with API keys, and
/// the durable queue. An older quackapi parses the first and not the rest,
/// which would serve the session to anyone on loopback — so this is checked
/// before anything listens.
fn require_capabilities(conn: &Connection) -> Result<(), String> {
    for probe in ["quackapi_routes()", "quackapi_auths()", "quackapi_queues()"] {
        conn.query_row(&format!("SELECT count(*) FROM {probe}"), [], |row| row.get::<_, i64>(0))
            .map_err(|e| format!("this quackapi is too old for Quackpad: {probe} failed ({e})"))?;
    }
    let leases: i64 = conn.query_row(
        "SELECT count(DISTINCT function_name) FROM duckdb_functions() WHERE function_name IN
         ('quackapi_ack', 'quackapi_renew') AND len(parameter_types) = 3",
        [], |row| row.get(0),
    ).map_err(|e| e.to_string())?;
    if leases != 2 {
        return Err("this quackapi is too old: queue leases require generation-fenced ack and renew".into());
    }
    let unsafe_queue_functions: i64 = conn.query_row(
        "SELECT count(*) FROM duckdb_functions() WHERE function_name IN
         ('quackapi_enqueue', 'quackapi_ack', 'quackapi_nack', 'quackapi_renew')
         AND NOT has_side_effects", [], |row| row.get(0),
    ).map_err(|e| e.to_string())?;
    if unsafe_queue_functions != 0 {
        return Err("quackapi queue mutations must be VOLATILE; apply the queue-volatility fix before serving Quackpad".into());
    }
    Ok(())
}

/// One API_KEY scheme, one key: the bearer token in `agent.json`. quackapi
/// accepts it as `Authorization: Bearer <token>` or `X-API-Key: <token>`.
fn install_auth(conn: &Connection, token: &str) -> Result<(), String> {
    conn.execute_batch("CREATE OR REPLACE AUTH quackpad AS API_KEY")
        .map_err(|e| format!("could not create the auth scheme: {e}"))?;
    conn.execute_batch(&format!("SELECT * FROM quackapi_add_api_key('quackpad', {}, 'agent')", lit(token)))
        .map_err(|e| format!("could not register the agent token: {e}"))
}

//===========================================================================
// The routes: name, and the SQL that is the handler
//===========================================================================

/// Reads, answered from the app's own database with no session involved. These
/// are the same rows the window is showing, because it is the same database.
const READS: &[(&str, &str, &str, &str)] = &[
    ("history_status", "GET", "/history/status", "\
SELECT EXISTS(SELECT 1 FROM duckdb_databases() WHERE database_name = 'quackpad_history') AS available,
       count(*) FILTER (WHERE delivered_at IS NULL) AS pending,
       count(*) FILTER (WHERE delivered_at IS NULL AND last_error IS NOT NULL) AS failed,
       (SELECT last_error FROM history_outbox WHERE last_error IS NOT NULL ORDER BY created_at DESC LIMIT 1) AS last_error
FROM history_outbox"),
    ("messages", "GET", "/canvas/:canvas_id/messages", "\
SELECT * EXCLUDE(created_at), CAST(created_at AS VARCHAR) AS created_at
FROM canvas_messages WHERE canvas_id = $canvas_id::VARCHAR ORDER BY created_at, id"),
    ("inbox", "GET", "/inbox", "\
SELECT m.* EXCLUDE(created_at), CAST(m.created_at AS VARCHAR) AS created_at, c.title AS canvas_title
FROM canvas_messages m JOIN canvases c ON c.id = m.canvas_id
WHERE m.recipient IS NOT NULL AND m.recipient <> ''
ORDER BY m.created_at DESC, m.id DESC LIMIT 200"),
    ("acknowledgements", "GET", "/canvas/:canvas_id/acknowledgements", "\
SELECT * EXCLUDE(created_at), CAST(created_at AS VARCHAR) AS created_at
FROM canvas_acknowledgements WHERE canvas_id = $canvas_id::VARCHAR ORDER BY created_at, id"),
    ("status", "GET", "/status", "\
SELECT pid, config_dir, duckdb_version, target, startup_ran, current_run,
       CAST(session_started_at AS VARCHAR) AS session_started_at,
       CAST(updated_at AS VARCHAR) AS updated_at, length(page) AS page_chars
FROM app_state"),
    ("page", "GET", "/page", "SELECT page AS text FROM app_state"),
    // 'dead' is quackapi's word for a delivery that will not be retried; here
    // that only ever means the app stopped mid-command, so the outcome is
    // unknown rather than failed.
    ("command", "GET", "/command/:job_id", "\
SELECT j.id AS request_id, j.queue, j.payload AS request,
       coalesce(r.state, CASE j.status WHEN 'dead' THEN 'unknown' ELSE j.status END) AS status,
       r.response, coalesce(r.error, j.last_error) AS error,
       CAST(j.created_at AS VARCHAR) AS requested_at,
       CAST(r.finished_at AS VARCHAR) AS finished_at
FROM quackapi_jobs j LEFT JOIN command_results r ON r.request_id = j.id
WHERE j.id = TRY_CAST($job_id AS BIGINT)"),
    ("canvases", "GET", "/canvases", "\
SELECT id, title, kind, file_path, current_revision AS revision, content_hash,
       CAST(updated_at AS VARCHAR) AS updated_at
FROM canvases ORDER BY updated_at DESC, id"),
    ("canvas", "GET", "/canvas/:canvas_id", "\
SELECT c.id, c.title, c.kind, c.current_revision AS revision, c.content_hash, r.sql,
       r.author, CAST(c.updated_at AS VARCHAR) AS updated_at
FROM canvases c JOIN canvas_revisions r ON r.canvas_id = c.id AND r.revision = c.current_revision
WHERE c.id = $canvas_id::VARCHAR"),
    ("canvas_runs", "GET", "/canvas/:canvas_id/runs", "\
SELECT id, canvas_id, revision, content_hash, sql, target, requested_by, state, cancel_requested,
       error, CAST(created_at AS VARCHAR) AS created_at, CAST(finished_at AS VARCHAR) AS finished_at
FROM run_requests WHERE canvas_id = $canvas_id::VARCHAR ORDER BY created_at, id"),
    // The result stays out of the list above: one run's rows can be large.
    ("run_row", "GET", "/run/:run_id", "\
SELECT id, canvas_id, revision, content_hash, sql, target, requested_by, state, cancel_requested,
       result_json, error, CAST(created_at AS VARCHAR) AS created_at,
       CAST(started_at AS VARCHAR) AS started_at, CAST(finished_at AS VARCHAR) AS finished_at
FROM run_requests WHERE id = $run_id::VARCHAR"),
    ("canvas_reviews", "GET", "/canvas/:canvas_id/reviews", "\
SELECT a.id, a.canvas_id, a.revision, a.content_hash, a.reviewer,
       CAST(a.created_at AS VARCHAR) AS created_at,
       a.revision = c.current_revision AND a.content_hash = c.content_hash AS current
FROM approvals a JOIN canvases c ON c.id = a.canvas_id
WHERE a.canvas_id = $canvas_id::VARCHAR ORDER BY a.created_at, a.id"),
    // Both texts, where the original lives, and how much review is on it. The
    // replacement is read from the revision the proposal named, not from the
    // canvas head, so a proposal does not silently start describing later work.
    ("canvas_proposals", "GET", "/canvas/:canvas_id/proposals", "\
SELECT p.id, p.canvas_id,
       json_object('repo', p.source_repo, 'ref', p.source_ref, 'path', p.source_path,
                   'blob_hash', p.source_blob_hash, 'span_start', p.source_span_start,
                   'span_end', p.source_span_end) AS source,
       p.original_sql, p.replacement_revision, p.replacement_hash, r.sql AS replacement_sql,
       p.diff_text, p.diff_hash, p.pr_url, p.head_sha, p.proposer,
       CAST(p.created_at AS VARCHAR) AS created_at,
       coalesce((SELECT count(*) FROM proposal_approvals a WHERE a.proposal_id = p.id), 0) AS reviews,
       coalesce((SELECT count(*) FROM proposal_approvals a WHERE a.proposal_id = p.id
          AND a.diff_hash = p.diff_hash AND a.replacement_revision = c.current_revision
          AND a.replacement_hash = c.content_hash), 0) AS current_reviews
FROM review_proposals p
JOIN canvases c ON c.id = p.canvas_id
JOIN canvas_revisions r ON r.canvas_id = p.canvas_id AND r.revision = p.replacement_revision
WHERE p.canvas_id = $canvas_id::VARCHAR ORDER BY p.created_at, p.id"),
    ("focus", "GET", "/focus",
     "SELECT canvas_id, focused_by, CAST(focused_at AS VARCHAR) AS focused_at FROM canvas_focus"),
    // Arbitrary SELECT over the app's own store. Not the person's session:
    // that is POST /run.
    ("sql", "POST", "/sql", "SELECT * FROM query($q)"),
];

/// Writes: name, path, queue, command kind, extra PARAM declarations, extra
/// output columns, and the payload the dispatcher will read back.
///
/// Anything that must run in the editor session goes on the session queue and
/// waits its turn; everything else goes on the control queue, which never waits
/// behind a running statement.
type CommandRoute = (&'static str, &'static str, &'static str, &'static str, &'static str, &'static str,
                     &'static [(&'static str, &'static str)]);

const COMMANDS: &[CommandRoute] = &[
    ("pad_action", "/pad", CONTROL_QUEUE, "pad_action", "", "", &[("request", "$request::JSON")]),
    ("message", "/message", CONTROL_QUEUE, "message", "", "", &[("message", "$message::JSON")]),
    ("ack_instruction", "/ack-instruction", CONTROL_QUEUE, "ack_instruction", "", "", &[("message", "$message::JSON")]),
    // Ad-hoc SQL in the person's session. 'job-<id>' is the name a cancel uses,
    // and it is the only identity such a run has.
    ("run", "/run", SESSION_QUEUE, "sql", "\n  PARAM row_limit BIGINT DEFAULT NULL",
     ", 'job-' || request_id::VARCHAR AS run_id",
     &[("sql", "$sql::VARCHAR"), ("row_limit", "$row_limit::BIGINT")]),
    ("catalog", "/catalog", SESSION_QUEUE, "catalog", "", "", &[]),
    ("target", "/target", SESSION_QUEUE, "target", "", "", &[("target", "$target::VARCHAR")]),
    ("reconnect", "/reconnect", SESSION_QUEUE, "reconnect", "", "", &[]),
    // The ATTACH runs in the local session whatever the run target is, so this
    // is a command like any other; the session thread owns that rule.
    //
    // The caller's `kind` (postgres, quack, ...) travels as `source_kind`:
    // `kind` in the payload is the command, and a second `kind` key would win
    // the parse and dispatch as `unknown command postgres`.
    ("connect", "/connect", SESSION_QUEUE, "connect",
     "\n  PARAM token VARCHAR DEFAULT NULL PARAM read_only BOOLEAN DEFAULT false\
      \n  PARAM persist BOOLEAN DEFAULT true", "",
     &[("name", "$name::VARCHAR"), ("source_kind", "$kind::VARCHAR"), ("dsn", "$dsn::VARCHAR"),
       ("token", "$token::VARCHAR"), ("read_only", "$read_only::BOOLEAN"),
       ("persist", "$persist::BOOLEAN")]),
    // An exact saved revision, named by hash, at a named target. The dispatcher
    // refuses a revision the store does not have rather than running the head.
    //
    // On the control queue although it runs SQL: this command only writes the
    // request down and queues the run, so it answers with a run id while the
    // statement is still going. Waiting here would mean the run's own cancel
    // could not be delivered until the run it names had finished.
    ("canvas_run", "/canvas/run", CONTROL_QUEUE, "canvas_run",
     "\n  PARAM start_utf16 BIGINT DEFAULT NULL PARAM end_utf16 BIGINT DEFAULT NULL", "",
     &[("canvas_id", "$canvas_id::VARCHAR"), ("revision", "$revision::BIGINT"),
       ("content_hash", "$content_hash::VARCHAR"), ("target", "$target::VARCHAR"),
       ("start_utf16", "$start_utf16::BIGINT"), ("end_utf16", "$end_utf16::BIGINT")]),
    ("canvas_create", "/canvas/create", CONTROL_QUEUE, "canvas_create", " PARAM client VARCHAR DEFAULT NULL PARAM session_id VARCHAR DEFAULT NULL PARAM cwd VARCHAR DEFAULT NULL", "",
     &[("title", "$title::VARCHAR"), ("sql", "$sql::VARCHAR"), ("client", "$client::VARCHAR"), ("session_id", "$session_id::VARCHAR"), ("cwd", "$cwd::VARCHAR")]),
    ("canvas_save", "/canvas/save", CONTROL_QUEUE, "canvas_save", "", "",
     &[("canvas_id", "$canvas_id::VARCHAR"), ("expected_revision", "$expected_revision::BIGINT"),
       ("sql", "$sql::VARCHAR")]),
    // One whole NewReviewProposal, as JSON: the source span, both texts and the
    // diff arrive together or not at all. There is deliberately no route that
    // approves one — an agent approving its own proposal is not review.
    ("propose", "/proposal", CONTROL_QUEUE, "propose", "", "", &[("proposal", "$proposal::JSON")]),
    ("set_page", "/page", CONTROL_QUEUE, "page", "", "", &[("text", "$text::VARCHAR")]),
    // "Look at this one": the window opens the canvas and makes it active.
    ("focus_ask", "/focus", CONTROL_QUEUE, "focus", "", "", &[("canvas_id", "$canvas_id::VARCHAR")]),
    // Cancel names the run it means and is answered on the control thread, so
    // it lands while the dispatcher is inside the query it is meant to stop.
    ("cancel", "/cancel", CONTROL_QUEUE, "cancel", "\n  PARAM run_id VARCHAR DEFAULT NULL", "",
     &[("run_id", "$run_id::VARCHAR")]),
];

fn routes() -> Vec<String> {
    let middleware = std::iter::once("CREATE OR REPLACE MIDDLEWARE quackpad_response_headers AFTER AS
SELECT true AS allow, NULL::INTEGER AS status, NULL::VARCHAR AS body,
       header_name, header_value
FROM (VALUES ('Cache-Control','no-store'), ('Referrer-Policy','no-referrer'),
             ('X-Content-Type-Options','nosniff')) headers(header_name,header_value);".to_string());
    let reads = READS.iter().map(|&(name, method, path, sql)| {
        format!("CREATE OR REPLACE ROUTE quackpad_{name} {method} '{path}' REQUIRE quackpad AS\n{sql};")
    });
    let commands = COMMANDS.iter().map(|&(name, path, queue, kind, params, extra, fields)| {
        let pairs: String = fields.iter().map(|(key, expr)| format!(", '{key}', {expr}")).collect();
        format!(
            "CREATE OR REPLACE ROUTE quackpad_{name} POST '{path}' STATUS 202 REQUIRE quackpad
  {params}
  AS
SELECT request_id{extra}, '/command/' || request_id::VARCHAR AS poll FROM (
  SELECT quackapi_enqueue('{queue}', json_object('kind', '{kind}',
         'requested_by', 'agent'{pairs})) AS request_id);"
        )
    });
    middleware.chain(reads).chain(commands).chain(public_routes()).collect()
}

fn public_routes() -> Vec<String> {
    // No query text or table name comes from a reader. A capability names one
    // pad/revision and is checked on EVERY read, with no response caching.
    let source="FROM pad_shares s JOIN canvases c ON c.id=s.canvas_id JOIN canvas_revisions r ON r.canvas_id=c.id AND r.revision=coalesce(s.revision,c.current_revision) WHERE s.token_hash=sha256($token::VARCHAR) AND NOT s.revoked";
    let escape=|field:&str|format!("replace(replace(replace({field}, '&', '&amp;'), '<', '&lt;'), '>', '&gt;')");
    vec![
        format!("CREATE OR REPLACE ROUTE pad_read_json GET '/s/:token/json' AS SELECT c.id,c.title,r.revision,r.content_hash,r.sql,CAST(r.created_at AS VARCHAR) AS saved_at {source}"),
        format!("CREATE OR REPLACE ROUTE pad_read_html GET '/s/:token' AS SELECT '<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><meta name=\"viewport\" content=\"width=device-width\"><title>Quackpad</title><style>body{{max-width:70rem;margin:3rem auto;padding:1rem;font:16px system-ui}}pre{{white-space:pre-wrap;background:#f4f4f4;padding:1.5rem}}small{{overflow-wrap:anywhere}}</style></head><body><h1>' || {} || '</h1><small>Pad ' || c.id || ' · revision ' || r.revision::VARCHAR || ' · ' || r.content_hash || '</small><pre>' || {} || '</pre><p>Read-only shared pad. Reading does not execute SQL.</p></body></html>' AS html {source}",escape("c.title"),escape("r.sql")),
        format!("CREATE OR REPLACE ROUTE pad_read_results GET '/s/:token/results' AS SELECT rr.revision,rr.result_json,rr.state {source} AND s.include_results JOIN_PLACEHOLDER" ).replace(" JOIN_PLACEHOLDER", "").replace(" WHERE s.token_hash", " JOIN run_requests rr ON rr.canvas_id=c.id AND rr.revision=r.revision WHERE s.token_hash"),
    ]
}

//===========================================================================
// Listening
//===========================================================================

/// Binds the first port that is free, or the one `settings.json` pinned.
fn serve(conn: &Connection, settings: &Settings) -> Result<u16, String> {
    let candidates: Vec<u16> = match settings.agent_port {
        Some(port) if port > 0 => vec![port],
        _ => (0..PORT_CANDIDATES).filter_map(|i| FIRST_PORT.checked_add(i)).collect(),
    };
    let mut last = String::new();
    for port in candidates {
        // Do not adopt a port another process already owns. Some quackapi
        // builds enable socket reuse; a successful listener or readiness
        // probe alone would not prove requests reach this app instance.
        match std::net::TcpListener::bind(("127.0.0.1", port)) {
            Ok(reservation) => drop(reservation),
            Err(error) => {
                last = error.to_string();
                continue;
            }
        }
        let sql = format!(
            "SELECT listen_url FROM quackapi_serve({port}, host := '127.0.0.1', \
             block := false, access_log := false, log_level := 'warn')"
        );
        match conn.query_row(&sql, [], |row| row.get::<_, String>(0)) {
            Ok(_) => {
                // Prove the socket accepts before anyone is told the port. If
                // it does not, this call still started something: close it
                // rather than leave a half-open port behind the failure.
                let wait = format!("SELECT ready FROM quackapi_wait({port}, 5000)");
                let ready = conn.query_row(&wait, [], |row| row.get::<_, bool>(0));
                match ready {
                    Ok(true) => return Ok(port),
                    Ok(false) => {
                        stop_listening(conn, port);
                        return Err(format!("quackapi_serve returned {port} but nothing is accepting on it"));
                    }
                    Err(e) => {
                        stop_listening(conn, port);
                        return Err(e.to_string());
                    }
                }
            }
            // Only a taken port is worth another try; anything else would fail
            // the same way 64 times and hide the real message.
            Err(e) if taken(&e.to_string()) => last = e.to_string(),
            Err(e) => return Err(format!("quackapi_serve({port}): {e}")),
        }
    }
    Err(format!("no free port for the agent interface: {last}"))
}

fn taken(error: &str) -> bool {
    let e = error.to_lowercase();
    e.contains("in use") || e.contains("eaddrinuse") || e.contains("bind") || e.contains("already")
}

/// Asks the routing and auth machinery the two questions that matter, through
/// quackapi's own in-process request path: does a request without the token get
/// turned away, and does one with it get through.
fn check_auth(conn: &Connection, port: u16, token: &str) -> Result<(), String> {
    let status = |headers: String| {
        let sql = format!("SELECT status FROM quackapi_request('GET', '/status'{headers})");
        conn.query_row(&sql, [], |row| row.get::<_, i32>(0)).map_err(|e| e.to_string())
    };
    let anonymous = status(String::new())?;
    if anonymous != 401 {
        return Err(format!(
            "the agent interface on {port} answered an unauthenticated /status with {anonymous}; \
             refusing to serve the session unauthenticated"
        ));
    }
    let authorized = status(format!(", headers := MAP {{'Authorization': {}}}", lit(&format!("Bearer {token}"))))?;
    if authorized != 200 {
        return Err(format!("the agent interface rejected its own token on /status (status {authorized})"));
    }
    Ok(())
}

/// Writes `agent.json`: a token, 0600 from the moment it exists, in place of
/// whatever was there before.
///
/// Creating the file and then chmod-ing it would publish the token to every
/// account on the Mac for the length of that gap, and truncating in place would
/// leave half a handshake if the write failed. So the bytes go to a private
/// temporary file and the rename puts them there atomically. Every failure is
/// the caller's to handle: a handshake nobody could write is a control surface
/// nobody can reach, which the caller has to report rather than swallow.
fn write_handshake(dir: &Path, handshake: Handshake<'_>) -> Result<(), String> {
    use std::io::Write;

    let path = dir.join("agent.json");
    // A symlink here would write the token wherever it points, under whatever
    // permissions live there. Replace a real file; refuse a redirection.
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!("{} is a symlink; refusing to write the agent token through it", path.display()))
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    let text = serde_json::to_string_pretty(&handshake).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("agent.json.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = options
        .open(&tmp)
        .and_then(|mut file| file.write_all(text.as_bytes()).and_then(|()| file.sync_all()));
    if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, &path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(())
}

/// Leaves nothing behind that names a token: a handshake from a boot that did
/// not finish would send an agent to a port with nothing configured on it.
fn discard_handshake(dir: &Path) {
    let path = dir.join("agent.json");
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => eprintln!("quackpad: could not remove {}: {e}", path.display()),
    }
}

fn random_hex(bytes: usize) -> String {
    // /dev/urandom rather than an rng crate; a weak token here would be a real
    // hole, since holding it means running SQL in the person's session. Without
    // randomness, refuse to guess: the caller turns an empty token into a server
    // that never starts, which is safer than a predictable one.
    let mut buf = vec![0u8; bytes];
    match std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf).map(|_| ())) {
        Ok(()) => buf.iter().map(|b| format!("{b:02x}")).collect(),
        Err(_) => String::new(),
    }
}

/// DuckDB string literal. Tokens are hex and paths are ours, but quoting by
/// hand is how a path with an apostrophe becomes a syntax error at launch.
fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn first_line(s: &str) -> String {
    s.trim().lines().next().unwrap_or_default().to_string()
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use serde_json::Value;
    use tempfile::tempdir;

    use super::*;

    /// A command's payload starts with `kind` (the command) and `requested_by`.
    /// A field with either name is a second JSON key that wins the parse, so
    /// `/connect kind=postgres` once dispatched as `unknown command postgres`.
    #[test]
    fn no_command_field_shadows_the_command_itself() {
        for (name, .., fields) in COMMANDS {
            for (key, _) in *fields {
                assert!(!matches!(*key, "kind" | "requested_by"), "{name} writes a second {key}");
            }
        }
    }

    fn handshake<'a>(dir: &Path, token: &'a str) -> Handshake<'a> {
        Handshake {
            ok: true,
            url: Some("http://127.0.0.1:9497"),
            token: Some(token),
            pid: std::process::id(),
            config_dir: dir.display().to_string(),
            api: "quackapi",
            error: None,
            hint: None,
        }
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// The token is never readable by anyone else, not even for the moment
    /// between creating the file and chmod-ing it, and what was there before is
    /// replaced whole rather than truncated and rewritten.
    #[test]
    #[cfg(unix)]
    fn the_handshake_is_private_from_the_moment_it_exists() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("agent.json");
        fs::write(&path, "{\"ok\": false}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        write_handshake(dir.path(), handshake(dir.path(), "deadbeef")).unwrap();

        assert_eq!(mode_of(&path), 0o600, "agent.json is {:o}", mode_of(&path));
        let written: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["token"], "deadbeef");
        assert_eq!(written["ok"], true);
        // No temporary file survived the rename.
        let strays: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name != "agent.json")
            .collect();
        assert!(strays.is_empty(), "left behind {strays:?}");
    }

    /// Both ways of writing a token somewhere it should not go are errors the
    /// caller sees, rather than a handshake that quietly did not happen.
    #[test]
    #[cfg(unix)]
    fn a_handshake_that_cannot_be_written_safely_is_an_error() {
        let dir = tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere.json");
        fs::write(&elsewhere, "not a token").unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.path().join("agent.json")).unwrap();

        let error = write_handshake(dir.path(), handshake(dir.path(), "deadbeef")).unwrap_err();
        assert!(error.contains("symlink"), "{error}");
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "not a token");

        let missing = dir.path().join("no-such-directory");
        assert!(write_handshake(&missing, handshake(&missing, "deadbeef")).is_err());
    }

    /// Boots the whole control surface — routes, auth, queues, handshake — on a
    /// real quackapi build, in a config directory of its own.
    ///
    /// `QUACKPAD_TEST_QUACKAPI` names the artifact under test: a path to a
    /// `.duckdb_extension`, or `installed` for whatever `LOAD quackapi` finds.
    /// Unset, no artifact was asked for and there is nothing to boot. Set and
    /// unusable is a failure and not a skip: an unsigned build or one for
    /// another DuckDB is exactly the answer this test exists to give, and the
    /// app does not allow unsigned extensions to make it load anyway.
    #[test]
    #[ignore = "requires an explicitly selected live quackapi artifact"]
    fn the_agent_boots_its_routes_auth_and_queues_on_a_real_quackapi() {
        let artifact = std::env::var_os("QUACKPAD_TEST_QUACKAPI")
            .expect("set QUACKPAD_TEST_QUACKAPI to installed or an explicit extension path");
        let artifact = artifact.to_string_lossy().into_owned();
        let dir = tempdir().unwrap();
        let settings = Settings {
            quackapi_path: (artifact != "installed").then(|| artifact.clone()),
            agent_port: Some(std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port()),
            ..Settings::default()
        };
        let store = Store::open_with_config(&dir.path().join(STORE_FILE), crate::store_config(&settings).unwrap()).unwrap();

        let agent = start(dir.path(), &settings, &store)
            .unwrap_or_else(|e| panic!("quackapi {artifact} did not serve the agent interface: {e}"));
        let status = agent.status();
        assert!(status.ok && status.port.is_some());

        let path = dir.path().join("agent.json");
        let written: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let token = written["token"].as_str().expect("agent.json names a token").to_string();
        assert_eq!(written["url"].as_str(), status.url.as_deref());
        #[cfg(unix)]
        assert_eq!(mode_of(&path), 0o600);

        // Every declared route, both queues and the one auth scheme exist.
        // `>=` because quackapi is free to register routes of its own.
        let conn = agent.connection().unwrap();
        let count = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
        let declared = (READS.len() + COMMANDS.len()) as i64;
        assert!(count("SELECT count(*) FROM quackapi_routes()") >= declared);
        assert!(count("SELECT count(*) FROM quackapi_queues()") >= 2);
        assert!(count("SELECT count(*) FROM quackapi_auths()") >= 1);
        // Preparing a queue mutation must neither enqueue nor crash DuckDB's
        // constant folder. Each actual execution must produce exactly one job.
        let before = count("SELECT count(*) FROM quackapi_jobs");
        let mut enqueue = conn.prepare("SELECT quackapi_enqueue('quackpad_session', ?)").unwrap();
        assert_eq!(count("SELECT count(*) FROM quackapi_jobs"), before);
        let first: i64 = enqueue.query_row(["{}"], |row| row.get(0)).unwrap();
        let second: i64 = enqueue.query_row(["{}"], |row| row.get(0)).unwrap();
        assert_ne!(first, second);
        assert_eq!(count("SELECT count(*) FROM quackapi_jobs"), before + 2);

        // The proposals route is SQL that has to run, not just parse. Asking
        // through quackapi's own request path also proves the token works on a
        // route `check_auth` never touched.
        let ask = |path: &str, headers: String| {
            let sql = format!("SELECT status FROM quackapi_request('GET', '{path}'{headers})");
            conn.query_row(&sql, [], |row| row.get::<_, i32>(0)).unwrap()
        };
        let bearer = format!(", headers := MAP {{'Authorization': {}}}", lit(&format!("Bearer {token}")));
        assert_eq!(ask("/canvas/nothing-here/proposals", bearer.clone()), 200);
        assert_eq!(ask("/inbox", bearer.clone()), 200);
        assert_eq!(ask(&format!("/command/{first}"), bearer), 200);
        assert_eq!(ask("/canvas/nothing-here/proposals", String::new()), 401);
        assert_eq!(ask("/inbox", String::new()), 401);

        // A public capability reads exactly one pad without the bearer token,
        // cannot reach authenticated writes, and stops returning the pad as
        // soon as it is revoked.
        let shared = store.create_canvas(quackpad_core::store::NewCanvas {
            title: "Shared <pad>".into(), kind: quackpad_core::store::CanvasKind::Agent,
            file_path: None, sql: "SELECT '<private-other-pad>' AS value".into(), author: "test".into(),
        }).unwrap();
        let other = store.create_canvas(quackpad_core::store::NewCanvas {
            title: "Unrelated".into(), kind: quackpad_core::store::CanvasKind::Agent,
            file_path: None, sql: "SELECT 'must-not-leak'".into(), author: "test".into(),
        }).unwrap();
        let grant = store.share_pad(&shared.id, None, false).unwrap();
        let token = grant["token"].as_str().unwrap();
        let request = |path: &str| conn.query_row(
            &format!("SELECT status, content_type, decode(body), CAST(headers AS VARCHAR) FROM quackapi_request('GET', {})", lit(path)), [],
            |row| Ok((row.get::<_,i32>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?)),
        ).unwrap();
        let (status,content_type,body,headers)=request(&format!("/s/{token}/json"));
        assert_eq!(status,200); assert_eq!(content_type,"application/json");
        assert!(body.contains(&shared.id) && body.contains("private-other-pad"));
        assert!(!body.contains(&other.id) && !body.contains("must-not-leak"));
        assert!(headers.to_ascii_lowercase().contains("no-store"));
        let (_,html_type,html,_)=request(&format!("/s/{token}"));
        assert!(html_type.starts_with("text/html")); assert!(html.contains("&lt;pad&gt;") && html.contains("&lt;private-other-pad&gt;"));
        assert_eq!(request(&format!("/s/{token}/results")).2,"[]");
        store.revoke_share(token).unwrap();
        assert_eq!(request(&format!("/s/{token}/json")).2,"[]");
        assert_eq!(ask("/canvas/create",String::new()),401);
    }
}
