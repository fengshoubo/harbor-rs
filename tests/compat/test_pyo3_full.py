"""Comprehensive tests for all 11 PyO3 functions and Python wrappers in `harbor_rs`."""

from __future__ import annotations

import io
import json
import tarfile
from pathlib import Path

import harbor_rs
import pytest
from harbor_rs import _harbor_rs as native


def _sample_trial_result_json(idx: int) -> str:
    return json.dumps(
        {
            "id": f"00000000-0000-4000-8000-{idx:012d}",
            "task_name": f"task-{idx}",
            "trial_name": f"trial-{idx}",
            "trial_uri": f"file:///tmp/trial-{idx}",
            "task_id": {"path": f"/tmp/task-{idx}"},
            "source": "bench",
            "task_checksum": "abc",
            "config": {"task": {"path": f"/tmp/task-{idx}"}},
            "agent_info": {"name": "oracle", "version": "0.31.0", "model_info": None},
            "reward_valid": True,
        }
    )


def test_pyo3_all_functions_and_wrappers(tmp_path: Path) -> None:
    assert harbor_rs.is_native_available() is True
    assert native.version() == "0.31.0"

    agents = harbor_rs.list_agents()
    assert len(agents) >= 52 and "terminus-2" in agents

    envs = harbor_rs.list_environments()
    assert len(envs) >= 41 and "docker" in envs

    # pass@k & eligible_k_values (including negative/zero edge cases)
    assert abs(harbor_rs.pass_at_k(10, 3, 2) - (48.0 / 90.0)) < 1e-12
    assert harbor_rs.eligible_k_values(-3) == []
    assert harbor_rs.eligible_k_values(0) == []
    assert harbor_rs.eligible_k_values(10) == [2, 4, 5, 8, 10]

    # Parallel batch TrialResult parse (valid + error)
    batch = [_sample_trial_result_json(i) for i in range(100)]
    assert harbor_rs.parse_trial_results_batch(batch) == 100
    with pytest.raises(RuntimeError):
        harbor_rs.parse_trial_results_batch(["{not valid json"])

    # lint_path
    tdir = tmp_path / "task"
    (tdir / "environment").mkdir(parents=True)
    (tdir / "tests").mkdir(parents=True)
    (tdir / "task.toml").write_text('version = "1.0"\n', encoding="utf-8")
    (tdir / "environment" / "Dockerfile").write_text("FROM debian:trixie\n", encoding="utf-8")
    (tdir / "tests" / "test.sh").write_text("#!/bin/sh\necho 1\n", encoding="utf-8")
    findings = harbor_rs.lint_path(str(tdir))
    rules = {f["rule"] for f in findings}
    assert "unpinned-image" in rules and "invalid-task-files" in rules

    # extract_tar_safe
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tf:
        data = b"hello"
        info = tarfile.TarInfo("ok.txt")
        info.size = len(data)
        tf.addfile(info, io.BytesIO(data))
        sym = tarfile.TarInfo("escape")
        sym.type = tarfile.SYMTYPE
        sym.linkname = "../../etc/passwd"
        tf.addfile(sym)
    dest = tmp_path / "extracted"
    extracted, _dirs, skipped = harbor_rs.extract_tar_safe(buf.getvalue(), str(dest))
    assert extracted == 1
    assert "escape" in skipped
    assert (dest / "ok.txt").read_text(encoding="utf-8") == "hello"

    # dir_digest
    d1 = harbor_rs.dir_digest(str(tdir))
    d2 = harbor_rs.dir_digest(str(tdir))
    assert len(d1) == 64 and d1 == d2

    # redact_secrets
    out = harbor_rs.redact_secrets("key=sk-1234567890abcdefghijklmnop")
    assert "[REDACTED]" in out and "sk-1234567890" not in out

    # bench_orchestrator (small run)
    rep = harbor_rs.bench_orchestrator(n_concurrent=10, total_trials=20, delay_ms=1)
    assert rep["succeeded"] == 20 and rep["failed"] == 0

    # install_shim
    assert harbor_rs.install_shim() is True
