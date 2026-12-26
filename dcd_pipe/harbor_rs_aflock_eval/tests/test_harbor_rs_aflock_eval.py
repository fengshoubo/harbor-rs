"""Offline tests for harbor_rs_aflock_eval pipe."""

from __future__ import annotations

import json
from pathlib import Path

from dcd_cli.pipe.package.loader import load_pipe_from_dir
from harbor_rs_aflock_eval.main import (
    _build_aflock_profile,
    _build_artifact_pack_cmd,
    _classify_resume_reason,
    _extract_chat_id,
    _extract_pytest_summary,
    _is_compaction_exit,
    _parse_artifact_markers,
    _parse_ctrf_json,
    _parse_reward,
    _parse_task_toml,
    _pull_with_retry,
    _run_harbor_lint,
    _stagger_delay_s,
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


def test_tb4_task_toml_and_ctrf_parsers() -> None:
    toml_text = (
        'schema_version = "2.0"\n'
        'artifacts = ["/app/", { source = "/usr/local/lib/pkg", exclude = ["__pycache__", "*.pyc"] }]\n'
        '[verifier]\n'
        'environment_mode = "separate"\n'
        'timeout_sec = 900.0\n'
        '[[verifier.collect]]\n'
        'command = "git diff > /tmp/agent.patch"\n'
        '[environment]\n'
        'cpus = 4\n'
        'memory_mb = 8192\n'
        'docker_image = "harborframework/terminal-bench:demo-env@sha256:abc"\n'
    )
    cfg = _parse_task_toml(toml_text)
    assert cfg["artifacts"] == ["/app/", "/usr/local/lib/pkg"]
    assert cfg["artifact_specs"] == [
        {"source": "/app/", "exclude": []},
        {"source": "/usr/local/lib/pkg", "exclude": ["__pycache__", "*.pyc"]},
    ]
    assert cfg["verifier_collect"] == ["git diff > /tmp/agent.patch"]
    assert cfg["verifier_env_mode"] == "separate"
    assert cfg["memory_mb"] == 8192
    assert cfg["cpus"] == 4.0
    assert cfg["docker_image"] == "harborframework/terminal-bench:demo-env@sha256:abc"

    cmd = _build_artifact_pack_cmd(cfg["artifact_specs"], "/tmp/harbor_artifacts.tar")
    assert "tar -C /" in cmd and "-rf /tmp/harbor_artifacts.tar" in cmd
    assert "--exclude=" in cmd and "*.pyc" in cmd
    present, missing = _parse_artifact_markers(
        "__ARTIFACT_PRESENT__:/app/\n__ARTIFACT_MISSING__:/app/out.csv\n"
    )
    assert present == ["/app/"]
    assert missing == ["/app/out.csv"]

    ctrf = json.dumps({
        "results": {
            "summary": {"tests": 3, "passed": 2, "failed": 1, "skipped": 0, "pending": 0, "other": 0},
            "tests": [
                {"name": "test_a", "status": "passed"},
                {"name": "test_b", "status": "passed"},
                {"name": "test_c", "status": "failed"},
            ],
        }
    })
    summary, tests = _parse_ctrf_json(ctrf)
    assert summary == {"tests": 3, "passed": 2, "failed": 1, "skipped": 0, "pending": 0, "other": 0}
    assert len(tests) == 3 and tests[2] == {"name": "test_c", "status": "failed"}


def test_stagger_and_pull_with_retry(monkeypatch) -> None:
    import harbor_rs_aflock_eval.main as m

    assert _stagger_delay_s(0, 1, 90.0) == 0.0
    assert _stagger_delay_s(0, 8, 0.0) == 0.0
    d_early = _stagger_delay_s(0, 16, 90.0)
    d_late = _stagger_delay_s(15, 16, 90.0)
    assert 0.0 <= d_early < d_late <= 95.0

    sleeps: list[float] = []
    monkeypatch.setattr(m, "_sleep_with_heartbeat", lambda s, _lc: sleeps.append(s))
    calls: list[str] = []

    class _FakeSandbox:
        def pull(self, image: str, lifecycle=None) -> None:
            calls.append(image)
            if len(calls) < 3:
                raise RuntimeError("EOF")

    class _FakeReporter:
        def log(self, _msg: str) -> None:
            pass

    class _FakeLifecycle:
        def heartbeat(self) -> None:
            pass

    class _FakeCtx:
        sandbox = _FakeSandbox()
        reporter = _FakeReporter()
        lifecycle = _FakeLifecycle()

    attempts = _pull_with_retry(_FakeCtx(), "img:latest", max_attempts=5, label="env", row_id="t1")  # type: ignore[arg-type]
    assert attempts == 3
    assert len(calls) == 3
    assert len(sleeps) == 2


def test_v8_profile_compaction_and_resume_helpers() -> None:
    from dcd_cli.pipe import harness

    assert _build_aflock_profile("") is None
    prof = _build_aflock_profile("xhigh")
    assert isinstance(prof, str)
    rendered = harness.layer_text(prof)
    assert rendered == prof
    assert "format = 3" in rendered
    assert "\n[comp]\n" not in rendered
    assert "[comp.sampling]" in rendered
    assert 'use = "d.sampling"' in rendered
    assert 'reasoning_effort = "xhigh"' in rendered

    assert _is_compaction_exit("<analysis>foo</analysis>\n<summary>bar</summary>") is True
    assert _is_compaction_exit("Summary:\n1. Primary Request and Intent: fix bug") is True
    assert _is_compaction_exit("All tests pass and output written to /app/result.json.") is False

    assert _extract_chat_id([{"type": "usage"}, {"type": "chat_meta", "chat_id": "abc-123"}]) == "abc-123"
    assert _extract_chat_id([]) == ""

    assert _classify_resume_reason({"stop_reason": "error", "n_tool_calls": 5, "final_text": ""}, 1, False, False) == "api_error"
    assert _classify_resume_reason({"stop_reason": "", "n_tool_calls": 0, "final_text": ""}, 1, False, False) == "api_error"
    assert _classify_resume_reason({"stop_reason": "continuation_cap", "n_tool_calls": 4, "final_text": ""}, 0, False, False) == "continuation_cap"
    assert _classify_resume_reason({"stop_reason": "end_turn", "n_tool_calls": 4, "final_text": "<analysis>x</analysis><summary>y</summary>"}, 0, False, False) == "compaction_exit"
    assert _classify_resume_reason({"stop_reason": "end_turn", "n_tool_calls": 4, "final_text": "Done."}, 0, False, False) == ""
    assert _classify_resume_reason({"stop_reason": "error", "n_tool_calls": 0, "final_text": ""}, 1, False, False, "error: unknown flag --chat") == ""
    assert _classify_resume_reason({"stop_reason": "error", "n_tool_calls": 0, "final_text": ""}, 1, False, False, "Error: --config profile.toml:4:1: an instance is `[comp.<id>]`") == ""
    assert _classify_resume_reason({"stop_reason": "error", "n_tool_calls": 4, "final_text": ""}, 1, True, False) == ""
