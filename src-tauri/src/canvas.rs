//! Canvases: a named SQL document with a revision, a run history bound to the
//! revision each run ran against, and an approval trail.
//!
//! The rows are `quackpad_core::store`; the shapes are the window's contract.
//! Nothing here talks to DuckDB directly, and the same rows are readable over
//! HTTP (`/canvases`, `/canvas/:id`, `/canvas/:id/runs`) because quackapi
//! serves from the same instance.
//!
//! The window and an agent take the same path: a `#[tauri::command]` and the
//! matching route both end up in the functions below. `submit` writes the
//! immutable request down; `execute` claims it and runs it in the session.
//! Neither can run a revision the caller did not name, and neither runs
//! anything twice.
//!
//! Submitting never waits for the statement. Both callers get the pending run
//! back as soon as it is durable and poll for the verdict: a run can take ten
//! minutes, and a window that cannot repaint or a queue that cannot deliver a
//! cancel for that long is a worse answer than one more poll.

use quackpad_core::store::{
    Approval, Canvas, CanvasKind, NewCanvas, NewReviewProposal, NewRunRequest, ProposalApproval,
    ReviewProposal, RunRequest, RunSelection, RunState, SourceProvenance, Store, StoreError,
};
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::bridge::{self, as_i64, as_str};
use crate::{AppState, RunJob};

/// Who is asking. The window is the person; agents name themselves over HTTP.
const HUMAN: &str = "human";

/// The list is polled; a canvas's whole text does not belong in it.
#[derive(Serialize)]
pub struct CanvasSummary {
    id: String,
    title: String,
    revision: i64,
    updated_at: String,
}

#[derive(Serialize)]
pub struct SaveConflict {
    revision: i64,
    sql: String,
}

#[derive(Serialize)]
pub struct CanvasSaveResult {
    pub(crate) ok: bool,
    pub(crate) revision: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) conflict: Option<SaveConflict>,
}

#[derive(Serialize)]
pub struct CanvasRun {
    id: String,
    canvas_id: String,
    revision: i64,
    start: Option<u64>,
    end: Option<u64>,
    sql: String,
    /// Where it ran, as captured when it was submitted.
    target: String,
    requested_by: String,
    /// The `ResultSet` of the last statement, exactly as `run_sql` returns it.
    result: Option<Value>,
    /// The rows of this run were dropped under the unsaved canvas rule.
    result_dropped: bool,
    /// The `RunError` that stopped the run, exactly as `run_sql` returns it.
    error: Option<Value>,
    elapsed_ms: f64,
    created_at: String,
    /// The hash of the revision this ran against; what an approval names.
    diff_hash: String,
    /// pending | running | succeeded | failed | cancelled | unknown.
    state: String,
}

#[derive(Serialize)]
pub struct CanvasReview {
    id: String,
    canvas_id: String,
    revision: i64,
    diff_hash: String,
    approved: bool,
    approved_at: String,
    note: Option<String>,
    /// Whether the approval still names the canvas's head.
    current: bool,
}

/// One proposal to replace SQL that lives in a repository with a canvas
/// revision, as the reviewer needs to see it: both texts, the diff between
/// them, where the original came from, and who has signed it off.
#[derive(Serialize)]
pub struct CanvasProposal {
    id: String,
    canvas_id: String,
    /// Repo, ref, path, blob and the byte span inside that blob, copied when
    /// the proposal was made rather than looked up from a moving branch.
    source: SourceProvenance,
    /// The SQL in the repository, exactly as the proposal captured it.
    original_sql: String,
    /// What would replace it: the text of the revision the proposal names,
    /// never the canvas head.
    replacement_sql: String,
    replacement_revision: i64,
    replacement_hash: String,
    diff_text: String,
    /// What an approval has to name, so it cannot follow an edited diff.
    diff_hash: String,
    pr_url: Option<String>,
    head_sha: Option<String>,
    proposer: String,
    created_at: String,
    /// Physical non-empty lines of each side. Derived here, never stored: a
    /// count that was written down once is a count that can go stale.
    original_loc: usize,
    replacement_loc: usize,
    /// Every human approval of this proposal, newest last.
    approvals: Vec<CanvasProposalApproval>,
}

#[derive(Serialize)]
pub struct CanvasProposalApproval {
    id: String,
    proposal_id: String,
    diff_hash: String,
    replacement_revision: i64,
    replacement_hash: String,
    /// The PR head the reviewer was looking at, if the proposal named one.
    /// Reviewed, not merged: nothing here claims a remote branch still matches.
    pr_head_sha: Option<String>,
    reviewer: String,
    approved_at: String,
    /// Whether the approved replacement is still the canvas head.
    current: bool,
}

fn store(state: &AppState) -> Result<&Store, String> {
    state.store.as_ref().ok_or_else(|| {
        "the canvas store is not open; agent.json in the config directory says why".to_string()
    })
}

//===========================================================================
// Reading
//===========================================================================

#[tauri::command]
pub fn canvas_list(state: State<'_, AppState>) -> Result<Vec<CanvasSummary>, String> {
    let canvases = store(&state)?.list_canvases().map_err(|e| e.to_string())?;
    Ok(canvases
        .into_iter()
        .map(|c| CanvasSummary { id: c.id, title: c.title, revision: c.revision, updated_at: c.updated_at })
        .collect())
}

#[tauri::command]
pub fn canvas_get(state: State<'_, AppState>, id: String) -> Result<Canvas, String> {
    store(&state)?
        .get_canvas(&id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("canvas {id} was not found"))
}

#[tauri::command]
pub fn canvas_runs(state: State<'_, AppState>, id: String) -> Result<Vec<CanvasRun>, String> {
    let runs = store(&state)?.list_run_summaries(&id).map_err(|e| e.to_string())?;
    Ok(runs.into_iter().map(run_record).collect())
}

#[tauri::command]
pub async fn canvas_run_get(app: AppHandle, run_id: String) -> Result<CanvasRun, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut run = store(&state)?
            .get_run(&run_id)
            .map_err(|e| e.to_string())?
            .map(run_record)
            .ok_or_else(|| format!("run {run_id} was not found"))?;
        // Older saved runs may contain much larger result sets than today's
        // grid limit. Keep the durable result, bound the window payload.
        if let Some(result) = run.result.as_mut() {
            if let Some(rows) = result.get_mut("rows").and_then(Value::as_array_mut) {
                let limit = state.settings().row_limit.min(5_000);
                if rows.len() > limit {
                    rows.truncate(limit);
                    result["row_count"] = json!(limit);
                    result["truncated"] = json!(true);
                }
            }
        }
        Ok(run)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn canvas_reviews(state: State<'_, AppState>, id: String) -> Result<Vec<CanvasReview>, String> {
    let approvals = store(&state)?.list_approvals(&id).map_err(|e| e.to_string())?;
    Ok(approvals.into_iter().map(review).collect())
}

/// Every proposal against this canvas, each with both texts and its approvals.
/// The same rows an agent reads at `GET /canvas/:canvas_id/proposals`.
#[tauri::command]
pub fn canvas_proposals(state: State<'_, AppState>, id: String) -> Result<Vec<CanvasProposal>, String> {
    let store = store(&state)?;
    store
        .list_review_proposals(&id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|proposal| proposal_record(store, proposal))
        .collect()
}

//===========================================================================
// Editing
//===========================================================================

/// The `#[tauri::command]`s below are also the implementation an agent's route
/// reaches, called straight from the dispatcher: one path, one set of rules.
#[tauri::command]
pub fn canvas_create(app: AppHandle, title: String, sql: String) -> Result<Canvas, String> {
    create(&app, title, sql, HUMAN)
}

pub fn create(app: &AppHandle, title: String, sql: String, author: &str) -> Result<Canvas, String> {
    let state = app.state::<AppState>();
    let new = NewCanvas { title, kind: CanvasKind::Agent, file_path: None, sql, author: author.into() };
    let store = store(&state)?;
    let canvas = store.create_canvas(new).map_err(|e| e.to_string())?;
    let target = state.last_target.lock().unwrap().clone();
    store.configure_pad(&canvas.id, None, None, None, Some(&target)).map_err(|e| e.to_string())?;
    let _ = app.emit("canvas-changed", json!({"id": canvas.id}));
    Ok(canvas)
}

/// Optimistic concurrency: a save that names a revision the store has moved
/// past returns what the store has instead of merging. Both texts survive —
/// theirs in the conflict, the caller's still in the caller's hands — and the
/// person picks which one wins.
#[tauri::command]
pub fn canvas_save(app: AppHandle, id: String, expected_revision: i64, sql: String) -> Result<CanvasSaveResult, String> {
    save(&app, id, expected_revision, sql, HUMAN)
}

pub fn save(app: &AppHandle, id: String, expected_revision: i64, sql: String, author: &str) -> Result<CanvasSaveResult, String> {
    let state = app.state::<AppState>();
    let store = store(&state)?;
    match store.save_canvas(&id, expected_revision, &sql, author) {
        Ok(saved) => {
            let _ = app.emit("canvas-changed", json!({"id": id}));
            Ok(CanvasSaveResult { ok: true, revision: saved.revision, conflict: None })
        }
        Err(StoreError::Conflict { actual, .. }) => {
            store.retain_draft(&id, expected_revision, &sql, "save conflict").map_err(|e|e.to_string())?;
            let theirs = store.get_canvas(&id).map_err(|e| e.to_string())?.map(|c| c.sql);
            let conflict = SaveConflict { revision: actual, sql: theirs.unwrap_or_default() };
            Ok(CanvasSaveResult { ok: false, revision: actual, conflict: Some(conflict) })
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Approves an exact result: a revision and the hash of what it ran against.
/// The store refuses when the canvas has moved on, which is the point — an
/// approval that silently followed the head would approve unseen text.
#[tauri::command]
pub fn canvas_approve(app: AppHandle, id: String, revision: i64, diff_hash: String) -> Result<CanvasReview, String> {
    let state = app.state::<AppState>();
    let approval = store(&state)?
        .approve_current_revision(&id, revision, &diff_hash, HUMAN)
        .map_err(|e| e.to_string())?;
    let _ = app.emit("canvas-changed", json!({"id": id}));
    Ok(review(approval))
}

/// Human review of one proposal, and only from the window: there is no route
/// that approves, because an agent approving its own proposal is not review.
///
/// `diff_hash` is the diff the reviewer was shown; the store refuses if the
/// stored diff is not that one, or if the canvas has moved past the revision
/// being proposed. `head_sha` is the PR head they were looking at, when there
/// is one — an approval that named a different head reviewed different code.
#[tauri::command]
pub fn canvas_approve_proposal(
    app: AppHandle,
    proposal_id: String,
    diff_hash: String,
    head_sha: Option<String>,
) -> Result<CanvasProposalApproval, String> {
    let state = app.state::<AppState>();
    let store = store(&state)?;
    let proposal = store
        .get_review_proposal(&proposal_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("review proposal {proposal_id} was not found"))?;
    if proposal.head_sha != head_sha {
        return Err(format!("review proposal {proposal_id} requires its exact displayed PR head"));
    }
    let approval = store
        .approve_proposal(&proposal_id, &diff_hash, HUMAN)
        .map_err(|e| e.to_string())?;
    let _ = app.emit("canvas-changed", json!({"id": proposal.canvas_id}));
    Ok(proposal_approval(approval))
}

/// `POST /proposal`: an agent writes down what it would replace and with what.
/// Proposing is not approving; this only records something a person can review.
pub fn propose(app: &AppHandle, body: &Value) -> Result<CanvasProposal, String> {
    let raw = body.get("proposal").ok_or_else(|| "proposal is required".to_string())?;
    // A route may hand the object through as JSON or as the text of it.
    let mut value = match raw {
        Value::String(text) => {
            serde_json::from_str(text).map_err(|e| format!("proposal is not JSON: {e}"))?
        }
        other => other.clone(),
    };
    if let Some(map) = value.as_object_mut() {
        map.insert("proposer".into(), json!("agent"));
    }
    let new: NewReviewProposal =
        serde_json::from_value(value).map_err(|e| format!("proposal: {e}"))?;
    let state = app.state::<AppState>();
    let store = store(&state)?;
    let proposal = store.create_review_proposal(new).map_err(|e| e.to_string())?;
    let _ = app.emit("canvas-changed", json!({"id": proposal.canvas_id}));
    proposal_record(store, proposal)
}

/// Where the person is looking, so an agent polling `GET /focus` can work on
/// the canvas in front of them rather than guessing.
#[tauri::command]
pub fn canvas_focus(app: AppHandle, id: String) {
    bridge::mirror_focus(&app.state::<AppState>(), &id, HUMAN);
}

//===========================================================================
// Running
//===========================================================================

/// One run, as asked for. `content_hash` and `target` are what an agent names
/// explicitly; the window leaves them out and gets the revision it asked for,
/// at whatever target statements are currently going to.
pub struct RunSpec<'a> {
    pub canvas_id: &'a str,
    pub revision: i64,
    pub content_hash: Option<&'a str>,
    pub target: Option<&'a str>,
    pub start_utf16: Option<u64>,
    pub end_utf16: Option<u64>,
    pub requested_by: &'a str,
}

/// Writes the run down: the exact revision, its text, and the selection inside
/// it. Nothing runs yet.
///
/// The revision has to exist. Falling back to the head would run text the
/// caller never saw, against offsets that belong to a different document.
pub fn submit(app: &AppHandle, spec: RunSpec<'_>) -> Result<String, String> {
    let state = app.state::<AppState>();
    let fallback = store(&state)?.pad_state(spec.canvas_id).map_err(|e|e.to_string())?.target;
    submit_to(store(&state)?, spec, &fallback)
}

/// The whole of `submit` that does not need a window: the store, the request,
/// and the rules about which revision and which text may be run.
pub fn submit_to(store: &Store, spec: RunSpec<'_>, fallback_target: &str) -> Result<String, String> {
    let revision = store
        .get_revision(spec.canvas_id, spec.revision)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("canvas {} has no revision {}", spec.canvas_id, spec.revision))?;
    if spec.content_hash.is_some_and(|expected| expected != revision.content_hash) {
        return Err(format!(
            "canvas {} revision {} is {}, not what was named",
            spec.canvas_id, spec.revision, revision.content_hash
        ));
    }
    let selection = match (spec.start_utf16, spec.end_utf16) {
        // Omitted offsets mean the whole revision. An explicit empty range is
        // not permission to execute text outside that range.
        (None, None) => None,
        (Some(start), Some(end)) if end > start => Some(RunSelection {
            start_utf16: start,
            end_utf16: end,
            sql: slice_utf16(&revision.sql, start, end)
                .ok_or_else(|| format!("selection {start}..{end} is outside revision {}", revision.revision))?,
        }),
        _ => return Err("supply both selection offsets, with start no greater than end".into()),
    };
    let target = spec.target.map_or_else(|| fallback_target.to_string(), str::to_string);
    let run = store
        .create_run_request(NewRunRequest {
            canvas_id: spec.canvas_id.to_string(),
            revision: revision.revision,
            content_hash: revision.content_hash,
            target,
            selection,
            requested_by: spec.requested_by.to_string(),
        })
        .map_err(|e| e.to_string())?;
    Ok(run.id)
}

/// Claims one written-down run and executes it in the editor session.
///
/// Claiming is the atomic part: whoever wins the store's single-winner update
/// runs it, once. A run cancelled while pending is not claimable, so it never
/// reaches the session; one someone else already took is reported as the store
/// has it rather than run again.
pub fn execute(app: &AppHandle, run_id: &str) -> Result<CanvasRun, String> {
    let state = app.state::<AppState>();
    let store = store(&state)?;
    let Ok(run) = store.claim_run(run_id) else {
        return store
            .get_run(run_id)
            .map_err(|e| e.to_string())?
            .map(run_record)
            .ok_or_else(|| format!("run {run_id} was not found"));
    };

    bridge::mirror_current_run(&state, Some(&run.id));
    let job = RunJob {
        sql: run.sql.clone(),
        limit: state.settings().row_limit,
        run_id: Some(run.id.clone()),
        target: Some(run.target.clone()),
    };
    let pad = store.pad_state(&run.canvas_id).map_err(|e|e.to_string())?;
    let outcome = state.workspace.run(&pad.session_group, &run.id, &job.sql, &run.target, pad.cwd.as_deref(), job.limit,
        || store.get_run(&run.id).ok().flatten().is_some_and(|r|r.cancel_requested));
    bridge::mirror_current_run(&state, None);

    let finished = match outcome {
        Ok(response) => {
            let asked_to_stop = store.get_run(&run.id).ok().flatten().is_some_and(|r| r.cancel_requested);
            if response.interrupted && asked_to_stop {
                store.mark_run_cancelled(&run.id)
            } else {
                match serde_json::to_value(&response) {
                    Ok(value) if response.error.is_some() => store.fail_run_with_result(
                        &run.id, &response.error.as_ref().unwrap().message, value,
                    ),
                    Ok(value) => store.complete_run(&run.id, value),
                    Err(e) => store.fail_run(&run.id, &e.to_string()),
                }
            }
        }
        Err(e) => store.fail_run(&run.id, &e),
    }
    .map_err(|e| e.to_string())?;

    let _ = app.emit("canvas-changed", json!({"id": finished.canvas_id}));
    Ok(run_record(finished))
}

/// `POST /canvas/run`: write the run down and hand it to the session queue.
///
/// This command is answered as soon as the request is durable, on the control
/// queue, so the agent has the run id while the statement is still running —
/// and so the cancel for that id is not stuck behind it. The run itself is
/// `dispatch_run` on the session queue; `GET /run/:run_id` is the verdict.
pub fn run_request(app: &AppHandle, body: &Value) -> Result<CanvasRun, String> {
    let spec = RunSpec {
        canvas_id: as_str(body, "canvas_id")?,
        revision: as_i64(body, "revision")?,
        content_hash: Some(as_str(body, "content_hash")?),
        target: Some(as_str(body, "target")?),
        start_utf16: optional_offset(body, "start_utf16")?,
        end_utf16: optional_offset(body, "end_utf16")?,
        requested_by: "agent",
    };
    let run_id = submit(app, spec)?;
    dispatch(app, &run_id)
}

/// Cmd+Enter: write the run down, hand it to the dispatcher, and say so.
///
/// Persisting first is what makes the run knowable afterwards. The enqueue
/// that follows opens its own connection, so the two are not one transaction;
/// a crash in between leaves a pending request the dispatcher reconciles,
/// never a run that is lost or one that is quietly run twice.
///
/// The pending run comes straight back rather than the finished one. The
/// window polls `canvas_runs` for the verdict, which is what lets it draw a
/// running query, and lets `canvas_cancel` name this run while it is still in
/// flight instead of waiting behind it.
#[tauri::command]
pub async fn canvas_run(
    app: AppHandle,
    id: String,
    revision: i64,
    start: Option<u64>,
    end: Option<u64>,
) -> Result<CanvasRun, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let spec = RunSpec {
            canvas_id: &id,
            revision,
            content_hash: None,
            target: None,
            start_utf16: start,
            end_utf16: end,
            requested_by: HUMAN,
        };
        let run_id = submit(&app, spec)?;
        dispatch(&app, &run_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Stops one run by name, and nothing else. A cancel that lost the race — the
/// run it named has already finished — leaves whatever started next alone;
/// Cmd+. (`cancel` in main) is the other question, "stop what is running now".
#[tauri::command]
pub fn canvas_cancel(app: AppHandle, run_id: String) -> Result<Value, String> {
    bridge::cancel(&app, Some(&run_id))
}

/// Queues the run and reads back what the store has for it now. Usually
/// pending; if the dispatcher was quick it is already further along, and
/// saying so is more honest than reporting a state that has been left behind.
fn dispatch(app: &AppHandle, run_id: &str) -> Result<CanvasRun, String> {
    let state = app.state::<AppState>();
    bridge::wake(&state, run_id);
    store(&state)?
        .get_run(run_id)
        .map_err(|e| e.to_string())?
        .map(run_record)
        .ok_or_else(|| format!("run {run_id} disappeared from the store"))
}

/// Turns a stored run into what the window shows. The store's state is about
/// the dispatch; the verdict is inside the response the session produced.
fn run_record(run: RunRequest) -> CanvasRun {
    let (start, end) = match &run.selection {
        Some(s) => (Some(s.start_utf16), Some(s.end_utf16)),
        None => (None, None),
    };
    let response = run.result.unwrap_or(Value::Null);
    let field = |name: &str| response.get(name).cloned().filter(|v| !v.is_null());
    // A run that never reached a verdict still has to say something the window
    // can show; it just has no statement to point at.
    let unfinished = match run.state {
        RunState::Failed => run.error.clone().or_else(|| Some("the run failed".into())),
        RunState::Cancelled => Some("cancelled".into()),
        RunState::Unknown => Some(run.error.clone().unwrap_or_else(|| {
            "the app stopped while this run was in flight; it was not run again".into()
        })),
        _ => None,
    };
    CanvasRun {
        id: run.id,
        canvas_id: run.canvas_id,
        revision: run.revision,
        start,
        end,
        sql: run.sql,
        target: run.target,
        requested_by: run.requested_by,
        result: field("result"),
        result_dropped: response.get("dropped").and_then(Value::as_bool).unwrap_or(false),
        error: field("error").or_else(|| {
            unfinished.map(|m| json!({"message": m, "statement_index": 0, "start": 0, "end": 0}))
        }),
        elapsed_ms: response.get("elapsed_ms").and_then(Value::as_f64).unwrap_or(0.0),
        created_at: run.created_at,
        diff_hash: run.content_hash,
        state: run.state.to_string(),
    }
}

/// Fills in what the reviewer needs and the store does not keep: the exact
/// text that would replace the original, and the approvals so far.
fn proposal_record(store: &Store, proposal: ReviewProposal) -> Result<CanvasProposal, String> {
    let replacement = store
        .get_revision(&proposal.canvas_id, proposal.replacement_revision)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            format!(
                "canvas {} has no revision {}",
                proposal.canvas_id, proposal.replacement_revision
            )
        })?;
    let approvals = store
        .list_proposal_approvals(&proposal.id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(proposal_approval)
        .collect();
    Ok(CanvasProposal {
        original_loc: nonempty_loc(&proposal.original_sql),
        replacement_loc: nonempty_loc(&replacement.sql),
        replacement_sql: replacement.sql,
        id: proposal.id,
        canvas_id: proposal.canvas_id,
        source: proposal.source,
        original_sql: proposal.original_sql,
        replacement_revision: proposal.replacement_revision,
        replacement_hash: proposal.replacement_hash,
        diff_text: proposal.diff_text,
        diff_hash: proposal.diff_hash,
        pr_url: proposal.pr_url,
        head_sha: proposal.head_sha,
        proposer: proposal.proposer,
        created_at: proposal.created_at,
        approvals,
    })
}

fn proposal_approval(approval: ProposalApproval) -> CanvasProposalApproval {
    CanvasProposalApproval {
        id: approval.id,
        proposal_id: approval.proposal_id,
        diff_hash: approval.diff_hash,
        replacement_revision: approval.replacement_revision,
        replacement_hash: approval.replacement_hash,
        pr_head_sha: approval.pr_head_sha,
        reviewer: approval.reviewer,
        approved_at: approval.created_at,
        current: approval.current,
    }
}

/// Physical lines with something on them. Blank lines are not work, and a
/// count that includes them makes a whitespace change look like a rewrite.
fn nonempty_loc(sql: &str) -> usize {
    sql.lines().filter(|line| !line.trim().is_empty()).count()
}

fn optional_offset(body: &Value, field: &str) -> Result<Option<u64>, String> {
    match body.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().map(Some)
            .ok_or_else(|| format!("{field} must be a nonnegative UTF-16 offset")),
    }
}

fn review(approval: Approval) -> CanvasReview {
    CanvasReview {
        id: approval.id,
        canvas_id: approval.canvas_id,
        revision: approval.revision,
        diff_hash: approval.content_hash,
        approved: true,
        approved_at: approval.created_at,
        note: None,
        current: approval.current,
    }
}

/// Byte slice of `text` for a `[start, end)` range in UTF-16 code units, which
/// is what an editor's offsets are. Returns None when the range is not inside
/// the text or splits a character.
fn slice_utf16(text: &str, start: u64, end: u64) -> Option<String> {
    let (mut from, mut to) = (None, None);
    let mut units: u64 = 0;
    for (byte, ch) in text.char_indices() {
        if units == start {
            from = Some(byte);
        }
        if units == end {
            to = Some(byte);
        }
        units += ch.len_utf16() as u64;
    }
    if units == start {
        from = Some(text.len());
    }
    if units == end {
        to = Some(text.len());
    }
    match (from, to) {
        (Some(from), Some(to)) if to >= from => Some(text[from..to].to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    fn store_with(sql: &str) -> (tempfile::TempDir, Store, Canvas) {
        let dir = tempdir().unwrap();
        let store = Store::open(&dir.path().join("store.duckdb")).unwrap();
        let canvas = store
            .create_canvas(NewCanvas {
                title: "analysis".into(),
                kind: CanvasKind::Agent,
                file_path: None,
                sql: sql.into(),
                author: HUMAN.into(),
            })
            .unwrap();
        (dir, store, canvas)
    }

    /// Submitting answers with the run it just wrote down, still pending, and
    /// each submission is its own run: what `canvas_run` and `POST /canvas/run`
    /// hand back before the statement has gone anywhere.
    #[test]
    fn submitting_answers_with_the_pending_run_it_wrote_down() {
        let (_dir, store, canvas) = store_with("select 1; select 2");
        let spec = |start, end| RunSpec {
            canvas_id: &canvas.id,
            revision: canvas.revision,
            content_hash: None,
            target: None,
            start_utf16: start,
            end_utf16: end,
            requested_by: HUMAN,
        };
        let first = submit_to(&store, spec(Some(0), Some(8)), "local").unwrap();
        let second = submit_to(&store, spec(None, None), "local").unwrap();
        assert_ne!(first, second);

        let record = run_record(store.get_run(&first).unwrap().unwrap());
        assert_eq!(record.id, first);
        assert_eq!(record.state, "pending");
        assert_eq!(record.sql, "select 1");
        assert_eq!(record.target, "local");
        assert!(record.result.is_none() && record.error.is_none());

        // Cancelling by id is cancelling that run and no other.
        store.request_cancel(&first).unwrap();
        assert_eq!(run_record(store.get_run(&first).unwrap().unwrap()).state, "cancelled");
        assert_eq!(run_record(store.get_run(&second).unwrap().unwrap()).state, "pending");
    }

    /// A proposal shows the revision it named even after the canvas moves on,
    /// and the line counts are of the text, not of the blank lines around it.
    #[test]
    fn a_proposal_shows_the_revision_it_names_not_the_head() {
        let (_dir, store, canvas) = store_with("select 1\n\n-- why\nfrom t");
        let proposal = store
            .create_review_proposal(NewReviewProposal {
                canvas_id: canvas.id.clone(),
                source: SourceProvenance {
                    repo: "asubbarao/example".into(),
                    source_ref: "refs/heads/main".into(),
                    path: "queries/report.sql".into(),
                    blob_hash: "7ce4b4f2f746d67f28eb027c81a9f7bf8f4f53d1".into(),
                    span_start: 0,
                    span_end: 18,
                },
                original_sql: "select *\n\nfrom old".into(),
                replacement_revision: canvas.revision,
                replacement_hash: canvas.content_hash.clone(),
                diff_text: "-select *\n+select 1\n".into(),
                pr_url: None,
                head_sha: None,
                proposer: "agent".into(),
            })
            .unwrap();
        store.save_canvas(&canvas.id, canvas.revision, "select 99", HUMAN).unwrap();

        let record = proposal_record(&store, proposal).unwrap();
        assert_eq!(record.replacement_sql, "select 1\n\n-- why\nfrom t");
        assert_eq!(record.replacement_revision, canvas.revision);
        assert_eq!((record.original_loc, record.replacement_loc), (2, 3));
        assert_eq!(record.source.span_end, 18);
        assert!(record.approvals.is_empty());
    }

    #[test]
    fn utf16_offsets_are_editor_offsets() {
        // "𝄞" is one character, two UTF-16 units, four bytes: an editor counts
        // the units, and slicing by bytes would cut the wrong statement.
        let text = "select '𝄞' as clef; select 1";
        assert_eq!(slice_utf16(text, 0, 20).as_deref(), Some("select '𝄞' as clef;"));
        assert_eq!(slice_utf16(text, 21, 29).as_deref(), Some("select 1"));
        assert_eq!(slice_utf16(text, 0, 999), None);
        // Splitting the surrogate pair is not a range in the text.
        assert_eq!(slice_utf16(text, 8, 9), None);
    }
}
