#!/usr/bin/env python3
"""Head-to-head Rust benchmark suite mirroring upstream Benchmarks A, B, C, D."""
from __future__ import annotations

import asyncio
import json
import os
import shutil
import signal
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

import httpx

ROOT = Path("/home/fengshoubo/harbor_rust")
RUST_BIN = ROOT / "target/release/harbor"
TASK_DIR = ROOT / "benchmarks/tasks/tiny-echo"
OUT_DIR = ROOT / "benchmarks/results"
API_VERSION = "2026-11-21"


def get_mem_avail_gib() -> float:
    with open("/proc/meminfo") as f:
        for line in f:
            if line.startswith("MemAvailable:"):
                return int(line.split()[1]) / (1024 * 1024)
    return 999.0


def get_proc_rss_mb(pid: int) -> float:
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith("VmRSS:"):
                    return round(int(line.split()[1]) / 1024.0, 1)
    except OSError:
        pass
    return 0.0


def bench_cmd(args: list[str], runs: int = 10) -> dict:
    times_ms = []
    for _ in range(runs):
        t0 = time.perf_counter()
        subprocess.run([str(RUST_BIN), *args], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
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
            f'version = "1.0"\n\n[metadata]\nauthor_name = "bench"\ndifficulty = "easy"\ncategory = "test"\ntags = ["t{i%5}"]\n\n[verifier]\ntimeout_sec = 60.0\n\n[agent]\ntimeout_sec = 60.0\n\n[environment]\nbuild_timeout_sec = 60.0\ndocker_image = "debian:trixie"\ncpus = 1\nmemory_mb = 256\nstorage_mb = 1024\n'
        )
        (td / "instruction.md").write_text(f"Solve task {i}.\n")
        (td / "environment" / "Dockerfile").write_text("FROM debian:trixie\nWORKDIR /app\n")
        (td / "solution" / "solve.sh").write_text("#!/bin/sh\necho ok > /app/out.txt\n")
        (td / "tests" / "test.sh").write_text("#!/bin/sh\necho 1 > /logs/verifier/reward.txt\n")


def bench_cli_and_data() -> dict:
    tmp = Path(tempfile.mkdtemp(prefix="hb_rust_lint_"))
    try:
        make_synthetic_tasks(tmp, 100)
        t0 = time.perf_counter()
        proc = subprocess.run([str(RUST_BIN), "lint", str(tmp)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        lint_wall = time.perf_counter() - t0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)

    # Data parse + pass@k via PyO3 _harbor_rs
    import harbor_rs._harbor_rs as hrs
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
    raw_list = [json.dumps(sample)] * 5000
    t1 = time.perf_counter()
    parsed = hrs.rust_parse_trial_results_batch(raw_list)
    parse_sec = time.perf_counter() - t1

    res = {
        "cold_start_version": bench_cmd(["--version"], 10),
        "cold_start_help": bench_cmd(["--help"], 10),
        "cold_start_agent_list": bench_cmd(["agent", "list"], 10),
        "lint_100_tasks": {
            "tasks": 100,
            "returncode": proc.returncode,
            "wall_sec": round(lint_wall, 4),
            "tasks_per_sec": round(100 / lint_wall, 1) if lint_wall > 0 else 0,
        },
        "data_parse": {
            "n_trial_results_parsed": parsed,
            "parse_wall_sec": round(parse_sec, 4),
            "parses_per_sec": round(parsed / parse_sec, 1) if parse_sec > 0 else 0,
        },
    }
    (OUT_DIR / "rust_cli_data.json").write_text(json.dumps(res, indent=2))
    print("=== BENCH D (RUST) ===", json.dumps(res, indent=2), flush=True)
    return res


def bench_orchestrator() -> dict:
    levels = [
        (10, 100),
        (50, 250),
        (100, 500),
        (250, 1000),
        (500, 1000),
        (1000, 2000),
        (10000, 20000),
        (50000, 50000),
        (100000, 100000),
    ]
    rows = []
    for nc, tot in levels:
        out = subprocess.check_output(
            [str(RUST_BIN), "bench-orchestrator", "--n-concurrent", str(nc), "--total-trials", str(tot), "--delay-ms", "50"],
            text=True,
            timeout=120,
        )
        row = json.loads(out)
        print("ORCH:", json.dumps(row), flush=True)
        rows.append(row)
    res = {"levels": rows}
    (OUT_DIR / "rust_orchestrator.json").write_text(json.dumps(res, indent=2))
    return res


async def bench_server() -> dict:
    data_dir = Path(tempfile.mkdtemp(prefix="hb_rust_srv_"))
    port = 18495
    base_url = f"http://127.0.0.1:{port}"
    proc = subprocess.Popen(
        [str(RUST_BIN), "serve", "--data-dir", str(data_dir), "--port", str(port), "--host", "127.0.0.1"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        preexec_fn=os.setsid,
    )
    rows = []
    try:
        t0 = time.perf_counter()
        limits = httpx.Limits(max_connections=1200, max_keepalive_connections=1200)
        async with httpx.AsyncClient(base_url=base_url, headers={"Harbor-API-Version": API_VERSION}, trust_env=False, timeout=10.0, limits=limits) as c:
            for _ in range(200):
                try:
                    if (await c.get("/health")).status_code == 200:
                        break
                except Exception:
                    await asyncio.sleep(0.01)
            startup_ms = round((time.perf_counter() - t0) * 1000.0, 2)
            idle_rss = get_proc_rss_mb(proc.pid)
            print(f"=== BENCH C (RUST) startup={startup_ms}ms idle_rss={idle_rss}MB ===", flush=True)

            async def run_op(name, fn, conc, n):
                sem = asyncio.Semaphore(conc)
                errs = 0
                lats = []
                async def one():
                    nonlocal errs
                    async with sem:
                        ts = time.perf_counter()
                        try:
                            r = await fn(c)
                            if r.status_code != 200:
                                errs += 1
                        except Exception:
                            errs += 1
                        lats.append((time.perf_counter() - ts) * 1000.0)
                ts0 = time.perf_counter()
                await asyncio.gather(*(one() for _ in range(n)))
                w = time.perf_counter() - ts0
                lats.sort()
                row = {
                    "op": name, "concurrency": conc, "total_reqs": n, "errors": errs,
                    "wall_sec": round(w, 3), "qps": round((n - errs) / w, 1),
                    "p50_ms": round(lats[n // 2], 2),
                    "p95_ms": round(lats[int(n * 0.95)], 2),
                    "p99_ms": round(lats[min(n - 1, int(n * 0.99))], 2),
                }
                print("SRV:", json.dumps(row), flush=True)
                rows.append(row)

            payload = {"config": {"tasks": [{"path": str(TASK_DIR)}], "agents": [{"name": "nop"}], "environment": {"type": "docker"}}, "dry_run": True}
            for conc, n in [(10, 1000), (50, 2000), (100, 2000), (250, 3000), (500, 3000), (1000, 3000)]:
                await run_op("GET /agents", lambda cl: cl.get("/agents"), conc, n)
            for conc, n in [(10, 500), (50, 1000), (100, 1000), (250, 1000), (500, 1000)]:
                await run_op("GET /jobs", lambda cl: cl.get("/jobs"), conc, n)
            for conc, n in [(10, 300), (50, 500), (100, 500), (250, 500)]:
                await run_op("POST /jobs/submit (dry_run)", lambda cl: cl.post("/jobs/submit", json=payload), conc, n)
            peak_rss = get_proc_rss_mb(proc.pid)
        res = {"startup_ms": startup_ms, "idle_rss_mb": idle_rss, "peak_rss_mb": peak_rss, "benchmarks": rows}
        (OUT_DIR / "rust_server.json").write_text(json.dumps(res, indent=2))
        return res
    finally:
        try:
            os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
            proc.wait(timeout=3)
        except Exception:
            pass
        shutil.rmtree(data_dir, ignore_errors=True)


def bench_docker() -> dict:
    rows = []
    for n in [1, 4, 8, 16, 32, 64]:
        if get_mem_avail_gib() < 25.0:
            print(f"Safety guard triggered before n={n}")
            break
        tmp = Path(tempfile.mkdtemp(prefix=f"hb_rust_dk_{n}_"))
        try:
            t0 = time.perf_counter()
            proc = subprocess.run(
                [
                    str(RUST_BIN), "run",
                    "--path", str(TASK_DIR),
                    "--agent", "oracle",
                    "--env", "docker",
                    "--shared-network", "bridge",
                    "--n-attempts", str(n),
                    "--n-concurrent", str(n),
                    "--jobs-dir", str(tmp),
                    "--job-name", f"rd-{n}",
                    "--quiet",
                    "--json",
                ],
                capture_output=True,
                text=True,
                timeout=120,
            )
            wall = time.perf_counter() - t0
            data = json.loads(proc.stdout) if proc.returncode == 0 and proc.stdout.strip() else {}
            n_tot = data.get("n_total_trials", 0)
            n_err = (data.get("stats") or {}).get("n_errors", n)
            row = {
                "n_concurrent": n,
                "returncode": proc.returncode,
                "wall_sec": round(wall, 3),
                "succeeded": n_tot - n_err,
                "failed": n_err,
                "throughput_trials_per_sec": round((n_tot - n_err) / wall, 2) if wall > 0 else 0,
            }
            print("DOCKER:", json.dumps(row), flush=True)
            rows.append(row)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
    res = {"levels": rows}
    (OUT_DIR / "rust_docker.json").write_text(json.dumps(res, indent=2))
    return res


def main() -> None:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    bench_cli_and_data()
    bench_orchestrator()
    asyncio.run(bench_server())
    bench_docker()
    print("ALL RUST BENCHMARKS COMPLETE")


if __name__ == "__main__":
    main()
