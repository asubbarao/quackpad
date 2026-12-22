"""MCP tools delegate to the running app; they never create another SQL session."""

import json
from urllib.parse import quote

from mcp.server.fastmcp import FastMCP
from pydantic import BaseModel, Field

from .client import Client

mcp = FastMCP("Quackpad")
client = Client()


class SourceProvenance(BaseModel):
    repo: str
    ref: str
    path: str
    blob_hash: str
    span_start: int = Field(ge=0)
    span_end: int = Field(ge=0)


def segment(value: str) -> str:
    return quote(value, safe="")


# An MCP client disconnects a server that sends one very large message (Claude
# Code at 16 MB). Quackpad keeps and shows the whole result; agents get a preview.
RESULT_PREVIEW_BYTES = 1024 * 1024


def bounded_result(result_json: str) -> str:
    """Keeps the columns, the true row count and the first rows that fit."""
    if len(result_json) <= RESULT_PREVIEW_BYTES:
        return result_json
    response = json.loads(result_json)
    result = response.get("result") if isinstance(response, dict) else None
    if not isinstance(result, dict) or not isinstance(result.get("rows"), list):
        return json.dumps({"note": f"Result of {len(result_json)} bytes omitted; open it in Quackpad."})
    kept, used = [], 0
    for row in result["rows"]:
        used += len(json.dumps(row))
        if used > RESULT_PREVIEW_BYTES:
            break
        kept.append(row)
    total = len(result["rows"])
    result["rows"] = kept
    result["agent_preview"] = (
        f"First {len(kept)} of {total} rows, because the result is {len(result_json)} bytes. "
        "Every row is in Quackpad; narrow the query with a WHERE to read specific rows here."
    )
    return json.dumps(response)


def bounded(value):
    """Applies bounded_result to every stored run in an agent response."""
    if isinstance(value, list):
        return [bounded(item) for item in value]
    if isinstance(value, dict):
        return {key: bounded_result(item) if key == "result_json" and isinstance(item, str) else bounded(item)
                for key, item in value.items()}
    return value


@mcp.tool()
def quackpad_status() -> dict:
    """Inspect the selected app, its actual execution target and active run."""
    return {"status": client.request("GET", "/status"),
            "history": client.request("GET", "/history/status")}


@mcp.tool()
def quackpad_canvases() -> dict:
    """List shared query canvases and their current revisions."""
    return {"canvases": client.request("GET", "/canvases")}


@mcp.tool()
def quackpad_read(canvas_id: str) -> dict:
    """Read exact canvas SQL, revision and hash before editing or running it."""
    return {"canvas": client.request("GET", f"/canvas/{segment(canvas_id)}")}


@mcp.tool()
def quackpad_create(title: str, sql: str, client_name: str | None = None,
                    session_id: str | None = None, cwd: str | None = None) -> dict:
    """Create a pad without executing SQL, optionally recording client/session provenance."""
    return {"command": client.request("POST", "/canvas/create", {
        "title": title, "sql": sql, "client": client_name,
        "session_id": session_id, "cwd": cwd,
    })}


@mcp.tool()
def quackpad_resolve(reference: str) -> dict:
    """Resolve a pad ID with SQL and feedback, including image data URLs.

    Poll the returned command. Inspect image attachments with an image-capable
    client; if unavailable, explicitly report them as unread. Public read links
    retain their limited text-only scope.
    """
    return {"command": client.request("POST", "/pad", {
        "request": {"action": "resolve", "reference": reference},
    })}


@mcp.tool()
def quackpad_feedback(canvas_id: str) -> dict:
    """Read review notes, exact SQL/run evidence, selected cells and image data URLs."""
    return {"command": client.request("POST", "/pad", {
        "request": {"action": "feedback_list", "id": canvas_id},
    })}


@mcp.tool()
def quackpad_add_feedback(canvas_id: str, revision: int, content_hash: str,
                         body: str, run_id: str | None = None,
                         start_utf16: int | None = None, end_utf16: int | None = None) -> dict:
    """Record a review note on exact SQL or a completed run without executing anything."""
    return {"command": client.request("POST", "/pad", {"request": {
        "action": "feedback_add", "feedback": {
            "canvas_id": canvas_id, "revision": revision, "content_hash": content_hash,
            "body": body, "run_id": run_id, "start_utf16": start_utf16,
            "end_utf16": end_utf16, "images": [], "cells": None,
        },
    }})}


@mcp.tool()
def quackpad_resolve_feedback(canvas_id: str, feedback_id: str, resolved: bool = True) -> dict:
    """Mark a saved review note resolved, or reopen it, without changing or running SQL."""
    return {"command": client.request("POST", "/pad", {"request": {
        "action": "feedback_resolve", "id": canvas_id,
        "feedback_id": feedback_id, "resolved": resolved,
    }})}


@mcp.tool()
def quackpad_share(canvas_id: str, revision: int | None = None,
                   include_results: bool = False) -> dict:
    """Create a revocable read link; omit revision to follow the latest saved revision."""
    return {"command": client.request("POST", "/pad", {
        "request": {"action": "share", "id": canvas_id,
                    "revision": revision, "include_results": include_results},
    })}


@mcp.tool()
def quackpad_revoke_share(token: str) -> dict:
    """Revoke a read capability immediately. It cannot edit or execute SQL."""
    return {"command": client.request("POST", "/pad", {
        "request": {"action": "revoke_share", "token": token},
    })}


@mcp.tool()
def quackpad_save(canvas_id: str, expected_revision: int, sql: str) -> dict:
    """Propose a new canvas revision. Conflicting edits are preserved, never overwritten."""
    return {"command": client.request("POST", "/canvas/save", {
        "canvas_id": canvas_id, "expected_revision": expected_revision, "sql": sql,
    })}


@mcp.tool()
def quackpad_focus(canvas_id: str) -> dict:
    """Ask the app to open and focus this canvas for the human."""
    return {"command": client.request("POST", "/focus", {"canvas_id": canvas_id})}


@mcp.tool()
def quackpad_run(canvas_id: str, revision: int, content_hash: str, target: str,
                 start_utf16: int | None = None, end_utf16: int | None = None) -> dict:
    """Submit an exact saved revision to the named target in the person's live session.

    Selection offsets are UTF-16 code units, as in Monaco. Omit both to run the
    whole revision. Submission does not mean completion; poll the returned ID.
    """
    if (start_utf16 is None) != (end_utf16 is None):
        raise ValueError("Supply both selection offsets or neither")
    if start_utf16 is not None and (start_utf16 < 0 or end_utf16 < start_utf16):
        raise ValueError("Invalid selection range")
    payload = {"canvas_id": canvas_id, "revision": revision,
               "content_hash": content_hash, "target": target}
    if start_utf16 is not None:
        payload.update(start_utf16=start_utf16, end_utf16=end_utf16)
    return {"command": client.request("POST", "/canvas/run", payload)}


@mcp.tool()
def quackpad_command(request_id: str) -> dict:
    """Read a submitted command's result. Unknown outcomes must not be blindly retried."""
    return {"command": client.request("GET", f"/command/{segment(request_id)}")}


@mcp.tool()
def quackpad_run_status(run_id: str) -> dict:
    """Read the immutable run snapshot, execution state and a preview of its result (first 1 MB of rows)."""
    return {"run": bounded(client.request("GET", f"/run/{segment(run_id)}"))}


@mcp.tool()
def quackpad_cancel(run_id: str) -> dict:
    """Request cancellation of this exact run; never cancels a subsequent run."""
    return {"command": client.request("POST", "/cancel", {"run_id": run_id})}


@mcp.tool()
def quackpad_history(canvas_id: str) -> dict:
    """Read revision-bound run history and human review records."""
    path = f"/canvas/{segment(canvas_id)}"
    return {"runs": bounded(client.request("GET", path + "/runs")),
            "reviews": client.request("GET", path + "/reviews")}


@mcp.tool()
def quackpad_catalog() -> dict:
    """Request the live editor session's catalog, including its selected remote target."""
    return {"command": client.request("POST", "/catalog", {})}


@mcp.tool()
def quackpad_propose(canvas_id: str, source: SourceProvenance,
                     original_sql: str, replacement_revision: int,
                     replacement_hash: str, diff_text: str,
                     pr_url: str | None = None, head_sha: str | None = None) -> dict:
    """Stage an exact source-to-replacement diff for human review, without approving it.

    Source spans are byte offsets in the captured source blob. The replacement
    must already exist as a saved canvas revision. Include the PR head when
    available; approval of this proposal never merges or publishes anything.
    """
    if source.span_end < source.span_start:
        raise ValueError("Source span end must be at or after its start")
    proposal = dict(canvas_id=canvas_id, source=source.model_dump(),
                    original_sql=original_sql, replacement_revision=replacement_revision,
                    replacement_hash=replacement_hash, diff_text=diff_text,
                    pr_url=pr_url, head_sha=head_sha, proposer="agent")
    return {"command": client.request("POST", "/proposal", {"proposal": proposal})}


@mcp.tool()
def quackpad_proposals(canvas_id: str) -> dict:
    """Read source provenance, exact proposed diffs and their human review status."""
    return {"proposals": client.request("GET", f"/canvas/{segment(canvas_id)}/proposals")}



@mcp.tool()
def quackpad_messages(canvas_id: str) -> dict:
    """Read revision-bound messages and instruction acknowledgements in a shared canvas."""
    path = f"/canvas/{segment(canvas_id)}"
    return {"messages": client.request("GET", path + "/messages"),
            "acknowledgements": client.request("GET", path + "/acknowledgements")}


@mcp.tool()
def quackpad_message(canvas_id: str, revision: int, content_hash: str, body: str,
                      start_utf16: int | None = None, end_utf16: int | None = None,
                      run_id: str | None = None, recipient: str | None = None) -> dict:
    """Leave a message against exact stored SQL; never execute it or impersonate the human.

    A recipient is an address label, not proof that an external agent received
    the request. Poll for an acknowledgement to establish that.
    """
    message = dict(canvas_id=canvas_id, revision=revision, content_hash=content_hash,
                   body=body, start_utf16=start_utf16, end_utf16=end_utf16,
                   run_id=run_id, recipient=recipient)
    return {"command": client.request("POST", "/message", {"message": message})}


@mcp.tool()
def quackpad_ack_instruction(canvas_id: str, revision: int, content_hash: str,
                             start_utf16: int, end_utf16: int, note: str,
                             message_id: str | None = None) -> dict:
    """Acknowledge a message or exact --# instruction, with a durable note of the work.

    The app derives the acknowledged text from the stored revision. This is
    agent acknowledgement, never human approval of SQL or a source rewrite.
    """
    message = dict(canvas_id=canvas_id, revision=revision, content_hash=content_hash,
                   start_utf16=start_utf16, end_utf16=end_utf16, note=note,
                   message_id=message_id)
    return {"command": client.request("POST", "/ack-instruction", {"message": message})}


def main():
    mcp.run(transport="stdio")


if __name__ == "__main__":
    main()
