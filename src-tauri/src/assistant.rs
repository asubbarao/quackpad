//! Local SQL repair through Ollama and quackapi's pooled outbound HTTP client.
//!
//! The model response is an untrusted edit suggestion. This module neither
//! executes it nor turns it into an approval. Calls run on a connection cloned
//! from the app-owned control database, away from the editor SQL thread.

use std::collections::{HashMap, HashSet};

use duckdb::{params, Connection};
use quackpad_core::catalog::FunctionInfo;
use quackpad_core::source::{sql_string, string_rows};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::AppState;

const HTTP_TIMEOUT_SECONDS: i64 = 60;
const MAX_CONTEXT_CHARS: usize = 4_000;
const MAX_DIAGNOSTICS: usize = 12;
const MAX_DIAGNOSTIC_CHARS: usize = 500;

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS assistant_calls (
    id UUID PRIMARY KEY,
    canvas_id VARCHAR,
    revision BIGINT,
    provider VARCHAR NOT NULL,
    model VARCHAR NOT NULL,
    url VARCHAR NOT NULL,
    request_json VARCHAR NOT NULL,
    http_status INTEGER,
    http_reason VARCHAR,
    response_body VARCHAR,
    response_headers VARCHAR,
    http_error VARCHAR,
    reused_connection BOOLEAN,
    call_error VARCHAR,
    parse_error VARCHAR,
    repaired_sql VARCHAR,
    created_at TIMESTAMPTZ NOT NULL
);
";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepairSqlRequest {
    pub sql: String,
    pub before: Option<String>,
    pub diagnostics: Vec<String>,
    pub canvas_id: Option<String>,
    pub revision: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grounding: Option<AssistantGrounding>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct AssistantGrounding {
    target: String,
    duckdb_version: String,
    functions: Vec<GroundedFunction>,
    extension_docs: Vec<ExtensionDoc>,
    warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GroundedFunction {
    signature: String,
    description: Option<String>,
    examples: Vec<String>,
    extension: Option<String>,
    documented: bool,
    installed: bool,
    loaded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExtensionDoc {
    extension: String,
    version: Option<String>,
    source: String,
    content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HttpResult {
    status: i32,
    reason: String,
    body: String,
    headers: String,
    error: Option<String>,
    reused_connection: bool,
}

#[derive(Debug)]
struct CallRecord<'a> {
    request: &'a RepairSqlRequest,
    model: &'a str,
    url: &'a str,
    request_json: &'a str,
    http: Option<&'a HttpResult>,
    call_error: Option<&'a str>,
    parse_error: Option<&'a str>,
    repaired_sql: Option<&'a str>,
}

/// Creates the durable raw-call ledger in the app-owned store. Safe to invoke
/// at agent startup and again lazily before a repair.
pub fn init(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(SCHEMA_SQL)
        .map_err(|error| format!("could not initialize assistant call history: {error}"))
}

#[tauri::command]
pub async fn repair_sql(app: AppHandle, mut request: RepairSqlRequest) -> Result<String, String> {
    validate_request(&request)?;
    let (base_url, model, conn) = {
        let state = app.state::<AppState>();
        let settings = state.settings();
        request.grounding = Some(grounding_for(&state, &request));
        let conn = state
            .agent
            .as_ref()
            .ok_or_else(|| {
                let detail = state
                    .agent_status
                    .error
                    .as_deref()
                    .unwrap_or("the app-owned quackapi control surface is unavailable");
                format!("Local SQL repair is unavailable: {detail}")
            })?
            .connection()?;
        (settings.ollama_url, settings.ollama_model, conn)
    };
    let url = ollama_generate_url(&base_url)?;
    if model.trim().is_empty() {
        return Err("Ollama model must not be empty".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        repair_with_connection(conn, &url, &model, request)
    })
    .await
    .map_err(|error| format!("local repair task failed: {error}"))?
}

fn grounding_for(state: &AppState, request: &RepairSqlRequest) -> AssistantGrounding {
    let mut result = AssistantGrounding::default();
    let Some(canvas_id) = request.canvas_id.as_deref() else {
        result.warnings.push("No saved pad was selected; loaded-capability grounding is unavailable.".into());
        return result;
    };
    let Some(store) = state.store.as_ref() else {
        result.warnings.push("The pad store is unavailable.".into());
        return result;
    };
    let pad = match store.pad_state(canvas_id) {
        Ok(pad) => pad,
        Err(error) => { result.warnings.push(error.to_string()); return result; }
    };
    let session = match state.workspace.session(&pad.session_group) {
        Ok(session) => session,
        Err(error) => { result.warnings.push(error); return result; }
    };
    let engine = session.engine.lock().unwrap();
    let target = match crate::resolve_target(&engine, &pad.target) {
        Ok(target) => target,
        Err(error) => { result.warnings.push(error); return result; }
    };
    result.target = target.label();
    result.duckdb_version = engine.connection().query_row(
        "SELECT library_version FROM pragma_version()", [], |row| row.get(0),
    ).unwrap_or_default();

    let index_path = state.path(&format!("extension-index-{}.json", quackpad_core::ext_index::duckdb_version()));
    let index = std::fs::read_to_string(index_path).ok()
        .and_then(|raw| serde_json::from_str::<quackpad_core::ext_index::ExtIndex>(&raw).ok());
    if index.is_none() {
        result.warnings.push("The extension function index is unavailable; indexed-but-unloaded functions are omitted.".into());
    }
    let mut indexed_extension = HashMap::<String,String>::new();
    if let Some(index) = &index {
        for function in &index.functions {
            if let Some(extension) = &function.extension {
                indexed_extension.entry(function.name.to_ascii_lowercase()).or_insert_with(|| extension.clone());
            }
        }
    }
    let capability_rows = string_rows(engine.connection(), &target,
        "SELECT extension_name, CAST(installed AS VARCHAR), CAST(loaded AS VARCHAR) FROM duckdb_extensions()")
        .unwrap_or_default();
    let capabilities: HashMap<String,(bool,bool)> = capability_rows.into_iter().filter_map(|row| Some((
        row.first()?.clone()?,
        (row.get(1)?.as_deref()==Some("true"), row.get(2)?.as_deref()==Some("true")),
    ))).collect();
    let needle = format!("{} {}", request.sql, request.diagnostics.join(" ")).to_ascii_lowercase();
    let words: HashSet<&str> = needle.split(|c:char|!(c.is_ascii_alphanumeric()||c=='_')).filter(|word|!word.is_empty()).collect();
    let catalog = quackpad_core::read_catalog(engine.connection(), &target);
    let mut functions = catalog.functions;
    if let Some(index) = &index { functions.extend(index.functions.clone()); }
    let mut seen = HashSet::new();
    for function in functions {
        let signature_key=format!("{}|{}|{}|{}",function.name,function.kind,function.param_types.join(","),function.varargs.as_deref().unwrap_or(""));
        if !words.contains(function.name.to_ascii_lowercase().as_str()) || !seen.insert(signature_key) { continue; }
        let extension = function.extension.clone().or_else(|| indexed_extension.get(&function.name.to_ascii_lowercase()).cloned());
        let (installed,loaded) = extension.as_ref().and_then(|name| capabilities.get(name)).copied().unwrap_or((extension.is_none(),extension.is_none()));
        result.functions.push(grounded_function(function,extension,installed,loaded));
    }
    let extensions: Vec<String> = result.functions.iter().filter_map(|f|f.extension.clone()).collect::<HashSet<_>>().into_iter().collect();
    if extensions.is_empty() {
        result.warnings.push("No extension-specific function in the selected SQL matched the cached function index.".into());
        return result;
    }
    let names=extensions.iter().map(|name|sql_string(name)).collect::<Vec<_>>().join(",");
    let docs_sql=format!("SELECT extension_name, coalesce(version, ''), coalesce(gh_repo, ''), content FROM ext_catalog_clean WHERE extension_name IN ({names}) AND element_type IN ('code','paragraph') ORDER BY extension_name, block_order LIMIT 24");
    match string_rows(engine.connection(),&target,&docs_sql) {
        Ok(rows) => {
            result.extension_docs=rows.into_iter().filter_map(|row|Some(ExtensionDoc{
                extension:row.first()?.clone()?, version:row.get(1)?.clone().filter(|v|!v.is_empty()),
                source:row.get(2)?.clone().filter(|v|!v.is_empty()).unwrap_or_else(||"ext_catalog_clean".into()),
                content:prefix_chars(row.get(3)?.as_deref()?,800),
            })).collect();
            if !result.extension_docs.is_empty() { cache_grounding(state,&result); }
        }
        Err(error) => {
            result.warnings.push(format!("ext_catalog_clean is unavailable on target {}: {error}",result.target));
            if let Some(cached)=read_cached_grounding(state,&extensions) {
                result.extension_docs=cached.extension_docs;
                result.warnings.push("Using cached extension documentation; its version and source are included below.".into());
            }
        }
    }
    result
}

fn grounded_function(function:FunctionInfo,extension:Option<String>,installed:bool,loaded:bool)->GroundedFunction {
    let params=function.params.iter().zip(function.param_types.iter()).map(|(name,ty)|format!("{name} {ty}")).collect::<Vec<_>>().join(", ");
    GroundedFunction{signature:format!("{}({}) -> {}",function.name,params,function.return_type.unwrap_or_else(||"TABLE".into())),
        documented:function.description.is_some() || !function.examples.is_empty(),description:function.description,
        examples:function.examples,extension,installed,loaded}
}

fn cache_grounding(state:&AppState,grounding:&AssistantGrounding) {
    let path=state.path("extension-assistance-v1.json"); let tmp=state.path("extension-assistance-v1.json.tmp");
    if let Ok(raw)=serde_json::to_vec_pretty(grounding) {
        if std::fs::write(&tmp,raw).is_ok(){let _=std::fs::rename(tmp,path);}
    }
}
fn read_cached_grounding(state:&AppState,extensions:&[String])->Option<AssistantGrounding>{
    let raw=std::fs::read(state.path("extension-assistance-v1.json")).ok()?;
    let mut cached:AssistantGrounding=serde_json::from_slice(&raw).ok()?;
    cached.extension_docs.retain(|doc|extensions.contains(&doc.extension));
    (!cached.extension_docs.is_empty()).then_some(cached)
}

fn repair_with_connection(
    conn: Connection,
    url: &str,
    model: &str,
    request: RepairSqlRequest,
) -> Result<String, String> {
    init(&conn)?;
    conn.execute_batch(&format!(
        "SET GLOBAL http_timeout = {HTTP_TIMEOUT_SECONDS}; SET GLOBAL http_retries = 0;"
    ))
    .map_err(|error| format!("could not set the Ollama request timeout: {error}"))?;

    let outbound = build_ollama_request(model, &request)?;
    let request_json = serde_json::to_string(&outbound)
        .map_err(|error| format!("could not encode the Ollama request: {error}"))?;
    let http = match post_json(&conn, url, &request_json) {
        Ok(http) => http,
        Err(error) => {
            let record = CallRecord {
                request: &request,
                model,
                url,
                request_json: &request_json,
                http: None,
                call_error: Some(&error),
                parse_error: None,
                repaired_sql: None,
            };
            return Err(with_recording_result(&conn, record, &error));
        }
    };

    let parsed = parse_ollama_result(&http);
    let (parse_error, repaired_sql) = match &parsed {
        Ok(sql) => (None, Some(sql.as_str())),
        Err(error) => (Some(error.as_str()), None),
    };
    let record = CallRecord {
        request: &request,
        model,
        url,
        request_json: &request_json,
        http: Some(&http),
        call_error: None,
        parse_error,
        repaired_sql,
    };
    record_call(&conn, record)?;
    parsed
}

fn post_json(conn: &Connection, url: &str, body: &str) -> Result<HttpResult, String> {
    conn.query_row(
        "WITH response AS MATERIALIZED (
             SELECT quackapi_post(?, ?, 'application/json') AS value
         )
         SELECT (value).status, (value).reason, (value).body,
                CAST((value).headers AS VARCHAR), (value).error,
                (value).reused_connection
         FROM response",
        params![url, body],
        |row| {
            Ok(HttpResult {
                status: row.get(0)?,
                reason: row.get(1)?,
                body: row.get(2)?,
                headers: row.get(3)?,
                error: row.get(4)?,
                reused_connection: row.get(5)?,
            })
        },
    )
    .map_err(|error| format!("quackapi_post to Ollama failed: {error}"))
}

fn record_call(conn: &Connection, record: CallRecord<'_>) -> Result<(), String> {
    conn.execute(
        "INSERT INTO assistant_calls
         (id, canvas_id, revision, provider, model, url, request_json,
          http_status, http_reason, response_body, response_headers, http_error,
          reused_connection, call_error, parse_error, repaired_sql, created_at)
         VALUES (uuid(), ?, ?, 'ollama', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, current_timestamp)",
        params![
            record.request.canvas_id,
            record.request.revision,
            record.model,
            record.url,
            record.request_json,
            record.http.map(|http| http.status),
            record.http.map(|http| http.reason.as_str()),
            record.http.map(|http| http.body.as_str()),
            record.http.map(|http| http.headers.as_str()),
            record.http.and_then(|http| http.error.as_deref()),
            record.http.map(|http| http.reused_connection),
            record.call_error,
            record.parse_error,
            record.repaired_sql,
        ],
    )
    .map(|_| ())
    .map_err(|error| format!("could not preserve the Ollama call in assistant_calls: {error}"))
}

fn with_recording_result(conn: &Connection, record: CallRecord<'_>, error: &str) -> String {
    match record_call(conn, record) {
        Ok(()) => error.to_string(),
        Err(record_error) => format!("{error}; {record_error}"),
    }
}

fn build_ollama_request(model: &str, request: &RepairSqlRequest) -> Result<Value, String> {
    validate_request(request)?;
    let before = request
        .before
        .as_deref()
        .map(|value| suffix_chars(value, MAX_CONTEXT_CHARS))
        .unwrap_or_default();
    let diagnostics = request
        .diagnostics
        .iter()
        .take(MAX_DIAGNOSTICS)
        .map(|value| prefix_chars(value, MAX_DIAGNOSTIC_CHARS))
        .collect::<Vec<_>>();
    let prompt = format!(
        "Repair the SQL in <selection>. Return only the JSON object required by the schema. \
         Preserve the user's intent and change only what is necessary. Do not execute SQL.\n\
         <preceding_context>\n{before}\n</preceding_context>\n\
         <diagnostics>\n{}\n</diagnostics>\n\
         <capabilities>\n{}\n</capabilities>\n\
         <selection>\n{}\n</selection>",
        diagnostics.join("\n"),
        serde_json::to_string_pretty(&request.grounding.clone().unwrap_or_else(|| AssistantGrounding{warnings:vec!["Capability grounding was not collected.".into()],..Default::default()})).unwrap_or_default(),
        request.sql,
    );
    Ok(json!({
        "model": model,
        "prompt": prompt,
        "stream": false,
        "format": {
            "type": "object",
            "properties": {"sql": {"type": "string"}},
            "required": ["sql"],
            "additionalProperties": false
        },
        "options": {"temperature": 0}
    }))
}

fn parse_ollama_result(http: &HttpResult) -> Result<String, String> {
    if let Some(error) = http.error.as_deref() {
        return Err(format!("Ollama request failed: {error}"));
    }
    if !(200..300).contains(&http.status) {
        return Err(format!(
            "Ollama returned HTTP {} {}: {}",
            http.status,
            http.reason,
            bounded_error_body(&http.body)
        ));
    }
    let envelope: Value = serde_json::from_str(&http.body)
        .map_err(|error| format!("Ollama returned invalid JSON: {error}"))?;
    if let Some(error) = envelope.get("error").and_then(Value::as_str) {
        return Err(format!("Ollama returned an error: {error}"));
    }
    let response = envelope
        .get("response")
        .and_then(Value::as_str)
        .ok_or_else(|| "Ollama response is missing the structured response string".to_string())?;
    let structured: Value = serde_json::from_str(response)
        .map_err(|error| format!("Ollama structured response is invalid JSON: {error}"))?;
    let object = structured
        .as_object()
        .ok_or_else(|| "Ollama structured response must be a JSON object".to_string())?;
    if object.len() != 1 || !object.contains_key("sql") {
        return Err("Ollama structured response must contain only the sql field".into());
    }
    let sql = object
        .get("sql")
        .and_then(Value::as_str)
        .ok_or_else(|| "Ollama structured response sql field must be a string".to_string())?;
    validate_repaired_sql(sql)?;
    Ok(sql.to_string())
}

fn validate_request(request: &RepairSqlRequest) -> Result<(), String> {
    if request.sql.trim().is_empty() {
        return Err("SQL repair target must not be empty".into());
    }
    if request.revision.is_some_and(|revision| revision < 1) {
        return Err("canvas revision must be positive".into());
    }
    Ok(())
}

fn validate_repaired_sql(sql: &str) -> Result<(), String> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err("Ollama returned an empty SQL repair".into());
    }
    if trimmed.contains("```") || trimmed.contains('\0') {
        return Err("Ollama returned prose or a fenced block instead of plain SQL".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("sql:")
        || lower.starts_with("here is")
        || lower.starts_with("here's")
        || lower.starts_with("sure,")
    {
        return Err("Ollama returned prose instead of plain SQL".into());
    }
    Ok(())
}

fn ollama_generate_url(base: &str) -> Result<String, String> {
    if base != base.trim() || base.contains('?') || base.contains('#') || base.contains('@') {
        return Err(
            "Ollama URL must be a loopback HTTP origin without credentials, query, or fragment"
                .into(),
        );
    }
    let authority = base
        .strip_prefix("http://")
        .ok_or_else(|| "Ollama URL must use http:// on loopback".to_string())?
        .strip_suffix('/')
        .unwrap_or_else(|| base.strip_prefix("http://").expect("prefix checked"));
    if authority.contains('/') {
        return Err("Ollama URL must be an origin without a path".into());
    }
    let port = if let Some(port) = authority.strip_prefix("127.0.0.1:") {
        port
    } else if authority.len() >= "localhost:".len()
        && authority[.."localhost:".len()].eq_ignore_ascii_case("localhost:")
    {
        &authority["localhost:".len()..]
    } else if let Some(port) = authority.strip_prefix("[::1]:") {
        port
    } else {
        return Err("Ollama URL host must be localhost, 127.0.0.1, or [::1]".into());
    };
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| "Ollama URL must include an explicit nonzero port".to_string())?;
    let host = if authority.starts_with("127.0.0.1:") {
        "127.0.0.1"
    } else if authority.starts_with('[') {
        "[::1]"
    } else {
        "localhost"
    };
    Ok(format!("http://{host}:{port}/api/generate"))
}

fn suffix_chars(value: &str, limit: usize) -> String {
    let mut chars = value.chars().rev().take(limit).collect::<Vec<_>>();
    chars.reverse();
    chars.into_iter().collect()
}

fn prefix_chars(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

fn bounded_error_body(body: &str) -> String {
    prefix_chars(body, 500)
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::TcpListener;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    fn request() -> RepairSqlRequest {
        RepairSqlRequest {
            sql: "SELEC 1".into(),
            before: Some("select 'context';".into()),
            diagnostics: vec!["Parser Error: syntax error near SELEC".into()],
            canvas_id: Some("canvas-1".into()),
            revision: Some(2),
            grounding: None,
        }
    }

    #[test]
    fn accepts_only_explicit_loopback_origins() {
        assert_eq!(
            ollama_generate_url("http://127.0.0.1:11434").unwrap(),
            "http://127.0.0.1:11434/api/generate"
        );
        assert_eq!(
            ollama_generate_url("http://LOCALHOST:8080/").unwrap(),
            "http://localhost:8080/api/generate"
        );
        assert!(ollama_generate_url("http://localhost").is_err());
        assert!(ollama_generate_url("http://user@localhost:11434").is_err());
        assert!(ollama_generate_url("http://127.0.0.1:11434/path").is_err());
        assert!(ollama_generate_url("https://127.0.0.1:11434").is_err());
        assert!(ollama_generate_url("http://0.0.0.0:11434").is_err());
    }

    #[test]
    fn outbound_request_is_nonstreaming_schema_constrained_and_exact() {
        let mut request = request();
        request.grounding=Some(AssistantGrounding{
            target:"local".into(),duckdb_version:"v1.5.5".into(),warnings:vec![],
            functions:vec![GroundedFunction{signature:"st_area(geom GEOMETRY) -> DOUBLE".into(),
                description:Some("Area of a geometry".into()),examples:vec!["SELECT st_area(geom)".into()],
                extension:Some("spatial".into()),documented:true,installed:true,loaded:false}],
            extension_docs:vec![ExtensionDoc{extension:"spatial".into(),version:Some("1.5.5".into()),source:"duckdb/duckdb-spatial".into(),content:"SELECT st_area(geom)".into()}],
        });
        let body = build_ollama_request("qwen2.5-coder:1.5b", &request).unwrap();
        assert_eq!(body["stream"], false);
        assert_eq!(body["options"]["temperature"], 0);
        assert_eq!(body["format"]["additionalProperties"], false);
        let prompt = body["prompt"].as_str().unwrap();
        assert!(prompt.contains("<selection>\nSELEC 1\n</selection>"));
        assert!(prompt.contains("Parser Error"));
        assert!(prompt.contains("st_area(geom GEOMETRY) -> DOUBLE"));
        assert!(prompt.contains("\"loaded\": false"));
        assert!(prompt.contains("duckdb/duckdb-spatial"));
    }

    #[test]
    fn strict_response_parser_rejects_fences_prose_and_extra_fields() {
        let good = HttpResult {
            status: 200,
            reason: "OK".into(),
            body: json!({"response": "{\"sql\":\"SELECT 1\"}"}).to_string(),
            headers: "{}".into(),
            error: None,
            reused_connection: false,
        };
        assert_eq!(parse_ollama_result(&good).unwrap(), "SELECT 1");
        for response in [
            "{\"sql\":\"```sql\\nSELECT 1\\n```\"}",
            "{\"sql\":\"Here is the SQL: SELECT 1\"}",
            "{\"sql\":\"SELECT 1\",\"note\":\"fixed\"}",
            "{\"sql\":\"\"}",
        ] {
            let mut invalid = good.clone();
            invalid.body = json!({"response": response}).to_string();
            assert!(
                parse_ollama_result(&invalid).is_err(),
                "accepted {response}"
            );
        }
    }

    #[test]
    fn prompt_context_and_diagnostics_are_bounded_without_truncating_sql() {
        let sql = "x".repeat(MAX_CONTEXT_CHARS + 500);
        let request = RepairSqlRequest {
            sql: sql.clone(),
            before: Some("b".repeat(MAX_CONTEXT_CHARS + 500)),
            diagnostics: (0..MAX_DIAGNOSTICS + 5)
                .map(|_| "d".repeat(MAX_DIAGNOSTIC_CHARS + 50))
                .collect(),
            canvas_id: None,
            revision: None,
            grounding: None,
        };
        let body = build_ollama_request("model", &request).unwrap();
        let prompt = body["prompt"].as_str().unwrap();
        assert!(prompt.contains(&format!("<selection>\n{sql}\n</selection>")));
        assert_eq!(
            prompt.matches(&"d".repeat(MAX_DIAGNOSTIC_CHARS)).count(),
            MAX_DIAGNOSTICS
        );
        assert!(!prompt.contains(&"b".repeat(MAX_CONTEXT_CHARS + 1)));
    }

    #[test]
    fn raw_http_and_parse_failure_are_persisted() {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();
        init(&conn).unwrap();
        let request = request();
        let http = HttpResult {
            status: 200,
            reason: "OK".into(),
            body: "{\"response\":\"not-json\"}".into(),
            headers: "{'content-type': application/json}".into(),
            error: None,
            reused_connection: true,
        };
        record_call(
            &conn,
            CallRecord {
                request: &request,
                model: "model",
                url: "http://127.0.0.1:11434/api/generate",
                request_json: "{\"raw\":true}",
                http: Some(&http),
                call_error: None,
                parse_error: Some("structured response is invalid"),
                repaired_sql: None,
            },
        )
        .unwrap();
        let stored: (String, String, String, bool) = conn
            .query_row(
                "SELECT request_json, response_body, parse_error, reused_connection
                 FROM assistant_calls",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(stored.0, "{\"raw\":true}");
        assert_eq!(stored.1, http.body);
        assert_eq!(stored.2, "structured response is invalid");
        assert!(stored.3);
    }

    #[test]
    #[ignore = "requires explicit QUACKAPI_EXTENSION_PATH and a live local Ollama"]
    fn live_quackapi_ollama_repair_records_the_raw_envelope() {
        let artifact = std::env::var("QUACKAPI_EXTENSION_PATH")
            .expect("set QUACKAPI_EXTENSION_PATH to the matching quackapi artifact");
        let url = ollama_generate_url(
            &std::env::var("OLLAMA_URL").unwrap_or_else(|_| "http://127.0.0.1:11434".into()),
        )
        .unwrap();
        let model = std::env::var("OLLAMA_MODEL").unwrap_or_else(|_| "qwen2.5-coder:1.5b".into());
        let conn = Connection::open_in_memory_with_flags(
            duckdb::Config::default()
                .allow_unsigned_extensions()
                .unwrap(),
        )
        .unwrap();
        conn.execute_batch("LOAD curl_httpfs").unwrap();
        conn.execute_batch(&format!("LOAD {}", sql_literal(&artifact)))
            .unwrap();
        let repaired = repair_with_connection(conn, &url, &model, request()).unwrap();
        assert!(!repaired.trim().is_empty());
    }

    #[test]
    #[ignore = "requires explicit QUACKAPI_EXTENSION_PATH"]
    fn live_quackapi_timeout_setting_is_seconds_and_bounds_a_stalled_provider() {
        let artifact = std::env::var("QUACKAPI_EXTENSION_PATH")
            .expect("set QUACKAPI_EXTENSION_PATH to the matching quackapi artifact");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let fixture = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request);
            thread::sleep(Duration::from_secs(2));
        });

        let conn = Connection::open_in_memory_with_flags(
            duckdb::Config::default()
                .allow_unsigned_extensions()
                .unwrap(),
        )
        .unwrap();
        conn.execute_batch("LOAD curl_httpfs").unwrap();
        conn.execute_batch(&format!("LOAD {}", sql_literal(&artifact)))
            .unwrap();
        conn.execute_batch("SET GLOBAL http_timeout = 1; SET GLOBAL http_retries = 0")
            .unwrap();
        let started = Instant::now();
        let result = post_json(&conn, &format!("http://{address}/api/generate"), "{}");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(1_800),
            "1s setting did not bound the request: {elapsed:?}"
        );
        match result {
            Ok(http) => assert!(
                http.error.is_some(),
                "stalled request unexpectedly succeeded"
            ),
            Err(error) => assert!(error.to_ascii_lowercase().contains("timeout")),
        }
        fixture.join().unwrap();
    }

    fn sql_literal(value: &str) -> String {
        format!("'{}'", value.replace('\'', "''"))
    }
}
