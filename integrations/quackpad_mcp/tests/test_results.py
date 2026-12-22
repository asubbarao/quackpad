import json

from quackpad_mcp.server import RESULT_PREVIEW_BYTES, bounded


def stored(rows):
    return json.dumps({"elapsed_ms": 1.0, "result": {"columns": [{"name": "v"}], "rows": rows, "row_count": len(rows), "truncated": False}})


def test_a_small_result_is_returned_unchanged():
    text = stored([["a"], ["b"]])
    assert bounded([{"id": "r", "result_json": text}]) == [{"id": "r", "result_json": text}]


def test_a_large_result_becomes_a_preview_with_the_true_row_count():
    rows = [["x" * 1024] for _ in range(5000)]
    run = bounded([{"id": "r", "result_json": stored(rows)}])[0]
    assert len(run["result_json"]) < RESULT_PREVIEW_BYTES + 4096
    result = json.loads(run["result_json"])["result"]
    assert result["row_count"] == 5000
    assert 0 < len(result["rows"]) < 5000
    assert "of 5000 rows" in result["agent_preview"]


def test_one_row_over_the_budget_still_returns_the_columns():
    run = bounded({"result_json": stored([["x" * (2 * RESULT_PREVIEW_BYTES)]])})
    result = json.loads(run["result_json"])["result"]
    assert result["columns"] == [{"name": "v"}]
    assert result["rows"] == []
