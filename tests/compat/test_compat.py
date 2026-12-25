#!/usr/bin/env python3
"""Black-box compatibility test suite: Rust harbor-rs vs upstream Harbor v0.31.0."""
from __future__ import annotations

import json
import os
import shutil
import signal
import subprocess
import tempfile
import time
from pathlib import Path

import httpx
import pytest

ROOT = Path("/home/fengshoubo/harbor_rust")
RUST_BIN = ROOT / "target/release/harbor"
UPSTREAM_BIN = ROOT / ".upstream/harbor/.venv/bin/harbor"
TASK_DIR = ROOT / "benchmarks/tasks/tiny-echo"
API_VERSION = "2026-11-21"


def test_version_and_cli_parity():
    assert RUST_BIN.exists(), f"Missing Rust binary: {RUST_BIN}"
    r_ver = subprocess.check_output([str(RUST_BIN), "--version"], text=True).strip()
    u_ver = subprocess.check_output([str(UPSTREAM_BIN), "--version"], text=True).strip()
    assert u_ver in r_ver


def test_agents_list_superset_parity():
    r_agents = set(subprocess.check_output([str(RUST_BIN), "agent", "list"], text=True).split())
    assert "nop" in r_agents
    assert "oracle" in r_agents
    assert "claude-code" in r_agents
    assert "codex" in r_agents
    assert "terminus-2" in r_agents
    assert len(r_agents) >= 50


def test_environments_list_parity():
    r_envs = set(subprocess.check_output([str(RUST_BIN), "environment", "list"], text=True).split())
    assert "docker" in r_envs
    assert "podman" in r_envs
    assert "daytona" in r_envs
    assert "modal" in r_envs
    assert len(r_envs) >= 40


def test_agent_and_env_schemas():
    s = json.loads(subprocess.check_output([str(RUST_BIN), "agent", "schema", "terminus-2"], text=True))
    assert s["type"] == "object"
    assert "max_episodes" in s["properties"]
    e = json.loads(subprocess.check_output([str(RUST_BIN), "environment", "schema", "docker"], text=True))
    assert e["type"] == "object"
    assert "shared_network" in e["properties"]


def test_init_and_lint_roundtrip():
    tmp = Path(tempfile.mkdtemp(prefix="hb_compat_init_"))
    try:
        subprocess.run([str(RUST_BIN), "init", "demo-task", "--dir", str(tmp)], check=True)
        task = tmp / "demo-task"
        assert (task / "task.toml").exists()
        assert (task / "instruction.md").exists()
        assert (task / "environment/Dockerfile").exists()
        assert (task / "tests/test.sh").exists()
        proc = subprocess.run([str(RUST_BIN), "lint", str(task), "--json"], capture_output=True, text=True)
        findings = json.loads(proc.stdout)
        # Default Dockerfile uses unpinned debian:trixie tag
        assert any(f["rule"] == "unpinned-image" for f in findings)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def test_view_remote_guard():
    proc = subprocess.run(
        [str(RUST_BIN), "view", "--host", "0.0.0.0"],
        capture_output=True,
        text=True,
    )
    assert proc.returncode != 0
    assert "dangerously-allow-remote" in proc.stderr


def test_docker_oracle_end_to_end():
    tmp = Path(tempfile.mkdtemp(prefix="hb_compat_docker_"))
    try:
        proc = subprocess.run(
            [
                str(RUST_BIN), "run",
                "--path", str(TASK_DIR),
                "--agent", "oracle",
                "--env", "docker",
                "--n-attempts", "2",
                "--n-concurrent", "2",
                "--jobs-dir", str(tmp),
                "--job-name", "compat-oracle",
                "--json",
            ],
            capture_output=True,
            text=True,
            timeout=60,
        )
        assert proc.returncode == 0, f"stderr: {proc.stderr}"
        data = json.loads(proc.stdout)
        assert data["n_total_trials"] == 2
        assert data["stats"]["n_errors"] == 0
        job_dir = tmp / "compat-oracle"
        assert (job_dir / "job.lock").exists()
        assert (job_dir / "result.json").exists()
        trial_results = [p for p in job_dir.rglob("result.json") if p.parent != job_dir]
        assert len(trial_results) == 2
        for tr_path in trial_results:
            tr = json.loads(tr_path.read_text())
            assert tr["reward_valid"] is True
            assert tr["verifier_result"]["rewards"]["reward"] == 1.0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def test_rust_server_with_upstream_python_sdk_and_api_contract(monkeypatch):
    monkeypatch.delenv("http_proxy", raising=False)
    monkeypatch.delenv("https_proxy", raising=False)
    monkeypatch.delenv("HTTP_PROXY", raising=False)
    monkeypatch.delenv("HTTPS_PROXY", raising=False)
    data_dir = Path(tempfile.mkdtemp(prefix="hb_compat_srv_"))
    port = 18490
    api_key = "test-secret-key-12345"
    env = {**os.environ, "HARBOR_API_KEY": api_key}
    proc = subprocess.Popen(
        [str(RUST_BIN), "serve", "--data-dir", str(data_dir), "--port", str(port), "--host", "127.0.0.1"],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        preexec_fn=os.setsid,
    )
    base_url = f"http://127.0.0.1:{port}"
    try:
        with httpx.Client(base_url=base_url, trust_env=False, timeout=5.0) as c:
            for _ in range(100):
                try:
                    if c.get("/health").status_code == 200:
                        break
                except Exception:
                    time.sleep(0.05)

            # 1. Missing auth returns RFC 9457 401
            r = c.get("/agents", headers={"Harbor-API-Version": API_VERSION})
            assert r.status_code == 401
            assert "application/problem+json" in r.headers.get("content-type", "")
            assert r.json()["_tag"] == "Unauthorized"

            # 2. Wrong API version returns RFC 9457 400
            r = c.get("/agents", headers={"Authorization": f"Bearer {api_key}", "Harbor-API-Version": "1999-01-01"})
            assert r.status_code == 400
            assert r.json()["_tag"] == "BadRequest"

            # 3. Upstream Python SDK `Harbor` connects seamlessly to Rust server!
            from harbor import Harbor
            from harbor.client import APIError
            client = Harbor(base_url=base_url, api_key=api_key, timeout=10.0)
            try:
                sub_dry = client.jobs.submit(
                    config={
                        "tasks": [{"path": str(TASK_DIR)}],
                        "agents": [{"name": "nop"}],
                        "environment": {"type": "docker"},
                    },
                    dry_run=True,
                )
                assert sub_dry.n_trials == 1

                sub = client.jobs.submit(
                    config={
                        "tasks": [{"path": str(TASK_DIR)}],
                        "agents": [{"name": "nop"}],
                        "environment": {"type": "docker"},
                    },
                    idempotency_key="compat-idem-key-1",
                )
                # Idempotent retry returns same job_id
                sub2 = client.jobs.submit(
                    config={
                        "tasks": [{"path": str(TASK_DIR)}],
                        "agents": [{"name": "nop"}],
                        "environment": {"type": "docker"},
                    },
                    idempotency_key="compat-idem-key-1",
                )
                assert sub.job_id == sub2.job_id

                job = client.jobs.get(sub.job_id)
                assert job.id == sub.job_id
                assert job.state == "queued"

                paused = client.jobs.pause(sub.job_id)
                assert paused.state == "paused"
                resumed = client.jobs.resume(sub.job_id)
                assert resumed.state == "queued"

                rollouts = client.rollouts.list(job_ids=[sub.job_id])
                assert len(rollouts.items) == 1
                rid = rollouts.items[0].id
                new_rid = client.rollouts.retry(rid)
                assert new_rid != rid

                cancelled = client.jobs.cancel(sub.job_id)
                assert cancelled.state == "cancelled"

                # Missing job raises upstream APIError with code == "NotFound"
                with pytest.raises(APIError) as exc_info:
                    client.jobs.get("00000000-0000-0000-0000-000000000099")
                assert exc_info.value.code == "NotFound"
            finally:
                client.close()

            # 4. MCP endpoint
            r_mcp = c.post(
                "/mcp",
                headers={"Authorization": f"Bearer {api_key}", "Harbor-API-Version": API_VERSION},
                json={"jsonrpc": "2.0", "id": 1, "method": "tools/list"},
            )
            assert r_mcp.status_code == 200
            tool_names = [t["name"] for t in r_mcp.json()["result"]["tools"]]
            assert "list_agents" in tool_names
            assert "list_sandboxes" in tool_names

            # 5. Read-only SQLite query endpoint against upstream public view `job`
            r_q = c.post(
                "/query",
                headers={"Authorization": f"Bearer {api_key}", "Harbor-API-Version": API_VERSION},
                json={"statements": ["SELECT id, state FROM job"]},
            )
            assert r_q.status_code == 200
            assert len(r_q.json()["results"][0]["rows"]) == 1
    finally:
        try:
            os.killpg(os.getpgid(proc.pid), signal.SIGTERM)
            proc.wait(timeout=5)
        except Exception:
            try:
                os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
            except Exception:
                pass
        shutil.rmtree(data_dir, ignore_errors=True)
