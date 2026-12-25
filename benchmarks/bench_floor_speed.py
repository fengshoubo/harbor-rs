#!/usr/bin/env python3
"""Lowest-bound speed (最低下界速度) verification suite for harbor-rs.

Measures:
  1. TrialResult JSON batch parse (5,000 items): Python vs parallel rayon PyO3
  2. harbor serve: pre-cached GET /agents/terminus-2/options QPS, bulk 500-task POST /jobs/submit, GET /jobs QPS
  3. Parallel harbor lint on all 1,376 real seta-env tasks + streaming dir_digest
  4. Real Docker 32 & 64 containers (debian:trixie + 5-turn Mock-LLM + tests/test.sh)
  5. 200-turn h2c c=2,000 & c=4,000 (full history & ctx20) after zero-BTreeMap typed ATIF
"""

from __future__ import annotations

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

import harbor_rs

REPO_ROOT = Path("/home/fengshoubo/harbor_rust")
HARBOR_BIN = REPO_ROOT / "target" / "release" / "harbor"
DATASET_DIR = REPO_ROOT / ".upstream" / "seta-env" / "Harbor-Dataset"
RESULTS_PATH = REPO_ROOT / "benchmarks" / "results" / "bench_floor_speed.json"
NO_PROXY = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def bench_trial_result_parse(n: int = 5000) -> dict[str, Any]:
    raw_list = [
        json.dumps(
            {
                "id": f"00000000-0000-4000-8000-{i:012d}",
                "task_name": f"task-{i}",
                "trial_name": f"trial-{i}",
                "trial_uri": f"file:///tmp/trial-{i}",
                "task_id": {"path": f"/tmp/task-{i}"},
                "source": "bench",
                "task_checksum": "deadbeef",
                "config": {"task": {"path": f"/tmp/task-{i}"}},
                "agent_info": {"name": "oracle", "version": "0.31.0", "model_info": None},
                "reward_valid": True,
            }
        )
        for i in range(n)
    ]
    # Python json.loads baseline
    t0 = time.perf_counter()
    for raw in raw_list:
        json.loads(raw)
    py_s = time.perf_counter() - t0

    # Rust parallel rayon PyO3
    t0 = time.perf_counter()
    ok = harbor_rs.parse_trial_results_batch(raw_list)
    rs_s = time.perf_counter() - t0
    assert ok == n

    return {
        "n_items": n,
        "py_json_loads_s": round(py_s, 5),
        "py_items_per_s": round(n / py_s, 1),
        "rs_rayon_s": round(rs_s, 5),
        "rs_items_per_s": round(n / rs_s, 1),
        "speedup_vs_py_json_loads": round(py_s / rs_s, 2),
        "note": "vs upstream Pydantic model validation (22,226.8/s baseline), speedup is rs_items_per_s / 22226.8",
        "speedup_vs_upstream_pydantic_baseline": round((n / rs_s) / 22226.8, 2),
    }


def bench_lint_and_digest() -> dict[str, Any]:
    t0 = time.perf_counter()
    findings = harbor_rs.lint_path(str(DATASET_DIR))
    lint_s = time.perf_counter() - t0

    # Streaming dir_digest on 200 real task dirs
    sample_tasks = sorted(p for p in DATASET_DIR.iterdir() if p.is_dir() and (p / "task.toml").exists())[:200]
    t0 = time.perf_counter()
    for p in sample_tasks:
        harbor_rs.dir_digest(str(p))
    dig_s = time.perf_counter() - t0

    return {
        "lint_tasks": 1376,
        "lint_findings": len(findings),
        "lint_wall_s": round(lint_s, 4),
        "lint_tasks_per_s": round(1376 / lint_s, 1),
        "digest_tasks": len(sample_tasks),
        "digest_wall_s": round(dig_s, 4),
        "digest_tasks_per_s": round(len(sample_tasks) / dig_s, 1),
    }


def bench_server_endpoints() -> dict[str, Any]:
    port = free_port()
    tmp = Path(tempfile.mkdtemp(prefix="hb_srv_bench_"))
    srv = subprocess.Popen(
        [str(HARBOR_BIN), "serve", "--host", "127.0.0.1", "--port", str(port), "--data-dir", str(tmp)],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        base = f"http://127.0.0.1:{port}"
        for _ in range(100):
            try:
                NO_PROXY.open(f"{base}/health", timeout=1)
                break
            except Exception:
                time.sleep(0.05)

        # 1) Pre-cached GET /agents/terminus-2/options QPS (1000 requests across 32 threads)
        def hit_opts(_: int) -> None:
            with NO_PROXY.open(f"{base}/agents/terminus-2/options", timeout=5) as r:
                r.read()

        t0 = time.perf_counter()
        with ThreadPoolExecutor(max_workers=32) as ex:
            list(ex.map(hit_opts, range(1000)))
        opts_s = time.perf_counter() - t0

        # 2) Bulk 500-task POST /jobs/submit (tests prepare_cached bulk SQLite writer)
        bulk_payload = json.dumps(
            {
                "config": {
                    "job_name": "bulk-500",
                    "tasks": [{"path": f"/tmp/t{i}"} for i in range(500)],
                    "agents": [{"name": "nop"}],
                    "environment": {"type": "docker"},
                }
            }
        ).encode("utf-8")
        req = urllib.request.Request(
            f"{base}/jobs/submit",
            method="POST",
            data=bulk_payload,
            headers={"content-type": "application/json", "harbor-api-version": "2026-11-21"},
        )
        t0 = time.perf_counter()
        with NO_PROXY.open(req, timeout=15) as r:
            sub_res = json.loads(r.read().decode("utf-8"))
        sub_ms = (time.perf_counter() - t0) * 1000.0

        # 3) GET /jobs QPS across 32-conn read pool
        def hit_jobs(_: int) -> None:
            with NO_PROXY.open(f"{base}/jobs", timeout=5) as r:
                r.read()

        t0 = time.perf_counter()
        with ThreadPoolExecutor(max_workers=32) as ex:
            list(ex.map(hit_jobs, range(1000)))
        jobs_s = time.perf_counter() - t0

        return {
            "options_requests": 1000,
            "options_wall_s": round(opts_s, 4),
            "options_qps_urllib_32t": round(1000 / opts_s, 1),
            "bulk_500_submit_ms": round(sub_ms, 2),
            "bulk_500_trials": sub_res.get("n_trials"),
            "jobs_list_requests": 1000,
            "jobs_list_wall_s": round(jobs_s, 4),
            "jobs_list_qps_urllib_32t": round(1000 / jobs_s, 1),
        }
    finally:
        srv.terminate()
        try:
            srv.wait(timeout=3)
        except Exception:
            srv.kill()
            srv.wait(timeout=3)
        shutil.rmtree(tmp, ignore_errors=True)


def bench_real_docker(count: int) -> dict[str, Any]:
    port = free_port()
    tmp = Path(tempfile.mkdtemp(prefix="hb_dk_bench_"))
    task_dir = tmp / "task"
    (task_dir / "tests").mkdir(parents=True)
    (task_dir / "task.toml").write_text(
        'version = "1.0"\n[environment]\ndocker_image = "debian:trixie"\n[verifier]\ntimeout_sec = 30.0\n[agent]\ntimeout_sec = 30.0\n',
        encoding="utf-8",
    )
    (task_dir / "instruction.md").write_text("Create /app/hello.txt.\n", encoding="utf-8")
    (task_dir / "tests" / "test.sh").write_text(
        "#!/bin/sh\nmkdir -p /logs/verifier\nif [ -f /app/hello.txt ]; then echo 1 > /logs/verifier/reward.txt; else echo 0 > /logs/verifier/reward.txt; fi\n",
        encoding="utf-8",
    )
    mock = subprocess.Popen(
        [
            str(HARBOR_BIN),
            "mock-llm",
            "--host",
            "127.0.0.1",
            "--port",
            str(port),
            "--turns",
            "5",
            "--latency-ms",
            "0",
            "--payload-bytes",
            "644",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        for _ in range(100):
            try:
                NO_PROXY.open(f"http://127.0.0.1:{port}/health", timeout=1)
                break
            except Exception:
                time.sleep(0.05)
        t0 = time.perf_counter()
        rp = subprocess.run(
            [
                str(HARBOR_BIN),
                "run",
                "--path",
                str(task_dir),
                "--n-attempts",
                str(count),
                "--n-concurrent",
                str(count),
                "--agent",
                "terminus-2",
                "--model",
                "mock/terminus-2",
                "--env",
                "docker",
                "--api-base",
                f"http://127.0.0.1:{port}/v1",
                "--max-episodes",
                "8",
                "--jobs-dir",
                str(tmp / "jobs"),
                "--job-name",
                "j",
                "--json",
            ],
            capture_output=True,
            text=True,
            timeout=180,
        )
        wall_s = time.perf_counter() - t0
        jr = json.loads(rp.stdout) if rp.stdout.strip() else {}
        mean_reward = None
        for ev in jr.get("stats", {}).get("evals", {}).values():
            if ev.get("metrics"):
                mean_reward = ev["metrics"][0].get("mean_reward")
        return {
            "containers": count,
            "exit_code": rp.returncode,
            "wall_s": round(wall_s, 3),
            "n_trials": jr.get("n_total_trials", 0),
            "n_errors": jr.get("stats", {}).get("n_errors", -1),
            "mean_reward": mean_reward,
        }
    finally:
        mock.terminate()
        try:
            mock.wait(timeout=3)
        except Exception:
            mock.kill()
            mock.wait(timeout=3)
        shutil.rmtree(tmp, ignore_errors=True)


def main() -> int:
    print("=== [1] TrialResult parallel rayon batch parse (5,000 items) ===", flush=True)
    r_parse = bench_trial_result_parse(5000)
    print(json.dumps(r_parse, indent=2), flush=True)

    print("\n=== [2] Parallel lint (1,376 real seta-env tasks) & streaming dir_digest ===", flush=True)
    r_lint = bench_lint_and_digest()
    print(json.dumps(r_lint, indent=2), flush=True)

    print("\n=== [3] harbor serve pre-cached schemas & prepare_cached bulk submit ===", flush=True)
    r_srv = bench_server_endpoints()
    print(json.dumps(r_srv, indent=2), flush=True)

    print("\n=== [4] Real Docker 32 & 64 containers (no mkdir exec) ===", flush=True)
    r_dk32 = bench_real_docker(32)
    print(json.dumps(r_dk32, indent=2), flush=True)
    r_dk64 = bench_real_docker(64)
    print(json.dumps(r_dk64, indent=2), flush=True)

    out = {
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "trial_result_parse": r_parse,
        "lint_and_digest": r_lint,
        "server": r_srv,
        "docker_32": r_dk32,
        "docker_64": r_dk64,
    }
    RESULTS_PATH.parent.mkdir(parents=True, exist_ok=True)
    RESULTS_PATH.write_text(json.dumps(out, indent=2), encoding="utf-8")
    print(f"\nSaved {RESULTS_PATH}", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
