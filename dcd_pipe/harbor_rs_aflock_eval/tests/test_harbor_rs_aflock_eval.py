"""Offline tests for harbor_rs_aflock_eval pipe."""

from __future__ import annotations

import json
from pathlib import Path

from dcd_cli.pipe.package.loader import load_pipe_from_dir
from harbor_rs_aflock_eval.main import (
    _extract_pytest_summary,
    _parse_reward,
    _run_harbor_lint,
    parse_aflock_ndjson,
)

PIPE_DIR = Path(__file__).resolve().parent.parent
HARBOR_BIN = PIPE_DIR.parent.parent / "target" / "release" / "harbor"


def test_manifest_contract() -> None:
    loaded = load_pipe_from_dir(PIPE_DIR)
    m = loaded.manifest
    assert m.name == "harbor_rs_aflock_eval"
    assert m.operation == "map"
    assert m.sandbox is True
    assert m.agent is True
    assert m.network is True


def test_harbor_lint_integration(tmp_path: Path) -> None:
    assert HARBOR_BIN.is_file(), f"release binary missing: {HARBOR_BIN}"
    tdir = tmp_path / "sample_task"
    (tdir / "environment").mkdir(parents=True)
    (tdir / "tests").mkdir(parents=True)
    (tdir / "task.toml").write_text('version = "1.0"\n[agent]\ntimeout_sec = 60\n[verifier]\ntimeout_sec = 60\n')
    (tdir / "instruction.md").write_text("Write hello to /app/hello.txt.\n")
    (tdir / "environment" / "Dockerfile").write_text("FROM ubuntu:24.04\nWORKDIR /app\n")
    (tdir / "tests" / "test.sh").write_text("#!/bin/bash\necho 1 > /logs/verifier/reward.txt\n")
    ok, issues, rc = _run_harbor_lint(HARBOR_BIN, tdir)
    assert isinstance(ok, bool)
    assert isinstance(issues, list)
    assert rc in (0, 1)


def test_parse_aflock_ndjson_to_atif() -> None:
    stream = "\n".join([
        json.dumps({"type": "thinking", "text": "Plan shell redirection"}),
        json.dumps({"type": "tool_call", "id": "c1", "name": "shell", "arguments": {"cmd": "echo hi > out.txt"}}),
        json.dumps({"type": "tool_result", "id": "c1", "output": "ok", "is_error": False}),
        json.dumps({"type": "assistant", "text": "Done.", "usage": {"input_tokens": 500, "output_tokens": 120}}),
        json.dumps({"type": "done", "stop_reason": "end_turn"}),
    ])
    parsed = parse_aflock_ndjson(stream, "Save hi to out.txt", "deepseek-v4.1-flash-1214-main", session_id="s1")
    assert parsed["n_tool_calls"] == 1
    assert parsed["n_turns"] == 2
    assert parsed["n_input_tokens"] == 500
    assert parsed["n_output_tokens"] == 120
    assert parsed["stop_reason"] == "end_turn"
    assert parsed["trajectory"]["schema_version"] == "ATIF-v2.0"


def test_reward_and_pytest_summary_parsers() -> None:
    r, d = _parse_reward("__HARBOR_REWARD_TXT__:1\n__HARBOR_REWARD_JSON__:MISSING\n")
    assert r == 1.0 and d["reward"] == 1.0
    assert _extract_pytest_summary("===== 3 passed in 0.12s =====") == "3 passed"
