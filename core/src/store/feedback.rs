//! Review notes freeze source and result evidence; recording one never runs SQL.
use super::*;
use super::communication::exact_revision;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedbackImage {
    pub name: String,
    pub data_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResultSelection {
    pub r0: usize,
    pub r1: usize,
    pub c0: usize,
    pub c1: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewFeedback {
    pub canvas_id: String,
    pub revision: i64,
    pub content_hash: String,
    pub start_utf16: Option<u64>,
    pub end_utf16: Option<u64>,
    pub run_id: Option<String>,
    pub body: String,
    #[serde(default)]
    pub images: Vec<FeedbackImage>,
    pub cells: Option<ResultSelection>,
}

pub(super) fn migrate(conn: &Connection) -> StoreResult<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS pad_feedback (
        id VARCHAR PRIMARY KEY, canvas_id VARCHAR NOT NULL,
        revision BIGINT NOT NULL, payload VARCHAR NOT NULL,
        resolved BOOLEAN NOT NULL DEFAULT false,
        created_at TIMESTAMPTZ NOT NULL DEFAULT current_timestamp);
        CREATE INDEX IF NOT EXISTS feedback_canvas ON pad_feedback(canvas_id);")?;
    Ok(())
}

fn invalid(text: &str) -> StoreError { StoreError::Invalid(text.into()) }

fn validate_images(images: &[FeedbackImage]) -> StoreResult<()> {
    if images.len() > 4 { return Err(invalid("A note supports up to four images")); }
    if images.iter().map(|i|i.data_url.len()).sum::<usize>() > 5_600_000 {
        return Err(invalid("Images in one note must total at most 4 MiB"));
    }
    let mut total=0usize;
    for image in images {
        if image.name.len() > 512 || image.data_url.len() > 2_800_000 {
            return Err(invalid("Images must be at most 2 MiB each"));
        }
        let (prefix, encoded) = image.data_url.split_once(',').ok_or_else(|| invalid("Invalid image data"))?;
        let bytes = STANDARD.decode(encoded).map_err(|_| invalid("Invalid image base64"))?;
        total+=bytes.len();
        if total>4*1024*1024 {return Err(invalid("Images in one note must total at most 4 MiB"));}
        let valid = match prefix {
            "data:image/png;base64" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "data:image/jpeg;base64" => bytes.starts_with(b"\xff\xd8\xff"),
            "data:image/webp;base64" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
            _ => false,
        };
        if !valid || bytes.len() > 2 * 1024 * 1024 {
            return Err(invalid("Use a PNG, JPEG or WebP image of at most 2 MiB"));
        }
    }
    Ok(())
}

impl Store {
    pub fn add_feedback(&self, new: NewFeedback, author: &str) -> StoreResult<Value> {
        if author.trim().is_empty() || new.body.len() > 32_000 || (new.body.trim().is_empty() && new.images.is_empty()) {
            return Err(invalid("Add a note or image; notes must be at most 32000 bytes"));
        }
        validate_images(&new.images)?;
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let revision = exact_revision(&tx, &new.canvas_id, new.revision, &new.content_hash)?;
        let sql = match (new.start_utf16, new.end_utf16) {
            (None, None) => revision.sql.clone(),
            (Some(start), Some(end)) if start < end => slice_utf16(&revision.sql, start, end)?,
            _ => return Err(invalid("Supply a nonempty SQL selection or omit both offsets")),
        };
        let mut evidence = Value::Null;
        if let Some(id) = &new.run_id {
            let run = run_in(&tx, id)?.ok_or_else(|| not_found("run", id))?;
            if run.canvas_id != new.canvas_id || run.revision != new.revision || run.content_hash != new.content_hash {
                return Err(invalid("Feedback run must belong to the supplied pad revision"));
            }
            if matches!(run.state, RunState::Pending | RunState::Running) {
                return Err(invalid("Wait for the run to finish before reviewing its result"));
            }
            let result = run.result.as_ref().and_then(|v| v.get("result"));
            let mut cells = Value::Null;
            if let Some(sel) = &new.cells {
                let result = result.ok_or_else(|| invalid("This run has no result cells"))?;
                let rows = result["rows"].as_array().ok_or_else(|| invalid("This run has no result rows"))?;
                let columns = result["columns"].as_array().ok_or_else(|| invalid("This run has no result columns"))?;
                if sel.r0 > sel.r1 || sel.c0 > sel.c1 || sel.r1 >= rows.len() || sel.c1 >= columns.len()
                    || (sel.r1 - sel.r0 + 1).saturating_mul(sel.c1 - sel.c0 + 1) > 10_000 {
                    return Err(invalid("Invalid result selection or more than 10000 cells"));
                }
                let selected: Vec<Value> = rows[sel.r0..=sel.r1].iter().map(|row| {
                    let row=row.as_array().and_then(|r|r.get(sel.c0..=sel.c1))
                        .ok_or_else(||invalid("Recorded result has inconsistent columns"))?;
                    Ok(Value::Array(row.to_vec()))
                }).collect::<StoreResult<_>>()?;
                cells = json!({"range":sel,"columns":&columns[sel.c0..=sel.c1],"rows":selected});
            }
            evidence = json!({"id":run.id,"target":run.target,"state":run.state,"sql":run.sql,
                "error":run.error,"row_count":result.and_then(|v|v.get("row_count")),
                "truncated":result.and_then(|v|v.get("truncated")),"cells":cells});
        } else if new.cells.is_some() { return Err(invalid("Result cells require a run")); }
        let id = Uuid::new_v4().to_string();
        let value = json!({"id":id,"canvas_id":new.canvas_id,"revision":new.revision,
            "content_hash":new.content_hash,"start_utf16":new.start_utf16,"end_utf16":new.end_utf16,
            "sql":sql,"run":evidence,"body":new.body,"images":new.images,"author":author});
        tx.execute("INSERT INTO pad_feedback(id,canvas_id,revision,payload) VALUES (?,?,?,?)",
            params![id,new.canvas_id,new.revision,value.to_string()])?;
        enqueue_history(&tx,self.history_enabled,&history_event("feedback.add","pad_feedback",&id,author,
            "Record SQL feedback".into(),value.clone()))?;
        tx.commit()?;
        self.flush_history_with_connection(&mut conn);
        let mut value=value; value["resolved"]=json!(false);
        Ok(value)
    }

    pub fn list_feedback(&self, canvas_id: &str, revision: Option<i64>) -> StoreResult<Vec<Value>> {
        let conn=self.lock()?;
        let mut stmt=conn.prepare("SELECT payload,resolved,created_at::VARCHAR FROM pad_feedback
            WHERE canvas_id=? AND (? IS NULL OR revision=?) ORDER BY created_at,id")?;
        let rows=stmt.query_map(params![canvas_id,revision,revision],|r| {
            Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?,r.get::<_,String>(2)?))
        })?;
        rows.map(|row| {
            let (raw,resolved,created)=row?;
            let mut value: Value=serde_json::from_str(&raw).map_err(|e|invalid(&e.to_string()))?;
            value["resolved"]=json!(resolved); value["created_at"]=json!(created); Ok(value)
        }).collect()
    }

    pub fn resolve_feedback(&self, canvas_id: &str, id: &str, resolved: bool, author: &str) -> StoreResult<()> {
        let mut conn=self.lock()?; let tx=conn.transaction()?;
        if tx.execute("UPDATE pad_feedback SET resolved=? WHERE canvas_id=? AND id=?",params![resolved,canvas_id,id])? == 0 {
            return Err(not_found("feedback",id));
        }
        enqueue_history(&tx,self.history_enabled,&history_event("feedback.resolve","pad_feedback",id,author,
            "Change feedback state".into(),json!({"canvas_id":canvas_id,"resolved":resolved})))?;
        tx.commit()?; self.flush_history_with_connection(&mut conn); Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(store:&Store)->Canvas {
        store.create_canvas(NewCanvas{title:"Feedback".into(),kind:CanvasKind::Agent,file_path:None,
            sql:"SELECT '😀'; SELECT 42;".into(),author:"test".into()}).unwrap()
    }
    fn note(c:&Canvas)->NewFeedback {
        NewFeedback{canvas_id:c.id.clone(),revision:c.revision,content_hash:c.content_hash.clone(),
            start_utf16:Some(13),end_utf16:Some(23),run_id:None,body:"Expected more rows".into(),images:vec![],cells:None}
    }
    #[test]
    fn feedback_preserves_run_cells_and_images_after_edits_and_restart() {
        let dir=tempfile::tempdir().unwrap();let path=dir.path().join("pad.duckdb");
        let (id,note_id,image)={
            let store=Store::open(&path).unwrap();let c=canvas(&store);
            let run=store.create_run_request(NewRunRequest{canvas_id:c.id.clone(),revision:1,
                content_hash:c.content_hash.clone(),target:"dev".into(),selection:None,requested_by:"human".into()}).unwrap();
            store.claim_run(&run.id).unwrap();
            store.complete_run(&run.id,json!({"result":{"columns":[{"name":"answer","type":"INTEGER"}],
                "rows":[["42"]],"row_count":1,"truncated":true}})).unwrap();
            let image="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aX1sAAAAASUVORK5CYII=";
            let mut new=note(&c);new.run_id=Some(run.id.clone());
            new.cells=Some(ResultSelection{r0:0,r1:0,c0:0,c1:0});
            new.images.push(FeedbackImage{name:"screenshot.png".into(),data_url:image.into()});
            let value=store.add_feedback(new,"human").unwrap();
            assert_eq!(value["sql"],"SELECT 42;");
            assert_eq!(value["run"]["cells"]["rows"][0][0],"42");
            assert_eq!(value["run"]["target"],"dev");
            assert_eq!(value["run"]["truncated"],true);
            store.save_canvas(&c.id,1,"SELECT 100;","agent").unwrap();
            let share=store.share_pad(&c.id,None,false).unwrap();
            assert!(store.read_share(share["token"].as_str().unwrap()).unwrap().get("feedback").is_none());
            (c.id,value["id"].as_str().unwrap().to_string(),image.to_string())
        };
        let store=Store::open(&path).unwrap();
        let notes=store.list_feedback(&id,None).unwrap();
        assert_eq!(notes.len(),1);assert_eq!(notes[0]["revision"],1);
        assert_eq!(notes[0]["images"][0]["data_url"],image);
        assert!(store.list_feedback(&id,Some(2)).unwrap().is_empty());
        store.resolve_feedback(&id,&note_id,true,"human").unwrap();
        assert_eq!(store.list_feedback(&id,None).unwrap()[0]["resolved"],true);
        assert!(store.resolve_feedback("unrelated",&note_id,false,"agent").is_err());
        assert_eq!(store.list_runs(&id).unwrap().len(),1);
    }
    #[test]
    fn feedback_migration_backs_up_v4_and_preserves_pad_identity() {
        let dir=tempfile::tempdir().unwrap();let path=dir.path().join("store.duckdb");
        let id={
            let store=Store::open(&path).unwrap();let c=canvas(&store);
            store.lock().unwrap().execute_batch("DROP TABLE pad_feedback; UPDATE quackpad_store_meta SET schema_version=4;").unwrap();
            c.id
        };
        let store=Store::open(&path).unwrap();
        assert_eq!(store.get_canvas(&id).unwrap().unwrap().revision,1);
        assert!(store.list_feedback(&id,None).unwrap().is_empty());
        let backup=std::fs::read_dir(dir.path()).unwrap().map(|p|p.unwrap().path())
            .find(|p|p.file_name().unwrap().to_string_lossy().starts_with("store.before-v5-")).unwrap();
        let conn=Connection::open(&backup).unwrap();
        assert_eq!(conn.query_row("SELECT schema_version FROM quackpad_store_meta",[],|r|r.get::<_,i64>(0)).unwrap(),4);
        assert_eq!(conn.query_row("SELECT id FROM canvases",[],|r|r.get::<_,String>(0)).unwrap(),id);
    }

    #[test]
    fn feedback_rejects_wrong_revisions_runs_ranges_and_image_types() {
        let store=Store::open_in_memory().unwrap();let c=canvas(&store);
        let mut new=note(&c);new.content_hash="wrong".into();assert!(store.add_feedback(new,"human").is_err());
        let mut new=note(&c);new.start_utf16=Some(9);new.end_utf16=Some(10);assert!(store.add_feedback(new,"human").is_err());
        let other=canvas(&store);
        let run=store.create_run_request(NewRunRequest{canvas_id:other.id,revision:1,
            content_hash:other.content_hash,target:"local".into(),selection:None,requested_by:"agent".into()}).unwrap();
        let mut new=note(&c);new.run_id=Some(run.id);assert!(store.add_feedback(new,"human").is_err());
        let mut new=note(&c);new.images.push(FeedbackImage{name:"bad.svg".into(),data_url:"data:image/svg+xml;base64,PHN2Zy8+".into()});
        assert!(store.add_feedback(new,"human").is_err());
        assert!(store.list_feedback(&c.id,None).unwrap().is_empty());
    }
}
