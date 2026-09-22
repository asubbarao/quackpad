//! Messages refer to immutable canvas text; they never execute that text.
use quackpad_core::store::{CanvasAcknowledgement, CanvasMessage, NewCanvasMessage, NewInstructionAcknowledgement};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};
use crate::AppState;

#[tauri::command]
pub fn canvas_messages(state: State<'_, AppState>, id: String) -> Result<Vec<CanvasMessage>, String> {
    state.store.as_ref().ok_or("canvas store unavailable")?.list_messages(&id).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn canvas_acknowledgements(state: State<'_, AppState>, id: String) -> Result<Vec<CanvasAcknowledgement>, String> {
    state.store.as_ref().ok_or("canvas store unavailable")?.list_acknowledgements(&id).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn canvas_send_message(app: AppHandle, id: String, revision: i64, content_hash: String,
    start_utf16: Option<u64>, end_utf16: Option<u64>, run_id: Option<String>, recipient: Option<String>, body: String,
) -> Result<CanvasMessage, String> {
    send(&app, NewCanvasMessage {canvas_id:id, revision, content_hash, start_utf16, end_utf16, run_id, recipient, body}, "human")
}

fn send(app: &AppHandle, new: NewCanvasMessage, actor: &str) -> Result<CanvasMessage, String> {
    let state = app.state::<AppState>();
    let message = state.store.as_ref().ok_or("canvas store unavailable")?.send_message(new, actor).map_err(|e| e.to_string())?;
    let _ = app.emit("canvas-changed", json!({"id":message.canvas_id}));
    Ok(message)
}

pub fn command(app: &AppHandle, kind: &str, body: &Value) -> Result<Value, String> {
    let raw = body.get("message").ok_or("message is required")?;
    let value = match raw { Value::String(text) => serde_json::from_str(text).map_err(|e| format!("invalid message JSON: {e}"))?, other => other.clone() };
    if kind == "message" {
        let new = serde_json::from_value(value).map_err(|e| format!("invalid message: {e}"))?;
        serde_json::to_value(send(app, new, "agent")?).map_err(|e| e.to_string())
    } else {
        let new: NewInstructionAcknowledgement = serde_json::from_value(value).map_err(|e| format!("invalid acknowledgement: {e}"))?;
        let state = app.state::<AppState>();
        let ack = state.store.as_ref().ok_or("canvas store unavailable")?.ack_instruction(new, "agent").map_err(|e| e.to_string())?;
        let _ = app.emit("canvas-changed", json!({"id":ack.canvas_id}));
        serde_json::to_value(ack).map_err(|e| e.to_string())
    }
}
