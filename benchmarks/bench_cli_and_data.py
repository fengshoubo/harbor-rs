#!/usr/bin/env python3
"""Benchmark D: CLI cold-start, static linting throughput, and pass@k / result parsing."""
from __future__ import annotations

import json
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

ROOT = Path("/home/fengshoubo/harbor_rust")
HARBOR_BIN = ROOT / ".upstream/harbor/.venv/bin/harbor"
OUT_JSON = ROOT / "benchmarks/results/baseline_cli_data.json"


def bench_cmd(args: list[str], runs: int = 10) -> dict:
    times_ms = []
    for _ in range(runs):
        t0 = time.perf_counter()
        subprocess.run([str(HARBOR_BIN), *args], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        times_ms.append((time.perf_counter() - t0) * 1000.0)
    times_ms.sort()
    return {
        "cmd": "harbor " + " ".join(args),
        "runs": runs,
        "min_ms": round(times_ms[0], 2),
        "median_ms": round(statistics.median(times_ms), 2),
        "p95_ms": round(times_ms[min(runs - 1, int(runs * 0.95))], 2),
        "max_ms": round(times_ms[-1], 2),
    }


def make_synthetic_tasks(base: Path, count: int = 100) -> None:
    for i in range(count):
        td = base / f"task-{i:04d}"
        (td / "environment").mkdir(parents=True)
        (td / "solution").mkdir(parents=True)
        (td / "tests").mkdir(parents=True)
        (td / "task.toml").write_text(
            f'version = "1.0"\n\n[metadata]\nauthor_name = "bench"\ndifficulty = "easy"\ncategory = "test"\ntags = ["t{i%5}"]\n\n[verifier]\ntimeout_sec = 60.0\n\n[agent]\ntimeout_sec = 60.0\n\n[environment]\nbuild_timeout_sec = 60.0\ndocker_image = "alpine:3.21"\ncpus = 1\nmemory_mb = 256\nstorage_mb = 1024\n'
        )
        (td / "instruction.md").write_text(f"Solve task {i}.\n")
        (td / "environment" / "Dockerfile").write_text("FROM alpine:3.21\nWORKDIR /app\n")
        (td / "solution" / "solve.sh").write_text("#!/bin/sh\necho ok > /app/out.txt\n")
        (td / "tests" / "test.sh").write_text("#!/bin/sh\necho 1 > /logs/verifier/reward.txt\n")


def bench_lint(count: int = 100) -> dict:
    tmp = Path(tempfile.mkdtemp(prefix="hb_lint_bench_"))
    try:
        make_synthetic_tasks(tmp, count)
        t0 = time.perf_counter()
        proc = subprocess.run(
            [str(HARBOR_BIN), "lint", str(tmp)],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        wall = time.perf_counter() - t0
        return {
            "tasks": count,
            "returncode": proc.returncode,
            "wall_sec": round(wall, 3),
            "tasks_per_sec": round(count / wall, 2) if wall > 0 else 0,
        }
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def bench_data_parse(n_results: int = 5000) -> dict:
    from harbor.models.trial.result import TrialResult
    from harbor.utils.pass_at_k import compute_pass_at_k_by_evals

    sample = {
        "id": "00000000-0000-0000-0000-000000000001",
        "task_name": "tiny-echo",
        "trial_name": "tiny-echo__abc123",
        "trial_uri": "file:///tmp/tiny-echo__abc123",
        "task_id": {"path": "/tmp/tiny-echo"},
        "task_checksum": "a" * 64,
        "config": {
            "task": {"path": "/tmp/tiny-echo"},
            "agent": {"name": "oracle"},
            "environment": {"type": "docker"},
        },
        "agent_info": {"name": "oracle", "version": "1.0.0"},
        "verifier_result": {"rewards": {"reward": 1.0}},
    }
    raw_json = json.dumps(sample)
    t0 = time.perf_counter()
    for _ in range(n_results):
        TrialResult.model_validate_json(raw_json)
    parse_sec = time.perf_counter() - t0

    # pass@k aggregation
    sample_tr = TrialResult.model_validate_json(raw_json)
    eval_trials: list[TrialResult] = []
    for i in range(10):
        for j in range(100):
            for k in range(10):
                tr = sample_tr.model_copy(deep=True)
                tr.task_name = f"task-{j}"
                tr.source = f"eval-{i}"
                tr.verifier_result.rewards = {"reward": 1.0 if (i + j + k) % 3 == 0 else 0.0}
                eval_trials.append(tr)
    t1 = time.perf_counter()
    for _ in range(10):
        compute_pass_at_k_by_evals(eval_trials)
    passk_sec = time.perf_counter() - t1

    return {
        "n_trial_results_parsed": n_results,
        "parse_wall_sec": round(parse_sec, 4),
        "parses_per_sec": round(n_results / parse_sec, 1),
        "pass_at_k_10x_wall_sec": round(passk_sec, 4),
    }


def main() -> None:
    res = {
        "cold_start_version": bench_cmd(["--version"], 10),
        "cold_start_help": bench_cmd(["--help"], 10),
        "cold_start_agent_list": bench_cmd(["agent", "list"], 5),
        "lint_100_tasks": bench_lint(100),
        "data_parse_and_passk": bench_data_parse(5000),
    }
    OUT_JSON.parent.mkdir(parents=True, exist_ok=True)
    OUT_JSON.write_text(json.dumps(res, indent=2))
    print(json.dumps(res, indent=2))


if __name__ == "__main__":
    main()
