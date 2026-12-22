//! UI and authenticated agent contracts share one implementation.
use std::{path::{Path,PathBuf},io::Write};
use serde_json::{json,Value};
use tauri::{AppHandle,Manager,Emitter};
use quackpad_core::{Store,CanvasKind,NewCanvas};
use crate::{AppState,bridge::{self,as_str},canvas};

#[tauri::command]
pub async fn pad_action(app:AppHandle,request:Value)->Result<Value,String> {
    tauri::async_runtime::spawn_blocking(move||perform(&app,request)).await.map_err(|e|e.to_string())?
}

pub fn perform(app:&AppHandle, request:Value)->Result<Value,String> {
    perform_as(app, request, "human")
}

pub fn perform_as(app:&AppHandle, request:Value, actor:&str)->Result<Value,String> {
    let request=if let Some(raw)=request.as_str(){serde_json::from_str(raw).map_err(|e|format!("request: {e}"))?}else{request};
    let state=app.state::<AppState>(); let store=state.store.as_ref().ok_or("pad store unavailable")?;
    let id=request.get("id").and_then(Value::as_str).unwrap_or("");
    let action=as_str(&request,"action")?;
    let result=match action {
        "show"=>show_pad(app,&state,&request,actor)?,
        "resolve"=>{
            let reference=as_str(&request,"reference")?;
            let mut pad=store.resolve_pad(reference).map_err(|e|e.to_string())?;
            // Public read capabilities retain their deliberately narrow payload.
            if !reference.contains("/s/") {
                let id=pad["id"].as_str().or_else(||pad["canvas_id"].as_str()).ok_or("pad has no ID")?;
                let revision=if reference.contains('#') {pad["revision"].as_i64()} else {None};
                let feedback=store.list_feedback(id,revision).map_err(|e|e.to_string())?;
                pad["feedback"]=json!(feedback);
            }
            pad
        },
        "feedback_list"=>json!(store.list_feedback(id,None).map_err(|e|e.to_string())?),
        "feedback_add"=>{
            let new=serde_json::from_value(request.get("feedback").ok_or("feedback required")?.clone()).map_err(|e|format!("feedback: {e}"))?;
            let value=store.add_feedback(new,actor).map_err(|e|e.to_string())?;
            let _=app.emit("canvas-changed",json!({"id":value["canvas_id"]}));
            value
        },
        "feedback_resolve"=>{
            store.resolve_feedback(id,as_str(&request,"feedback_id")?,request["resolved"].as_bool().ok_or("resolved required")?,actor).map_err(|e|e.to_string())?;
            json!({"ok":true})
        },
        "share"=>{
            let mut share=store.share_pad(id,request.get("revision").and_then(Value::as_i64),request.get("include_results").and_then(Value::as_bool).unwrap_or(false)).map_err(|e|e.to_string())?;
            let base=state.settings().public_base_url.or_else(||state.agent_status.url.clone()).ok_or("Quackapi is unavailable")?;
            if !(base.starts_with("https://") || base.starts_with("http://127.0.0.1:")) {return Err("public_base_url must use HTTPS".into());}
            share["url"]=json!(format!("{}/s/{}",base.trim_end_matches('/'),share["token"].as_str().unwrap()));
            share
        },
        "revoke_share"=>{store.revoke_share(as_str(&request,"token")?).map_err(|e|e.to_string())?;json!({"revoked":true})},
        "rename"=>serde_json::to_value(store.rename_pad(id,as_str(&request,"title")?).map_err(|e|e.to_string())?).unwrap(),
        "configure"=>serde_json::to_value(store.configure_pad(id,None,None,request.get("cwd").and_then(Value::as_str),request.get("target").and_then(Value::as_str)).map_err(|e|e.to_string())?).unwrap(),
        "state"=>serde_json::to_value(store.pad_state(id).map_err(|e|e.to_string())?).unwrap(),
        "ui_load"=>store.load_ui().map_err(|e|e.to_string())?,
        "ui_save"=>{store.save_ui(request.get("state").ok_or("state required")?).map_err(|e|e.to_string())?;json!({"ok":true})},
        "agent_sessions"=>crate::agent_sessions::list(&state,request["offset"].as_i64().unwrap_or(0))?,
        "agent_session_messages"=>crate::agent_sessions::messages(&state,as_str(&request,"source")?,as_str(&request,"session_id")?,request["offset"].as_i64().unwrap_or(0))?,
        "extension_detail"=>crate::extension_browser::detail(&state,id,as_str(&request,"extension")?)?,
        "draft"=>{store.retain_draft(id,request["revision"].as_i64().ok_or("revision required")?,as_str(&request,"sql")?,"unsaved editor recovery").map_err(|e|e.to_string())?;json!({"ok":true})},
        "open_file"=>open_file(store,as_str(&request,"path")?)?,
        "save_file"=>save_file(store,id,request.get("path").and_then(Value::as_str))?,
        "sync_files"=>sync_files(store)?,
        "catalog"=>{
            let pad=store.pad_state(id).map_err(|e|e.to_string())?;
            let session=state.workspace.session(&pad.session_group)?;
            let engine=session.engine.lock().unwrap();
            let target=crate::resolve_target(&engine,&pad.target)?;
            serde_json::to_value(quackpad_core::read_catalog(engine.connection(),&target)).unwrap()
        },
        "lint"=>{
            let pad=store.pad_state(id).map_err(|e|e.to_string())?;
            let session=state.workspace.session(&pad.session_group)?;
            let engine=session.engine.lock().unwrap();
            let target=crate::resolve_target(&engine,&pad.target)?;
            serde_json::to_value(quackpad_core::lint::lint(engine.connection(),&target,as_str(&request,"sql")?,&mut Default::default())).unwrap()
        },
        other=>return Err(format!("unknown pad action {other}")),
    };
    if !id.is_empty() && matches!(action,"feedback_resolve"|"rename"|"configure"|"save_file"|"draft") {
        let _=app.emit("canvas-changed",json!({"id":id}));
    }
    Ok(result)
}

/// One control request puts SQL on screen. Pad ID is stable; revision is not.
fn show_pad(app:&AppHandle,state:&AppState,request:&Value,actor:&str)->Result<Value,String>{
    let store=state.store.as_ref().ok_or("pad store unavailable")?;
    let id=if let Some(id)=request.get("id").and_then(Value::as_str).filter(|id|!id.is_empty()) {
        if let Some(sql)=request.get("sql").and_then(Value::as_str) {
            let expected=request.get("expected_revision").and_then(Value::as_i64)
                .ok_or("expected_revision required when updating an existing pad")?;
            let saved=canvas::save(app,id.to_string(),expected,sql.to_string(),actor)?;
            if !saved.ok { return Ok(json!({"ok":false,"id":id,"revision":saved.revision,"conflict":saved.conflict})); }
        }
        id.to_string()
    } else {
        let title=request.get("title").and_then(Value::as_str).unwrap_or("Agent scratch");
        let sql=request.get("sql").and_then(Value::as_str).ok_or("sql required for a new pad")?;
        let canvas=canvas::create(app,title.to_string(),sql.to_string(),actor)?;
        store.configure_pad(&canvas.id,
            request.get("client").and_then(Value::as_str),
            request.get("session_id").and_then(Value::as_str),
            request.get("cwd").and_then(Value::as_str),None).map_err(|e|e.to_string())?;
        canvas.id
    };
    let pad=store.get_canvas(&id).map_err(|e|e.to_string())?.ok_or_else(||format!("pad {id} not found"))?;
    bridge::mirror_focus(state,&id,actor);
    app.emit("canvas-focused",json!({"id":id})).map_err(|e|e.to_string())?;
    Ok(json!({"ok":true,"id":pad.id,"title":pad.title,"revision":pad.revision,"content_hash":pad.content_hash}))
}

fn sql_path(path:&str)->Result<PathBuf,String> {
    let path=PathBuf::from(path);
    if !path.is_absolute() || path.extension().and_then(|s|s.to_str())!=Some("sql") {return Err("Choose an absolute .sql path".into());}
    Ok(path)
}
fn file_hash(text:&str)->String { quackpad_core::store::pads::hash_text(text) }
fn open_file(store:&Store,path:&str)->Result<Value,String> {
    let path=sql_path(path)?.canonicalize().map_err(|e|e.to_string())?;
    let name=path.to_string_lossy().to_string();
    sync_files(store)?;
    if let Some(c)=store.list_canvases().map_err(|e|e.to_string())?.into_iter().find(|c|c.file_path.as_deref()==Some(&name)) {return Ok(serde_json::to_value(c).unwrap());}
    let sql=std::fs::read_to_string(&path).map_err(|e|e.to_string())?;
    let c=store.create_canvas(NewCanvas{title:path.file_name().unwrap().to_string_lossy().into(),kind:CanvasKind::File,file_path:Some(name),sql:sql.clone(),author:"file".into()}).map_err(|e|e.to_string())?;
    store.bind_file(&c.id,&path.to_string_lossy(),&file_hash(&sql)).map_err(|e|e.to_string())?;
    store.configure_pad(&c.id,None,None,path.parent().and_then(Path::to_str),None).map_err(|e|e.to_string())?;
    Ok(serde_json::to_value(c).unwrap())
}

fn save_file(store:&Store,id:&str,path:Option<&str>)->Result<Value,String> {
    let c=store.get_canvas(id).map_err(|e|e.to_string())?.ok_or("pad not found")?;
    let path=sql_path(path.or(c.file_path.as_deref()).ok_or("Save As needs a .sql path")?)?;
    let metadata=store.pad_state(id).map_err(|e|e.to_string())?;
    if path.exists() {
        let disk=std::fs::read_to_string(&path).map_err(|e|e.to_string())?;
        if disk!=c.sql && (c.file_path.as_deref()!=path.to_str() || metadata.file_hash.as_deref()!=Some(&file_hash(&disk))) {
            store.retain_draft(id,c.revision,&c.sql,"file changed before save").map_err(|e|e.to_string())?;
            if c.file_path.as_deref()==path.to_str() {sync_files(store)?;}
            return Err("File has different contents. Your version is retained in pad recovery; open the file changes or choose another Save As path.".into());
        }
    }
    let tmp=path.with_extension(format!("sql.{}.tmp",std::process::id()));
    let mut file=std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|e|e.to_string())?;
    file.write_all(c.sql.as_bytes()).and_then(|_|file.sync_all()).map_err(|e|e.to_string())?;
    std::fs::rename(&tmp,&path).map_err(|e|e.to_string())?;
    store.bind_file(id,&path.to_string_lossy(),&file_hash(&c.sql)).map_err(|e|e.to_string())?;
    Ok(json!({"path":path,"revision":c.revision}))
}

pub fn sync_files(store:&Store)->Result<Value,String> {
    let mut changed=Vec::new();
    for c in store.list_canvases().map_err(|e|e.to_string())? {
        let Some(path)=c.file_path.as_deref() else{continue};
        let Ok(sql)=std::fs::read_to_string(path) else{continue};
        let hash=file_hash(&sql);
        let pad=store.pad_state(&c.id).map_err(|e|e.to_string())?;
        if pad.file_hash.as_deref()==Some(&hash){continue;}
        // The old head remains an immutable revision, including unsaved-to-file work.
        store.save_canvas(&c.id,c.revision,&sql,"external file change").map_err(|e|e.to_string())?;
        store.bind_file(&c.id,path,&hash).map_err(|e|e.to_string())?;
        changed.push(c.id);
    }
    Ok(json!(changed))
}
