//! Read-only, on-demand conversation tail. The reader discovers providers itself.
use duckdb::{params, Config, Connection};
use sha2::{Digest, Sha256};
use serde_json::{json, Value};

use crate::AppState;

fn reader(state: &AppState) -> Result<Connection, String> {
    // An independent, short-lived read connection keeps a large transcript scan
    // off the editor workspace and its per-pad execution permits. It owns no data.
    const BUNDLED_SHA256: &str = "a8ef2d7d951ebe382d84368f2b457f329d31ae08874285c857716c41f8a8bbd2";
    let configured = state.settings().agent_data_path;
    let bundled = state.agent_data_bundled_path.as_ref().filter(|path| path.is_file());
    let name = configured.as_deref().or_else(|| bundled.and_then(|path| path.to_str()))
        .ok_or("The bundled agent_data reader is missing; agent sessions cannot be discovered")?;
    let mut config = Config::default().max_memory("512MiB").map_err(|e| e.to_string())?;
    if configured.is_none() && bundled.is_some() {
        let bytes = std::fs::read(name).map_err(|e| format!("Cannot read bundled agent_data: {e}"))?;
        let hash = format!("{:x}", Sha256::digest(&bytes));
        if hash != BUNDLED_SHA256 { return Err("Bundled agent_data hash mismatch".into()); }
        config = config.allow_unsigned_extensions().map_err(|e| e.to_string())?;
    } else if configured.is_some() && cfg!(debug_assertions)
        && std::env::var("QUACKPAD_ALLOW_UNSIGNED_EXTENSIONS").as_deref() == Ok("1") {
        config = config.allow_unsigned_extensions().map_err(|e| e.to_string())?;
    }
    let con = Connection::open_in_memory_with_flags(config).map_err(|e| e.to_string())?;
    con.execute_batch(&format!("LOAD {}", quackpad_core::source::sql_string(name)))
        .map_err(|e| format!("Agent sessions need agent_data: {e}"))?;
    Ok(con)
}

pub fn list(state: &AppState, offset: i64) -> Result<Value, String> {
    let con = reader(state)?;
    let mut stmt = con.prepare(
        "SELECT source, session_id, max(timestamp) AS updated_at, \
         first(project_path ORDER BY timestamp DESC) FILTER (WHERE project_path <> '') AS project_path, \
         count(*) AS event_count, \
         first(left(message_content, 160) ORDER BY timestamp DESC) \
             FILTER (WHERE message_role = 'user' AND length(trim(coalesce(message_content, ''))) > 24 \
               AND NOT starts_with(message_content, '# AGENTS.md') \
               AND NOT starts_with(message_content, '<recommended_plugins>') \
               AND NOT starts_with(message_content, '<local-command-caveat>') \
               AND NOT starts_with(message_content, '<image') \
               AND NOT starts_with(message_content, '<turn_aborted>')) AS latest_request \
         FROM read_conversations() \
         WHERE session_id <> '' AND timestamp IS NOT NULL AND NOT is_agent \
         GROUP BY source, session_id ORDER BY updated_at DESC LIMIT 50 OFFSET ?")
        .map_err(|e| e.to_string())?;
    let rows = stmt.query_map(params![offset.max(0)], |row| Ok(json!({
        "source": row.get::<_, String>(0)?,
        "session_id": row.get::<_, String>(1)?,
        "updated_at": row.get::<_, String>(2)?,
        "project_path": row.get::<_, Option<String>>(3)?,
        "event_count": row.get::<_, i64>(4)?,
        "latest_request": row.get::<_, Option<String>>(5)?,
    }))).map_err(|e| e.to_string())?;
    rows.collect::<duckdb::Result<Vec<_>>>().map(Value::Array).map_err(|e| e.to_string())
}

pub fn messages(state: &AppState, source: &str, session_id: &str, offset: i64) -> Result<Value, String> {
    if source.is_empty() || session_id.is_empty() { return Err("source and session_id required".into()); }
    let con = reader(state)?;
    let mut stmt = con.prepare(
        "SELECT timestamp, message_role, message_type, message_content, tool_name, tool_input, \
         tool_use_id, file_name, line_number, project_path \
         FROM read_conversations() WHERE source = ? AND session_id = ? \
         AND (message_content IS NOT NULL OR tool_name IS NOT NULL OR message_role = 'tool') \
         ORDER BY timestamp DESC NULLS LAST, file_name DESC, line_number DESC \
         LIMIT 101 OFFSET ?")
        .map_err(|e| e.to_string())?;
    let rows = stmt.query_map(params![source, session_id, offset.max(0)], |row| Ok(json!({
        "timestamp": row.get::<_, Option<String>>(0)?,
        "role": row.get::<_, Option<String>>(1)?,
        "type": row.get::<_, String>(2)?,
        "content": row.get::<_, Option<String>>(3)?,
        "tool_name": row.get::<_, Option<String>>(4)?,
        "tool_input": row.get::<_, Option<String>>(5)?,
        "tool_use_id": row.get::<_, Option<String>>(6)?,
        "file_name": row.get::<_, String>(7)?,
        "line_number": row.get::<_, i64>(8)?,
        "project_path": row.get::<_, String>(9)?,
    }))).map_err(|e| e.to_string())?;
    let mut items = rows.collect::<duckdb::Result<Vec<_>>>().map_err(|e| e.to_string())?;
    let has_earlier = items.len() > 100;
    items.truncate(100);
    items.reverse();
    Ok(json!({"items": items, "has_earlier": has_earlier, "offset": offset.max(0)}))
}
