//! Stable pad identity, session grouping and revocable read capabilities.
use super::*;
use serde_json::{json, Value};
pub fn hash_text(text: &str) -> String { content_hash(text) }

pub(super) fn backup_before_migration(conn: &Connection, path: &Path) -> StoreResult<()> {
    let version = conn.query_row("SELECT schema_version FROM quackpad_store_meta", [], |r| r.get::<_, i64>(0));
    if version.is_ok_and(|v| v < SCHEMA_VERSION) {
        conn.execute_batch("CHECKPOINT")?;
        let backup = path.with_extension(format!("before-v{SCHEMA_VERSION}-{}.duckdb", Uuid::new_v4()));
        std::fs::copy(path, &backup).map_err(|e| StoreError::Invalid(format!("migration backup: {e}")))?;
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(backup, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| StoreError::Invalid(e.to_string()))?;
        }
    }
    Ok(())
}

pub(super) fn migrate(conn: &Connection) -> StoreResult<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS pad_state (
        canvas_id VARCHAR PRIMARY KEY, session_group VARCHAR NOT NULL,
        client VARCHAR, client_session_id VARCHAR, target VARCHAR NOT NULL DEFAULT 'local',
        cwd VARCHAR, file_hash VARCHAR);
        INSERT INTO pad_state (canvas_id, session_group)
        SELECT id, 'legacy' FROM canvases WHERE id NOT IN (SELECT canvas_id FROM pad_state);
        CREATE TABLE IF NOT EXISTS pad_shares (
        token_hash VARCHAR PRIMARY KEY, canvas_id VARCHAR NOT NULL, revision BIGINT,
        include_results BOOLEAN NOT NULL DEFAULT false, revoked BOOLEAN NOT NULL DEFAULT false,
        created_at TIMESTAMPTZ DEFAULT current_timestamp);
        CREATE TABLE IF NOT EXISTS pad_drafts (
        id VARCHAR PRIMARY KEY, canvas_id VARCHAR NOT NULL, base_revision BIGINT NOT NULL,
        sql VARCHAR NOT NULL, reason VARCHAR NOT NULL, created_at TIMESTAMPTZ DEFAULT current_timestamp);
        CREATE TABLE IF NOT EXISTS pad_ui (singleton BOOLEAN PRIMARY KEY, state_json VARCHAR NOT NULL);")?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PadState {
    pub canvas_id: String,
    pub session_group: String,
    pub client: Option<String>,
    pub client_session_id: Option<String>,
    pub target: String,
    pub cwd: Option<String>,
    pub file_hash: Option<String>,
}

impl Store {
    pub fn bind_file(&self,id:&str,path:&str,hash:&str)->StoreResult<()> {
        let mut conn=self.lock()?; let tx=conn.transaction()?;
        tx.execute("UPDATE canvases SET kind='file',file_path=? WHERE id=?",params![path,id])?;
        tx.execute("UPDATE pad_state SET file_hash=? WHERE canvas_id=?",params![hash,id])?;
        tx.commit()?;Ok(())
    }
    pub fn pad_state(&self, id: &str) -> StoreResult<PadState> {
        self.lock()?.query_row("SELECT canvas_id,session_group,client,client_session_id,target,cwd,file_hash FROM pad_state WHERE canvas_id=?", [id], |r| Ok(PadState {
            canvas_id:r.get(0)?, session_group:r.get(1)?, client:r.get(2)?, client_session_id:r.get(3)?, target:r.get(4)?, cwd:r.get(5)?, file_hash:r.get(6)?,
        })).map_err(StoreError::from)
    }

    pub fn configure_pad(&self, id: &str, client: Option<&str>, session: Option<&str>, cwd: Option<&str>, target: Option<&str>) -> StoreResult<PadState> {
        if let Some(cwd) = cwd { if !Path::new(cwd).is_absolute() { return Err(StoreError::Invalid("cwd must be absolute".into())); } }
        self.lock()?.execute("UPDATE pad_state SET client=coalesce(?,client),client_session_id=coalesce(?,client_session_id),cwd=coalesce(?,cwd),target=coalesce(?,target) WHERE canvas_id=?", params![client,session,cwd,target,id])?;
        self.pad_state(id)
    }

    pub fn rename_pad(&self, id: &str, title: &str) -> StoreResult<Canvas> {
        if title.trim().is_empty() { return Err(StoreError::Invalid("title must not be empty".into())); }
        self.lock()?.execute("UPDATE canvases SET title=?,updated_at=current_timestamp WHERE id=?", params![title,id])?;
        self.get_canvas(id)?.ok_or_else(|| not_found("canvas",id))
    }

    /// The secret is returned once. Only its SHA-256 digest is stored.
    pub fn share_pad(&self, id: &str, revision: Option<i64>, include_results: bool) -> StoreResult<Value> {
        let canvas = self.get_canvas(id)?.ok_or_else(|| not_found("canvas",id))?;
        if let Some(revision) = revision {
            self.get_revision(id,revision)?.ok_or_else(|| not_found("revision",&revision.to_string()))?;
        }
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        self.lock()?.execute("INSERT INTO pad_shares(token_hash,canvas_id,revision,include_results) VALUES (?,?,?,?)",params![content_hash(&token),id,revision,include_results])?;
        Ok(json!({"canvas_id":canvas.id,"revision":revision,"token":token,"include_results":include_results}))
    }

    pub fn revoke_share(&self, token: &str) -> StoreResult<()> {
        self.lock()?.execute("UPDATE pad_shares SET revoked=true WHERE token_hash=?", [content_hash(token)])?;
        Ok(())
    }

    /// Only text and revision metadata; paths, origin sessions and results stay private.
    pub fn read_share(&self, token: &str) -> StoreResult<Value> {
        let conn = self.lock()?;
        let row: Option<(String,String,i64,String,String,bool)> = conn.query_row(
            "SELECT c.id,c.title,r.revision,r.content_hash,r.sql,s.include_results FROM pad_shares s JOIN canvases c ON c.id=s.canvas_id JOIN canvas_revisions r ON r.canvas_id=c.id AND r.revision=coalesce(s.revision,c.current_revision) WHERE s.token_hash=? AND NOT s.revoked", [content_hash(token)],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional()?;
        let (id,title,revision,hash,sql,include) = row.ok_or_else(|| not_found("share","unavailable"))?;
        let mut result = json!({"id":id,"title":title,"revision":revision,"content_hash":hash,"sql":sql});
        if include {
            let mut stmt=conn.prepare("SELECT result_json FROM run_requests WHERE canvas_id=? AND revision=? AND state='succeeded' ORDER BY created_at DESC LIMIT 1")?;
            let rows=stmt.query_map(params![id,revision],|r|r.get::<_,Option<String>>(0))?.collect::<Result<Vec<_>,_>>()?;
            result["result"] = rows.first().and_then(|s|s.as_ref()).and_then(|s|serde_json::from_str(s).ok()).unwrap_or(Value::Null);
        }
        Ok(result)
    }

    pub fn resolve_pad(&self, reference: &str) -> StoreResult<Value> {
        let reference=reference.trim();
        if let Some((_,tail))=reference.split_once("/s/") {
            let token=tail.split(['/', '?', '#']).next().unwrap_or("");
            return self.read_share(token);
        }
        let raw=reference.strip_prefix("quackpad://pad/").unwrap_or(reference);
        let (id, hash)=raw.split_once('#').map_or((raw,None),|(a,b)|(a,Some(b)));
        let canvas=self.get_canvas(id)?.ok_or_else(|| not_found("canvas",id))?;
        if let Some(hash)=hash {
            let revision=self.lock()?.query_row("SELECT revision FROM canvas_revisions WHERE canvas_id=? AND content_hash=? ORDER BY revision LIMIT 1",params![id,hash],|r|r.get::<_,i64>(0))?;
            return Ok(serde_json::to_value(self.get_revision(id,revision)?).unwrap());
        }
        Ok(serde_json::to_value(canvas).unwrap())
    }

    pub fn retain_draft(&self, id: &str, revision: i64, sql: &str, reason: &str) -> StoreResult<()> {
        self.lock()?.execute("INSERT INTO pad_drafts(id,canvas_id,base_revision,sql,reason) VALUES (?,?,?,?,?)",params![Uuid::new_v4().to_string(),id,revision,sql,reason])?;
        Ok(())
    }

    pub fn save_ui(&self, state: &Value) -> StoreResult<()> {
        self.lock()?.execute("INSERT INTO pad_ui VALUES (true,?) ON CONFLICT(singleton) DO UPDATE SET state_json=excluded.state_json", [state.to_string()])?;
        Ok(())
    }

    pub fn load_ui(&self) -> StoreResult<Value> {
        let raw: Option<String>=self.lock()?.query_row("SELECT state_json FROM pad_ui",[],|r|r.get(0)).optional()?;
        Ok(raw.and_then(|s|serde_json::from_str(&s).ok()).unwrap_or(json!({"tabs":[],"active":null})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shares_follow_heads_pin_revisions_and_revoke_without_leaking() {
        let store=Store::open_in_memory().unwrap();
        let c=store.create_canvas(NewCanvas{title:"One".into(),kind:CanvasKind::Agent,file_path:None,sql:"select 1".into(),author:"test".into()}).unwrap();
        let latest=store.share_pad(&c.id,None,false).unwrap();
        let pinned=store.share_pad(&c.id,Some(1),false).unwrap();
        store.save_canvas(&c.id,1,"select 2","other agent").unwrap();
        store.rename_pad(&c.id,"Renamed").unwrap();
        assert_eq!(store.read_share(latest["token"].as_str().unwrap()).unwrap()["sql"],"select 2");
        let value=store.read_share(pinned["token"].as_str().unwrap()).unwrap();
        assert_eq!(value["sql"],"select 1");
        assert!(value.get("result").is_none());
        assert!(value.get("file_path").is_none());
        store.revoke_share(latest["token"].as_str().unwrap()).unwrap();
        assert!(store.read_share(latest["token"].as_str().unwrap()).is_err());
        assert!(store.read_share(pinned["token"].as_str().unwrap()).is_ok());
        assert_eq!(store.pad_state(&c.id).unwrap().session_group,c.id);
    }
}
