#!/usr/bin/env python3
"""Benchmark B: Upstream Harbor TrialQueue orchestrator concurrency ceiling.

Measures pure control-plane / asyncio orchestration overhead with a lightweight
mock environment (50ms async simulated sandbox lifecycle) and nop agent.
"""
from __future__ import annotations

import asyncio
import json
import os
import resource
import shutil
import tempfile
import time
import tracemalloc
from pathlib import Path
from unittest.mock import patch
from uuid import uuid4

from harbor.environments.base import BaseEnvironment, ExecResult
from harbor.models.environment_type import EnvironmentType
from harbor.models.trial.config import AgentConfig, EnvironmentConfig, TaskConfig, TrialConfig
from harbor.trial.queue import TrialQueue

ROOT = Path("/home/fengshoubo/harbor_rust")
TASK_DIR = ROOT / "benchmarks/tasks/tiny-echo"
OUT_JSON = ROOT / "benchmarks/results/baseline_orchestrator.json"


def get_rss_mb() -> float:
    with open("/proc/self/status") as f:
        for line in f:
            if line.startswith("VmRSS:"):
                return int(line.split()[1]) / 1024.0
    return 0.0


def get_fds() -> int:
    try:
        return len(os.listdir("/proc/self/fd"))
    except OSError:
        return -1


class FastMockEnv(BaseEnvironment):
    def __init__(self, *args, delay_sec: float = 0.05, **kwargs):
        super().__init__(*args, **kwargs)
        self._delay = delay_sec

    @staticmethod
    def type() -> EnvironmentType:
        return EnvironmentType.DOCKER

    @property
    def is_mounted(self) -> bool:
        return False

    @property
    def supports_gpus(self) -> bool:
        return False

    @property
    def can_disable_internet(self) -> bool:
        return True

    def _validate_definition(self) -> None:
        pass

    async def start(self, force_build: bool = False) -> None:
        await asyncio.sleep(self._delay)

    async def stop(self, delete: bool = True) -> None:
        await asyncio.sleep(0.005)

    async def upload_file(self, source_path: Path | str, target_path: str) -> None:
        pass

    async def upload_dir(self, source_dir: Path | str, target_dir: str) -> None:
        pass

    async def download_file(self, source_path: str, target_path: Path | str) -> None:
        Path(target_path).parent.mkdir(parents=True, exist_ok=True)
        Path(target_path).write_text("1\n")

    async def download_dir(self, source_dir: str, target_dir: Path | str) -> None:
        t = Path(target_dir)
        t.mkdir(parents=True, exist_ok=True)
        if "verifier" in str(source_dir) or "verifier" in str(t):
            (t / "reward.txt").write_text("1\n")

    async def exec(self, command: str, cwd: str | None = None, env=None, timeout_sec=None, **kwargs) -> ExecResult:
        await asyncio.sleep(0.01)
        if "reward" in command or "test.sh" in command:
            vp = self.trial_paths.verifier_dir
            vp.mkdir(parents=True, exist_ok=True)
            (vp / "reward.txt").write_text("1\n")
        return ExecResult(stdout="ok", stderr="", return_code=0)


async def run_level(n_concurrent: int, total_trials: int, delay_sec: float = 0.05) -> dict:
    trials_dir = Path(tempfile.mkdtemp(prefix=f"hb_orch_{n_concurrent}_"))
    rss_before = get_rss_mb()
    fds_before = get_fds()
    peak_rss = rss_before
    peak_fds = fds_before
    max_lag = 0.0
    lags: list[float] = []
    done = False

    async def monitor_lag():
        nonlocal peak_rss, peak_fds, max_lag
        interval = 0.02
        while not done:
            t = time.perf_counter()
            await asyncio.sleep(interval)
            lag = (time.perf_counter() - t) - interval
            if lag > 0:
                lags.append(lag)
                if lag > max_lag:
                    max_lag = lag
            r = get_rss_mb()
            if r > peak_rss:
                peak_rss = r
            fd = get_fds()
            if fd > peak_fds:
                peak_fds = fd

    configs = [
        TrialConfig(
            task=TaskConfig(path=TASK_DIR),
            agent=AgentConfig(name="nop"),
            environment=EnvironmentConfig(type=EnvironmentType.DOCKER),
            trials_dir=trials_dir,
            trial_name=f"t-{i}",
            job_id=uuid4(),
        )
        for i in range(total_trials)
    ]

    def fake_create(*args, **kwargs):
        return FastMockEnv(*args, delay_sec=delay_sec, **kwargs)

    mon_task = asyncio.create_task(monitor_lag())
    queue = TrialQueue(n_concurrent=n_concurrent)
    t0 = time.perf_counter()
    succeeded = 0
    failed = 0
    errors: list[str] = []
    try:
        with patch("harbor.environments.factory.EnvironmentFactory.create_environment_from_config", side_effect=fake_create):
            coros = queue.submit_batch(configs)
            results = await asyncio.wait_for(
                asyncio.gather(*coros, return_exceptions=True),
                timeout=60.0,
            )
        for r in results:
            if isinstance(r, BaseException):
                failed += 1
                msg = f"{type(r).__name__}: {str(r)[:150]}"
                if msg not in errors and len(errors) < 5:
                    errors.append(msg)
            elif getattr(r, "exception_info", None) is not None:
                failed += 1
                ei = r.exception_info
                msg = f"{ei.exception_type}: {ei.exception_message[:150]}"
                if msg not in errors and len(errors) < 5:
                    errors.append(msg)
            else:
                succeeded += 1
    except Exception as e:
        failed = total_trials - succeeded
        errors.append(f"LEVEL_ERR {type(e).__name__}: {str(e)[:200]}")
    wall = time.perf_counter() - t0
    done = True
    await mon_task
    shutil.rmtree(trials_dir, ignore_errors=True)

    lags.sort()
    p99_lag = lags[min(len(lags) - 1, int(len(lags) * 0.99))] * 1000 if lags else 0.0
    delta_rss = max(0.0, peak_rss - rss_before)
    return {
        "n_concurrent": n_concurrent,
        "total_trials": total_trials,
        "delay_sec": delay_sec,
        "wall_sec": round(wall, 4),
        "succeeded": succeeded,
        "failed": failed,
        "throughput_trials_per_sec": round(succeeded / wall, 2) if wall > 0 else 0,
        "rss_before_mb": round(rss_before, 1),
        "peak_rss_mb": round(peak_rss, 1),
        "delta_rss_mb": round(delta_rss, 1),
        "kb_per_concurrent_trial": round((delta_rss * 1024) / max(1, n_concurrent), 1),
        "fds_before": fds_before,
        "peak_fds": peak_fds,
        "max_event_loop_lag_ms": round(max_lag * 1000, 2),
        "p99_event_loop_lag_ms": round(p99_lag, 2),
        "sample_errors": errors,
    }


async def main() -> None:
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    print(f"RLIMIT_NOFILE: soft={soft}, hard={hard}")
    # Also test with default soft limit first, note EMFILE if hit
    levels = [
        (10, 100, 0.05),
        (50, 250, 0.05),
        (100, 500, 0.05),
        (250, 1000, 0.05),
        (500, 1000, 0.05),
        (1000, 1000, 0.05),
        (2000, 2000, 0.05),
    ]
    results = []
    for nc, tot, delay in levels:
        print(f"--> Running upstream orchestrator n_concurrent={nc}, total={tot} ...", flush=True)
        res = await run_level(nc, tot, delay)
        print(json.dumps(res), flush=True)
        results.append(res)
        if res["failed"] > 0 and res["succeeded"] == 0:
            break
        if res["max_event_loop_lag_ms"] > 2000:
            print(f"Saturation reached at n_concurrent={nc}: lag={res['max_event_loop_lag_ms']}ms")
            break
    OUT_JSON.parent.mkdir(parents=True, exist_ok=True)
    OUT_JSON.write_text(json.dumps({"nofile_soft": soft, "nofile_hard": hard, "levels": results}, indent=2))
    print(f"Saved {OUT_JSON}")


if __name__ == "__main__":
    asyncio.run(main())
