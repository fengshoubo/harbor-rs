#!/usr/bin/env python3
"""200+ turn high-concurrency rollout stress test & profiler for harbor-rs.

Runs real Harbor tasks from seta-env/Harbor-Dataset through `harbor run`
against a local OpenAI-compatible `harbor mock-llm` HTTP endpoint with real
ATIF-v2.0 trajectory persistence on disk, while polling /proc metrics (CPU%,
VmRSS, FD count) for both client and server.
"""

from __future__ import annotations

import argparse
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
HARBOR_BIN = REPO_ROOT / "target" / "release" / "harbor"
DATASET_DIR = REPO_ROOT / ".upstream" / "seta-env" / "Harbor-Dataset"
RESULTS_DIR = REPO_ROOT / "benchmarks" / "results"
CLK_TCK = os.sysconf(os.sysconf_names["SC_CLK_TCK"])

# Bypass corporate http_proxy / https_proxy for loopback calls.
NO_PROXY_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def mem_available_mb() -> int:
    try:
        with open("/proc/meminfo", "r", encoding="utf-8") as f:
            for line in f:
                if line.startswith("MemAvailable:"):
                    return int(line.split()[1]) // 1024
    except OSError:
        pass
    return 0


def read_proc_cpu_ticks(pid: int) -> int | None:
    try:
        stat = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
        rparen = stat.rfind(")")
        if rparen < 0:
            return None
        fields = stat[rparen + 2 :].split()
        # utime is field 14 (index 11 after state), stime is 15 (index 12)
        return int(fields[11]) + int(fields[12])
    except (OSError, ValueError, IndexError):
        return None


def read_proc_rss_mb(pid: int) -> float | None:
    try:
        for line in Path(f"/proc/{pid}/status").read_text(encoding="utf-8").splitlines():
            if line.startswith("VmRSS:"):
                return int(line.split()[1]) / 1024.0
    except (OSError, ValueError, IndexError):
        pass
    return None


def read_proc_fds(pid: int) -> int | None:
    try:
        return len(os.listdir(f"/proc/{pid}/fd"))
    except OSError:
        return None


class ProcProfiler:
    def __init__(self, pid: int, interval: float = 0.1) -> None:
        self.pid = pid
        self.interval = interval
        self.stop_event = threading.Event()
        self.peak_rss_mb = 0.0
        self.peak_fds = 0
        self.samples = 0
        self.t0 = 0.0
        self.t1 = 0.0
        self.cpu_t0 = 0
        self.cpu_t1 = 0
        self.cpu_samples: list[float] = []
        self._thread = threading.Thread(target=self._run, daemon=True)

    def start(self) -> None:
        self.t0 = time.monotonic()
        self.cpu_t0 = read_proc_cpu_ticks(self.pid) or 0
        self.cpu_t1 = self.cpu_t0
        self.t1 = self.t0
        self._sample_once()
        self._thread.start()

    def _sample_once(self) -> None:
        rss = read_proc_rss_mb(self.pid)
        if rss is not None and rss > self.peak_rss_mb:
            self.peak_rss_mb = rss
        fds = read_proc_fds(self.pid)
        if fds is not None and fds > self.peak_fds:
            self.peak_fds = fds
        ticks = read_proc_cpu_ticks(self.pid)
        now = time.monotonic()
        if ticks is not None:
            dt = now - self.t1
            if self.samples > 0 and dt >= 0.05:
                pct = ((ticks - self.cpu_t1) / CLK_TCK) / dt * 100.0
                if pct >= 0:
                    self.cpu_samples.append(pct)
            self.cpu_t1 = ticks
            self.t1 = now
        self.samples += 1

    def _run(self) -> None:
        while not self.stop_event.wait(self.interval):
            self._sample_once()

    def stop(self) -> dict[str, float]:
        self.stop_event.set()
        self._thread.join(timeout=2.0)
        self._sample_once()
        total_dt = max(self.t1 - self.t0, 1e-6)
        avg_cpu_pct = ((self.cpu_t1 - self.cpu_t0) / CLK_TCK) / total_dt * 100.0
        peak_cpu_pct = max(self.cpu_samples) if self.cpu_samples else avg_cpu_pct
        return {
            "avg_cpu_pct": round(avg_cpu_pct, 1),
            "peak_cpu_pct": round(peak_cpu_pct, 1),
            "peak_rss_mb": round(self.peak_rss_mb, 1),
            "peak_fds": int(self.peak_fds),
        }


def http_get_json(url: str, timeout: float = 5.0) -> dict[str, Any]:
    with NO_PROXY_OPENER.open(url, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def http_post_json(url: str, timeout: float = 5.0) -> dict[str, Any]:
    req = urllib.request.Request(url, method="POST", data=b"")
    with NO_PROXY_OPENER.open(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def wait_for_health(port: int, timeout_s: float = 15.0) -> None:
    url = f"http://127.0.0.1:{port}/health"
    deadline = time.monotonic() + timeout_s
    last_err: Exception | None = None
    while time.monotonic() < deadline:
        try:
            data = http_get_json(url, timeout=1.0)
            if data.get("status") == "ok":
                return
        except Exception as e:  # noqa: BLE001
            last_err = e
        time.sleep(0.05)
    raise RuntimeError(f"mock-llm on port {port} failed health check: {last_err}")


def estimate_wire_bytes_per_rollout(
    turns: int,
    payload_bytes: int,
    max_context_messages: int = 0,
    avg_user_obs_bytes: int = 115,
    sys_and_inst_bytes: int = 500,
) -> int:
    """Approximate OpenAI HTTP request+response JSON bytes for one rollout."""
    # Response JSON wraps content JSON (~payload_bytes + ~180 framing).
    # Request content escapes quotes, so approximate assistant serialized size.
    asst_wire = max(payload_bytes, 180) + 100
    resp_wire = asst_wire + 240
    total = 0
    history_sizes: list[int] = []
    for _t in range(turns):
        if max_context_messages > 0:
            active = history_sizes[-max_context_messages:]
        else:
            active = history_sizes
        req_wire = sys_and_inst_bytes + sum(active) + 120
        total += req_wire + resp_wire
        history_sizes.append(asst_wire + 45)
        history_sizes.append(avg_user_obs_bytes + 45)
    return total


def scan_and_validate_atif(jobs_dir: Path, expected_turns: int, sample_limit: int = 10) -> dict[str, Any]:
    total_bytes = 0
    file_count = 0
    traj_files: list[Path] = []
    for root, _, files in os.walk(jobs_dir):
        for fn in files:
            p = Path(root) / fn
            file_count += 1
            try:
                total_bytes += p.stat().st_size
            except OSError:
                pass
            if fn == "trajectory.json" and p.parent.name == "agent":
                traj_files.append(p)

    validated = 0
    valid_ok = 0
    bad_samples: list[str] = []
    for p in traj_files[:sample_limit]:
        validated += 1
        try:
            obj = json.loads(p.read_text(encoding="utf-8"))
            steps = obj.get("steps", [])
            ok = obj.get("schema_version") == "ATIF-v2.0" and len(steps) == expected_turns + 1
            if ok:
                valid_ok += 1
            else:
                bad_samples.append(
                    f"{p.name}: schema={obj.get('schema_version')} steps={len(steps)} expected={expected_turns+1}"
                )
        except Exception as e:  # noqa: BLE001
            bad_samples.append(f"{p.name}: {e}")

    return {
        "disk_mb": round(total_bytes / (1024 * 1024), 2),
        "file_count": file_count,
        "trajectory_count": len(traj_files),
        "atif_sampled": validated,
        "atif_valid": valid_ok,
        "atif_bad_samples": bad_samples,
    }


def run_case(case: dict[str, Any], timeout_s: float = 300.0) -> dict[str, Any]:
    name = case["name"]
    turns = int(case["turns"])
    payload_bytes = int(case["payload_bytes"])
    latency_ms = int(case["latency_ms"])
    limit = int(case["limit"])
    attempts = int(case["attempts"])
    conc = int(case["conc"])
    http2 = bool(case.get("http2", False))
    max_ctx = int(case.get("max_context_messages", 0))
    expected_rollouts = limit * attempts
    expected_requests = expected_rollouts * turns

    mem_before = mem_available_mb()
    print(
        f"\n=== [{name}] turns={turns} payload={payload_bytes}B lat={latency_ms}ms "
        f"rollouts={expected_rollouts} ({limit}x{attempts}) c={conc} http2={http2} max_ctx={max_ctx} "
        f"MemAvail={mem_before}MB ===",
        flush=True,
    )
    if mem_before < 25 * 1024:
        print(f"SKIPPING {name}: MemAvailable {mem_before}MB < 25600MB safety floor", flush=True)
        return {"name": name, "skipped": True, "reason": f"MemAvailable={mem_before}MB"}

    port = free_port()
    tmp_dir = Path(tempfile.mkdtemp(prefix="hb_200t_"))
    mock_proc: subprocess.Popen[str] | None = None
    client_proc: subprocess.Popen[str] | None = None
    t_start = 0.0
    t_end = 0.0
    try:
        mock_cmd = [
            str(HARBOR_BIN),
            "mock-llm",
            "--host",
            "127.0.0.1",
            "--port",
            str(port),
            "--turns",
            str(turns),
            "--latency-ms",
            str(latency_ms),
            "--payload-bytes",
            str(payload_bytes),
        ]
        mock_proc = subprocess.Popen(
            mock_cmd,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        wait_for_health(port)

        srv_prof = ProcProfiler(mock_proc.pid, interval=0.1)
        srv_prof.start()

        run_cmd = [
            str(HARBOR_BIN),
            "run",
            "--path",
            str(DATASET_DIR),
            "--limit",
            str(limit),
            "--n-attempts",
            str(attempts),
            "--n-concurrent",
            str(conc),
            "--agent",
            "terminus-2",
            "--model",
            "mock/terminus-2",
            "--env",
            "mock",
            "--api-base",
            f"http://127.0.0.1:{port}/v1",
            "--max-episodes",
            str(turns if max_ctx > 0 else turns + 5),
            "--mock-delay-ms",
            "0",
            "--jobs-dir",
            str(tmp_dir),
            "--job-name",
            "job",
            "--json",
        ]
        if http2:
            run_cmd.append("--llm-http2")
        if max_ctx > 0:
            run_cmd.extend(["--max-context-messages", str(max_ctx)])

        t_start = time.monotonic()
        client_proc = subprocess.Popen(
            run_cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        cli_prof = ProcProfiler(client_proc.pid, interval=0.1)
        cli_prof.start()

        try:
            stdout, stderr = client_proc.communicate(timeout=timeout_s)
        except subprocess.TimeoutExpired:
            client_proc.kill()
            stdout, stderr = client_proc.communicate()
            return {
                "name": name,
                "error": f"timeout after {timeout_s}s",
                "stderr_tail": (stderr or "")[-500:],
            }
        t_end = time.monotonic()

        cli_stats = cli_prof.stop()
        srv_stats = srv_prof.stop()
        wall_s = max(t_end - t_start, 1e-6)

        mock_stats = {}
        try:
            mock_stats = http_get_json(f"http://127.0.0.1:{port}/stats")
        except Exception as e:  # noqa: BLE001
            mock_stats = {"error": str(e)}

        n_trials = 0
        n_errors = 0
        sample_err = ""
        parsed_ok = False
        if stdout.strip():
            try:
                job_res = json.loads(stdout)
                parsed_ok = True
                n_trials = int(job_res.get("n_total_trials", 0))
                n_errors = int(job_res.get("stats", {}).get("n_errors", 0))
                evals = job_res.get("stats", {}).get("evals", {})
                for ev in evals.values():
                    exc_stats = ev.get("exception_stats", {})
                    if exc_stats:
                        sample_err = ", ".join(f"{k}:{len(v)}" for k, v in exc_stats.items())
                        break
            except Exception as e:  # noqa: BLE001
                sample_err = f"json parse err: {e}"

        # Also inspect one trial result.json if errors occurred
        err_detail = ""
        if n_errors > 0:
            job_dir = tmp_dir / "job"
            if job_dir.exists():
                for child in sorted(job_dir.iterdir()):
                    rp = child / "result.json"
                    if child.is_dir() and rp.exists():
                        try:
                            tr = json.loads(rp.read_text(encoding="utf-8"))
                            ei = tr.get("exception_info")
                            if ei:
                                err_detail = f"{ei.get('exception_type')}: {ei.get('exception_message','')[:240]}"
                                break
                        except Exception:  # noqa: BLE001
                            pass

        atif_info = scan_and_validate_atif(tmp_dir, expected_turns=turns, sample_limit=10)
        total_req = int(mock_stats.get("total_requests", 0))
        wire_bytes = estimate_wire_bytes_per_rollout(
            turns=turns,
            payload_bytes=payload_bytes,
            max_context_messages=max_ctx,
        ) * expected_rollouts
        wire_gb = wire_bytes / (1024**3)
        wire_gb_per_s = wire_gb / wall_s if wall_s > 0 else 0.0

        # If errors occurred, actual bytes reflect completed requests ratio
        if expected_requests > 0 and total_req < expected_requests:
            actual_wire_gb = wire_gb * (total_req / expected_requests)
            actual_wire_gb_per_s = actual_wire_gb / wall_s
        else:
            actual_wire_gb = wire_gb
            actual_wire_gb_per_s = wire_gb_per_s

        res: dict[str, Any] = {
            "name": name,
            "turns": turns,
            "payload_bytes": payload_bytes,
            "latency_ms": latency_ms,
            "limit": limit,
            "attempts": attempts,
            "conc": conc,
            "http2": http2,
            "max_context_messages": max_ctx,
            "exit_code": client_proc.returncode,
            "json_parsed": parsed_ok,
            "wall_s": round(wall_s, 3),
            "n_trials": n_trials,
            "n_errors": n_errors,
            "error_summary": sample_err,
            "error_detail": err_detail,
            "stderr_tail": (stderr or "").strip()[-300:] if client_proc.returncode != 0 else "",
            "expected_requests": expected_requests,
            "actual_requests": total_req,
            "rollouts_per_s": round(expected_rollouts / wall_s, 2) if n_errors == 0 else 0.0,
            "llm_qps": round(total_req / wall_s, 1),
            "est_wire_gb": round(actual_wire_gb, 3),
            "est_wire_gb_per_s": round(actual_wire_gb_per_s, 3),
            "client": cli_stats,
            "server": srv_stats,
            "atif": atif_info,
            "mem_avail_before_mb": mem_before,
            "mem_avail_after_mb": mem_available_mb(),
        }
        print(
            f"  -> exit={res['exit_code']} wall={res['wall_s']}s trials={n_trials} err={n_errors} "
            f"reqs={total_req}/{expected_requests} qps={res['llm_qps']} r/s={res['rollouts_per_s']} "
            f"wire={res['est_wire_gb']}GB ({res['est_wire_gb_per_s']}GB/s) | "
            f"cli CPU={cli_stats['avg_cpu_pct']}%/{cli_stats['peak_cpu_pct']}% RSS={cli_stats['peak_rss_mb']}MB FD={cli_stats['peak_fds']} | "
            f"srv CPU={srv_stats['avg_cpu_pct']}%/{srv_stats['peak_cpu_pct']}% RSS={srv_stats['peak_rss_mb']}MB FD={srv_stats['peak_fds']} | "
            f"disk={atif_info['disk_mb']}MB traj={atif_info['trajectory_count']} valid={atif_info['atif_valid']}/{atif_info['atif_sampled']}",
            flush=True,
        )
        if err_detail:
            print(f"  -> err_detail: {err_detail}", flush=True)
        if atif_info["atif_bad_samples"]:
            print(f"  -> atif_bad: {atif_info['atif_bad_samples'][:3]}", flush=True)
        return res
    finally:
        if client_proc is not None and client_proc.poll() is None:
            client_proc.kill()
            try:
                client_proc.wait(timeout=3)
            except Exception:  # noqa: BLE001
                pass
        if mock_proc is not None:
            mock_proc.terminate()
            try:
                mock_proc.wait(timeout=3)
            except Exception:  # noqa: BLE001
                mock_proc.kill()
                mock_proc.wait(timeout=3)
        shutil.rmtree(tmp_dir, ignore_errors=True)


def build_cases(mode: str) -> list[dict[str, Any]]:
    if mode == "baseline":
        return [
            {
                "name": "base_200t_644B_c100",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 100,
                "attempts": 1,
                "conc": 100,
            },
            {
                "name": "base_200t_644B_c500",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 500,
                "attempts": 1,
                "conc": 500,
            },
            {
                "name": "base_200t_644B_c1000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 1,
                "conc": 1000,
            },
            {
                "name": "base_200t_4635B_c10_probe",
                "turns": 200,
                "payload_bytes": 4635,
                "latency_ms": 0,
                "limit": 10,
                "attempts": 1,
                "conc": 10,
            },
        ]
    if mode == "after":
        return [
            # A. Apples-to-apples HTTP/1.1 vs baseline
            {
                "name": "after_200t_644B_h1_c100",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 100,
                "attempts": 1,
                "conc": 100,
                "http2": False,
            },
            {
                "name": "after_200t_644B_h1_c500",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 500,
                "attempts": 1,
                "conc": 500,
                "http2": False,
            },
            {
                "name": "after_200t_644B_h1_c1000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 1,
                "conc": 1000,
                "http2": False,
            },
            # B. Higher concurrency (2000 & 4000), HTTP/1.1 vs HTTP/2
            {
                "name": "after_200t_644B_h1_c2000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 2,
                "conc": 2000,
                "http2": False,
            },
            {
                "name": "after_200t_644B_h2_c2000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 2,
                "conc": 2000,
                "http2": True,
            },
            {
                "name": "after_200t_644B_h1_c4000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 4,
                "conc": 4000,
                "http2": False,
            },
            {
                "name": "after_200t_644B_h2_c4000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 4,
                "conc": 4000,
                "http2": True,
            },
            # C. 300 turns (matching real 307-turn v4/trajectory.jsonl) & heavy 4.6KB payload (413 fix proof)
            {
                "name": "after_300t_644B_h2_c1000",
                "turns": 300,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 1,
                "conc": 1000,
                "http2": True,
            },
            {
                "name": "after_200t_4635B_h2_c100",
                "turns": 200,
                "payload_bytes": 4635,
                "latency_ms": 0,
                "limit": 100,
                "attempts": 1,
                "conc": 100,
                "http2": True,
            },
            {
                "name": "after_200t_4635B_h2_c500",
                "turns": 200,
                "payload_bytes": 4635,
                "latency_ms": 0,
                "limit": 500,
                "attempts": 1,
                "conc": 500,
                "http2": True,
            },
            # D. Protocol isolation: windowed context (max_context_messages=20)
            {
                "name": "after_200t_644B_h2_ctx20_c2000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 2,
                "conc": 2000,
                "http2": True,
                "max_context_messages": 20,
            },
            {
                "name": "after_200t_644B_h2_ctx20_c4000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 4,
                "conc": 4000,
                "http2": True,
                "max_context_messages": 20,
            },
            # E. Realistic LLM latency (20ms/turn) high-concurrency holding test
            {
                "name": "after_200t_644B_h2_lat20_c4000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 20,
                "limit": 1000,
                "attempts": 4,
                "conc": 4000,
                "http2": True,
            },
            {
                "name": "after_200t_644B_h2_lat20_c8000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 20,
                "limit": 1000,
                "attempts": 8,
                "conc": 8000,
                "http2": True,
            },
        ]
    if mode == "after_extreme":
        return [
            {
                "name": "after_200t_644B_h2_c6000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 6,
                "conc": 6000,
                "http2": True,
            },
            {
                "name": "after_200t_644B_h2_c8000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 8,
                "conc": 8000,
                "http2": True,
            },
            {
                "name": "after_200t_644B_h2_ctx20_c8000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 8,
                "conc": 8000,
                "http2": True,
                "max_context_messages": 20,
            },
        ]
    if mode == "h2_scale":
        return [
            {
                "name": "after_200t_644B_h2_c1000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 1,
                "conc": 1000,
                "http2": True,
            },
            {
                "name": "after_200t_644B_h2_c4000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 4,
                "conc": 4000,
                "http2": True,
            },
            {
                "name": "after_200t_644B_h2_c6000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 6,
                "conc": 6000,
                "http2": True,
            },
            {
                "name": "after_200t_644B_h2_c8000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 8,
                "conc": 8000,
                "http2": True,
            },
            {
                "name": "after_200t_644B_h2_ctx20_c2000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 2,
                "conc": 2000,
                "http2": True,
                "max_context_messages": 20,
            },
            {
                "name": "after_200t_644B_h2_ctx20_c4000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 4,
                "conc": 4000,
                "http2": True,
                "max_context_messages": 20,
            },
            {
                "name": "after_200t_644B_h2_ctx20_c8000",
                "turns": 200,
                "payload_bytes": 644,
                "latency_ms": 0,
                "limit": 1000,
                "attempts": 8,
                "conc": 8000,
                "http2": True,
                "max_context_messages": 20,
            },
        ]
    raise ValueError(f"unknown mode: {mode}")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--mode",
        choices=["baseline", "after", "after_extreme", "h2_scale"],
        required=True,
    )
    parser.add_argument("--out", type=Path, default=None)
    parser.add_argument("--only", nargs="*", default=None)
    parser.add_argument("--timeout", type=float, default=300.0)
    args = parser.parse_args()

    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    out_path = args.out or (RESULTS_DIR / f"bench_200turns_{args.mode}.json")

    cases = build_cases(args.mode)
    if args.only:
        cases = [c for c in cases if c["name"] in set(args.only)]

    results: list[dict[str, Any]] = []
    for case in cases:
        res = run_case(case, timeout_s=args.timeout)
        results.append(res)
        # Write incrementally so partial runs are preserved
        payload = {
            "mode": args.mode,
            "timestamp": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
            "results": results,
        }
        out_path.write_text(json.dumps(payload, indent=2), encoding="utf-8")

    print(f"\nSaved results to {out_path}", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
