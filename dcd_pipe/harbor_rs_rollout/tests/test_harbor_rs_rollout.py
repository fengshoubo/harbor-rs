"""Offline unit + local binary integration tests for harbor_rs_rollout pipe."""

from __future__ import annotations

import json
from pathlib import Path

from dcd_cli.pipe.package.loader import load_pipe_from_dir
from dcd_cli.pipe.testing import make_context

PIPE_DIR = Path(__file__).resolve().parent.parent
HARBOR_BIN = PIPE_DIR.parent.parent / "target" / "release" / "harbor"


def test_manifest_contract() -> None:
    loaded = load_pipe_from_dir(PIPE_DIR)
    m = loaded.manifest
    assert m.name == "harbor_rs_rollout"
    assert m.operation == "map"
    assert m.sandbox is True
    assert m.network is True


def test_map_mock_oracle_batch() -> None:
    assert HARBOR_BIN.is_file(), f"release binary missing: {HARBOR_BIN}"
    loaded = load_pipe_from_dir(PIPE_DIR)
    batch = {
        "id": ["t0", "t1", "t2", "t3"],
        "data": ["task 0", "task 1", "task 2", "task 3"],
        "info": ['{"suite":"unit"}'] * 4,
    }
    ctx = make_context(
        "harbor_rs_rollout",
        config={
            "env": "mock",
            "agent": "oracle",
            "n_concurrent": 4,
            "harbor_bin_override": str(HARBOR_BIN),
        },
    )
    out = loaded.entry_fn(batch, ctx)
    assert out["id"] == batch["id"]
    assert len(out["info"]) == 4
    for raw in out["info"]:
        info = json.loads(raw)
        assert info["suite"] == "unit"
        h = info["harbor"]
        assert h["status"] == "ok"
        assert h["reward"] == 1.0
        assert h["batch_size"] == 4
        assert h["harbor_exit_code"] == 0


def test_map_mock_terminus2_with_atif() -> None:
    assert HARBOR_BIN.is_file(), f"release binary missing: {HARBOR_BIN}"
    loaded = load_pipe_from_dir(PIPE_DIR)
    batch = {
        "id": ["llm0", "llm1"],
        "data": ["solve llm 0", "solve llm 1"],
        "info": ["{}", "{}"],
    }
    ctx = make_context(
        "harbor_rs_rollout",
        config={
            "env": "mock",
            "agent": "terminus-2",
            "turns": 5,
            "n_concurrent": 2,
            "keep_trajectory": True,
            "harbor_bin_override": str(HARBOR_BIN),
        },
    )
    out = loaded.entry_fn(batch, ctx)
    assert len(out["info"]) == 2
    for raw in out["info"]:
        h = json.loads(raw)["harbor"]
        assert h["status"] == "ok"
        assert h["reward"] == 1.0
        assert h["atif_steps"] > 0
        assert isinstance(h.get("trajectory"), dict)
        assert h["trajectory"].get("schema_version", "").startswith("ATIF-")
