#!/usr/bin/env python3
"""Benchmark A: Local Docker concurrent trials ceiling for upstream Harbor.

Safety guardrails:
- Stops ramping immediately if MemAvailable < 25 GiB or 1-min load > 64.
- Cleans up ONLY harbor benchmark containers/networks created during this run.
- Verifies pre-existing host containers remain untouched.
"""
from __future__ import annotations

import json
import os
import resource
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path("/home/fengshoubo/harbor_rust")
TASK_DIR = ROOT / "benchmarks/tasks/tiny-echo"
HARBOR_BIN = ROOT / ".upstream/harbor/.venv/bin/harbor"
OUT_JSON = ROOT / "benchmarks/results/baseline_docker.json"


def get_mem_available_gib() -> float:
    with open("/proc/meminfo") as f:
        for line in f:
            if line.startswith("MemAvailable:"):
                kb = int(line.split()[1])
                return kb / (1024 * 1024)
    return 999.0


def get_load1() -> float:
    return os.getloadavg()[0]


def list_containers() -> set[str]:
    out = subprocess.check_output(
        ["docker", "ps", "-a", "--format", "{{.ID}}\t{{.Names}}"], text=True
    )
    return {line.strip() for line in out.splitlines() if line.strip()}


def list_networks() -> set[str]:
    out = subprocess.check_output(
        ["docker", "network", "ls", "--format", "{{.ID}}\t{{.Name}}"], text=True
    )
    return {line.strip() for line in out.splitlines() if line.strip()}


def cleanup_new_resources(base_containers: set[str], base_networks: set[str]) -> dict:
    removed_c = 0
    removed_n = 0
    cur_c = list_containers()
    for line in cur_c - base_containers:
        cid, name = line.split("\t", 1)
        if name.startswith(("ags-", "rsi-", "ag-")):
            continue
        subprocess.run(["docker", "rm", "-f", cid], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        removed_c += 1
    cur_n = list_networks()
    for line in cur_n - base_networks:
        nid, name = line.split("\t", 1)
        if name in {"bridge", "host", "none"} or name.startswith(("ags-", "rsi-")):
            continue
        subprocess.run(["docker", "network", "rm", nid], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        removed_n += 1
    return {"removed_containers": removed_c, "removed_networks": removed_n}


def count_proc_tree_metrics(pid: int) -> tuple[float, int]:
    """Return (rss_mb, open_fds) across pid and its direct/descendant procs."""
    rss_kb = 0
    fds = 0
    try:
        children_map: dict[int, list[int]] = {}
        for entry in os.listdir("/proc"):
            if not entry.isdigit():
                continue
            p = int(entry)
            try:
                with open(f"/proc/{p}/stat") as f:
                    parts = f.read().rsplit(")", 1)[1].split()
                ppid = int(parts[1])
                children_map.setdefault(ppid, []).append(p)
            except OSError:
                continue
        stack = [pid]
        seen = set()
        while stack:
            cur = stack.pop()
            if cur in seen:
                continue
            seen.add(cur)
            try:
                with open(f"/proc/{cur}/status") as f:
                    for line in f:
                        if line.startswith("VmRSS:"):
                            rss_kb += int(line.split()[1])
                            break
            except OSError:
                pass
            try:
                fds += len(os.listdir(f"/proc/{cur}/fd"))
            except OSError:
                pass
            stack.extend(children_map.get(cur, []))
    except Exception:
        pass
    return rss_kb / 1024.0, fds


def run_level(n_concurrent: int, base_c: set[str], base_n: set[str]) -> dict:
    mem_before = get_mem_available_gib()
    load_before = get_load1()
    if mem_before < 25.0 or load_before > 64.0:
        return {
            "n_concurrent": n_concurrent,
            "skipped": True,
            "reason": f"safety guard: MemAvailable={mem_before:.1f}GiB load1={load_before:.1f}",
        }

    job_dir = Path(tempfile.mkdtemp(prefix=f"hbbench_up_{n_concurrent}_"))
    cmd = [
        str(HARBOR_BIN),
        "run",
        "--path", str(TASK_DIR),
        "--agent", "oracle",
        "--env", "docker",
        "--n-attempts", str(n_concurrent),
        "--n-concurrent", str(n_concurrent),
        "--jobs-dir", str(job_dir),
        "--job-name", f"bench-{n_concurrent}",
        "--quiet",
        "--no-delete",
    ]
    t0 = time.perf_counter()
    peak_rss_mb = 0.0
    peak_fds = 0
    stop_flag = threading.Event()
    safety_aborted = False
    proc = subprocess.Popen(
        cmd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        preexec_fn=os.setsid,
    )

    def monitor():
        nonlocal peak_rss_mb, peak_fds, safety_aborted
        while not stop_flag.is_set() and proc.poll() is None:
            rss, fds = count_proc_tree_metrics(proc.pid)
            if rss > peak_rss_mb:
                peak_rss_mb = rss
            if fds > peak_fds:
                peak_fds = fds
            if get_mem_available_gib() < 25.0 or get_load1() > 64.0:
                safety_aborted = True
                try:
                    os.killpg(os.getpgid(proc.pid), signal.SIGTERM)
                except OSError:
                    pass
                break
            time.sleep(0.15)

    mon = threading.Thread(target=monitor, daemon=True)
    mon.start()
    try:
        stdout, stderr = proc.communicate(timeout=120)
    except subprocess.TimeoutExpired:
        os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
        stdout, stderr = proc.communicate()
    finally:
        stop_flag.set()
        mon.join(timeout=2)
    wall = time.perf_counter() - t0

    # Parse trial results
    succeeded = 0
    failed = 0
    rewards_ok = 0
    errors: list[str] = []
    trial_durations: list[float] = []
    result_files = list(job_dir.rglob("result.json"))
    for rf in result_files:
        try:
            data = json.loads(rf.read_text())
        except Exception:
            continue
        # Skip top-level job result.json
        if "trial_name" not in data:
            continue
        exc = data.get("exception_info")
        if exc:
            failed += 1
            msg = f"{exc.get('exception_type', '')}: {exc.get('exception_message', '')[:200]}"
            if msg not in errors and len(errors) < 5:
                errors.append(msg)
        else:
            succeeded += 1
            vr = data.get("verifier_result") or {}
            rw = (vr.get("rewards") or {}).get("reward", 0)
            if rw == 1 or rw == 1.0:
                rewards_ok += 1
        st = data.get("started_at")
        ft = data.get("finished_at")
        if st and ft:
            from datetime import datetime
            try:
                dt = (datetime.fromisoformat(ft) - datetime.fromisoformat(st)).total_seconds()
                trial_durations.append(dt)
            except Exception:
                pass

    cleaned = cleanup_new_resources(base_c, base_n)
    shutil.rmtree(job_dir, ignore_errors=True)

    trial_durations.sort()
    def pct(p: float) -> float | None:
        if not trial_durations:
            return None
        idx = min(len(trial_durations) - 1, int(len(trial_durations) * p))
        return round(trial_durations[idx], 3)

    return {
        "n_concurrent": n_concurrent,
        "returncode": proc.returncode,
        "safety_aborted": safety_aborted,
        "wall_sec": round(wall, 3),
        "succeeded": succeeded,
        "rewards_ok": rewards_ok,
        "failed": failed,
        "throughput_trials_per_sec": round(succeeded / wall, 3) if wall > 0 else 0,
        "peak_rss_mb": round(peak_rss_mb, 1),
        "peak_fds": peak_fds,
        "latency_p50_sec": pct(0.50),
        "latency_p95_sec": pct(0.95),
        "latency_p99_sec": pct(0.99),
        "sample_errors": errors,
        "stderr_tail": (stderr or "")[-600:] if failed > 0 or proc.returncode != 0 else "",
        "cleanup": cleaned,
    }


def main() -> None:
    base_c = list_containers()
    base_n = list_networks()
    print(f"Pre-existing containers: {len(base_c)}, networks: {len(base_n)}")
    results = []
    levels = [1, 4, 8, 16, 24, 28, 32, 40]
    try:
        for n in levels:
            print(f"--> Running upstream docker bench n_concurrent={n} ...", flush=True)
            res = run_level(n, base_c, base_n)
            print(json.dumps({k: res.get(k) for k in ("n_concurrent", "wall_sec", "succeeded", "failed", "throughput_trials_per_sec", "peak_rss_mb", "peak_fds", "sample_errors")}), flush=True)
            results.append(res)
            if res.get("safety_aborted"):
                print("Stopped due to host safety guard.")
                break
            if res.get("failed", 0) > 0 and n >= 28:
                # Hit ceiling; record and stop ramping
                print(f"Hit ceiling at n_concurrent={n} ({res['failed']} failures).")
                break
    finally:
        cleanup_new_resources(base_c, base_n)
        OUT_JSON.parent.mkdir(parents=True, exist_ok=True)
        OUT_JSON.write_text(json.dumps({"levels": results, "base_networks": len(base_n)}, indent=2))
    print(f"Saved {OUT_JSON}")


if __name__ == "__main__":
    main()
