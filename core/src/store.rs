//! Persistent, versioned state for canvases and their runs.
//!
//! This database is deliberately independent from [`crate::Engine`]. The
//! editor's Engine connection owns session state (ATTACHes, temp tables and
//! variables); this store owns durable coordination metadata only.

use std::fmt;
use std::path::Path;
use std::sync::Mutex;

use duckdb::{params, Config, Connection, OptionalExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::history::{HistoryConfig, HistoryJournal, NewHistoryEntry};

mod communication;
pub mod feedback;
pub mod pads;
pub use communication::{
    slice_utf16, CanvasAcknowledgement, CanvasMessage, NewCanvasMessage,
    NewInstructionAcknowledgement,
};

const SCHEMA_VERSION: i64 = 5;
const HISTORY_SERVICE_AUTHOR: &str = "quackpad";

#[derive(Debug)]
pub enum StoreError {
    Database(duckdb::Error),
    NotFound {
        entity: &'static str,
        id: String,
    },
    Conflict {
        canvas_id: String,
        expected: i64,
        actual: i64,
    },
    HashMismatch {
        entity: &'static str,
        id: String,
        expected: String,
        actual: String,
    },
    Invalid(String),
    InvalidTransition {
        run_id: String,
        from: RunState,
        to: RunState,
    },
    UnsupportedSchema(i64),
    Poisoned,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(e) => write!(f, "{e}"),
            Self::NotFound { entity, id } => write!(f, "{entity} {id} was not found"),
            Self::Conflict { canvas_id, expected, actual } => write!(
                f,
                "canvas {canvas_id} changed: expected revision {expected}, current revision is {actual}"
            ),
            Self::HashMismatch { entity, id, expected, actual } => write!(
                f,
                "{entity} {id} hash changed: expected {expected}, actual hash is {actual}"
            ),
            Self::Invalid(message) => f.write_str(message),
            Self::InvalidTransition { run_id, from, to } => {
                write!(f, "run {run_id} cannot move from {from} to {to}")
            }
            Self::UnsupportedSchema(version) => {
                write!(f, "unsupported Quackpad store schema version {version}")
            }
            Self::Poisoned => f.write_str("Quackpad store lock was poisoned"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<duckdb::Error> for StoreError {
    fn from(value: duckdb::Error) -> Self {
        Self::Database(value)
    }
}

pub type StoreResult<T> = Result<T, StoreError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanvasKind {
    Agent,
    File,
}

impl CanvasKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::File => "file",
        }
    }

    fn parse(value: String) -> StoreResult<Self> {
        match value.as_str() {
            "agent" => Ok(Self::Agent),
            "file" => Ok(Self::File),
            _ => Err(StoreError::Invalid(format!("unknown canvas kind {value}"))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewCanvas {
    pub title: String,
    pub kind: CanvasKind,
    pub file_path: Option<String>,
    pub sql: String,
    pub author: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Canvas {
    pub id: String,
    pub title: String,
    pub kind: CanvasKind,
    pub file_path: Option<String>,
    pub revision: i64,
    pub content_hash: String,
    pub sql: String,
    pub author: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanvasRevision {
    pub canvas_id: String,
    pub revision: i64,
    pub content_hash: String,
    pub sql: String,
    pub author: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Approval {
    pub id: String,
    pub canvas_id: String,
    pub revision: i64,
    pub content_hash: String,
    pub reviewer: String,
    pub created_at: String,
    /// Whether this approval still names the current canvas head.
    pub current: bool,
}

/// Exact location of SQL being replaced. These values are copied into the
/// immutable proposal rather than looked up later from a moving Git branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceProvenance {
    pub repo: String,
    #[serde(rename = "ref")]
    pub source_ref: String,
    pub path: String,
    pub blob_hash: String,
    pub span_start: u64,
    pub span_end: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewReviewProposal {
    pub canvas_id: String,
    pub source: SourceProvenance,
    pub original_sql: String,
    pub replacement_revision: i64,
    pub replacement_hash: String,
    pub diff_text: String,
    pub pr_url: Option<String>,
    pub head_sha: Option<String>,
    pub proposer: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewProposal {
    pub id: String,
    pub canvas_id: String,
    pub source: SourceProvenance,
    pub original_sql: String,
    pub replacement_revision: i64,
    pub replacement_hash: String,
    pub diff_text: String,
    pub diff_hash: String,
    pub pr_url: Option<String>,
    pub head_sha: Option<String>,
    pub proposer: String,
    pub created_at: String,
}

/// Human approval of a review proposal. This records review only; it does not
/// merge a PR or claim that its head still matches a remote repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalApproval {
    pub id: String,
    pub proposal_id: String,
    pub diff_hash: String,
    pub replacement_revision: i64,
    pub replacement_hash: String,
    pub pr_head_sha: Option<String>,
    pub reviewer: String,
    pub created_at: String,
    /// Whether the approved replacement is still the canvas head.
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSelection {
    /// Monaco/JavaScript UTF-16 offset in the revision snapshot.
    pub start_utf16: u64,
    /// Monaco/JavaScript UTF-16 offset in the revision snapshot.
    pub end_utf16: u64,
    /// Exact selected text sent to the Engine. Kept to avoid lossy offset conversion.
    pub sql: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewRunRequest {
    pub canvas_id: String,
    pub revision: i64,
    pub content_hash: String,
    pub target: String,
    pub selection: Option<RunSelection>,
    pub requested_by: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Unknown,
}

impl RunState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
        }
    }

    fn parse(value: String) -> StoreResult<Self> {
        match value.as_str() {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            "unknown" => Ok(Self::Unknown),
            _ => Err(StoreError::Invalid(format!("unknown run state {value}"))),
        }
    }
}

impl fmt::Display for RunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRequest {
    pub id: String,
    pub canvas_id: String,
    pub revision: i64,
    pub content_hash: String,
    /// Full immutable canvas revision used to create the request.
    pub revision_sql: String,
    /// Exact SQL sent to the Engine (selection or full revision).
    pub sql: String,
    pub selection: Option<RunSelection>,
    pub target: String,
    pub requested_by: String,
    pub state: RunState,
    pub cancel_requested: bool,
    pub result: Option<serde_json::Value>,
    pub error: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryOutboxEvent {
    pub event_id: String,
    pub operation: String,
    pub entity_type: String,
    pub entity_id: String,
    pub author: String,
    pub message: String,
    pub payload_json: String,
    pub created_at: String,
    pub delivered_at: Option<String>,
    pub attempts: i64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryStatus {
    pub enabled: bool,
    pub available: bool,
    pub pending: i64,
    pub failed: i64,
    pub last_error: Option<String>,
}

struct HistoryDelivery {
    config: HistoryConfig,
    journal: Option<HistoryJournal>,
    initialization_error: Option<String>,
}

/// A synchronized connection to Quackpad's app-owned metadata database.
pub struct Store {
    conn: Mutex<Connection>,
    history: Mutex<Option<HistoryDelivery>>,
    history_enabled: bool,
}

impl Store {
    pub fn open(path: &Path) -> StoreResult<Self> {
        Self::open_with_config(path, Config::default())
    }

    pub fn open_with_config(path: &Path, config: Config) -> StoreResult<Self> {
        let mut conn = Connection::open_with_flags(path, config)?;
        pads::backup_before_migration(&conn, path)?;
        migrate(&mut conn)?;
        trim_oversized_results(&mut conn)?;
        recover_interrupted_runs(&mut conn, false)?;
        Ok(Self {
            conn: Mutex::new(conn),
            history: Mutex::new(None),
            history_enabled: false,
        })
    }

    /// Opens the authoritative store with an app-owned DuckLake history
    /// journal. Failure to attach or deliver history is exposed through
    /// [`Store::history_status`] and never changes the result of an already
    /// committed authoritative mutation.
    pub fn open_with_history(
        path: &Path,
        config: Config,
        history_config: HistoryConfig,
    ) -> StoreResult<Self> {
        let mut conn = Connection::open_with_flags(path, config)?;
        pads::backup_before_migration(&conn, path)?;
        migrate(&mut conn)?;
        trim_oversized_results(&mut conn)?;
        recover_interrupted_runs(&mut conn, true)?;
        let (journal, initialization_error) = match HistoryJournal::attach(&conn, &history_config) {
            Ok(journal) => (Some(journal), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let store = Self {
            conn: Mutex::new(conn),
            history: Mutex::new(Some(HistoryDelivery {
                config: history_config,
                journal,
                initialization_error,
            })),
            history_enabled: true,
        };
        let _ = store.flush_history();
        Ok(store)
    }

    #[cfg(test)]
    fn open_in_memory() -> StoreResult<Self> {
        let mut conn = Connection::open_in_memory()?;
        migrate(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            history: Mutex::new(None),
            history_enabled: false,
        })
    }

    pub fn create_canvas(&self, new: NewCanvas) -> StoreResult<Canvas> {
        validate_canvas(&new)?;
        let id = Uuid::new_v4().to_string();
        let hash = content_hash(&new.sql);
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO canvases
             (id, title, kind, file_path, current_revision, content_hash, created_at, updated_at)
             VALUES (?, ?, ?, ?, 1, ?, current_timestamp, current_timestamp)",
            params![id, new.title, new.kind.as_str(), new.file_path, hash],
        )?;
        tx.execute(
            "INSERT INTO canvas_revisions
             (canvas_id, revision, content_hash, sql, author, created_at)
             VALUES (?, 1, ?, ?, ?, current_timestamp)",
            params![id, hash, new.sql, new.author],
        )?;
        tx.execute("INSERT INTO pad_state (canvas_id, session_group) VALUES (?, ?)", params![id, id])?;
        enqueue_history(
            &tx,
            self.history_enabled,
            &history_event(
                "canvas.create",
                "canvas",
                &id,
                &new.author,
                format!("Create canvas {} revision 1", id),
                serde_json::json!({
                    "revision": 1,
                    "content_hash": hash,
                    "kind": new.kind.as_str(),
                    "file_path": new.file_path,
                }),
            ),
        )?;
        let canvas = canvas_in(&tx, &id)?.expect("inserted canvas must exist");
        tx.commit()?;
        self.flush_history_with_connection(&mut conn);
        Ok(canvas)
    }

    pub fn get_canvas(&self, id: &str) -> StoreResult<Option<Canvas>> {
        canvas_in(&*self.lock()?, id)
    }

    /// Opens another connection to the same in-process DuckDB DatabaseInstance.
    ///
    /// The app-owned quackapi server must be started with this clone. Reopening
    /// the file by path can create a competing instance with different settings
    /// and does not satisfy the shared-store contract.
    pub fn try_clone_connection(&self) -> StoreResult<Connection> {
        Ok(self.lock()?.try_clone()?)
    }

    pub fn list_canvases(&self) -> StoreResult<Vec<Canvas>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "{} ORDER BY c.updated_at DESC, c.id",
            CANVAS_SELECT
        ))?;
        let rows = stmt.query_map([], canvas_row)?;
        rows.map(|row| row.map_err(StoreError::from)).collect()
    }

    pub fn save_canvas(
        &self,
        canvas_id: &str,
        expected_revision: i64,
        sql: &str,
        author: &str,
    ) -> StoreResult<CanvasRevision> {
        if expected_revision < 1 {
            return Err(StoreError::Invalid(
                "expected_revision must be positive".into(),
            ));
        }
        if author.trim().is_empty() {
            return Err(StoreError::Invalid("author must not be empty".into()));
        }
        let hash = content_hash(sql);
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let current = current_revision(&tx, canvas_id)?;
        if current != expected_revision {
            return Err(StoreError::Conflict {
                canvas_id: canvas_id.into(),
                expected: expected_revision,
                actual: current,
            });
        }
        let revision = current + 1;
        let changed = tx.execute(
            "UPDATE canvases
             SET current_revision = ?, content_hash = ?, updated_at = current_timestamp
             WHERE id = ? AND current_revision = ?",
            params![revision, hash, canvas_id, expected_revision],
        )?;
        if changed != 1 {
            let actual = current_revision(&tx, canvas_id)?;
            return Err(StoreError::Conflict {
                canvas_id: canvas_id.into(),
                expected: expected_revision,
                actual,
            });
        }
        tx.execute(
            "INSERT INTO canvas_revisions
             (canvas_id, revision, content_hash, sql, author, created_at)
             VALUES (?, ?, ?, ?, ?, current_timestamp)",
            params![canvas_id, revision, hash, sql, author],
        )?;
        enqueue_history(
            &tx,
            self.history_enabled,
            &history_event(
                "canvas.save",
                "canvas",
                canvas_id,
                author,
                format!("Save canvas {canvas_id} revision {revision}"),
                serde_json::json!({"revision": revision, "content_hash": hash}),
            ),
        )?;
        let saved = revision_in(&tx, canvas_id, revision)?.expect("inserted revision must exist");
        tx.commit()?;
        self.flush_history_with_connection(&mut conn);
        Ok(saved)
    }

    pub fn get_revision(
        &self,
        canvas_id: &str,
        revision: i64,
    ) -> StoreResult<Option<CanvasRevision>> {
        revision_in(&*self.lock()?, canvas_id, revision)
    }

    pub fn list_revisions(&self, canvas_id: &str) -> StoreResult<Vec<CanvasRevision>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT canvas_id, revision, content_hash, sql, author, CAST(created_at AS VARCHAR)
             FROM canvas_revisions WHERE canvas_id = ? ORDER BY revision",
        )?;
        let rows = stmt.query_map([canvas_id], revision_row)?;
        rows.map(|row| row.map_err(StoreError::from)).collect()
    }

    pub fn approve_current_revision(
        &self,
        canvas_id: &str,
        revision: i64,
        content_hash: &str,
        reviewer: &str,
    ) -> StoreResult<Approval> {
        if reviewer.trim().is_empty() {
            return Err(StoreError::Invalid("reviewer must not be empty".into()));
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let canvas = canvas_in(&tx, canvas_id)?.ok_or_else(|| not_found("canvas", canvas_id))?;
        if canvas.revision != revision || canvas.content_hash != content_hash {
            return Err(StoreError::Conflict {
                canvas_id: canvas_id.into(),
                expected: revision,
                actual: canvas.revision,
            });
        }
        let id = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO approvals
             (id, canvas_id, revision, content_hash, reviewer, created_at)
             VALUES (?, ?, ?, ?, ?, current_timestamp)",
            params![id, canvas_id, revision, content_hash, reviewer],
        )?;
        enqueue_history(
            &tx,
            self.history_enabled,
            &history_event(
                "revision.approve",
                "approval",
                &id,
                reviewer,
                format!("Approve canvas {canvas_id} revision {revision}"),
                serde_json::json!({
                    "canvas_id": canvas_id,
                    "revision": revision,
                    "content_hash": content_hash,
                }),
            ),
        )?;
        let approval = approval_in(&tx, &id)?.ok_or_else(|| not_found("approval", &id))?;
        tx.commit()?;
        self.flush_history_with_connection(&mut conn);
        Ok(approval)
    }

    pub fn list_approvals(&self, canvas_id: &str) -> StoreResult<Vec<Approval>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT a.id, a.canvas_id, a.revision, a.content_hash, a.reviewer,
                    CAST(a.created_at AS VARCHAR),
                    a.revision = c.current_revision AND a.content_hash = c.content_hash
             FROM approvals a JOIN canvases c ON c.id = a.canvas_id
             WHERE a.canvas_id = ? ORDER BY a.created_at, a.id",
        )?;
        let rows = stmt.query_map([canvas_id], approval_row)?;
        rows.map(|row| row.map_err(StoreError::from)).collect()
    }

    pub fn create_review_proposal(&self, new: NewReviewProposal) -> StoreResult<ReviewProposal> {
        validate_proposal(&new)?;
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let revision =
            revision_in(&tx, &new.canvas_id, new.replacement_revision)?.ok_or_else(|| {
                not_found(
                    "canvas revision",
                    &format!("{}@{}", new.canvas_id, new.replacement_revision),
                )
            })?;
        if revision.content_hash != new.replacement_hash {
            return Err(StoreError::HashMismatch {
                entity: "canvas revision",
                id: format!("{}@{}", new.canvas_id, new.replacement_revision),
                expected: new.replacement_hash,
                actual: revision.content_hash,
            });
        }
        let id = Uuid::new_v4().to_string();
        let diff_hash = content_hash(&new.diff_text);
        tx.execute(
            "INSERT INTO review_proposals
             (id, canvas_id, source_repo, source_ref, source_path, source_blob_hash,
              source_span_start, source_span_end, original_sql, replacement_revision,
              replacement_hash, diff_text, diff_hash, pr_url, head_sha, proposer, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, current_timestamp)",
            params![
                id,
                new.canvas_id,
                new.source.repo,
                new.source.source_ref,
                new.source.path,
                new.source.blob_hash,
                new.source.span_start as i64,
                new.source.span_end as i64,
                new.original_sql,
                new.replacement_revision,
                new.replacement_hash,
                new.diff_text,
                diff_hash,
                new.pr_url,
                new.head_sha,
                new.proposer
            ],
        )?;
        enqueue_history(
            &tx,
            self.history_enabled,
            &history_event(
                "proposal.create",
                "review_proposal",
                &id,
                &new.proposer,
                format!("Create review proposal {id} for canvas {}", new.canvas_id),
                serde_json::json!({
                    "canvas_id": new.canvas_id,
                    "replacement_revision": new.replacement_revision,
                    "replacement_hash": new.replacement_hash,
                    "diff_hash": diff_hash,
                    "pr_url": new.pr_url,
                    "head_sha": new.head_sha,
                }),
            ),
        )?;
        let proposal = proposal_in(&tx, &id)?.ok_or_else(|| not_found("review proposal", &id))?;
        tx.commit()?;
        self.flush_history_with_connection(&mut conn);
        Ok(proposal)
    }

    pub fn get_review_proposal(&self, id: &str) -> StoreResult<Option<ReviewProposal>> {
        proposal_in(&*self.lock()?, id)
    }

    pub fn list_review_proposals(&self, canvas_id: &str) -> StoreResult<Vec<ReviewProposal>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "{} WHERE canvas_id = ? ORDER BY created_at, id",
            PROPOSAL_SELECT
        ))?;
        let rows = stmt.query_map([canvas_id], proposal_row)?;
        rows.map(|row| row.map_err(StoreError::from)).collect()
    }

    /// Approves an exact proposal for the canvas's current replacement
    /// revision. This records review only and performs no Git operation.
    pub fn approve_proposal(
        &self,
        proposal_id: &str,
        expected_diff_hash: &str,
        reviewer: &str,
    ) -> StoreResult<ProposalApproval> {
        if reviewer.trim().is_empty() {
            return Err(StoreError::Invalid("reviewer must not be empty".into()));
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let proposal = proposal_in(&tx, proposal_id)?
            .ok_or_else(|| not_found("review proposal", proposal_id))?;
        let actual_diff_hash = content_hash(&proposal.diff_text);
        if proposal.diff_hash != actual_diff_hash {
            return Err(StoreError::HashMismatch {
                entity: "stored review proposal",
                id: proposal_id.into(),
                expected: proposal.diff_hash,
                actual: actual_diff_hash,
            });
        }
        if expected_diff_hash != proposal.diff_hash {
            return Err(StoreError::HashMismatch {
                entity: "review proposal",
                id: proposal_id.into(),
                expected: expected_diff_hash.into(),
                actual: proposal.diff_hash,
            });
        }
        let canvas = canvas_in(&tx, &proposal.canvas_id)?
            .ok_or_else(|| not_found("canvas", &proposal.canvas_id))?;
        if canvas.revision != proposal.replacement_revision {
            return Err(StoreError::Conflict {
                canvas_id: canvas.id,
                expected: proposal.replacement_revision,
                actual: canvas.revision,
            });
        }
        if canvas.content_hash != proposal.replacement_hash {
            return Err(StoreError::HashMismatch {
                entity: "canvas",
                id: canvas.id,
                expected: proposal.replacement_hash,
                actual: canvas.content_hash,
            });
        }
        let id = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO proposal_approvals
             (id, proposal_id, diff_hash, replacement_revision, replacement_hash,
              pr_head_sha, reviewer, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, current_timestamp)",
            params![
                id,
                proposal_id,
                proposal.diff_hash,
                proposal.replacement_revision,
                proposal.replacement_hash,
                proposal.head_sha,
                reviewer
            ],
        )?;
        enqueue_history(
            &tx,
            self.history_enabled,
            &history_event(
                "proposal.approve",
                "proposal_approval",
                &id,
                reviewer,
                format!("Approve review proposal {proposal_id}"),
                serde_json::json!({
                    "proposal_id": proposal_id,
                    "canvas_id": proposal.canvas_id,
                    "diff_hash": proposal.diff_hash,
                    "replacement_revision": proposal.replacement_revision,
                    "replacement_hash": proposal.replacement_hash,
                    "pr_head_sha": proposal.head_sha,
                }),
            ),
        )?;
        let approval =
            proposal_approval_in(&tx, &id)?.ok_or_else(|| not_found("proposal approval", &id))?;
        tx.commit()?;
        self.flush_history_with_connection(&mut conn);
        Ok(approval)
    }

    pub fn list_proposal_approvals(&self, proposal_id: &str) -> StoreResult<Vec<ProposalApproval>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "{} WHERE pa.proposal_id = ? ORDER BY pa.created_at, pa.id",
            PROPOSAL_APPROVAL_SELECT
        ))?;
        let rows = stmt.query_map([proposal_id], proposal_approval_row)?;
        rows.map(|row| row.map_err(StoreError::from)).collect()
    }

    pub fn create_run_request(&self, new: NewRunRequest) -> StoreResult<RunRequest> {
        if new.target.trim().is_empty() || new.requested_by.trim().is_empty() {
            return Err(StoreError::Invalid(
                "target and requested_by must not be empty".into(),
            ));
        }
        if let Some(selection) = &new.selection {
            if selection.end_utf16 < selection.start_utf16 || selection.sql.is_empty() {
                return Err(StoreError::Invalid("run selection is invalid".into()));
            }
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let revision = revision_in(&tx, &new.canvas_id, new.revision)?.ok_or_else(|| {
            not_found(
                "canvas revision",
                &format!("{}@{}", new.canvas_id, new.revision),
            )
        })?;
        if revision.content_hash != new.content_hash {
            return Err(StoreError::Invalid(format!(
                "content hash does not match canvas {} revision {}",
                new.canvas_id, new.revision
            )));
        }
        let has_selection = new.selection.is_some();
        let (sql, selection_start, selection_end, selection_sql) = match new.selection {
            Some(selection) => {
                let selected =
                    slice_utf16(&revision.sql, selection.start_utf16, selection.end_utf16)?;
                if selected != selection.sql {
                    return Err(StoreError::Invalid(
                        "run selection text does not match the supplied UTF-16 range".into(),
                    ));
                }
                let start = i64::try_from(selection.start_utf16).map_err(|_| {
                    StoreError::Invalid("run selection start exceeds BIGINT".into())
                })?;
                let end = i64::try_from(selection.end_utf16)
                    .map_err(|_| StoreError::Invalid("run selection end exceeds BIGINT".into()))?;
                (selected.clone(), Some(start), Some(end), Some(selected))
            }
            None => (revision.sql.clone(), None, None, None),
        };
        let id = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO run_requests
             (id, canvas_id, revision, content_hash, revision_sql, sql,
              selection_start_utf16, selection_end_utf16, selection_sql,
              target, requested_by, state, cancel_requested, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', false, current_timestamp)",
            params![
                id,
                new.canvas_id,
                new.revision,
                new.content_hash,
                revision.sql,
                sql,
                selection_start,
                selection_end,
                selection_sql,
                new.target,
                new.requested_by
            ],
        )?;
        enqueue_history(
            &tx,
            self.history_enabled,
            &history_event(
                "run.create",
                "run",
                &id,
                &new.requested_by,
                format!("Create run {id} for canvas {}", new.canvas_id),
                serde_json::json!({
                    "canvas_id": new.canvas_id,
                    "revision": new.revision,
                    "content_hash": new.content_hash,
                    "target": new.target,
                    "has_selection": has_selection,
                    "state": RunState::Pending.as_str(),
                }),
            ),
        )?;
        let run = run_in(&tx, &id)?.ok_or_else(|| not_found("run", &id))?;
        tx.commit()?;
        self.flush_history_with_connection(&mut conn);
        Ok(run)
    }

    pub fn get_run(&self, id: &str) -> StoreResult<Option<RunRequest>> {
        run_in(&*self.lock()?, id)
    }

    pub fn list_runs(&self, canvas_id: &str) -> StoreResult<Vec<RunRequest>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "{} WHERE canvas_id = ? ORDER BY created_at, id",
            RUN_SELECT
        ))?;
        let rows = stmt.query_map([canvas_id], run_row)?;
        rows.map(|row| row.map_err(StoreError::from)).collect()
    }

    /// History and polling need run state, never every saved result row.
    /// Fetch one full result with get_run only when someone opens it.
    pub fn list_run_summaries(&self, canvas_id: &str) -> StoreResult<Vec<RunRequest>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "{} WHERE canvas_id = ? ORDER BY created_at, id",
            RUN_SUMMARY_SELECT
        ))?;
        let rows = stmt.query_map([canvas_id], run_row)?;
        rows.map(|row| row.map_err(StoreError::from)).collect()
    }

    pub fn list_pending_runs(&self) -> StoreResult<Vec<RunRequest>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "{} WHERE state = 'pending' ORDER BY created_at, id",
            RUN_SELECT
        ))?;
        let rows = stmt.query_map([], run_row)?;
        rows.map(|row| row.map_err(StoreError::from)).collect()
    }

    /// Claims one exact durable request. Only pending requests are claimable.
    pub fn claim_run(&self, id: &str) -> StoreResult<RunRequest> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let before = run_in(&tx, id)?.ok_or_else(|| not_found("run", id))?;
        if before.state != RunState::Pending {
            return Err(StoreError::InvalidTransition {
                run_id: id.into(),
                from: before.state,
                to: RunState::Running,
            });
        }
        let changed = tx.execute(
            "UPDATE run_requests SET state = 'running', started_at = current_timestamp
             WHERE id = ? AND state = 'pending'",
            [id],
        )?;
        if changed != 1 {
            let actual = run_in(&tx, id)?.ok_or_else(|| not_found("run", id))?;
            return Err(StoreError::InvalidTransition {
                run_id: id.into(),
                from: actual.state,
                to: RunState::Running,
            });
        }
        enqueue_history(
            &tx,
            self.history_enabled,
            &history_event(
                "run.transition",
                "run",
                id,
                HISTORY_SERVICE_AUTHOR,
                format!("Move run {id} from pending to running"),
                serde_json::json!({"from": "pending", "to": "running"}),
            ),
        )?;
        let claimed = run_in(&tx, id)?.ok_or_else(|| not_found("run", id))?;
        tx.commit()?;
        self.flush_history_with_connection(&mut conn);
        Ok(claimed)
    }

    /// Requests cancellation. A pending request is cancelled immediately;
    /// running/unknown work is flagged for the independent Engine interrupter.
    pub fn request_cancel(&self, id: &str) -> StoreResult<RunRequest> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let run = run_in(&tx, id)?.ok_or_else(|| not_found("run", id))?;
        let from = run.state;
        match run.state {
            RunState::Pending => {
                tx.execute(
                    "UPDATE run_requests SET state = 'cancelled', cancel_requested = true,
                     finished_at = current_timestamp WHERE id = ? AND state = 'pending'",
                    [id],
                )?;
            }
            RunState::Running | RunState::Unknown => {
                tx.execute(
                    "UPDATE run_requests SET cancel_requested = true WHERE id = ?",
                    [id],
                )?;
            }
            _ => return Ok(run),
        }
        let updated = run_in(&tx, id)?.ok_or_else(|| not_found("run", id))?;
        enqueue_history(
            &tx,
            self.history_enabled,
            &history_event(
                "run.cancel_request",
                "run",
                id,
                HISTORY_SERVICE_AUTHOR,
                format!("Request cancellation of run {id}"),
                serde_json::json!({
                    "from": from.as_str(),
                    "to": updated.state.as_str(),
                    "cancel_requested": true,
                }),
            ),
        )?;
        tx.commit()?;
        self.flush_history_with_connection(&mut conn);
        Ok(updated)
    }

    pub fn complete_run(&self, id: &str, result: serde_json::Value) -> StoreResult<RunRequest> {
        self.finish_run(id, RunState::Succeeded, Some(result), None)
    }

    pub fn fail_run(&self, id: &str, error: &str) -> StoreResult<RunRequest> {
        self.finish_run(id, RunState::Failed, None, Some(error))
    }

    /// Preserve statement offsets and partial results when SQL execution fails.
    pub fn fail_run_with_result(
        &self,
        id: &str,
        error: &str,
        result: serde_json::Value,
    ) -> StoreResult<RunRequest> {
        self.finish_run(id, RunState::Failed, Some(result), Some(error))
    }

    pub fn mark_run_cancelled(&self, id: &str) -> StoreResult<RunRequest> {
        self.finish_run(id, RunState::Cancelled, None, None)
    }

    pub fn mark_run_unknown(&self, id: &str, reason: &str) -> StoreResult<RunRequest> {
        self.finish_run(id, RunState::Unknown, None, Some(reason))
    }

    fn finish_run(
        &self,
        id: &str,
        to: RunState,
        result: Option<serde_json::Value>,
        error: Option<&str>,
    ) -> StoreResult<RunRequest> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let run = run_in(&tx, id)?.ok_or_else(|| not_found("run", id))?;
        let allowed = matches!(
            (run.state, to),
            (
                RunState::Running,
                RunState::Succeeded | RunState::Failed | RunState::Cancelled | RunState::Unknown
            ) | (
                RunState::Unknown,
                RunState::Succeeded | RunState::Failed | RunState::Cancelled
            )
        );
        if !allowed {
            return Err(StoreError::InvalidTransition {
                run_id: id.into(),
                from: run.state,
                to,
            });
        }
        let result_json = result.map(|mut value| {
            trim_result(&mut value);
            value.to_string()
        });
        tx.execute(
            "UPDATE run_requests SET state = ?, result_json = ?, error = ?, finished_at = current_timestamp
             WHERE id = ? AND state = ?",
            params![to.as_str(), result_json, error, id, run.state.as_str()],
        )?;
        enqueue_history(
            &tx,
            self.history_enabled,
            &history_event(
                "run.transition",
                "run",
                id,
                HISTORY_SERVICE_AUTHOR,
                format!("Move run {id} from {} to {to}", run.state),
                serde_json::json!({
                    "from": run.state.as_str(),
                    "to": to.as_str(),
                    "has_result": result_json.is_some(),
                    "error": error,
                }),
            ),
        )?;
        let finished = run_in(&tx, id)?.ok_or_else(|| not_found("run", id))?;
        tx.commit()?;
        self.flush_history_with_connection(&mut conn);
        Ok(finished)
    }

    /// Retries all undelivered history events. Delivery failures remain in the
    /// authoritative outbox and are returned through [`Store::history_status`].
    pub fn flush_history(&self) -> StoreResult<HistoryStatus> {
        let mut conn = self.lock()?;
        let _ = self.flush_history_with_connection_result(&mut conn);
        self.history_status_with_connection(&conn)
    }

    pub fn history_status(&self) -> StoreResult<HistoryStatus> {
        let conn = self.lock()?;
        self.history_status_with_connection(&conn)
    }

    pub fn list_history_outbox(&self) -> StoreResult<Vec<HistoryOutboxEvent>> {
        history_outbox_in(&*self.lock()?)
    }

    fn flush_history_with_connection(&self, conn: &mut Connection) {
        let _ = self.flush_history_with_connection_result(conn);
    }

    fn flush_history_with_connection_result(&self, conn: &mut Connection) -> StoreResult<()> {
        if !self.history_enabled {
            return Ok(());
        }
        let mut delivery = self.lock_history()?;
        let Some(delivery) = delivery.as_mut() else {
            return Ok(());
        };
        if delivery.journal.is_none() {
            match HistoryJournal::attach(conn, &delivery.config) {
                Ok(journal) => {
                    delivery.journal = Some(journal);
                    delivery.initialization_error = None;
                }
                Err(error) => {
                    let message = error.to_string();
                    delivery.initialization_error = Some(message.clone());
                    conn.execute(
                        "UPDATE history_outbox
                         SET attempts = attempts + 1, last_error = ?
                         WHERE delivered_at IS NULL",
                        [&message],
                    )?;
                    return Ok(());
                }
            }
        }

        let pending = pending_history_outbox_in(conn)?;
        for event in pending {
            let payload = match serde_json::from_str(&event.payload_json) {
                Ok(payload) => payload,
                Err(error) => {
                    record_history_error(conn, &event.event_id, &error.to_string())?;
                    continue;
                }
            };
            let entry = NewHistoryEntry {
                operation: event.operation,
                entity_type: event.entity_type,
                entity_id: event.entity_id,
                author: event.author,
                message: event.message,
                payload,
            };
            match delivery
                .journal
                .as_ref()
                .expect("journal was initialized")
                .append_with_id(conn, &event.event_id, &entry)
            {
                Ok(_) => {
                    conn.execute(
                        "UPDATE history_outbox
                         SET delivered_at = current_timestamp, attempts = attempts + 1,
                             last_error = NULL
                         WHERE event_id = ? AND delivered_at IS NULL",
                        [&event.event_id],
                    )?;
                }
                Err(error) => record_history_error(conn, &event.event_id, &error.to_string())?,
            }
        }
        Ok(())
    }

    fn history_status_with_connection(&self, conn: &Connection) -> StoreResult<HistoryStatus> {
        if !self.history_enabled {
            return Ok(HistoryStatus {
                enabled: false,
                available: false,
                pending: 0,
                failed: 0,
                last_error: None,
            });
        }
        let (pending, failed): (i64, i64) = conn.query_row(
            "SELECT count(*), count(*) FILTER (WHERE last_error IS NOT NULL)
             FROM history_outbox WHERE delivered_at IS NULL",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let outbox_error: Option<String> = conn
            .query_row(
                "SELECT last_error FROM history_outbox
                 WHERE delivered_at IS NULL AND last_error IS NOT NULL
                 ORDER BY created_at DESC, event_id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let delivery = self.lock_history()?;
        let runtime = delivery.as_ref();
        Ok(HistoryStatus {
            enabled: true,
            available: runtime.is_some_and(|runtime| runtime.journal.is_some()),
            pending,
            failed,
            last_error: runtime
                .and_then(|runtime| runtime.initialization_error.clone())
                .or(outbox_error),
        })
    }

    fn lock(&self) -> StoreResult<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| StoreError::Poisoned)
    }

    fn lock_history(&self) -> StoreResult<std::sync::MutexGuard<'_, Option<HistoryDelivery>>> {
        self.history.lock().map_err(|_| StoreError::Poisoned)
    }
}

pub(super) fn history_event(
    operation: &str,
    entity_type: &str,
    entity_id: &str,
    author: &str,
    message: String,
    payload: serde_json::Value,
) -> HistoryOutboxEvent {
    HistoryOutboxEvent {
        event_id: Uuid::new_v4().to_string(),
        operation: operation.into(),
        entity_type: entity_type.into(),
        entity_id: entity_id.into(),
        author: author.into(),
        message,
        payload_json: payload.to_string(),
        created_at: String::new(),
        delivered_at: None,
        attempts: 0,
        last_error: None,
    }
}

pub(super) fn enqueue_history(
    conn: &Connection,
    enabled: bool,
    event: &HistoryOutboxEvent,
) -> StoreResult<()> {
    if !enabled {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO history_outbox
         (event_id, operation, entity_type, entity_id, author, message,
          payload_json, created_at, attempts)
         VALUES (?, ?, ?, ?, ?, ?, ?, current_timestamp, 0)",
        params![
            event.event_id,
            event.operation,
            event.entity_type,
            event.entity_id,
            event.author,
            event.message,
            event.payload_json,
        ],
    )?;
    Ok(())
}

fn history_outbox_in(conn: &Connection) -> StoreResult<Vec<HistoryOutboxEvent>> {
    let mut stmt = conn.prepare(
        "SELECT event_id, operation, entity_type, entity_id, author, message,
                payload_json, CAST(created_at AS VARCHAR),
                CAST(delivered_at AS VARCHAR), attempts, last_error
         FROM history_outbox ORDER BY created_at, event_id",
    )?;
    let rows = stmt.query_map([], history_outbox_row)?;
    rows.map(|row| row.map_err(StoreError::from)).collect()
}

fn pending_history_outbox_in(conn: &Connection) -> StoreResult<Vec<HistoryOutboxEvent>> {
    let mut stmt = conn.prepare(
        "SELECT event_id, operation, entity_type, entity_id, author, message,
                payload_json, CAST(created_at AS VARCHAR),
                CAST(delivered_at AS VARCHAR), attempts, last_error
         FROM history_outbox WHERE delivered_at IS NULL ORDER BY created_at, event_id",
    )?;
    let rows = stmt.query_map([], history_outbox_row)?;
    rows.map(|row| row.map_err(StoreError::from)).collect()
}

fn history_outbox_row(row: &duckdb::Row<'_>) -> duckdb::Result<HistoryOutboxEvent> {
    Ok(HistoryOutboxEvent {
        event_id: row.get(0)?,
        operation: row.get(1)?,
        entity_type: row.get(2)?,
        entity_id: row.get(3)?,
        author: row.get(4)?,
        message: row.get(5)?,
        payload_json: row.get(6)?,
        created_at: row.get(7)?,
        delivered_at: row.get(8)?,
        attempts: row.get(9)?,
        last_error: row.get(10)?,
    })
}

fn record_history_error(conn: &Connection, event_id: &str, error: &str) -> StoreResult<()> {
    conn.execute(
        "UPDATE history_outbox
         SET attempts = attempts + 1, last_error = ?
         WHERE event_id = ? AND delivered_at IS NULL",
        params![error, event_id],
    )?;
    Ok(())
}

/// The most result JSON one run keeps. A result beyond this is trimmed to its
/// columns and count, at write time and again for anything older at open, so
/// no stored result can ever be pushed whole into the window and freeze it.
pub const RESULT_JSON_CAP: usize = 8 * 1024 * 1024;

/// Drops the rows of a run result that is over the cap, keeping what the run
/// history shows: columns, elapsed time, and a note with the row count lost.
pub fn trim_result(result: &mut serde_json::Value) -> bool {
    if result.to_string().len() <= RESULT_JSON_CAP {
        return false;
    }
    let Some(set) = result.get_mut("result").and_then(serde_json::Value::as_object_mut) else {
        return false;
    };
    let rows = set.get("rows").and_then(serde_json::Value::as_array).map_or(0, Vec::len);
    set.insert("rows".into(), serde_json::json!([]));
    set.insert("row_count".into(), serde_json::json!(0));
    set.insert("truncated".into(), serde_json::json!(true));
    set.insert("note".into(), serde_json::json!(format!("{rows} rows not stored: the result was over {} MB", RESULT_JSON_CAP / 1024 / 1024)));
    true
}

fn trim_oversized_results(conn: &mut Connection) -> StoreResult<()> {
    let tx = conn.transaction()?;
    let oversized = {
        let mut stmt = tx.prepare("SELECT id, result_json FROM run_requests WHERE len(result_json) > ?")?;
        let rows = stmt.query_map([RESULT_JSON_CAP as i64], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        rows.collect::<duckdb::Result<Vec<_>>>()?
    };
    for (id, json) in oversized {
        let mut value: serde_json::Value = match serde_json::from_str(&json) {
            Ok(value) => value,
            Err(_) => serde_json::json!({"result": {"rows": []}}),
        };
        trim_result(&mut value);
        tx.execute("UPDATE run_requests SET result_json = ? WHERE id = ?", params![value.to_string(), id])?;
    }
    tx.commit()?;
    Ok(())
}

fn recover_interrupted_runs(conn: &mut Connection, history_enabled: bool) -> StoreResult<()> {
    let tx = conn.transaction()?;
    let running_ids = {
        let mut stmt = tx.prepare(
            "SELECT id FROM run_requests WHERE state = 'running' ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<duckdb::Result<Vec<_>>>()?
    };
    for id in running_ids {
        tx.execute(
            "UPDATE run_requests
             SET state = 'unknown', finished_at = current_timestamp,
                 error = coalesce(error, 'runner exited before recording an outcome')
             WHERE id = ? AND state = 'running'",
            [&id],
        )?;
        enqueue_history(
            &tx,
            history_enabled,
            &history_event(
                "run.recover",
                "run",
                &id,
                "quackpad-recovery",
                format!("Mark interrupted run {id} unknown"),
                serde_json::json!({"from": "running", "to": "unknown"}),
            ),
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn migrate(conn: &mut Connection) -> StoreResult<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS quackpad_store_meta (
             singleton BOOLEAN PRIMARY KEY DEFAULT true CHECK (singleton),
             schema_version BIGINT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS canvases (
             id VARCHAR PRIMARY KEY,
             title VARCHAR NOT NULL,
             kind VARCHAR NOT NULL CHECK (kind IN ('agent', 'file')),
             file_path VARCHAR,
             current_revision BIGINT NOT NULL CHECK (current_revision > 0),
             content_hash VARCHAR NOT NULL,
             created_at TIMESTAMPTZ NOT NULL,
             updated_at TIMESTAMPTZ NOT NULL
         );
         CREATE TABLE IF NOT EXISTS canvas_revisions (
             canvas_id VARCHAR NOT NULL REFERENCES canvases(id),
             revision BIGINT NOT NULL CHECK (revision > 0),
             content_hash VARCHAR NOT NULL,
             sql VARCHAR NOT NULL,
             author VARCHAR NOT NULL,
             created_at TIMESTAMPTZ NOT NULL,
             PRIMARY KEY (canvas_id, revision)
         );
         CREATE TABLE IF NOT EXISTS approvals (
             id VARCHAR PRIMARY KEY,
             canvas_id VARCHAR NOT NULL REFERENCES canvases(id),
             revision BIGINT NOT NULL,
             content_hash VARCHAR NOT NULL,
             reviewer VARCHAR NOT NULL,
             created_at TIMESTAMPTZ NOT NULL,
             FOREIGN KEY (canvas_id, revision) REFERENCES canvas_revisions(canvas_id, revision)
         );
         CREATE TABLE IF NOT EXISTS review_proposals (
             id VARCHAR PRIMARY KEY,
             canvas_id VARCHAR NOT NULL,
             source_repo VARCHAR NOT NULL,
             source_ref VARCHAR NOT NULL,
             source_path VARCHAR NOT NULL,
             source_blob_hash VARCHAR NOT NULL,
             source_span_start BIGINT NOT NULL CHECK (source_span_start >= 0),
             source_span_end BIGINT NOT NULL CHECK (source_span_end >= source_span_start),
             original_sql VARCHAR NOT NULL,
             replacement_revision BIGINT NOT NULL,
             replacement_hash VARCHAR NOT NULL,
             diff_text VARCHAR NOT NULL,
             diff_hash VARCHAR NOT NULL,
             pr_url VARCHAR,
             head_sha VARCHAR,
             proposer VARCHAR NOT NULL,
             created_at TIMESTAMPTZ NOT NULL,
             FOREIGN KEY (canvas_id, replacement_revision)
                 REFERENCES canvas_revisions(canvas_id, revision)
         );
         CREATE TABLE IF NOT EXISTS proposal_approvals (
             id VARCHAR PRIMARY KEY,
             proposal_id VARCHAR NOT NULL REFERENCES review_proposals(id),
             diff_hash VARCHAR NOT NULL,
             replacement_revision BIGINT NOT NULL,
             replacement_hash VARCHAR NOT NULL,
             pr_head_sha VARCHAR,
             reviewer VARCHAR NOT NULL,
             created_at TIMESTAMPTZ NOT NULL
         );
         CREATE TABLE IF NOT EXISTS run_requests (
             id VARCHAR PRIMARY KEY,
             canvas_id VARCHAR NOT NULL,
             revision BIGINT NOT NULL,
             content_hash VARCHAR NOT NULL,
             revision_sql VARCHAR NOT NULL,
             sql VARCHAR NOT NULL,
             selection_start_utf16 BIGINT,
             selection_end_utf16 BIGINT,
             selection_sql VARCHAR,
             target VARCHAR NOT NULL,
             requested_by VARCHAR NOT NULL,
             state VARCHAR NOT NULL CHECK (state IN
                 ('pending', 'running', 'succeeded', 'failed', 'cancelled', 'unknown')),
             cancel_requested BOOLEAN NOT NULL DEFAULT false,
             result_json VARCHAR,
             error VARCHAR,
             created_at TIMESTAMPTZ NOT NULL,
             started_at TIMESTAMPTZ,
             finished_at TIMESTAMPTZ,
             FOREIGN KEY (canvas_id, revision) REFERENCES canvas_revisions(canvas_id, revision)
         );
         CREATE TABLE IF NOT EXISTS history_outbox (
             event_id VARCHAR PRIMARY KEY,
             operation VARCHAR NOT NULL,
             entity_type VARCHAR NOT NULL,
             entity_id VARCHAR NOT NULL,
             author VARCHAR NOT NULL,
             message VARCHAR NOT NULL,
             payload_json VARCHAR NOT NULL,
             created_at TIMESTAMPTZ NOT NULL,
             delivered_at TIMESTAMPTZ,
             attempts BIGINT NOT NULL DEFAULT 0,
             last_error VARCHAR
         );",
    )?;
    communication::migrate_communication(&tx)?;
    pads::migrate(&tx)?;
    feedback::migrate(&tx)?;
    let version: Option<i64> = tx
        .query_row(
            "SELECT schema_version FROM quackpad_store_meta WHERE singleton",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match version {
        None => {
            tx.execute(
                "INSERT INTO quackpad_store_meta (singleton, schema_version) VALUES (true, ?)",
                [SCHEMA_VERSION],
            )?;
        }
        Some(SCHEMA_VERSION) => {}
        Some(1 | 2 | 3 | 4) => {
            tx.execute(
                "UPDATE quackpad_store_meta SET schema_version = ? WHERE singleton",
                [SCHEMA_VERSION],
            )?;
        }
        Some(other) => return Err(StoreError::UnsupportedSchema(other)),
    }
    tx.commit()?;
    Ok(())
}

fn validate_canvas(new: &NewCanvas) -> StoreResult<()> {
    if new.title.trim().is_empty() || new.author.trim().is_empty() {
        return Err(StoreError::Invalid(
            "canvas title and author must not be empty".into(),
        ));
    }
    if new.kind == CanvasKind::File && new.file_path.as_deref().is_none_or(str::is_empty) {
        return Err(StoreError::Invalid(
            "file canvases require file_path".into(),
        ));
    }
    Ok(())
}

fn validate_proposal(new: &NewReviewProposal) -> StoreResult<()> {
    let source = &new.source;
    if source.repo.trim().is_empty()
        || source.source_ref.trim().is_empty()
        || source.path.trim().is_empty()
        || source.blob_hash.trim().is_empty()
    {
        return Err(StoreError::Invalid(
            "source repo, ref, path and blob_hash must not be empty".into(),
        ));
    }
    if source.span_end < source.span_start || source.span_end > i64::MAX as u64 {
        return Err(StoreError::Invalid("source span is invalid".into()));
    }
    if new.original_sql.is_empty() || new.diff_text.is_empty() || new.proposer.trim().is_empty() {
        return Err(StoreError::Invalid(
            "original_sql, diff_text and proposer must not be empty".into(),
        ));
    }
    if new.replacement_revision < 1 || new.replacement_hash.trim().is_empty() {
        return Err(StoreError::Invalid(
            "replacement revision and hash are required".into(),
        ));
    }
    match (&new.pr_url, &new.head_sha) {
        (Some(url), Some(sha)) if !url.trim().is_empty() && !sha.trim().is_empty() => {}
        (None, None) => {}
        _ => {
            return Err(StoreError::Invalid(
                "pr_url and head_sha must either both be present or both be absent".into(),
            ))
        }
    }
    Ok(())
}

fn content_hash(sql: &str) -> String {
    format!("{:x}", Sha256::digest(sql.as_bytes()))
}

fn not_found(entity: &'static str, id: &str) -> StoreError {
    StoreError::NotFound {
        entity,
        id: id.into(),
    }
}

fn current_revision(conn: &Connection, canvas_id: &str) -> StoreResult<i64> {
    conn.query_row(
        "SELECT current_revision FROM canvases WHERE id = ?",
        [canvas_id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| not_found("canvas", canvas_id))
}

const CANVAS_SELECT: &str =
    "SELECT c.id, c.title, c.kind, c.file_path, c.current_revision, c.content_hash,
            r.sql, r.author, CAST(c.created_at AS VARCHAR), CAST(c.updated_at AS VARCHAR)
     FROM canvases c JOIN canvas_revisions r
       ON r.canvas_id = c.id AND r.revision = c.current_revision";

fn canvas_in(conn: &Connection, id: &str) -> StoreResult<Option<Canvas>> {
    conn.query_row(
        &format!("{} WHERE c.id = ?", CANVAS_SELECT),
        [id],
        canvas_row,
    )
    .optional()
    .map_err(StoreError::from)
}

fn canvas_row(row: &duckdb::Row<'_>) -> duckdb::Result<Canvas> {
    let kind: String = row.get(2)?;
    Ok(Canvas {
        id: row.get(0)?,
        title: row.get(1)?,
        kind: CanvasKind::parse(kind).map_err(to_duckdb_error)?,
        file_path: row.get(3)?,
        revision: row.get(4)?,
        content_hash: row.get(5)?,
        sql: row.get(6)?,
        author: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

fn revision_in(
    conn: &Connection,
    canvas_id: &str,
    revision: i64,
) -> StoreResult<Option<CanvasRevision>> {
    conn.query_row(
        "SELECT canvas_id, revision, content_hash, sql, author, CAST(created_at AS VARCHAR)
         FROM canvas_revisions WHERE canvas_id = ? AND revision = ?",
        params![canvas_id, revision],
        revision_row,
    )
    .optional()
    .map_err(StoreError::from)
}

fn revision_row(row: &duckdb::Row<'_>) -> duckdb::Result<CanvasRevision> {
    Ok(CanvasRevision {
        canvas_id: row.get(0)?,
        revision: row.get(1)?,
        content_hash: row.get(2)?,
        sql: row.get(3)?,
        author: row.get(4)?,
        created_at: row.get(5)?,
    })
}

fn approval_in(conn: &Connection, id: &str) -> StoreResult<Option<Approval>> {
    conn.query_row(
        "SELECT a.id, a.canvas_id, a.revision, a.content_hash, a.reviewer,
                CAST(a.created_at AS VARCHAR),
                a.revision = c.current_revision AND a.content_hash = c.content_hash
         FROM approvals a JOIN canvases c ON c.id = a.canvas_id WHERE a.id = ?",
        [id],
        approval_row,
    )
    .optional()
    .map_err(StoreError::from)
}

fn approval_row(row: &duckdb::Row<'_>) -> duckdb::Result<Approval> {
    Ok(Approval {
        id: row.get(0)?,
        canvas_id: row.get(1)?,
        revision: row.get(2)?,
        content_hash: row.get(3)?,
        reviewer: row.get(4)?,
        created_at: row.get(5)?,
        current: row.get(6)?,
    })
}

const PROPOSAL_SELECT: &str =
    "SELECT id, canvas_id, source_repo, source_ref, source_path, source_blob_hash,
            source_span_start, source_span_end, original_sql, replacement_revision,
            replacement_hash, diff_text, diff_hash, pr_url, head_sha, proposer,
            CAST(created_at AS VARCHAR)
     FROM review_proposals";

fn proposal_in(conn: &Connection, id: &str) -> StoreResult<Option<ReviewProposal>> {
    conn.query_row(
        &format!("{} WHERE id = ?", PROPOSAL_SELECT),
        [id],
        proposal_row,
    )
    .optional()
    .map_err(StoreError::from)
}

fn proposal_row(row: &duckdb::Row<'_>) -> duckdb::Result<ReviewProposal> {
    let span_start: i64 = row.get(6)?;
    let span_end: i64 = row.get(7)?;
    if span_start < 0 || span_end < span_start {
        return Err(to_duckdb_error(StoreError::Invalid(
            "invalid source span in review proposal".into(),
        )));
    }
    Ok(ReviewProposal {
        id: row.get(0)?,
        canvas_id: row.get(1)?,
        source: SourceProvenance {
            repo: row.get(2)?,
            source_ref: row.get(3)?,
            path: row.get(4)?,
            blob_hash: row.get(5)?,
            span_start: span_start as u64,
            span_end: span_end as u64,
        },
        original_sql: row.get(8)?,
        replacement_revision: row.get(9)?,
        replacement_hash: row.get(10)?,
        diff_text: row.get(11)?,
        diff_hash: row.get(12)?,
        pr_url: row.get(13)?,
        head_sha: row.get(14)?,
        proposer: row.get(15)?,
        created_at: row.get(16)?,
    })
}

const PROPOSAL_APPROVAL_SELECT: &str =
    "SELECT pa.id, pa.proposal_id, pa.diff_hash, pa.replacement_revision,
            pa.replacement_hash, pa.pr_head_sha, pa.reviewer,
            CAST(pa.created_at AS VARCHAR),
            pa.diff_hash = p.diff_hash
                AND pa.replacement_revision = p.replacement_revision
                AND pa.replacement_hash = p.replacement_hash
                AND pa.pr_head_sha IS NOT DISTINCT FROM p.head_sha
                AND c.current_revision = p.replacement_revision
                AND c.content_hash = p.replacement_hash
     FROM proposal_approvals pa
     JOIN review_proposals p ON p.id = pa.proposal_id
     JOIN canvases c ON c.id = p.canvas_id";

fn proposal_approval_in(conn: &Connection, id: &str) -> StoreResult<Option<ProposalApproval>> {
    conn.query_row(
        &format!("{} WHERE pa.id = ?", PROPOSAL_APPROVAL_SELECT),
        [id],
        proposal_approval_row,
    )
    .optional()
    .map_err(StoreError::from)
}

fn proposal_approval_row(row: &duckdb::Row<'_>) -> duckdb::Result<ProposalApproval> {
    Ok(ProposalApproval {
        id: row.get(0)?,
        proposal_id: row.get(1)?,
        diff_hash: row.get(2)?,
        replacement_revision: row.get(3)?,
        replacement_hash: row.get(4)?,
        pr_head_sha: row.get(5)?,
        reviewer: row.get(6)?,
        created_at: row.get(7)?,
        current: row.get(8)?,
    })
}

const RUN_SELECT: &str = "SELECT id, canvas_id, revision, content_hash, revision_sql, sql,
            selection_start_utf16, selection_end_utf16, selection_sql,
            target, requested_by, state, cancel_requested, result_json, error,
            CAST(created_at AS VARCHAR), CAST(started_at AS VARCHAR), CAST(finished_at AS VARCHAR)
     FROM run_requests";

const RUN_SUMMARY_SELECT: &str = "SELECT id, canvas_id, revision, content_hash, revision_sql, sql,
            selection_start_utf16, selection_end_utf16, selection_sql,
            target, requested_by, state, cancel_requested, NULL::VARCHAR AS result_json, error,
            CAST(created_at AS VARCHAR), CAST(started_at AS VARCHAR), CAST(finished_at AS VARCHAR)
     FROM run_requests";

fn run_in(conn: &Connection, id: &str) -> StoreResult<Option<RunRequest>> {
    conn.query_row(&format!("{} WHERE id = ?", RUN_SELECT), [id], run_row)
        .optional()
        .map_err(StoreError::from)
}

fn run_row(row: &duckdb::Row<'_>) -> duckdb::Result<RunRequest> {
    let start: Option<i64> = row.get(6)?;
    let end: Option<i64> = row.get(7)?;
    let selection_sql: Option<String> = row.get(8)?;
    let selection = match (start, end, selection_sql) {
        (Some(start), Some(end), Some(sql)) => Some(RunSelection {
            start_utf16: start as u64,
            end_utf16: end as u64,
            sql,
        }),
        (None, None, None) => None,
        _ => {
            return Err(to_duckdb_error(StoreError::Invalid(
                "partial run selection in store".into(),
            )))
        }
    };
    let state: String = row.get(11)?;
    let result_json: Option<String> = row.get(13)?;
    let result = result_json
        .map(|json| {
            serde_json::from_str(&json)
                .map_err(|error| duckdb::Error::ToSqlConversionFailure(Box::new(error)))
        })
        .transpose()?;
    Ok(RunRequest {
        id: row.get(0)?,
        canvas_id: row.get(1)?,
        revision: row.get(2)?,
        content_hash: row.get(3)?,
        revision_sql: row.get(4)?,
        sql: row.get(5)?,
        selection,
        target: row.get(9)?,
        requested_by: row.get(10)?,
        state: RunState::parse(state).map_err(to_duckdb_error)?,
        cancel_requested: row.get(12)?,
        result,
        error: row.get(14)?,
        created_at: row.get(15)?,
        started_at: row.get(16)?,
        finished_at: row.get(17)?,
    })
}

fn to_duckdb_error(error: StoreError) -> duckdb::Error {
    duckdb::Error::ToSqlConversionFailure(Box::new(error))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};
    use std::thread;

    use serde_json::json;
    use tempfile::tempdir;

    use super::*;

    fn ducklake_extension_path() -> Option<std::path::PathBuf> {
        std::env::var_os("DUCKLAKE_EXTENSION_PATH").map(Into::into)
    }

    fn canvas(store: &Store) -> Canvas {
        store
            .create_canvas(NewCanvas {
                title: "analysis".into(),
                kind: CanvasKind::Agent,
                file_path: None,
                sql: "select 1".into(),
                author: "agent".into(),
            })
            .unwrap()
    }

    fn proposal(store: &Store, canvas: &Canvas) -> ReviewProposal {
        store
            .create_review_proposal(NewReviewProposal {
                canvas_id: canvas.id.clone(),
                source: SourceProvenance {
                    repo: "asubbarao/example".into(),
                    source_ref: "refs/heads/main".into(),
                    path: "queries/report.sql".into(),
                    blob_hash: "7ce4b4f2f746d67f28eb027c81a9f7bf8f4f53d1".into(),
                    span_start: 17,
                    span_end: 48,
                },
                original_sql: "select * from old_report".into(),
                replacement_revision: canvas.revision,
                replacement_hash: canvas.content_hash.clone(),
                diff_text: "-select * from old_report\n+select 1\n".into(),
                pr_url: Some("https://github.com/asubbarao/example/pull/7".into()),
                head_sha: Some("1234567890abcdef".into()),
                proposer: "agent".into(),
            })
            .unwrap()
    }

    #[test]
    fn stale_writer_loses_and_old_approval_becomes_non_current() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let initial = canvas(&store);
        let approved = store
            .approve_current_revision(
                &initial.id,
                initial.revision,
                &initial.content_hash,
                "human",
            )
            .unwrap();
        assert!(approved.current);

        let barrier = Arc::new(Barrier::new(3));
        let mut threads = Vec::new();
        for sql in ["select 2", "select 3"] {
            let store = Arc::clone(&store);
            let barrier = Arc::clone(&barrier);
            let id = initial.id.clone();
            threads.push(thread::spawn(move || {
                barrier.wait();
                store.save_canvas(&id, 1, sql, "agent")
            }));
        }
        barrier.wait();
        let outcomes: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
        assert!(outcomes
            .iter()
            .any(|result| matches!(result, Err(StoreError::Conflict { actual: 2, .. }))));

        let approvals = store.list_approvals(&initial.id).unwrap();
        assert_eq!(approvals.len(), 1);
        assert!(!approvals[0].current);
    }

    #[test]
    fn run_keeps_exact_revision_and_selection_snapshot() {
        let store = Store::open_in_memory().unwrap();
        let initial = canvas(&store);
        let request = store
            .create_run_request(NewRunRequest {
                canvas_id: initial.id.clone(),
                revision: initial.revision,
                content_hash: initial.content_hash.clone(),
                target: "local".into(),
                selection: Some(RunSelection {
                    start_utf16: 0,
                    end_utf16: 8,
                    sql: "select 1".into(),
                }),
                requested_by: "human".into(),
            })
            .unwrap();
        store
            .save_canvas(&initial.id, 1, "select 2", "agent")
            .unwrap();

        let claimed = store.claim_run(&request.id).unwrap();
        assert_eq!(claimed.revision_sql, "select 1");
        assert_eq!(claimed.sql, "select 1");
        assert_eq!(claimed.state, RunState::Running);
        let finished = store
            .complete_run(&request.id, json!({"rows": [["1"]]}))
            .unwrap();
        assert_eq!(finished.state, RunState::Succeeded);
        assert_eq!(finished.result.unwrap()["rows"][0][0], "1");
        let summaries = store.list_run_summaries(&initial.id).unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].state, RunState::Succeeded);
        assert!(summaries[0].result.is_none());
        assert_eq!(store.get_run(&request.id).unwrap().unwrap().result.unwrap()["rows"][0][0], "1");
    }

    #[test]
    fn sql_failure_remains_failed_with_statement_evidence_after_reopen() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("pad.duckdb");
        let id = {
            let store = Store::open(&path).unwrap();
            let initial = canvas(&store);
            let revision = store
                .save_canvas(&initial.id, 1, "select 1; select missing_column;", "human")
                .unwrap();
            let run = store
                .create_run_request(NewRunRequest {
                    canvas_id: initial.id,
                    revision: revision.revision,
                    content_hash: revision.content_hash,
                    target: "local".into(),
                    selection: None,
                    requested_by: "human".into(),
                })
                .unwrap();
            store.claim_run(&run.id).unwrap();
            let response = crate::Engine::open_in_memory().unwrap().run(&run.sql, 100);
            let error = response
                .error
                .as_ref()
                .expect("the second statement must fail");
            store
                .fail_run_with_result(
                    &run.id,
                    &error.message,
                    serde_json::to_value(&response).unwrap(),
                )
                .unwrap();
            run.id
        };
        let stored = Store::open(&path).unwrap().get_run(&id).unwrap().unwrap();
        assert_eq!(stored.state, RunState::Failed);
        let result = stored.result.unwrap();
        assert_eq!(result["error"]["statement_index"], 1);
        assert!(result["error"]["start"].as_u64().unwrap() > 0);
        assert!(stored.error.unwrap().contains("missing_column"));
    }

    #[test]
    fn oversized_results_are_trimmed_at_write_and_at_open() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("pad.duckdb");
        let huge = serde_json::json!({
            "elapsed_ms": 1.0, "error": null, "executed": 1, "interrupted": false,
            "result": {"columns": [{"name": "v", "type": "VARCHAR", "numeric": false}],
                       "rows": vec![vec!["x".repeat(64)]; 200_000], "row_count": 200_000, "truncated": false}
        });
        assert!(huge.to_string().len() > RESULT_JSON_CAP);
        let (written_id, raw_id) = {
            let store = Store::open(&path).unwrap();
            let initial = canvas(&store);
            let make = || NewRunRequest {
                canvas_id: initial.id.clone(),
                revision: initial.revision,
                content_hash: initial.content_hash.clone(),
                target: "local".into(),
                selection: None,
                requested_by: "human".into(),
            };
            let written = store.create_run_request(make()).unwrap();
            store.claim_run(&written.id).unwrap();
            store.complete_run(&written.id, huge.clone()).unwrap();
            // A result stored before the cap existed: written raw, behind the API.
            let raw = store.create_run_request(make()).unwrap();
            store.conn.lock().unwrap()
                .execute("UPDATE run_requests SET state = 'succeeded', result_json = ? WHERE id = ?", params![huge.to_string(), raw.id])
                .unwrap();
            (written.id, raw.id)
        };
        let store = Store::open(&path).unwrap();
        for id in [written_id, raw_id] {
            let result = store.get_run(&id).unwrap().unwrap().result.unwrap();
            assert_eq!(result["result"]["rows"].as_array().unwrap().len(), 0);
            assert_eq!(result["result"]["truncated"], true);
            assert_eq!(result["result"]["columns"][0]["name"], "v");
            assert!(result["result"]["note"].as_str().unwrap().starts_with("200000 rows not stored"));
            assert!(result.to_string().len() < 4096);
        }
    }

    #[test]
    fn reopening_marks_running_unknown_and_does_not_replay_it() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("pad.duckdb");
        let (pending_id, running_id) = {
            let store = Store::open(&path).unwrap();
            let initial = canvas(&store);
            let make = || NewRunRequest {
                canvas_id: initial.id.clone(),
                revision: initial.revision,
                content_hash: initial.content_hash.clone(),
                target: "local".into(),
                selection: None,
                requested_by: "agent".into(),
            };
            let pending = store.create_run_request(make()).unwrap();
            let running = store.create_run_request(make()).unwrap();
            store.claim_run(&running.id).unwrap();
            (pending.id, running.id)
        };

        let reopened = Store::open(&path).unwrap();
        assert_eq!(
            reopened.get_run(&running_id).unwrap().unwrap().state,
            RunState::Unknown
        );
        let pending = reopened.list_pending_runs().unwrap();
        assert_eq!(
            pending.iter().map(|r| &r.id).collect::<Vec<_>>(),
            vec![&pending_id]
        );
        assert!(matches!(
            reopened.claim_run(&running_id),
            Err(StoreError::InvalidTransition {
                from: RunState::Unknown,
                ..
            })
        ));

        let reconciled = reopened
            .fail_run(&running_id, "server reported failure")
            .unwrap();
        assert_eq!(reconciled.state, RunState::Failed);
    }

    #[test]
    fn cancellation_never_claims_pending_work() {
        let store = Store::open_in_memory().unwrap();
        let initial = canvas(&store);
        let run = store
            .create_run_request(NewRunRequest {
                canvas_id: initial.id.clone(),
                revision: 1,
                content_hash: initial.content_hash,
                target: "local".into(),
                selection: None,
                requested_by: "human".into(),
            })
            .unwrap();
        let cancelled = store.request_cancel(&run.id).unwrap();
        assert_eq!(cancelled.state, RunState::Cancelled);
        assert!(cancelled.cancel_requested);
        assert!(store.list_pending_runs().unwrap().is_empty());
    }

    #[test]
    fn exactly_one_competing_runner_claims_a_request() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let initial = canvas(&store);
        let run = store
            .create_run_request(NewRunRequest {
                canvas_id: initial.id,
                revision: 1,
                content_hash: initial.content_hash,
                target: "local".into(),
                selection: None,
                requested_by: "agent".into(),
            })
            .unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let mut threads = Vec::new();
        for _ in 0..2 {
            let store = Arc::clone(&store);
            let barrier = Arc::clone(&barrier);
            let id = run.id.clone();
            threads.push(thread::spawn(move || {
                barrier.wait();
                store.claim_run(&id)
            }));
        }
        barrier.wait();
        let outcomes: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 1);
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| matches!(outcome, Err(StoreError::InvalidTransition { .. })))
                .count(),
            1
        );
        assert_eq!(
            store.get_run(&run.id).unwrap().unwrap().state,
            RunState::Running
        );
    }

    #[test]
    fn cloned_connection_shares_the_store_database_instance() {
        let store = Store::open_in_memory().unwrap();
        let initial = canvas(&store);
        let clone = store.try_clone_connection().unwrap();
        let (revision, sql): (i64, String) = clone
            .query_row(
                "SELECT revision, sql FROM canvas_revisions WHERE canvas_id = ?",
                [&initial.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(revision, 1);
        assert_eq!(sql, "select 1");
    }

    #[test]
    fn proposal_preserves_source_and_hashes_the_exact_diff() {
        let store = Store::open_in_memory().unwrap();
        let initial = canvas(&store);
        let proposed = proposal(&store, &initial);

        assert_eq!(proposed.source.repo, "asubbarao/example");
        assert_eq!(proposed.source.source_ref, "refs/heads/main");
        assert_eq!(proposed.source.path, "queries/report.sql");
        assert_eq!(proposed.source.span_start, 17);
        assert_eq!(proposed.source.span_end, 48);
        assert_eq!(proposed.original_sql, "select * from old_report");
        assert_eq!(proposed.diff_hash, content_hash(&proposed.diff_text));
        assert_eq!(proposed.head_sha.as_deref(), Some("1234567890abcdef"));

        let loaded = store.get_review_proposal(&proposed.id).unwrap().unwrap();
        assert_eq!(loaded.source, proposed.source);
        assert_eq!(loaded.diff_text, proposed.diff_text);
    }

    #[test]
    fn approval_rejects_an_altered_or_unexpected_diff() {
        let store = Store::open_in_memory().unwrap();
        let initial = canvas(&store);
        let proposed = proposal(&store, &initial);

        assert!(matches!(
            store.approve_proposal(&proposed.id, "wrong-diff-hash", "human"),
            Err(StoreError::HashMismatch {
                entity: "review proposal",
                ..
            })
        ));
        assert!(store
            .list_proposal_approvals(&proposed.id)
            .unwrap()
            .is_empty());

        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE review_proposals SET diff_text = diff_text || '-- altered' WHERE id = ?",
                [&proposed.id],
            )
            .unwrap();
        assert!(matches!(
            store.approve_proposal(&proposed.id, &proposed.diff_hash, "human"),
            Err(StoreError::HashMismatch {
                entity: "stored review proposal",
                ..
            })
        ));
    }

    #[test]
    fn proposal_approval_requires_current_head_and_later_edits_invalidate_it() {
        let store = Store::open_in_memory().unwrap();
        let initial = canvas(&store);
        let first = proposal(&store, &initial);
        let approved = store
            .approve_proposal(&first.id, &first.diff_hash, "human")
            .unwrap();
        assert!(approved.current);
        assert_eq!(approved.pr_head_sha, first.head_sha);

        let next = store
            .save_canvas(&initial.id, 1, "select 2", "agent")
            .unwrap();
        assert!(!store.list_proposal_approvals(&first.id).unwrap()[0].current);

        let old = store
            .create_review_proposal(NewReviewProposal {
                canvas_id: initial.id.clone(),
                source: first.source,
                original_sql: first.original_sql,
                replacement_revision: 1,
                replacement_hash: initial.content_hash,
                diff_text: first.diff_text,
                pr_url: None,
                head_sha: None,
                proposer: "agent".into(),
            })
            .unwrap();
        assert!(matches!(
            store.approve_proposal(&old.id, &old.diff_hash, "human"),
            Err(StoreError::Conflict {
                expected: 1,
                actual: 2,
                ..
            })
        ));
        assert_eq!(next.revision, 2);
    }

    #[test]
    fn run_selection_text_must_match_the_revision_utf16_range() {
        let store = Store::open_in_memory().unwrap();
        let initial = canvas(&store);
        let result = store.create_run_request(NewRunRequest {
            canvas_id: initial.id,
            revision: initial.revision,
            content_hash: initial.content_hash,
            target: "local".into(),
            selection: Some(RunSelection {
                start_utf16: 0,
                end_utf16: 6,
                sql: "forged".into(),
            }),
            requested_by: "human".into(),
        });
        assert!(
            matches!(result, Err(StoreError::Invalid(message)) if message.contains("does not match"))
        );
    }

    #[test]
    fn history_outbox_survives_failure_reopen_and_idempotent_replay() {
        let Some(extension_path) = ducklake_extension_path() else {
            eprintln!("DUCKLAKE_EXTENSION_PATH not set; skipping live history outbox test");
            return;
        };
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("pad.duckdb");
        let history_config = HistoryConfig::new(
            dir.path().join("history.ducklake"),
            dir.path().join("history-data"),
        )
        .with_extension_path(extension_path);
        let broken_config = history_config
            .clone()
            .with_extension_path(dir.path().join("missing.duckdb_extension"));

        let canvas_id = {
            let store =
                Store::open_with_history(&store_path, Config::default(), broken_config).unwrap();
            let created = canvas(&store);
            let status = store.history_status().unwrap();
            assert!(status.enabled);
            assert!(!status.available);
            assert_eq!(status.pending, 1);
            assert_eq!(status.failed, 1);
            assert!(status.last_error.is_some());
            created.id
        };

        let store =
            Store::open_with_history(&store_path, Config::default(), history_config.clone())
                .unwrap();
        let status = store.history_status().unwrap();
        assert!(status.available);
        assert_eq!(status.pending, 0);
        let events = store.list_history_outbox().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].entity_id, canvas_id);
        assert!(events[0].delivered_at.is_some());
        assert!(events[0].attempts >= 2);

        let clone = store.try_clone_connection().unwrap();
        let snapshot_count = || {
            clone
                .query_row(
                    "SELECT count(*) FROM quackpad_history.snapshots() WHERE author IS NOT NULL",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap()
        };
        assert_eq!(snapshot_count(), 1);
        clone
            .execute(
                "UPDATE history_outbox SET delivered_at = NULL WHERE event_id = ?",
                [&events[0].event_id],
            )
            .unwrap();
        assert_eq!(store.flush_history().unwrap().pending, 0);
        assert_eq!(snapshot_count(), 1);
        drop(clone);
        drop(store);

        let reopened =
            Store::open_with_history(&store_path, Config::default(), history_config).unwrap();
        assert_eq!(reopened.history_status().unwrap().pending, 0);
        let clone = reopened.try_clone_connection().unwrap();
        let snapshots: i64 = clone
            .query_row(
                "SELECT count(*) FROM quackpad_history.snapshots() WHERE author IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(snapshots, 1);
    }

    #[test]
    fn every_authoritative_mutation_enqueues_a_described_history_event() {
        let dir = tempdir().unwrap();
        let store = Store::open_with_history(
            &dir.path().join("pad.duckdb"),
            Config::default(),
            HistoryConfig::new(
                dir.path().join("history.ducklake"),
                dir.path().join("history-data"),
            )
            .with_extension_path(dir.path().join("missing.duckdb_extension")),
        )
        .unwrap();
        let initial = canvas(&store);
        store
            .approve_current_revision(
                &initial.id,
                initial.revision,
                &initial.content_hash,
                "reviewer",
            )
            .unwrap();
        store
            .save_canvas(&initial.id, initial.revision, "select 2", "author")
            .unwrap();
        let current = store.get_canvas(&initial.id).unwrap().unwrap();
        let proposal = proposal(&store, &current);
        store
            .approve_proposal(&proposal.id, &proposal.diff_hash, "reviewer")
            .unwrap();
        let make_run = || NewRunRequest {
            canvas_id: current.id.clone(),
            revision: current.revision,
            content_hash: current.content_hash.clone(),
            target: "local".into(),
            selection: None,
            requested_by: "requester".into(),
        };
        let completed = store.create_run_request(make_run()).unwrap();
        store.claim_run(&completed.id).unwrap();
        store
            .complete_run(&completed.id, serde_json::json!({"rows": 1}))
            .unwrap();
        let cancelled = store.create_run_request(make_run()).unwrap();
        store.request_cancel(&cancelled.id).unwrap();

        let events = store.list_history_outbox().unwrap();
        let operations: Vec<_> = events
            .iter()
            .map(|event| event.operation.as_str())
            .collect();
        assert_eq!(
            operations,
            vec![
                "canvas.create",
                "revision.approve",
                "canvas.save",
                "proposal.create",
                "proposal.approve",
                "run.create",
                "run.transition",
                "run.transition",
                "run.create",
                "run.cancel_request",
            ]
        );
        assert!(events.iter().all(|event| {
            !event.author.trim().is_empty()
                && !event.message.trim().is_empty()
                && event.delivered_at.is_none()
                && event.last_error.is_some()
        }));
    }

    #[test]
    fn reopening_with_history_snapshots_interrupted_run_recovery() {
        let Some(extension_path) = ducklake_extension_path() else {
            eprintln!("DUCKLAKE_EXTENSION_PATH not set; skipping live history recovery test");
            return;
        };
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("pad.duckdb");
        let history_config = HistoryConfig::new(
            dir.path().join("history.ducklake"),
            dir.path().join("history-data"),
        )
        .with_extension_path(extension_path);
        let run_id = {
            let store =
                Store::open_with_history(&store_path, Config::default(), history_config.clone())
                    .unwrap();
            let initial = canvas(&store);
            let run = store
                .create_run_request(NewRunRequest {
                    canvas_id: initial.id,
                    revision: initial.revision,
                    content_hash: initial.content_hash,
                    target: "local".into(),
                    selection: None,
                    requested_by: "agent".into(),
                })
                .unwrap();
            store.claim_run(&run.id).unwrap();
            run.id
        };

        let reopened =
            Store::open_with_history(&store_path, Config::default(), history_config).unwrap();
        assert_eq!(
            reopened.get_run(&run_id).unwrap().unwrap().state,
            RunState::Unknown
        );
        assert_eq!(reopened.history_status().unwrap().pending, 0);
        let recoveries: Vec<_> = reopened
            .list_history_outbox()
            .unwrap()
            .into_iter()
            .filter(|event| event.operation == "run.recover" && event.entity_id == run_id)
            .collect();
        assert_eq!(recoveries.len(), 1);
        assert!(recoveries[0].delivered_at.is_some());
    }
}
