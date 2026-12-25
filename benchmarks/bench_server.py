#!/usr/bin/env python3
"""Benchmark C: Upstream `harbor serve` single-instance control plane ceiling."""
from __future__ import annotations

import asyncio
import json
import os
import shutil
import signal
import subprocess
import tempfile
import time
from pathlib import Path

import httpx

ROOT = Path("/home/fengshoubo/harbor_rust")
HARBOR_BIN = ROOT / ".upstream/harbor/.venv/bin/harbor"
TASK_DIR = ROOT / "benchmarks/tasks/tiny-echo"
OUT_JSON = ROOT / "benchmarks/results/baseline_server.json"
PORT = 18390
API_VERSION = "2026-11-21"


def get_proc_rss_mb(pid: int) -> float:
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1]) / 1024.0
    except OSError:
        pass
    return 0.0


async def wait_ready(url: str, timeout: float = 20.0) -> None:
    deadline = time.perf_counter() + timeout
    async with httpx.AsyncClient(trust_env=False) as client:
        while time.perf_counter() < deadline:
            try:
                r = await client.get(f"{url}/agents", headers={"Harbor-API-Version": API_VERSION}, timeout=1.0)
                if r.status_code == 200:
                    return
            except Exception:
                pass
            await asyncio.sleep(0.1)
    raise RuntimeError("harbor serve did not become ready")


async def bench_read_qps(base_url: str, concurrency: int, total_reqs: int) -> dict:
    latencies: list[float] = []
    errors = 0
    sem = asyncio.Semaphore(concurrency)
    headers = {"Harbor-API-Version": API_VERSION}
    limits = httpx.Limits(max_connections=concurrency + 16, max_keepalive_connections=concurrency + 16)
    async with httpx.AsyncClient(base_url=base_url, headers=headers, limits=limits, timeout=15.0, trust_env=False) as client:
        async def one():
            nonlocal errors
            async with sem:
                t0 = time.perf_counter()
                try:
                    r = await client.get("/agents")
                    if r.status_code != 200:
                        errors += 1
                except Exception:
                    errors += 1
                latencies.append((time.perf_counter() - t0) * 1000.0)

        t_start = time.perf_counter()
        await asyncio.gather(*(one() for _ in range(total_reqs)))
        wall = time.perf_counter() - t_start
    latencies.sort()
    pct = lambda p: round(latencies[min(len(latencies) - 1, int(len(latencies) * p))], 2) if latencies else 0
    return {
        "op": "GET /agents",
        "concurrency": concurrency,
        "total_reqs": total_reqs,
        "errors": errors,
        "wall_sec": round(wall, 3),
        "qps": round((total_reqs - errors) / wall, 1) if wall > 0 else 0,
        "p50_ms": pct(0.50),
        "p95_ms": pct(0.95),
        "p99_ms": pct(0.99),
    }


async def bench_submit_dry_run(base_url: str, concurrency: int, total_reqs: int) -> dict:
    latencies: list[float] = []
    errors = 0
    sample_err = ""
    sem = asyncio.Semaphore(concurrency)
    headers = {"Harbor-API-Version": API_VERSION}
    payload = {
        "config": {
            "tasks": [{"path": str(TASK_DIR)}],
            "agents": [{"name": "nop"}],
            "environment": {"type": "docker"},
        },
        "dry_run": True,
    }
    limits = httpx.Limits(max_connections=concurrency + 16, max_keepalive_connections=concurrency + 16)
    async with httpx.AsyncClient(base_url=base_url, headers=headers, limits=limits, timeout=30.0, trust_env=False) as client:
        async def one():
            nonlocal errors, sample_err
            async with sem:
                t0 = time.perf_counter()
                try:
                    r = await client.post("/jobs/submit", json=payload)
                    if r.status_code != 200:
                        errors += 1
                        if not sample_err:
                            sample_err = f"{r.status_code}: {r.text[:200]}"
                except Exception as e:
                    errors += 1
                    if not sample_err:
                        sample_err = f"{type(e).__name__}: {str(e)[:200]}"
                latencies.append((time.perf_counter() - t0) * 1000.0)

        t_start = time.perf_counter()
        await asyncio.gather(*(one() for _ in range(total_reqs)))
        wall = time.perf_counter() - t_start
    latencies.sort()
    pct = lambda p: round(latencies[min(len(latencies) - 1, int(len(latencies) * p))], 2) if latencies else 0
    return {
        "op": "POST /jobs/submit (dry_run=true)",
        "concurrency": concurrency,
        "total_reqs": total_reqs,
        "errors": errors,
        "sample_err": sample_err,
        "wall_sec": round(wall, 3),
        "qps": round((total_reqs - errors) / wall, 1) if wall > 0 else 0,
        "p50_ms": pct(0.50),
        "p95_ms": pct(0.95),
        "p99_ms": pct(0.99),
    }


async def bench_list_jobs(base_url: str, concurrency: int, total_reqs: int) -> dict:
    latencies: list[float] = []
    errors = 0
    sem = asyncio.Semaphore(concurrency)
    headers = {"Harbor-API-Version": API_VERSION}
    limits = httpx.Limits(max_connections=concurrency + 16, max_keepalive_connections=concurrency + 16)
    async with httpx.AsyncClient(base_url=base_url, headers=headers, limits=limits, timeout=15.0, trust_env=False) as client:
        async def one():
            nonlocal errors
            async with sem:
                t0 = time.perf_counter()
                try:
                    r = await client.get("/jobs")
                    if r.status_code != 200:
                        errors += 1
                except Exception:
                    errors += 1
                latencies.append((time.perf_counter() - t0) * 1000.0)

        t_start = time.perf_counter()
        await asyncio.gather(*(one() for _ in range(total_reqs)))
        wall = time.perf_counter() - t_start
    latencies.sort()
    pct = lambda p: round(latencies[min(len(latencies) - 1, int(len(latencies) * p))], 2) if latencies else 0
    return {
        "op": "GET /jobs",
        "concurrency": concurrency,
        "total_reqs": total_reqs,
        "errors": errors,
        "wall_sec": round(wall, 3),
        "qps": round((total_reqs - errors) / wall, 1) if wall > 0 else 0,
        "p50_ms": pct(0.50),
        "p95_ms": pct(0.95),
        "p99_ms": pct(0.99),
    }


async def main() -> None:
    data_dir = Path(tempfile.mkdtemp(prefix="hb_srv_bench_"))
    base_url = f"http://127.0.0.1:{PORT}"
    proc = subprocess.Popen(
        [str(HARBOR_BIN), "serve", "--data-dir", str(data_dir), "--port", str(PORT), "--host", "127.0.0.1"],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        preexec_fn=os.setsid,
    )
    results = []
    peak_rss = 0.0
    try:
        t0 = time.perf_counter()
        await wait_ready(base_url, timeout=30.0)
        startup_ms = round((time.perf_counter() - t0) * 1000.0, 1)
        idle_rss = round(get_proc_rss_mb(proc.pid), 1)
        print(f"Upstream harbor serve ready in {startup_ms} ms, idle RSS={idle_rss} MB", flush=True)

        for conc, n in [(10, 300), (50, 500), (100, 500), (250, 500)]:
            r = await bench_read_qps(base_url, conc, n)
            rss = get_proc_rss_mb(proc.pid)
            peak_rss = max(peak_rss, rss)
            print(json.dumps(r), flush=True)
            results.append(r)

        for conc, n in [(10, 150), (50, 300), (100, 300)]:
            r = await bench_list_jobs(base_url, conc, n)
            rss = get_proc_rss_mb(proc.pid)
            peak_rss = max(peak_rss, rss)
            print(json.dumps(r), flush=True)
            results.append(r)

        for conc, n in [(10, 50), (50, 100)]:
            r = await bench_submit_dry_run(base_url, conc, n)
            rss = get_proc_rss_mb(proc.pid)
            peak_rss = max(peak_rss, rss)
            print(json.dumps(r), flush=True)
            results.append(r)

        OUT_JSON.parent.mkdir(parents=True, exist_ok=True)
        OUT_JSON.write_text(json.dumps({
            "startup_ms": startup_ms,
            "idle_rss_mb": idle_rss,
            "peak_rss_mb": round(peak_rss, 1),
            "benchmarks": results,
        }, indent=2))
        print(f"Saved {OUT_JSON}")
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


if __name__ == "__main__":
    asyncio.run(main())
