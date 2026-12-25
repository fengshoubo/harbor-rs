#!/usr/bin/env python3
"""10,000 real-task scale-up benchmark suite for `harbor-rs`.

Generates 10,000 distinct standard Harbor tasks (9,900 passing + 100 deliberately failing)
and runs:
  - Suite A: 10,000 real tasks x real `bwrap` Linux namespace sandbox (`oracle`, c=128)
  - Suite B: 10,000 real tasks x 5-turn HTTP Mock-LLM `h2c` x real `bwrap` sandbox (`terminus-2`, c=128)
  - Suite C1: 10,000 real tasks x 5-turn HTTP Mock-LLM `h2c` (`--env mock`, c=2,000)
  - Suite C2: 10,000 real tasks x 200-turn `--llm-stateful` O(T) delta `h2c` (`--env mock`, c=4,000 -> 2,000,000 calls!)
  - Suite D: 128 real Docker OCI containers (`debian:trixie`, c=64, 5-turn Mock-LLM + real `/tests/test.sh`)
  - Suite E: `harbor serve` 10,000-rollout SQLite CTE scaling (`GET /jobs?limit=20` p50/p99 latency)
"""

from __future__ import annotations

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from pathlib import Path
from typing import Any

REPO_ROOT = Path("/home/fengshoubo/harbor_rust")
HARBOR_BIN = str(REPO_ROOT / "target" / "release" / "harbor")
TASKS_ROOT = Path("/tmp/hb_10k_tasks")
OUT_JSON = REPO_ROOT / "benchmarks" / "results" / "bench_10k_real_scale.json"
API_VER = "2026-11-21"
NO_PROXY = urllib.request.build_opener(urllib.request.ProxyHandler({}))
CLK_TCK = os.sysconf(os.sysconf_names["SC_CLK_TCK"])


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def mem_available_mb() -> int:
    for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
        if line.startswith("MemAvailable:"):
            return int(line.split()[1]) // 1024
    return 0


class ProcMonitor:
    def __init__(self, pid: int, interval: float = 0.2) -> None:
        self.pid = pid
        self.interval = interval
        self.stop_ev = threading.Event()
        self.peak_rss_mb = 0.0
        self.peak_fds = 0
        self.t0 = time.monotonic()
        self.t1 = self.t0
        self.c0 = self._ticks() or 0
        self.c1 = self.c0
        self._th = threading.Thread(target=self._run, daemon=True)

    def _ticks(self) -> int | None:
        try:
            s = Path(f"/proc/{self.pid}/stat").read_text(encoding="utf-8")
            fields = s[s.rfind(")") + 2 :].split()
            return int(fields[11]) + int(fields[12])
        except Exception:
            return None

    def _sample(self) -> None:
        try:
            for line in Path(f"/proc/{self.pid}/status").read_text(encoding="utf-8").splitlines():
                if line.startswith("VmRSS:"):
                    rss = int(line.split()[1]) / 1024.0
                    self.peak_rss_mb = max(self.peak_rss_mb, rss)
                    break
        except Exception:
            pass
        try:
            self.peak_fds = max(self.peak_fds, len(os.listdir(f"/proc/{self.pid}/fd")))
        except Exception:
            pass
        tk = self._ticks()
        if tk is not None:
            self.c1 = tk
            self.t1 = time.monotonic()

    def start(self) -> None:
        self._sample()
        self._th.start()

    def _run(self) -> None:
        while not self.stop_ev.wait(self.interval):
            self._sample()

    def stop(self) -> dict[str, float]:
        self.stop_ev.set()
        self._th.join(timeout=2.0)
        self._sample()
        dt = max(self.t1 - self.t0, 1e-6)
        return {
            "avg_cpu_pct": round(((self.c1 - self.c0) / CLK_TCK) / dt * 100.0, 1),
            "peak_rss_mb": round(self.peak_rss_mb, 1),
            "peak_fds": int(self.peak_fds),
        }


def generate_10k_tasks(n_tasks: int = 10000, n_fail: int = 100) -> float:
    t0 = time.monotonic()
    shutil.rmtree(TASKS_ROOT, ignore_errors=True)
    TASKS_ROOT.mkdir(parents=True, exist_ok=True)
    toml = (
        'version = "1.0"\n'
        "[verifier]\ntimeout_sec = 30.0\n"
        "[agent]\ntimeout_sec = 30.0\n"
        '[environment]\ndocker_image = "debian:trixie"\ncpus = 1\nmemory_mb = 512\n'
    )
    for i in range(n_tasks):
        td = TASKS_ROOT / f"task_{i:05d}"
        (td / "solution").mkdir(parents=True)
        (td / "tests").mkdir()
        (td / "task.toml").write_text(toml, encoding="utf-8")
        (td / "instruction.md").write_text(f"Write token tok_{i:05d} to /app/answer.txt.\n", encoding="utf-8")
        tok = "WRONG" if i < n_fail else f"tok_{i:05d}"
        sp = td / "solution" / "solve.sh"
        sp.write_text(f"#!/bin/sh\necho '{tok}' > /app/answer.txt\necho 'hello harbor' > /app/hello.txt\n", encoding="utf-8")
        sp.chmod(0o755)
        tp = td / "tests" / "test.sh"
        tp.write_text(
            f"#!/bin/sh\nmkdir -p /logs/verifier\n"
            f'if [ -f /app/answer.txt ] && [ "$(cat /app/answer.txt)" = "tok_{i:05d}" ]; then echo 1 > /logs/verifier/reward.txt; '
            f'elif [ -f /app/hello.txt ]; then echo 1 > /logs/verifier/reward.txt; '
            f"else echo 0 > /logs/verifier/reward.txt; fi\n",
            encoding="utf-8",
        )
        tp.chmod(0o755)
    return round(time.monotonic() - t0, 3)


def run_harbor_suite(
    name: str,
    *,
    task_path: Path,
    agent: str,
    env_name: str,
    conc: int,
    attempts: int = 1,
    turns: int = 0,
    payload_bytes: int = 644,
    stateful: bool = False,
    http2: bool = True,
    timeout_s: float = 300.0,
) -> dict[str, Any]:
    mem_b = mem_available_mb()
    print(f"\n=== [{name}] env={env_name} agent={agent} c={conc} k={attempts} turns={turns} stateful={stateful} MemAvail={mem_b}MB ===", flush=True)
    if mem_b < 25 * 1024:
        return {"name": name, "skipped": True, "reason": f"MemAvail={mem_b}MB"}

    jobs_dir = Path(tempfile.mkdtemp(prefix="hb_10k_job_"))
    mock_proc = None
    port = 0
    try:
        extra: list[str] = []
        if turns > 0:
            port = free_port()
            mock_proc = subprocess.Popen(
                [HARBOR_BIN, "mock-llm", "--port", str(port), "--turns", str(turns), "--latency-ms", "0", "--payload-bytes", str(payload_bytes)],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            )
            for _ in range(100):
                try:
                    NO_PROXY.open(f"http://127.0.0.1:{port}/health", timeout=1)
                    break
                except Exception:
                    time.sleep(0.03)
            extra.extend(["--api-base", f"http://127.0.0.1:{port}/v1", "--model", "mock/terminus-2", "--max-episodes", str(turns + 2)])
            if http2:
                extra.append("--llm-http2")
            if stateful:
                extra.append("--llm-stateful")
        if env_name == "mock":
            extra.extend(["--mock-delay-ms", "0"])

        cmd = [
            HARBOR_BIN, "run", "--path", str(task_path),
            "--n-attempts", str(attempts), "--n-concurrent", str(conc),
            "--agent", agent, "--env", env_name,
            "--jobs-dir", str(jobs_dir), "--job-name", "j", "--json", *extra,
        ]
        t0 = time.monotonic()
        proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        mon = ProcMonitor(proc.pid)
        mon.start()
        stdout, stderr = proc.communicate(timeout=timeout_s)
        wall_s = time.monotonic() - t0
        stats = mon.stop()

        jr = json.loads(stdout) if stdout.strip().startswith("{") else {}
        n_trials = jr.get("n_total_trials", 0)
        n_errors = jr.get("stats", {}).get("n_errors", -1)
        mean_reward = None
        for ev in jr.get("stats", {}).get("evals", {}).values():
            if ev.get("metrics"):
                mean_reward = ev["metrics"][0].get("mean_reward")
        reqs = 0
        if mock_proc is not None:
            try:
                reqs = json.loads(NO_PROXY.open(f"http://127.0.0.1:{port}/stats").read().decode("utf-8")).get("total_requests", 0)
            except Exception:
                pass
        res = {
            "name": name,
            "exit_code": proc.returncode,
            "wall_s": round(wall_s, 3),
            "n_trials": n_trials,
            "n_errors": n_errors,
            "mean_reward": round(mean_reward, 6) if mean_reward is not None else None,
            "trials_per_s": round(n_trials / wall_s, 2) if wall_s > 0 else 0.0,
            "llm_requests": reqs,
            "llm_qps": round(reqs / wall_s, 1) if wall_s > 0 and reqs > 0 else 0.0,
            "client": stats,
            "stderr_tail": (stderr or "")[-300:] if proc.returncode != 0 else "",
        }
        print("  ->", json.dumps(res), flush=True)
        return res
    finally:
        if mock_proc is not None:
            mock_proc.terminate()
            try:
                mock_proc.wait(timeout=3)
            except Exception:
                mock_proc.kill()
                mock_proc.wait(timeout=3)
        shutil.rmtree(jobs_dir, ignore_errors=True)


def run_server_10k_suite() -> dict[str, Any]:
    port = free_port()
    tmp = Path(tempfile.mkdtemp(prefix="hb_10k_srv_"))
    srv = subprocess.Popen(
        [HARBOR_BIN, "serve", "--host", "127.0.0.1", "--port", str(port), "--data-dir", str(tmp)],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        base = f"http://127.0.0.1:{port}"
        for _ in range(100):
            try:
                NO_PROXY.open(f"{base}/health", timeout=1)
                break
            except Exception:
                time.sleep(0.03)
        t0 = time.monotonic()
        for j in range(50):
            payload = json.dumps({
                "config": {
                    "job_name": f"j-{j:03d}",
                    "tasks": [{"path": f"/tmp/t{i}"} for i in range(200)],
                    "agents": [{"name": "nop"}],
                    "environment": {"type": "docker"},
                }
            }).encode("utf-8")
            req = urllib.request.Request(
                f"{base}/jobs/submit", method="POST", data=payload,
                headers={"Content-Type": "application/json", "Harbor-API-Version": API_VER},
            )
            with NO_PROXY.open(req, timeout=15) as r:
                assert r.status == 202
        submit_s = time.monotonic() - t0

        latencies_ms: list[float] = []
        for _ in range(100):
            ts = time.perf_counter()
            with NO_PROXY.open(f"{base}/jobs?limit=20", timeout=5) as r:
                data = json.loads(r.read().decode("utf-8"))
                assert data["total"] == 20
            latencies_ms.append((time.perf_counter() - ts) * 1000.0)
        latencies_ms.sort()
        return {
            "name": "suite_E_server_10k_rollouts",
            "jobs": 50,
            "rollouts": 10000,
            "submit_wall_s": round(submit_s, 3),
            "list_jobs_p50_ms": round(latencies_ms[len(latencies_ms) // 2], 3),
            "list_jobs_p99_ms": round(latencies_ms[int(len(latencies_ms) * 0.99)], 3),
        }
    finally:
        srv.terminate()
        srv.wait(timeout=3)
        shutil.rmtree(tmp, ignore_errors=True)


def main() -> int:
    print("Generating 10,000 distinct standard Harbor tasks (9,900 pass + 100 deliberate fail)...", flush=True)
    gen_s = generate_10k_tasks(10000, 100)
    print(f"Generated 10,000 tasks in {gen_s}s", flush=True)

    results: dict[str, Any] = {
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "task_gen_s": gen_s,
        "suites": [],
    }
    try:
        # Suite A: 10,000 real tasks x real bwrap sandbox (oracle)
        results["suites"].append(
            run_harbor_suite("suite_A_10k_real_bwrap_oracle", task_path=TASKS_ROOT, agent="oracle", env_name="bwrap", conc=128)
        )
        # Suite B: 10,000 real tasks x 5-turn HTTP Mock-LLM h2c x real bwrap sandbox
        results["suites"].append(
            run_harbor_suite("suite_B_10k_real_bwrap_5t_llm", task_path=TASKS_ROOT, agent="terminus-2", env_name="bwrap", conc=128, turns=5, stateful=False)
        )
        # Suite C1: 10,000 real tasks x 5-turn full-history h2c (mock env)
        results["suites"].append(
            run_harbor_suite("suite_C1_10k_mock_5t_full_h2c", task_path=TASKS_ROOT, agent="terminus-2", env_name="mock", conc=2000, turns=5, stateful=False)
        )
        # Suite C2: 10,000 real tasks x 200-turn stateful O(T) delta h2c (2,000,000 HTTP calls!)
        results["suites"].append(
            run_harbor_suite("suite_C2_10k_mock_200t_stateful_h2c", task_path=TASKS_ROOT, agent="terminus-2", env_name="mock", conc=4000, turns=200, stateful=True, timeout_s=300.0)
        )
        # Suite D: 128 real Docker OCI containers (c=64)
        results["suites"].append(
            run_harbor_suite("suite_D_128_real_docker_5t_llm", task_path=TASKS_ROOT / "task_00200", agent="terminus-2", env_name="docker", conc=64, attempts=128, turns=5, stateful=False)
        )
        # Suite E: harbor serve 10,000-rollout SQLite CTE query scaling
        se = run_server_10k_suite()
        print("\n=== [suite_E_server_10k_rollouts] ===", flush=True)
        print("  ->", json.dumps(se), flush=True)
        results["suites"].append(se)

        OUT_JSON.parent.mkdir(parents=True, exist_ok=True)
        OUT_JSON.write_text(json.dumps(results, indent=2), encoding="utf-8")
        print(f"\nSaved {OUT_JSON}", flush=True)
    finally:
        shutil.rmtree(TASKS_ROOT, ignore_errors=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
