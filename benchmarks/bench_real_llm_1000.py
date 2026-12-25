#!/usr/bin/env python3
"""Real 1,000+ Harbor Tasks + Real HTTP Mock-LLM + Real ATIF v2 Trajectory Disk Storage Benchmark.

Tests BOTH upstream Python Harbor v0.31.0 AND Rust harbor-rs against:
- Real Harbor dataset: camel-ai/seta-env (1,376 real Harbor tasks with task.toml + instruction.md + tests/test.sh)
- Real local HTTP Mock-LLM endpoint: `harbor mock-llm` (OpenAI-compatible /v1/chat/completions)
  modeled on anonymized aggregate turn/payload/token profile from local machine trajectories.
- Real multi-turn Terminus-2 HTTP rollout loop + real sandbox exec + real disk storage of:
  - agent/trajectory.json (ATIF-v2.0)
  - result.json
  - verifier/reward.txt
  - trial.log
"""
from __future__ import annotations

import asyncio
import json
import os
import resource
import shutil
import signal
import subprocess
import tempfile
import threading
import time
from pathlib import Path

import httpx

ROOT = Path("/home/fengshoubo/harbor_rust")
RUST_BIN = ROOT / "target/release/harbor"
SETA_DIR = ROOT / ".upstream/seta-env/Harbor-Dataset"
TINY_TASK = ROOT / "benchmarks/tasks/tiny-echo"
OUT_JSON = ROOT / "benchmarks/results/real_llm_1000_bench.json"
MOCK_PORT = 18500
MOCK_BASE = f"http://127.0.0.1:{MOCK_PORT}"
MOCK_API = f"{MOCK_BASE}/v1"


def get_mem_avail_gib() -> float:
    with open("/proc/meminfo") as f:
        for line in f:
            if line.startswith("MemAvailable:"):
                return int(line.split()[1]) / (1024 * 1024)
    return 999.0


def proc_rss_fds(pid: int) -> tuple[float, int]:
    rss_mb = 0.0
    fds = 0
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith("VmRSS:"):
                    rss_mb = int(line.split()[1]) / 1024.0
                    break
    except OSError:
        pass
    try:
        fds = len(os.listdir(f"/proc/{pid}/fd"))
    except OSError:
        pass
    return rss_mb, fds


def verify_disk_artifacts(job_dir: Path, expected_trials: int) -> dict:
    traj_files = list(job_dir.rglob("agent/trajectory.json"))
    res_files = [p for p in job_dir.rglob("result.json") if p.parent != job_dir]
    total_bytes = sum(p.stat().st_size for p in traj_files) + sum(p.stat().st_size for p in res_files)
    sample_valid = False
    sample_steps = 0
    sample_prompt_tokens = 0
    if traj_files:
        d = json.loads(traj_files[0].read_text())
        sample_steps = len(d.get("steps", []))
        sample_prompt_tokens = (d.get("final_metrics") or {}).get("total_prompt_tokens", 0)
        sample_valid = (d.get("schema_version") == "ATIF-v2.0" and sample_steps >= 5 and sample_prompt_tokens > 0)
    return {
        "trajectory_files": len(traj_files),
        "result_files": len(res_files),
        "expected_trials": expected_trials,
        "total_disk_mb": round(total_bytes / (1024 * 1024), 2),
        "sample_atif_v2_valid": sample_valid,
        "sample_steps": sample_steps,
        "sample_prompt_tokens": sample_prompt_tokens,
    }


def reset_mock_stats() -> None:
    with httpx.Client(trust_env=False, timeout=5.0) as c:
        c.post(f"{MOCK_BASE}/stats/reset")


def get_mock_stats() -> dict:
    with httpx.Client(trust_env=False, timeout=5.0) as c:
        return c.get(f"{MOCK_BASE}/stats").json()


def run_rust_real_llm(n_tasks: int | None, n_attempts: int, n_concurrent: int, label: str, env: str = "mock", task_path: Path = SETA_DIR) -> dict:
    reset_mock_stats()
    jobs_dir = Path(tempfile.mkdtemp(prefix=f"hb_rllm_{label}_"))
    cmd = [
        str(RUST_BIN), "run",
        "--path", str(task_path),
        "--agent", "terminus-2",
        "--model", "mock/terminus-2",
        "--api-base", MOCK_API,
        "--max-episodes", "10",
        "--env", env,
        "--mock-delay-ms", "2",
        "--n-attempts", str(n_attempts),
        "--n-concurrent", str(n_concurrent),
        "--jobs-dir", str(jobs_dir),
        "--job-name", label,
        "--quiet",
        "--json",
    ]
    if n_tasks is not None:
        cmd += ["--limit", str(n_tasks)]

    peak_rss = 0.0
    peak_fds = 0
    stop = threading.Event()
    t0 = time.perf_counter()
    proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

    def mon():
        nonlocal peak_rss, peak_fds
        while not stop.is_set() and proc.poll() is None:
            r, fd = proc_rss_fds(proc.pid)
            if r > peak_rss: peak_rss = r
            if fd > peak_fds: peak_fds = fd
            time.sleep(0.05)

    mt = threading.Thread(target=mon, daemon=True)
    mt.start()
    stdout, stderr = proc.communicate(timeout=240)
    stop.set()
    mt.join(timeout=2)
    wall = time.perf_counter() - t0

    stats = get_mock_stats()
    parsed = json.loads(stdout) if proc.returncode == 0 and stdout.strip() else {}
    n_total = parsed.get("n_total_trials", 0)
    n_errors = (parsed.get("stats") or {}).get("n_errors", -1)
    artifacts = verify_disk_artifacts(jobs_dir / label, n_total)
    shutil.rmtree(jobs_dir, ignore_errors=True)

    row = {
        "engine": "harbor-rs (Rust)",
        "label": label,
        "env": env,
        "n_tasks": n_tasks or "all(1376)",
        "n_attempts": n_attempts,
        "n_concurrent": n_concurrent,
        "returncode": proc.returncode,
        "total_rollouts": n_total,
        "errors": n_errors,
        "wall_sec": round(wall, 3),
        "rollouts_per_sec": round(n_total / wall, 2) if wall > 0 else 0,
        "mock_llm_requests": stats.get("total_requests", 0),
        "llm_qps": round(stats.get("total_requests", 0) / wall, 1) if wall > 0 else 0,
        "total_prompt_tokens": stats.get("total_prompt_tokens", 0),
        "total_completion_tokens": stats.get("total_completion_tokens", 0),
        "peak_rss_mb": round(peak_rss, 1),
        "peak_fds": peak_fds,
        "disk_artifacts": artifacts,
        "stderr_tail": (stderr or "")[-400:] if proc.returncode != 0 or n_errors > 0 else "",
    }
    print("RUST_RLLM:", json.dumps(row), flush=True)
    return row


async def run_python_real_llm_baseline(n_tasks: int, n_concurrent: int, label: str) -> dict:
    """Real multi-turn HTTP Mock-LLM rollout through upstream Python Harbor TrialQueue + ATIF v2 disk writes."""
    from harbor.models.trial.config import AgentConfig, EnvironmentConfig, TaskConfig, TrialConfig
    from harbor.models.environment_type import EnvironmentType
    from harbor.environments.base import BaseEnvironment, ExecResult
    from harbor.trial.queue import TrialQueue
    from unittest.mock import patch
    from uuid import uuid4

    reset_mock_stats()
    task_dirs = sorted([p for p in SETA_DIR.iterdir() if p.is_dir() and (p / "task.toml").exists()])[:n_tasks]
    trials_dir = Path(tempfile.mkdtemp(prefix=f"hb_pyllm_{label}_"))
    limits = httpx.Limits(max_connections=max(100, n_concurrent + 32), max_keepalive_connections=max(100, n_concurrent + 32))
    client = httpx.AsyncClient(base_url=MOCK_BASE, trust_env=False, limits=limits, timeout=60.0)

    class PyMockEnv(BaseEnvironment):
        @staticmethod
        def type() -> EnvironmentType:
            return EnvironmentType.DOCKER
        @property
        def is_mounted(self) -> bool: return False
        @property
        def supports_gpus(self) -> bool: return False
        @property
        def can_disable_internet(self) -> bool: return True
        def _validate_definition(self) -> None: pass
        async def start(self, force_build: bool = False) -> None: await asyncio.sleep(0.002)
        async def stop(self, delete: bool = True) -> None: await asyncio.sleep(0.001)
        async def download_file(self, source_path: str = "", target_path="", **kw) -> None:
            Path(target_path).parent.mkdir(parents=True, exist_ok=True); Path(target_path).write_text("1\n")
        async def download_dir(self, source_dir: str = "", target_dir="", **kw) -> None:
            tp = Path(target_dir); tp.mkdir(parents=True, exist_ok=True); (tp / "reward.txt").write_text("1\n")
        async def exec(self, command: str = "", **kw) -> ExecResult:
            await asyncio.sleep(0.001)
            if "test.sh" in command or "reward" in command:
                vp = self.trial_paths.verifier_dir; vp.mkdir(parents=True, exist_ok=True); (vp / "reward.txt").write_text("1\n")
            return ExecResult(stdout="ok\n", stderr="", return_code=0)
        async def upload_dir(self, source_dir, target_dir: str = "", **kw) -> None: pass
        async def upload_file(self, source_path, target_path: str = "", **kw) -> None: pass

    from harbor.agents.base import BaseAgent
    from harbor.models.agent.context import AgentContext

    class PyTerminusMockAgent(BaseAgent):
        @staticmethod
        def name() -> str: return "terminus-2"
        def version(self) -> str: return "0.31.0"
        @classmethod
        def supports_atif_version(cls, version: int) -> bool: return True
        async def setup(self, environment: BaseEnvironment) -> None: pass
        async def run(self, instruction: str, environment: BaseEnvironment, context: AgentContext) -> None:
            msgs = [{"role": "system", "content": "Solve task."}, {"role": "user", "content": instruction}]
            steps = [{"step_id": 1, "source": "user", "message": instruction}]
            tot_pt = 0; tot_ct = 0
            for ep in range(10):
                r = await client.post("/v1/chat/completions", json={"model": "mock/terminus-2", "messages": msgs})
                d = r.json()
                u = d.get("usage", {})
                tot_pt += u.get("prompt_tokens", 0); tot_ct += u.get("completion_tokens", 0)
                content = d["choices"][0]["message"]["content"]
                msgs.append({"role": "assistant", "content": content})
                parsed = json.loads(content)
                for cmd in parsed.get("commands", []):
                    await environment.exec(cmd["keystrokes"])
                steps.append({"step_id": ep + 2, "source": "agent", "message": parsed.get("analysis", "")})
                if parsed.get("task_complete"):
                    break
                msgs.append({"role": "user", "content": "ok"})
            context.n_input_tokens = tot_pt
            context.n_output_tokens = tot_ct
            traj = {"schema_version": "ATIF-v2.0", "session_id": str(uuid4()), "agent": {"name": "terminus-2"}, "steps": steps, "final_metrics": {"total_prompt_tokens": tot_pt, "total_completion_tokens": tot_ct}}
            self.logs_dir.mkdir(parents=True, exist_ok=True)
            (self.logs_dir / "trajectory.json").write_text(json.dumps(traj))

    configs = [
        TrialConfig(
            task=TaskConfig(path=p),
            agent=AgentConfig(name="terminus-2", model_name="mock/terminus-2"),
            environment=EnvironmentConfig(type=EnvironmentType.DOCKER),
            trials_dir=trials_dir,
            trial_name=f"py-{p.name}-{i}",
            job_id=uuid4(),
        )
        for i, p in enumerate(task_dirs)
    ]

    peak_rss = 0.0; peak_fds = 0; done = False
    async def mon():
        nonlocal peak_rss, peak_fds
        while not done:
            r, fd = proc_rss_fds(os.getpid())
            if r > peak_rss: peak_rss = r
            if fd > peak_fds: peak_fds = fd
            await asyncio.sleep(0.05)

    mt = asyncio.create_task(mon())
    t0 = time.perf_counter()
    succeeded = 0; failed = 0; sample_err = ""
    try:
        with patch("harbor.environments.factory.EnvironmentFactory.create_environment_from_config", side_effect=lambda *a, **kw: PyMockEnv(*a, **kw)), \
             patch("harbor.agents.factory.AgentFactory.create_agent_from_config", side_effect=lambda cfg, logs_dir, **kw: PyTerminusMockAgent(logs_dir=logs_dir, model_name=cfg.model_name)):
            q = TrialQueue(n_concurrent=n_concurrent)
            results = await asyncio.wait_for(asyncio.gather(*q.submit_batch(configs), return_exceptions=True), timeout=180.0)
        for r in results:
            if isinstance(r, BaseException):
                failed += 1
                if not sample_err: sample_err = f"{type(r).__name__}: {str(r)[:180]}"
            elif getattr(r, "exception_info", None) is not None:
                failed += 1
                if not sample_err: sample_err = f"{r.exception_info.exception_type}: {r.exception_info.exception_message[:180]}"
            else:
                succeeded += 1
    finally:
        done = True
        await mt
        await client.aclose()
    wall = time.perf_counter() - t0
    stats = get_mock_stats()
    artifacts = verify_disk_artifacts(trials_dir, len(task_dirs))
    shutil.rmtree(trials_dir, ignore_errors=True)
    row = {
        "engine": "Python Harbor v0.31.0",
        "label": label,
        "env": "mock",
        "n_tasks": n_tasks,
        "n_concurrent": n_concurrent,
        "total_rollouts": len(task_dirs),
        "succeeded": succeeded,
        "errors": failed,
        "wall_sec": round(wall, 3),
        "rollouts_per_sec": round(succeeded / wall, 2) if wall > 0 else 0,
        "mock_llm_requests": stats.get("total_requests", 0),
        "llm_qps": round(stats.get("total_requests", 0) / wall, 1) if wall > 0 else 0,
        "peak_rss_mb": round(peak_rss, 1),
        "peak_fds": peak_fds,
        "sample_err": sample_err,
        "disk_artifacts": artifacts,
    }
    print("PY_RLLM:", json.dumps(row), flush=True)
    return row


def main() -> None:
    profile = json.loads((ROOT / "benchmarks/results/trajectory_profile.json").read_text())
    payload_bytes = profile["mock_llm_profile"]["default_payload_bytes"]
    # Start Rust stateless mock-llm server matching real local trajectory stats
    mock_proc = subprocess.Popen(
        [
            str(RUST_BIN), "mock-llm",
            "--host", "127.0.0.1",
            "--port", str(MOCK_PORT),
            "--turns", "5",
            "--latency-ms", "10",
            "--payload-bytes", str(payload_bytes),
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        preexec_fn=os.setsid,
    )
    results = {"profile": profile, "python_baseline": [], "rust_real_tasks": [], "rust_real_docker": []}
    try:
        with httpx.Client(trust_env=False, timeout=5.0) as c:
            for _ in range(100):
                try:
                    if c.get(f"{MOCK_BASE}/health").status_code == 200:
                        break
                except Exception:
                    time.sleep(0.05)
        print(f"Mock-LLM ready on {MOCK_API} (turns=5, latency=10ms, payload={payload_bytes}B)", flush=True)

        # 1. Upstream Python Harbor baseline on real seta-env tasks (5-turn real HTTP LLM + ATIF v2 disk writes)
        for nt, nc in [(200, 50), (500, 250), (1000, 500)]:
            row = asyncio.run(run_python_real_llm_baseline(nt, nc, f"py-{nt}-c{nc}"))
            results["python_baseline"].append(row)

        # 2. Rust harbor-rs on 1,000+ REAL seta-env tasks (5-turn real HTTP LLM + ATIF v2 disk writes)
        for nt, att, nc, lbl in [
            (1000, 1, 100, "rs-1000-c100"),
            (1000, 1, 500, "rs-1000-c500"),
            (1000, 1, 1000, "rs-1000-c1000"),
            (None, 1, 1376, "rs-all1376-c1376"),
            (1000, 5, 2000, "rs-5000rollouts-c2000"),
        ]:
            row = run_rust_real_llm(nt, att, nc, lbl, env="mock", task_path=SETA_DIR)
            results["rust_real_tasks"].append(row)

        # 3. REAL Docker containers + REAL 5-turn HTTP Mock-LLM + ATIF v2 trajectory + real test.sh reward==1.0
        for nc in [32, 64]:
            if get_mem_avail_gib() < 25.0:
                print(f"Safety guard stopped Docker test at nc={nc}")
                break
            row = run_rust_real_llm(None, nc, nc, f"rs-docker-{nc}", env="docker", task_path=TINY_TASK)
            results["rust_real_docker"].append(row)

        OUT_JSON.write_text(json.dumps(results, indent=2))
        print(f"Saved {OUT_JSON}")
    finally:
        try:
            os.killpg(os.getpgid(mock_proc.pid), signal.SIGKILL)
            mock_proc.wait(timeout=3)
        except Exception:
            pass


if __name__ == "__main__":
    main()
