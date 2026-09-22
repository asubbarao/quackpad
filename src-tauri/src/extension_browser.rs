//! Extension reference for the selected pad target. Reads only; never LOADs an extension.
use serde_json::{json, Value};
use quackpad_core::{engine::Engine, source::{string_rows, sql_string, Target}};
use crate::AppState;

pub fn detail(state: &AppState, pad_id: &str, extension: &str) -> Result<Value, String> {
    if extension.is_empty() || !extension.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("Choose an extension from the indexed list".into());
    }
    let engine = Engine::from_connection(state.workspace.connection()?);
    let target = if pad_id.is_empty() { Target::Local } else {
        let store = state.store.as_ref().ok_or("pad store unavailable")?;
        let pad = store.pad_state(pad_id).map_err(|e| e.to_string())?;
        crate::resolve_target(&engine, &pad.target)?
    };
    let conn = engine.connection();
    let mut warnings = Vec::<String>::new();
    let status_sql = format!("SELECT extension_name, CAST(installed AS VARCHAR), CAST(loaded AS VARCHAR), coalesce(installed_from, '') FROM duckdb_extensions() WHERE extension_name = {}", sql_string(extension));
    let status = match string_rows(conn, &target, &status_sql) {
        Ok(rows) => rows.first().map(|row| json!({
            "installed": row.get(1).and_then(|x| x.as_deref()) == Some("true"),
            "loaded": row.get(2).and_then(|x| x.as_deref()) == Some("true"),
            "installed_from": row.get(3).and_then(|x| x.as_deref()),
        })),
        Err(error) => { warnings.push(format!("Cannot inspect installed/loaded state: {error}")); None }
    };
    let metadata_sql = format!("SELECT coalesce(version,''), coalesce(description,''), coalesce(gh_repo,''), coalesce(gh_ref,''), CAST(fetched_at AS VARCHAR) FROM ext_catalog WHERE extension_name = {} LIMIT 1", sql_string(extension));
    let mut metadata = match string_rows(conn, &target, &metadata_sql) {
        Ok(rows) => rows.first().map(|row| json!({
            "version": row.first().and_then(|x| x.as_deref()),
            "description": row.get(1).and_then(|x| x.as_deref()),
            "source": row.get(2).and_then(|x| x.as_deref()),
            "ref": row.get(3).and_then(|x| x.as_deref()),
            "fetched_at": row.get(4).and_then(|x| x.as_deref()),
        })),
        Err(error) => { warnings.push(format!("ext_catalog is unavailable on {}: {error}", target.label())); None }
    };
    let docs_sql = format!("SELECT element_type, left(content, 4000), coalesce(version,''), coalesce(gh_repo,'') FROM ext_catalog_clean WHERE extension_name = {} AND element_type IN ('paragraph','code') ORDER BY block_order LIMIT 12", sql_string(extension));
    let mut docs = match string_rows(conn, &target, &docs_sql) {
        Ok(rows) => rows.iter().map(|row| json!({
            "kind": row.first().and_then(|x| x.as_deref()),
            "content": row.get(1).and_then(|x| x.as_deref()),
            "version": row.get(2).and_then(|x| x.as_deref()),
            "source": row.get(3).and_then(|x| x.as_deref()),
        })).collect::<Vec<_>>(),
        Err(error) => { warnings.push(format!("ext_catalog_clean is unavailable on {}: {error}", target.label())); Vec::new() }
    };
    let cache = state.path(&format!("extension-reference-{}.json", extension));
    if (metadata.is_none() || docs.is_empty()) && cache.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&cache) {
            if let Ok(saved) = serde_json::from_str::<Value>(&raw) {
                if metadata.is_none() { metadata = saved.get("metadata").cloned().filter(|v| !v.is_null()); }
                if docs.is_empty() {
                    docs = saved.get("docs").and_then(Value::as_array).cloned().unwrap_or_default();
                }
                warnings.push("Using cached extension documentation; check its source, version and fetch time.".into());
            }
        }
    }
    if metadata.is_some() && !docs.is_empty() {
        let payload = json!({"metadata": metadata, "docs": docs});
        if let Ok(raw) = serde_json::to_vec(&payload) { let _ = std::fs::write(cache, raw); }
    }
    Ok(json!({"extension": extension, "target": target.label(), "status": status,
        "metadata": metadata, "docs": docs, "warnings": warnings}))
}
