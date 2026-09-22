//! Immutable canvas messages and instruction acknowledgements.
//!
//! These rows preserve coordination evidence only. Nothing in this module
//! executes SQL, calls a model, or mutates a canvas revision.

use duckdb::{params, Connection, OptionalExt};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    enqueue_history, history_event, not_found, revision_in, run_in, Store, StoreError, StoreResult,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewCanvasMessage {
    pub canvas_id: String,
    pub revision: i64,
    pub content_hash: String,
    pub start_utf16: Option<u64>,
    pub end_utf16: Option<u64>,
    pub run_id: Option<String>,
    pub recipient: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanvasMessage {
    pub id: String,
    pub canvas_id: String,
    pub revision: i64,
    pub content_hash: String,
    pub start_utf16: Option<u64>,
    pub end_utf16: Option<u64>,
    pub selection_sql: Option<String>,
    pub run_id: Option<String>,
    pub author: String,
    pub recipient: Option<String>,
    pub body: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewInstructionAcknowledgement {
    pub canvas_id: String,
    pub message_id: Option<String>,
    pub revision: i64,
    pub content_hash: String,
    pub start_utf16: u64,
    pub end_utf16: u64,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanvasAcknowledgement {
    pub id: String,
    pub canvas_id: String,
    pub message_id: Option<String>,
    pub revision: i64,
    pub content_hash: String,
    pub start_utf16: u64,
    pub end_utf16: u64,
    pub instruction_sql: String,
    pub actor: String,
    pub note: String,
    pub created_at: String,
}

/// Return the exact substring named by Monaco/JavaScript UTF-16 offsets.
///
/// Offsets that split a surrogate pair, run past the text, or are reversed
/// are rejected rather than rounded to a nearby Rust UTF-8 boundary.
pub fn slice_utf16(text: &str, start_utf16: u64, end_utf16: u64) -> StoreResult<String> {
    let (start, end) = utf16_byte_range(text, start_utf16, end_utf16)?;
    Ok(text[start..end].to_owned())
}

impl Store {
    pub fn send_message(&self, new: NewCanvasMessage, author: &str) -> StoreResult<CanvasMessage> {
        validate_identity("author", author)?;
        if new.body.trim().is_empty() {
            return Err(StoreError::Invalid("message body must not be empty".into()));
        }
        if let Some(recipient) = &new.recipient {
            validate_identity("recipient", recipient)?;
        }
        if new.revision < 1 || new.content_hash.trim().is_empty() {
            return Err(StoreError::Invalid(
                "message revision and content_hash are required".into(),
            ));
        }

        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let revision = exact_revision(&tx, &new.canvas_id, new.revision, &new.content_hash)?;
        let selection_sql = match (new.start_utf16, new.end_utf16) {
            (None, None) => None,
            (Some(start), Some(end)) => {
                let selected = slice_utf16(&revision.sql, start, end)?;
                if selected.is_empty() {
                    return Err(StoreError::Invalid(
                        "message selection must not be empty".into(),
                    ));
                }
                Some(selected)
            }
            _ => {
                return Err(StoreError::Invalid(
                    "message selection offsets must both be present or both be absent".into(),
                ))
            }
        };

        if let Some(run_id) = &new.run_id {
            let run = run_in(&tx, run_id)?.ok_or_else(|| not_found("run", run_id))?;
            if run.canvas_id != new.canvas_id
                || run.revision != new.revision
                || run.content_hash != new.content_hash
            {
                return Err(StoreError::Invalid(format!(
                    "run {run_id} does not belong to canvas {} revision {} with the supplied hash",
                    new.canvas_id, new.revision
                )));
            }
        }

        let id = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO canvas_messages
             (id, canvas_id, revision, content_hash, start_utf16, end_utf16,
              selection_sql, run_id, author, recipient, body, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, current_timestamp)",
            params![
                id,
                new.canvas_id,
                new.revision,
                new.content_hash,
                new.start_utf16.map(as_i64),
                new.end_utf16.map(as_i64),
                selection_sql,
                new.run_id,
                author,
                new.recipient,
                new.body,
            ],
        )?;
        let message = message_in(&tx, &id)?.ok_or_else(|| not_found("canvas message", &id))?;
        enqueue_history(
            &tx,
            self.history_enabled,
            &history_event(
                "message.send",
                "canvas_message",
                &id,
                author,
                format!(
                    "Send message {id} for canvas {} revision {}",
                    message.canvas_id, message.revision
                ),
                serde_json::json!({
                    "canvas_id": message.canvas_id.clone(),
                    "revision": message.revision,
                    "content_hash": message.content_hash.clone(),
                    "start_utf16": message.start_utf16,
                    "end_utf16": message.end_utf16,
                    "selection_sql": message.selection_sql.clone(),
                    "run_id": message.run_id.clone(),
                    "recipient": message.recipient.clone(),
                    "body": message.body.clone(),
                }),
            ),
        )?;
        tx.commit()?;
        self.flush_history_with_connection(&mut conn);
        Ok(message)
    }

    pub fn list_messages(&self, canvas_id: &str) -> StoreResult<Vec<CanvasMessage>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "{MESSAGE_SELECT} WHERE canvas_id = ? ORDER BY created_at, id"
        ))?;
        let rows = stmt.query_map([canvas_id], message_row)?;
        rows.map(|row| row.map_err(StoreError::from)).collect()
    }

    pub fn ack_instruction(
        &self,
        new: NewInstructionAcknowledgement,
        actor: &str,
    ) -> StoreResult<CanvasAcknowledgement> {
        validate_identity("actor", actor)?;
        if new.revision < 1 || new.content_hash.trim().is_empty() {
            return Err(StoreError::Invalid(
                "acknowledgement revision and content_hash are required".into(),
            ));
        }

        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let revision = exact_revision(&tx, &new.canvas_id, new.revision, &new.content_hash)?;
        let instruction_sql = slice_utf16(&revision.sql, new.start_utf16, new.end_utf16)?;
        if instruction_sql.is_empty() {
            return Err(StoreError::Invalid(
                "acknowledgement selection must not be empty".into(),
            ));
        }

        if let Some(message_id) = &new.message_id {
            let message = message_in(&tx, message_id)?
                .ok_or_else(|| not_found("canvas message", message_id))?;
            validate_message_ack(&message, &new, utf16_len(&revision.sql))?;
        } else {
            validate_direct_instruction(
                &revision.sql,
                new.start_utf16,
                new.end_utf16,
                &instruction_sql,
            )?;
        }

        if let Some(existing) = acknowledgement_by_identity(&tx, &new, actor)? {
            return Ok(existing);
        }

        let id = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO canvas_acknowledgements
             (id, canvas_id, message_id, revision, content_hash, start_utf16,
              end_utf16, instruction_sql, actor, note, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, current_timestamp)",
            params![
                id,
                new.canvas_id,
                new.message_id,
                new.revision,
                new.content_hash,
                as_i64(new.start_utf16),
                as_i64(new.end_utf16),
                instruction_sql,
                actor,
                new.note,
            ],
        )?;
        let acknowledgement = acknowledgement_in(&tx, &id)?
            .ok_or_else(|| not_found("canvas acknowledgement", &id))?;
        enqueue_history(
            &tx,
            self.history_enabled,
            &history_event(
                "instruction.ack",
                "canvas_acknowledgement",
                &id,
                actor,
                format!(
                    "Acknowledge instruction for canvas {} revision {}",
                    acknowledgement.canvas_id, acknowledgement.revision
                ),
                serde_json::json!({
                    "canvas_id": acknowledgement.canvas_id.clone(),
                    "message_id": acknowledgement.message_id.clone(),
                    "revision": acknowledgement.revision,
                    "content_hash": acknowledgement.content_hash.clone(),
                    "start_utf16": acknowledgement.start_utf16,
                    "end_utf16": acknowledgement.end_utf16,
                    "instruction_sql": acknowledgement.instruction_sql.clone(),
                    "note": acknowledgement.note.clone(),
                }),
            ),
        )?;
        tx.commit()?;
        self.flush_history_with_connection(&mut conn);
        Ok(acknowledgement)
    }

    pub fn list_acknowledgements(
        &self,
        canvas_id: &str,
    ) -> StoreResult<Vec<CanvasAcknowledgement>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "{ACK_SELECT} WHERE canvas_id = ? ORDER BY created_at, id"
        ))?;
        let rows = stmt.query_map([canvas_id], acknowledgement_row)?;
        rows.map(|row| row.map_err(StoreError::from)).collect()
    }
}

/// Called from the parent store migration transaction.
pub(super) fn migrate_communication(conn: &Connection) -> StoreResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS canvas_messages (
             id VARCHAR PRIMARY KEY,
             canvas_id VARCHAR NOT NULL REFERENCES canvases(id),
             revision BIGINT NOT NULL CHECK (revision > 0),
             content_hash VARCHAR NOT NULL,
             start_utf16 BIGINT,
             end_utf16 BIGINT,
             selection_sql VARCHAR,
             run_id VARCHAR REFERENCES run_requests(id),
             author VARCHAR NOT NULL,
             recipient VARCHAR,
             body VARCHAR NOT NULL,
             created_at TIMESTAMPTZ NOT NULL,
             FOREIGN KEY (canvas_id, revision)
                 REFERENCES canvas_revisions(canvas_id, revision),
             CHECK (
                 (start_utf16 IS NULL AND end_utf16 IS NULL AND selection_sql IS NULL)
                 OR
                 (start_utf16 IS NOT NULL AND end_utf16 IS NOT NULL
                  AND selection_sql IS NOT NULL AND start_utf16 >= 0
                  AND end_utf16 >= start_utf16)
             )
         );
         CREATE INDEX IF NOT EXISTS canvas_messages_canvas_created
             ON canvas_messages(canvas_id, created_at);
         CREATE TABLE IF NOT EXISTS canvas_acknowledgements (
             id VARCHAR PRIMARY KEY,
             canvas_id VARCHAR NOT NULL REFERENCES canvases(id),
             message_id VARCHAR REFERENCES canvas_messages(id),
             revision BIGINT NOT NULL CHECK (revision > 0),
             content_hash VARCHAR NOT NULL,
             start_utf16 BIGINT NOT NULL CHECK (start_utf16 >= 0),
             end_utf16 BIGINT NOT NULL CHECK (end_utf16 >= start_utf16),
             instruction_sql VARCHAR NOT NULL,
             actor VARCHAR NOT NULL,
             note VARCHAR NOT NULL,
             created_at TIMESTAMPTZ NOT NULL,
             FOREIGN KEY (canvas_id, revision)
                 REFERENCES canvas_revisions(canvas_id, revision)
         );
         CREATE INDEX IF NOT EXISTS canvas_acknowledgements_canvas_created
             ON canvas_acknowledgements(canvas_id, created_at);",
    )?;
    Ok(())
}

pub(super) fn exact_revision(
    conn: &Connection,
    canvas_id: &str,
    revision: i64,
    content_hash: &str,
) -> StoreResult<super::CanvasRevision> {
    let stored = revision_in(conn, canvas_id, revision)?
        .ok_or_else(|| not_found("canvas revision", &format!("{canvas_id}@{revision}")))?;
    if stored.content_hash != content_hash {
        return Err(StoreError::HashMismatch {
            entity: "canvas revision",
            id: format!("{canvas_id}@{revision}"),
            expected: content_hash.to_owned(),
            actual: stored.content_hash,
        });
    }
    Ok(stored)
}

fn validate_identity(label: &str, value: &str) -> StoreResult<()> {
    if value.trim().is_empty() {
        return Err(StoreError::Invalid(format!("{label} must not be empty")));
    }
    Ok(())
}

fn validate_message_ack(
    message: &CanvasMessage,
    new: &NewInstructionAcknowledgement,
    revision_len_utf16: u64,
) -> StoreResult<()> {
    if message.canvas_id != new.canvas_id
        || message.revision != new.revision
        || message.content_hash != new.content_hash
    {
        return Err(StoreError::Invalid(format!(
            "message {} does not name the supplied canvas revision and hash",
            message.id
        )));
    }
    let expected_range = match (message.start_utf16, message.end_utf16) {
        (Some(start), Some(end)) => (start, end),
        (None, None) => (0, revision_len_utf16),
        _ => {
            return Err(StoreError::Invalid(format!(
                "message {} has a partial stored selection",
                message.id
            )))
        }
    };
    if (new.start_utf16, new.end_utf16) != expected_range {
        return Err(StoreError::Invalid(format!(
            "acknowledgement range {}..{} does not match message {} range {}..{}",
            new.start_utf16, new.end_utf16, message.id, expected_range.0, expected_range.1
        )));
    }
    Ok(())
}

fn validate_direct_instruction(
    revision_sql: &str,
    start_utf16: u64,
    end_utf16: u64,
    selected: &str,
) -> StoreResult<()> {
    let (start_byte, end_byte) = utf16_byte_range(revision_sql, start_utf16, end_utf16)?;
    let starts_on_line =
        start_byte == 0 || revision_sql.as_bytes().get(start_byte.wrapping_sub(1)) == Some(&b'\n');
    let ends_on_line = end_byte == revision_sql.len()
        || revision_sql[end_byte..].starts_with('\n')
        || revision_sql[end_byte..].starts_with("\r\n")
        || selected.ends_with('\n');
    if !starts_on_line || !ends_on_line {
        return Err(StoreError::Invalid(
            "direct acknowledgement must select complete --# lines".into(),
        ));
    }

    let mut saw_line = false;
    for line in selected.lines() {
        let trimmed = line.trim();
        let Some(instruction) = trimmed.strip_prefix("--#") else {
            return Err(StoreError::Invalid(
                "direct acknowledgement may contain only --# instruction lines".into(),
            ));
        };
        if instruction.trim().is_empty() {
            return Err(StoreError::Invalid(
                "--# instruction lines must not be empty".into(),
            ));
        }
        saw_line = true;
    }
    if !saw_line {
        return Err(StoreError::Invalid(
            "direct acknowledgement must select a --# instruction".into(),
        ));
    }
    Ok(())
}

fn utf16_byte_range(text: &str, start_utf16: u64, end_utf16: u64) -> StoreResult<(usize, usize)> {
    if end_utf16 < start_utf16 {
        return Err(StoreError::Invalid(
            "UTF-16 selection end precedes its start".into(),
        ));
    }

    let mut units = 0_u64;
    let mut start_byte = if start_utf16 == 0 { Some(0) } else { None };
    let mut end_byte = if end_utf16 == 0 { Some(0) } else { None };
    for (byte, ch) in text.char_indices() {
        if units == start_utf16 {
            start_byte = Some(byte);
        }
        if units == end_utf16 {
            end_byte = Some(byte);
        }
        let next = units + ch.len_utf16() as u64;
        if (start_utf16 > units && start_utf16 < next) || (end_utf16 > units && end_utf16 < next) {
            return Err(StoreError::Invalid(
                "UTF-16 selection splits a surrogate pair".into(),
            ));
        }
        units = next;
    }
    if units == start_utf16 {
        start_byte = Some(text.len());
    }
    if units == end_utf16 {
        end_byte = Some(text.len());
    }
    match (start_byte, end_byte) {
        (Some(start), Some(end)) => Ok((start, end)),
        _ => Err(StoreError::Invalid(format!(
            "UTF-16 selection {start_utf16}..{end_utf16} exceeds document length {units}"
        ))),
    }
}

fn utf16_len(text: &str) -> u64 {
    text.encode_utf16().count() as u64
}

fn as_i64(value: u64) -> i64 {
    i64::try_from(value).expect("validated UTF-16 offsets must fit in i64")
}

const MESSAGE_SELECT: &str = "SELECT id, canvas_id, revision, content_hash, start_utf16, end_utf16,
            selection_sql, run_id, author, recipient, body,
            CAST(created_at AS VARCHAR)
     FROM canvas_messages";

fn message_in(conn: &Connection, id: &str) -> StoreResult<Option<CanvasMessage>> {
    conn.query_row(&format!("{MESSAGE_SELECT} WHERE id = ?"), [id], message_row)
        .optional()
        .map_err(StoreError::from)
}

fn message_row(row: &duckdb::Row<'_>) -> duckdb::Result<CanvasMessage> {
    let start: Option<i64> = row.get(4)?;
    let end: Option<i64> = row.get(5)?;
    Ok(CanvasMessage {
        id: row.get(0)?,
        canvas_id: row.get(1)?,
        revision: row.get(2)?,
        content_hash: row.get(3)?,
        start_utf16: start.map(|value| value as u64),
        end_utf16: end.map(|value| value as u64),
        selection_sql: row.get(6)?,
        run_id: row.get(7)?,
        author: row.get(8)?,
        recipient: row.get(9)?,
        body: row.get(10)?,
        created_at: row.get(11)?,
    })
}

const ACK_SELECT: &str = "SELECT id, canvas_id, message_id, revision, content_hash, start_utf16,
            end_utf16, instruction_sql, actor, note, CAST(created_at AS VARCHAR)
     FROM canvas_acknowledgements";

fn acknowledgement_in(conn: &Connection, id: &str) -> StoreResult<Option<CanvasAcknowledgement>> {
    conn.query_row(
        &format!("{ACK_SELECT} WHERE id = ?"),
        [id],
        acknowledgement_row,
    )
    .optional()
    .map_err(StoreError::from)
}

fn acknowledgement_by_identity(
    conn: &Connection,
    new: &NewInstructionAcknowledgement,
    actor: &str,
) -> StoreResult<Option<CanvasAcknowledgement>> {
    conn.query_row(
        &format!(
            "{ACK_SELECT}
             WHERE canvas_id = ? AND revision = ? AND start_utf16 = ?
               AND end_utf16 = ? AND actor = ? AND note = ?
               AND message_id IS NOT DISTINCT FROM ?"
        ),
        params![
            new.canvas_id,
            new.revision,
            as_i64(new.start_utf16),
            as_i64(new.end_utf16),
            actor,
            new.note,
            new.message_id,
        ],
        acknowledgement_row,
    )
    .optional()
    .map_err(StoreError::from)
}

fn acknowledgement_row(row: &duckdb::Row<'_>) -> duckdb::Result<CanvasAcknowledgement> {
    let start: i64 = row.get(5)?;
    let end: i64 = row.get(6)?;
    Ok(CanvasAcknowledgement {
        id: row.get(0)?,
        canvas_id: row.get(1)?,
        message_id: row.get(2)?,
        revision: row.get(3)?,
        content_hash: row.get(4)?,
        start_utf16: start as u64,
        end_utf16: end as u64,
        instruction_sql: row.get(7)?,
        actor: row.get(8)?,
        note: row.get(9)?,
        created_at: row.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use duckdb::Connection;
    use tempfile::tempdir;

    use super::*;
    use crate::store::{CanvasKind, NewCanvas, NewRunRequest};

    fn create_canvas(store: &Store, sql: &str) -> super::super::Canvas {
        store
            .create_canvas(NewCanvas {
                title: "coordination".into(),
                kind: CanvasKind::Agent,
                file_path: None,
                sql: sql.into(),
                author: "human".into(),
            })
            .unwrap()
    }

    fn store_with_pending_history() -> Store {
        let mut conn = Connection::open_in_memory().unwrap();
        super::super::migrate(&mut conn).unwrap();
        Store {
            conn: Mutex::new(conn),
            history: Mutex::new(None),
            history_enabled: true,
        }
    }

    #[test]
    fn utf16_slicing_rejects_half_a_surrogate_pair() {
        assert_eq!(slice_utf16("a😀b", 1, 3).unwrap(), "😀");
        assert!(matches!(
            slice_utf16("a😀b", 1, 2),
            Err(StoreError::Invalid(message)) if message.contains("surrogate")
        ));
        assert!(slice_utf16("a😀b", 0, 5).is_err());
    }

    #[test]
    fn message_preserves_historical_revision_and_reopens() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("coordination.duckdb");
        let (canvas_id, message_id, first_hash) = {
            let store = Store::open(&path).unwrap();
            let canvas = create_canvas(&store, "--# inspect 😀\nselect 1");
            let end = "--# inspect 😀".encode_utf16().count() as u64;
            let message = store
                .send_message(
                    NewCanvasMessage {
                        canvas_id: canvas.id.clone(),
                        revision: 1,
                        content_hash: canvas.content_hash.clone(),
                        start_utf16: Some(0),
                        end_utf16: Some(end),
                        run_id: None,
                        recipient: Some("agent".into()),
                        body: "Please follow this instruction.".into(),
                    },
                    "human",
                )
                .unwrap();
            assert_eq!(message.selection_sql.as_deref(), Some("--# inspect 😀"));
            store
                .save_canvas(&canvas.id, 1, "select 2", "agent")
                .unwrap();
            (canvas.id, message.id, canvas.content_hash)
        };

        let reopened = Store::open(&path).unwrap();
        let messages = reopened.list_messages(&canvas_id).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].id, message_id);
        assert_eq!(messages[0].revision, 1);
        assert_eq!(messages[0].content_hash, first_hash);
        assert_eq!(messages[0].selection_sql.as_deref(), Some("--# inspect 😀"));
    }

    #[test]
    fn message_rejects_mismatched_revision_hash_and_run() {
        let store = Store::open_in_memory().unwrap();
        let first = create_canvas(&store, "select 1");
        let second = create_canvas(&store, "select 2");
        let run = store
            .create_run_request(NewRunRequest {
                canvas_id: second.id,
                revision: 1,
                content_hash: second.content_hash,
                target: "local".into(),
                selection: None,
                requested_by: "human".into(),
            })
            .unwrap();
        let make = |hash: String, run_id: Option<String>| NewCanvasMessage {
            canvas_id: first.id.clone(),
            revision: 1,
            content_hash: hash,
            start_utf16: None,
            end_utf16: None,
            run_id,
            recipient: None,
            body: "context".into(),
        };
        assert!(matches!(
            store.send_message(make("wrong".into(), None), "human"),
            Err(StoreError::HashMismatch { .. })
        ));
        assert!(matches!(
            store.send_message(
                make(first.content_hash, Some(run.id)),
                "human"
            ),
            Err(StoreError::Invalid(message)) if message.contains("does not belong")
        ));
        assert!(store.list_messages(&first.id).unwrap().is_empty());
    }

    #[test]
    fn acknowledgement_is_exact_idempotent_and_durable() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("ack.duckdb");
        let (canvas_id, ack_id) = {
            let store = Store::open(&path).unwrap();
            let canvas = create_canvas(&store, "--# verify this\nselect 1");
            let end = "--# verify this".encode_utf16().count() as u64;
            let message = store
                .send_message(
                    NewCanvasMessage {
                        canvas_id: canvas.id.clone(),
                        revision: 1,
                        content_hash: canvas.content_hash.clone(),
                        start_utf16: Some(0),
                        end_utf16: Some(end),
                        run_id: None,
                        recipient: None,
                        body: "instruction".into(),
                    },
                    "human",
                )
                .unwrap();
            let new = NewInstructionAcknowledgement {
                canvas_id: canvas.id.clone(),
                message_id: Some(message.id),
                revision: 1,
                content_hash: canvas.content_hash,
                start_utf16: 0,
                end_utf16: end,
                note: "understood".into(),
            };
            let first = store.ack_instruction(new.clone(), "agent").unwrap();
            let duplicate = store.ack_instruction(new, "agent").unwrap();
            assert_eq!(duplicate.id, first.id);
            assert_eq!(first.instruction_sql, "--# verify this");
            (canvas.id, first.id)
        };

        let reopened = Store::open(&path).unwrap();
        let acknowledgements = reopened.list_acknowledgements(&canvas_id).unwrap();
        assert_eq!(acknowledgements.len(), 1);
        assert_eq!(acknowledgements[0].id, ack_id);
    }

    #[test]
    fn mutations_enqueue_history_once_in_the_authoritative_transaction() {
        let store = store_with_pending_history();
        let canvas = create_canvas(&store, "--# verify");
        let end = canvas.sql.encode_utf16().count() as u64;
        let message = store
            .send_message(
                NewCanvasMessage {
                    canvas_id: canvas.id.clone(),
                    revision: 1,
                    content_hash: canvas.content_hash.clone(),
                    start_utf16: Some(0),
                    end_utf16: Some(end),
                    run_id: None,
                    recipient: None,
                    body: "instruction".into(),
                },
                "human",
            )
            .unwrap();
        let new = NewInstructionAcknowledgement {
            canvas_id: canvas.id,
            message_id: Some(message.id),
            revision: 1,
            content_hash: canvas.content_hash,
            start_utf16: 0,
            end_utf16: end,
            note: "read".into(),
        };
        let first = store.ack_instruction(new.clone(), "agent").unwrap();
        let duplicate = store.ack_instruction(new, "agent").unwrap();
        assert_eq!(first.id, duplicate.id);

        let events = store.list_history_outbox().unwrap();
        assert_eq!(
            events
                .iter()
                .map(|event| event.operation.as_str())
                .collect::<Vec<_>>(),
            vec!["canvas.create", "message.send", "instruction.ack"]
        );
    }

    #[test]
    fn whole_page_message_requires_whole_page_ack_range() {
        let store = Store::open_in_memory().unwrap();
        let canvas = create_canvas(&store, "--# inspect\nselect 1");
        let message = store
            .send_message(
                NewCanvasMessage {
                    canvas_id: canvas.id.clone(),
                    revision: 1,
                    content_hash: canvas.content_hash.clone(),
                    start_utf16: None,
                    end_utf16: None,
                    run_id: None,
                    recipient: None,
                    body: "whole page".into(),
                },
                "human",
            )
            .unwrap();
        let full_len = canvas.sql.encode_utf16().count() as u64;
        let new = NewInstructionAcknowledgement {
            canvas_id: canvas.id,
            message_id: Some(message.id),
            revision: 1,
            content_hash: canvas.content_hash,
            start_utf16: 0,
            end_utf16: full_len - 1,
            note: String::new(),
        };
        assert!(matches!(
            store.ack_instruction(new, "agent"),
            Err(StoreError::Invalid(message)) if message.contains("does not match")
        ));
    }

    #[test]
    fn direct_ack_accepts_only_complete_nonempty_directives() {
        let store = Store::open_in_memory().unwrap();
        let sql = "select 0\n  --# first\n--# second\nselect 1";
        let canvas = create_canvas(&store, sql);
        let start = "select 0\n".encode_utf16().count() as u64;
        let instruction = "  --# first\n--# second";
        let end = start + instruction.encode_utf16().count() as u64;
        let valid = NewInstructionAcknowledgement {
            canvas_id: canvas.id.clone(),
            message_id: None,
            revision: 1,
            content_hash: canvas.content_hash.clone(),
            start_utf16: start,
            end_utf16: end,
            note: "read".into(),
        };
        let ack = store.ack_instruction(valid, "agent").unwrap();
        assert_eq!(ack.instruction_sql, instruction);

        let partial = NewInstructionAcknowledgement {
            canvas_id: canvas.id.clone(),
            message_id: None,
            revision: 1,
            content_hash: canvas.content_hash.clone(),
            start_utf16: start + 2,
            end_utf16: end,
            note: "spoof".into(),
        };
        assert!(matches!(
            store.ack_instruction(partial, "agent"),
            Err(StoreError::Invalid(message)) if message.contains("complete")
        ));

        let non_directive_start = 0;
        let non_directive_end = "select 0".encode_utf16().count() as u64;
        assert!(store
            .ack_instruction(
                NewInstructionAcknowledgement {
                    canvas_id: canvas.id,
                    message_id: None,
                    revision: 1,
                    content_hash: canvas.content_hash,
                    start_utf16: non_directive_start,
                    end_utf16: non_directive_end,
                    note: "no".into(),
                },
                "agent",
            )
            .is_err());
    }
}
