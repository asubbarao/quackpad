//! App-owned DuckLake journal for durable, queryable operation history.
//!
//! The ordinary DuckDB store remains authoritative for constraints, CAS, and
//! state transitions. This module adds one immutable DuckLake row and snapshot
//! after each successful logical store mutation. Keeping the journal attached
//! to the store connection also makes `quackpad_history.main.operation_history`
//! and DuckLake's native metadata functions visible to a cloned connection
//! served by Quackapi.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use duckdb::{params, Connection, OptionalExt};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const HISTORY_CATALOG: &str = "quackpad_history";
pub const HISTORY_TABLE: &str = "quackpad_history.main.operation_history";

#[derive(Debug)]
pub enum HistoryError {
    Database(duckdb::Error),
    Io(std::io::Error),
    Invalid(String),
    SnapshotMismatch { expected: i64, actual: Option<i64> },
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(error) => write!(f, "{error}"),
            Self::Io(error) => write!(f, "{error}"),
            Self::Invalid(message) => f.write_str(message),
            Self::SnapshotMismatch { expected, actual } => write!(
                f,
                "DuckLake history committed snapshot {actual:?}; expected {expected}"
            ),
        }
    }
}

impl std::error::Error for HistoryError {}

impl From<duckdb::Error> for HistoryError {
    fn from(value: duckdb::Error) -> Self {
        Self::Database(value)
    }
}

impl From<std::io::Error> for HistoryError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

pub type HistoryResult<T> = Result<T, HistoryError>;

#[derive(Debug, Clone)]
pub struct HistoryConfig {
    pub metadata_path: PathBuf,
    pub data_path: PathBuf,
    /// An already installed, ABI-matching DuckLake artifact. `None` uses
    /// `LOAD ducklake`; this module never installs or force-installs extensions.
    pub extension_path: Option<PathBuf>,
}

impl HistoryConfig {
    pub fn new(metadata_path: PathBuf, data_path: PathBuf) -> Self {
        Self {
            metadata_path,
            data_path,
            extension_path: None,
        }
    }

    pub fn for_store(store_path: &Path) -> Self {
        let metadata_path = store_path.with_extension("history.ducklake");
        let data_path = PathBuf::from(format!("{}.files", metadata_path.display()));
        Self::new(metadata_path, data_path)
    }

    pub fn with_extension_path(mut self, extension_path: PathBuf) -> Self {
        self.extension_path = Some(extension_path);
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewHistoryEntry {
    pub operation: String,
    pub entity_type: String,
    pub entity_id: String,
    pub author: String,
    pub message: String,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub operation_id: String,
    pub snapshot_id: i64,
    pub operation: String,
    pub entity_type: String,
    pub entity_id: String,
    pub author: String,
    pub message: String,
    pub payload_json: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySnapshot {
    pub snapshot_id: i64,
    pub snapshot_time: String,
    pub author: Option<String>,
    pub commit_message: Option<String>,
    pub changes: String,
}

#[derive(Debug, Clone)]
pub struct HistoryJournal {
    metadata_path: PathBuf,
    data_path: PathBuf,
}

impl HistoryJournal {
    /// Loads DuckLake without installing it, attaches the persistent catalog,
    /// and creates the append-only application table on first use.
    pub fn attach(conn: &Connection, config: &HistoryConfig) -> HistoryResult<Self> {
        validate_path(&config.metadata_path, "metadata_path")?;
        validate_path(&config.data_path, "data_path")?;
        if let Some(parent) = config.metadata_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir_all(&config.data_path)?;

        match &config.extension_path {
            Some(path) => {
                validate_path(path, "extension_path")?;
                conn.execute_batch(&format!("LOAD {};", sql_quote(path_string(path)?)))?;
            }
            None => conn.execute_batch("LOAD ducklake;")?,
        }
        conn.execute_batch(&format!(
            "ATTACH {} AS {HISTORY_CATALOG} (
                 DATA_PATH {},
                 DATA_INLINING_ROW_LIMIT 0
             );
             CREATE TABLE IF NOT EXISTS {HISTORY_TABLE} (
                 operation_id VARCHAR,
                 snapshot_id BIGINT,
                 operation VARCHAR,
                 entity_type VARCHAR,
                 entity_id VARCHAR,
                 author VARCHAR,
                 message VARCHAR,
                 payload_json VARCHAR,
                 created_at TIMESTAMPTZ
             );",
            sql_quote(&format!("ducklake:{}", path_string(&config.metadata_path)?)),
            sql_quote(path_string(&config.data_path)?),
        ))?;

        Ok(Self {
            metadata_path: config.metadata_path.clone(),
            data_path: config.data_path.clone(),
        })
    }

    pub fn metadata_path(&self) -> &Path {
        &self.metadata_path
    }

    pub fn data_path(&self) -> &Path {
        &self.data_path
    }

    /// Appends exactly one row and one DuckLake snapshot. Call this only after
    /// the authoritative store mutation succeeds; cross-catalog atomicity is
    /// deliberately not claimed.
    pub fn append(
        &self,
        conn: &mut Connection,
        new: &NewHistoryEntry,
    ) -> HistoryResult<HistoryEntry> {
        self.append_with_id(conn, &Uuid::new_v4().to_string(), new)
    }

    /// Delivers one authoritative outbox event. Replaying an event whose ID
    /// and contents already exist is a read-only success, so a crash between
    /// the DuckLake commit and the outbox acknowledgement cannot create a
    /// second snapshot.
    pub fn append_with_id(
        &self,
        conn: &mut Connection,
        operation_id: &str,
        new: &NewHistoryEntry,
    ) -> HistoryResult<HistoryEntry> {
        validate_entry(new)?;
        if operation_id.trim().is_empty() {
            return Err(HistoryError::Invalid(
                "operation_id must not be empty".into(),
            ));
        }
        let payload_json = serde_json::to_string(&new.payload)
            .map_err(|error| HistoryError::Invalid(format!("invalid history payload: {error}")))?;
        if let Some(existing) = self.get(conn, operation_id)? {
            if existing.operation == new.operation
                && existing.entity_type == new.entity_type
                && existing.entity_id == new.entity_id
                && existing.author == new.author
                && existing.message == new.message
                && existing.payload_json == payload_json
            {
                return Ok(existing);
            }
            return Err(HistoryError::Invalid(format!(
                "history event {operation_id} already exists with different contents"
            )));
        }
        let tx = conn.transaction()?;
        let snapshot_id: i64 = tx.query_row(
            &format!("SELECT id + 1 FROM {HISTORY_CATALOG}.current_snapshot()"),
            [],
            |row| row.get(0),
        )?;
        tx.execute(
            &format!(
                "INSERT INTO {HISTORY_TABLE}
                 (operation_id, snapshot_id, operation, entity_type, entity_id,
                  author, message, payload_json, created_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, current_timestamp)"
            ),
            params![
                operation_id,
                snapshot_id,
                new.operation,
                new.entity_type,
                new.entity_id,
                new.author,
                new.message,
                payload_json,
            ],
        )?;
        tx.execute(
            &format!("CALL {HISTORY_CATALOG}.set_commit_message(?, ?)"),
            params![new.author, new.message],
        )?;
        tx.commit()?;

        let actual: Option<i64> = conn
            .query_row(
                &format!("SELECT id FROM {HISTORY_CATALOG}.last_committed_snapshot()"),
                [],
                |row| row.get(0),
            )
            .optional()?;
        if actual != Some(snapshot_id) {
            return Err(HistoryError::SnapshotMismatch {
                expected: snapshot_id,
                actual,
            });
        }
        self.get(conn, operation_id)?
            .ok_or_else(|| HistoryError::Invalid("committed history row was not found".into()))
    }

    pub fn get(
        &self,
        conn: &Connection,
        operation_id: &str,
    ) -> HistoryResult<Option<HistoryEntry>> {
        conn.query_row(
            &format!(
                "SELECT operation_id, snapshot_id, operation, entity_type, entity_id,
                        author, message, payload_json, CAST(created_at AS VARCHAR)
                 FROM {HISTORY_TABLE} WHERE operation_id = ?"
            ),
            [operation_id],
            history_row,
        )
        .optional()
        .map_err(HistoryError::from)
    }

    pub fn list(&self, conn: &Connection) -> HistoryResult<Vec<HistoryEntry>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT operation_id, snapshot_id, operation, entity_type, entity_id,
                    author, message, payload_json, CAST(created_at AS VARCHAR)
             FROM {HISTORY_TABLE} ORDER BY snapshot_id, operation_id"
        ))?;
        let rows = stmt.query_map([], history_row)?;
        rows.map(|row| row.map_err(HistoryError::from)).collect()
    }

    pub fn snapshots(&self, conn: &Connection) -> HistoryResult<Vec<HistorySnapshot>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT snapshot_id, CAST(snapshot_time AS VARCHAR), author, commit_message,
                    CAST(changes AS VARCHAR)
             FROM {HISTORY_CATALOG}.snapshots() ORDER BY snapshot_id"
        ))?;
        let rows = stmt.query_map([], |row| {
            Ok(HistorySnapshot {
                snapshot_id: row.get(0)?,
                snapshot_time: row.get(1)?,
                author: row.get(2)?,
                commit_message: row.get(3)?,
                changes: row.get(4)?,
            })
        })?;
        rows.map(|row| row.map_err(HistoryError::from)).collect()
    }
}

fn history_row(row: &duckdb::Row<'_>) -> duckdb::Result<HistoryEntry> {
    Ok(HistoryEntry {
        operation_id: row.get(0)?,
        snapshot_id: row.get(1)?,
        operation: row.get(2)?,
        entity_type: row.get(3)?,
        entity_id: row.get(4)?,
        author: row.get(5)?,
        message: row.get(6)?,
        payload_json: row.get(7)?,
        created_at: row.get(8)?,
    })
}

fn validate_entry(entry: &NewHistoryEntry) -> HistoryResult<()> {
    for (name, value) in [
        ("operation", &entry.operation),
        ("entity_type", &entry.entity_type),
        ("entity_id", &entry.entity_id),
        ("author", &entry.author),
        ("message", &entry.message),
    ] {
        if value.trim().is_empty() {
            return Err(HistoryError::Invalid(format!("{name} must not be empty")));
        }
    }
    Ok(())
}

fn validate_path(path: &Path, name: &str) -> HistoryResult<()> {
    if path.as_os_str().is_empty() {
        return Err(HistoryError::Invalid(format!("{name} must not be empty")));
    }
    Ok(())
}

fn path_string(path: &Path) -> HistoryResult<&str> {
    path.to_str()
        .ok_or_else(|| HistoryError::Invalid(format!("path is not valid UTF-8: {path:?}")))
}

fn sql_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extension_path() -> Option<PathBuf> {
        std::env::var_os("DUCKLAKE_EXTENSION_PATH").map(PathBuf::from)
    }

    #[test]
    fn derives_history_paths_without_touching_the_store_file() {
        let config = HistoryConfig::for_store(Path::new("/tmp/quackpad.duckdb"));
        assert_eq!(
            config.metadata_path,
            Path::new("/tmp/quackpad.history.ducklake")
        );
        assert_eq!(
            config.data_path,
            Path::new("/tmp/quackpad.history.ducklake.files")
        );
    }

    #[test]
    fn rejects_an_entry_without_author_or_message() {
        let entry = NewHistoryEntry {
            operation: "canvas.create".into(),
            entity_type: "canvas".into(),
            entity_id: "canvas-1".into(),
            author: "".into(),
            message: "create canvas".into(),
            payload: serde_json::json!({}),
        };
        assert!(matches!(
            validate_entry(&entry),
            Err(HistoryError::Invalid(message)) if message == "author must not be empty"
        ));
    }

    #[test]
    fn persists_snapshots_and_exposes_history_to_a_cloned_connection() {
        let Some(extension_path) = extension_path() else {
            eprintln!("DUCKLAKE_EXTENSION_PATH not set; skipping live DuckLake history test");
            return;
        };
        let directory = tempfile::tempdir().unwrap();
        let config = HistoryConfig::new(
            directory.path().join("metadata.ducklake"),
            directory.path().join("data"),
        )
        .with_extension_path(extension_path);
        let mut conn = Connection::open_in_memory().unwrap();
        let journal = HistoryJournal::attach(&conn, &config).unwrap();

        let first = journal
            .append(
                &mut conn,
                &NewHistoryEntry {
                    operation: "canvas.create".into(),
                    entity_type: "canvas".into(),
                    entity_id: "canvas-1".into(),
                    author: "alice".into(),
                    message: "create shared canvas".into(),
                    payload: serde_json::json!({"revision": 1, "sql": "select 1"}),
                },
            )
            .unwrap();
        let second = journal
            .append(
                &mut conn,
                &NewHistoryEntry {
                    operation: "canvas.save".into(),
                    entity_type: "canvas".into(),
                    entity_id: "canvas-1".into(),
                    author: "bob".into(),
                    message: "save revision 2".into(),
                    payload: serde_json::json!({"revision": 2, "sql": "select 2"}),
                },
            )
            .unwrap();
        assert_eq!(second.snapshot_id, first.snapshot_id + 1);
        let replayed = journal
            .append_with_id(
                &mut conn,
                &first.operation_id,
                &NewHistoryEntry {
                    operation: "canvas.create".into(),
                    entity_type: "canvas".into(),
                    entity_id: "canvas-1".into(),
                    author: "alice".into(),
                    message: "create shared canvas".into(),
                    payload: serde_json::json!({"revision": 1, "sql": "select 1"}),
                },
            )
            .unwrap();
        assert_eq!(replayed, first);

        let clone = conn.try_clone().unwrap();
        let visible_to_quackapi: i64 = clone
            .query_row(
                &format!("SELECT count(*) FROM {HISTORY_TABLE}"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(visible_to_quackapi, 2);
        let native_snapshots_visible_to_quackapi: i64 = clone
            .query_row(
                &format!(
                    "SELECT count(*) FROM {HISTORY_CATALOG}.snapshots() WHERE author IS NOT NULL"
                ),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(native_snapshots_visible_to_quackapi, 2);

        let snapshots = journal.snapshots(&conn).unwrap();
        let logical_snapshots: Vec<_> = snapshots
            .iter()
            .filter(|snapshot| snapshot.author.is_some())
            .collect();
        assert_eq!(logical_snapshots.len(), 2);
        assert_eq!(logical_snapshots[0].author.as_deref(), Some("alice"));
        assert_eq!(
            logical_snapshots[0].commit_message.as_deref(),
            Some("create shared canvas")
        );
        assert_eq!(logical_snapshots[1].author.as_deref(), Some("bob"));
        assert_eq!(
            logical_snapshots[1].commit_message.as_deref(),
            Some("save revision 2")
        );

        drop(clone);
        drop(conn);
        let reopened = Connection::open_in_memory().unwrap();
        let reopened_journal = HistoryJournal::attach(&reopened, &config).unwrap();
        let entries = reopened_journal.list(&reopened).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].operation_id, first.operation_id);
        assert_eq!(entries[1].operation_id, second.operation_id);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&entries[1].payload_json).unwrap(),
            serde_json::json!({"revision": 2, "sql": "select 2"})
        );

        let parquet_files = walk_files(&config.data_path)
            .into_iter()
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "parquet")
            })
            .count();
        assert!(
            parquet_files >= 2,
            "expected persisted Parquet files, got {parquet_files}"
        );
    }

    fn walk_files(root: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let Ok(entries) = fs::read_dir(root) else {
            return files;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                files.extend(walk_files(&path));
            } else {
                files.push(path);
            }
        }
        files
    }
}
