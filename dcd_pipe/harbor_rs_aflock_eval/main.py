"""Real end-to-end Harbor evaluation pipe: harbor-rs + ctx.sandbox + aflock + DeepSeek.

Every row executes a verbatim Harbor task (``task.toml``, ``instruction.md``,
``environment/Dockerfile``, ``tests/test.sh`` + pytest) inside its own isolated
DinD container on DCD:

1. Materialize the task directory and run native Rust ``harbor lint --json``.
2. Build the task's verbatim ``environment/Dockerfile`` via ``ctx.sandbox.build()``.
3. Start an isolated container via ``ctx.sandbox.create()``, stage ``aflock``
   via ``ctx.agent.stage_binary()``, and copy the worker's CA bundle in.
4. Run ``ctx.agent.run(instruction, session=sb, model=..., mode="cli")`` so
   DCD's real ``aflock`` agent drives the built-in DeepSeek model inside the container.
5. Copy verbatim ``tests/*`` to ``/tests``, execute ``tests/test.sh``, read
   ``/logs/verifier/reward.txt`` and pytest stdout, and emit an ``ATIF-v2.0``
   trajectory plus full metrics into ``info.harbor``.
"""

from __future__ import annotations

import base64
import hashlib
import json
import os
import random
import re
import shlex
import shutil
import socket
import ssl
import subprocess
import tarfile
import tempfile
import threading
import time
import tomllib
import uuid
from pathlib import Path
from typing import Any

from dcd_cli.pipe import PipeContext

PIPE_ROOT = Path(__file__).resolve().parent
BUNDLED_HARBOR_TAR = PIPE_ROOT / "assets" / "harbor-bin.tar.gz"
BUNDLED_PYTEST_TAR = PIPE_ROOT / "assets" / "pytest-verifier.tar.gz"
RUNTIME_DIR = Path("/tmp/harbor_rs_eval_bin")
CA_DATA_DIR = "/opt/aflock-data"
CA_BUNDLE_IN_CONTAINER = f"{CA_DATA_DIR}/ca-certificates.crt"
LOGS_DIRS = "/logs/agent /logs/verifier /logs/artifacts"
TESTS_DIR = "/tests"
TEST_SCRIPT = f"{TESTS_DIR}/test.sh"
TEST_STDOUT = "/logs/verifier/test-stdout.txt"
REWARD_TEXT = "/logs/verifier/reward.txt"
REWARD_JSON = "/logs/verifier/reward.json"
CTRF_JSON = "/logs/verifier/ctrf.json"

_INIT_LOCK = threading.Lock()
_CACHED_HARBOR_BIN: Path | None = None
_CACHED_HARBOR_VER: str = ""
_SAFE_RE = re.compile(r"[^a-z0-9._-]+")
_PYTEST_SUMMARY_RE = re.compile(
    r"(?:=+\s*)?(\d+\s+(?:passed|failed|error|errors|skipped|xfailed|xpassed).*?)(?:\s+in\s+[\d.]+s)?(?:\s*=+)?$",
    re.MULTILINE,
)


def _worker_ca_bundle() -> Path | None:
    for candidate in (
        os.environ.get("SSL_CERT_FILE", ""),
        ssl.get_default_verify_paths().cafile or "",
    ):
        if candidate and Path(candidate).is_file():
            return Path(candidate).resolve()
    try:
        import certifi  # type: ignore[import-not-found]
        p = Path(certifi.where())
        if p.is_file():
            return p.resolve()
    except Exception:  # noqa: BLE001
        pass
    return None


def _stage_harbor_bin(override: str) -> tuple[Path, str]:
    global _CACHED_HARBOR_BIN, _CACHED_HARBOR_VER
    if override:
        p = Path(override)
        if not p.is_file():
            raise FileNotFoundError(f"harbor_bin_override not found: {p}")
        ver = subprocess.check_output([str(p), "--version"], text=True, timeout=10).strip()
        return p, ver

    with _INIT_LOCK:
        if _CACHED_HARBOR_BIN is not None and _CACHED_HARBOR_BIN.is_file():
            return _CACHED_HARBOR_BIN, _CACHED_HARBOR_VER
        if not BUNDLED_HARBOR_TAR.is_file():
            raise FileNotFoundError(f"Bundled harbor binary missing: {BUNDLED_HARBOR_TAR}")
        RUNTIME_DIR.mkdir(parents=True, exist_ok=True)
        dst = RUNTIME_DIR / "harbor"
        tmp = RUNTIME_DIR / f"harbor.{os.getpid()}.{uuid.uuid4().hex[:6]}.tmp"
        with tarfile.open(BUNDLED_HARBOR_TAR, "r:gz") as tf:
            for m in tf.getmembers():
                if Path(m.name).name == "harbor" and m.isfile():
                    src = tf.extractfile(m)
                    if src is None:
                        continue
                    with src, tmp.open("wb") as out:
                        shutil.copyfileobj(src, out, length=1 << 20)
                    tmp.chmod(0o755)
                    tmp.replace(dst)
                    break
        if not dst.is_file():
            raise RuntimeError(f"'harbor' entry not found in {BUNDLED_HARBOR_TAR}")
        ver = subprocess.check_output([str(dst), "--version"], text=True, timeout=15).strip()
        _CACHED_HARBOR_BIN = dst
        _CACHED_HARBOR_VER = ver
        return dst, ver


def _safe_tag_slug(raw: str) -> str:
    slug = _SAFE_RE.sub("-", raw.lower()).strip("-._")
    digest = hashlib.sha1(raw.encode("utf-8")).hexdigest()[:6]
    return f"{slug[:32] or 'task'}-{digest}"


def _write_b64_tree(root: Path, files: dict[str, str]) -> None:
    root.mkdir(parents=True, exist_ok=True)
    for rel, b64 in (files or {}).items():
        rel_path = Path(rel)
        if rel_path.is_absolute() or ".." in rel_path.parts:
            continue
        target = root / rel_path
        target.parent.mkdir(parents=True, exist_ok=True)
        raw = base64.b64decode(b64.encode("ascii"))
        target.write_bytes(raw)
        if rel_path.suffix == ".sh":
            target.chmod(0o755)


def _extract_base_image(dockerfile_text: str) -> str:
    for line in dockerfile_text.splitlines():
        s = line.strip()
        if s.upper().startswith("FROM "):
            parts = s.split()
            return parts[1] if len(parts) > 1 else s
    return ""


def _run_harbor_lint(harbor_bin: Path, task_dir: Path) -> tuple[bool, list[dict[str, Any]], int]:
    proc = subprocess.run(
        [str(harbor_bin), "lint", "--json", str(task_dir)],
        capture_output=True,
        text=True,
        timeout=30,
    )
    issues: list[dict[str, Any]] = []
    if proc.stdout.strip().startswith("["):
        try:
            parsed = json.loads(proc.stdout)
            if isinstance(parsed, list):
                issues = parsed
        except json.JSONDecodeError:
            pass
    return proc.returncode == 0, issues, proc.returncode


def _sb_rc(res: Any) -> int:
    val = getattr(res, "returncode", getattr(res, "exit_code", -1))
    return int(val) if val is not None else -1


def _sb_out(res: Any) -> str:
    out = str(getattr(res, "stdout", "") or "")
    err = str(getattr(res, "stderr", "") or "")
    return (out + ("\n" + err if err else "")).strip()


def _tail(text: str, limit: int) -> str:
    if limit <= 0 or len(text) <= limit:
        return text
    return "...[truncated]\n" + text[-limit:]


def _parse_reward(text: str) -> tuple[float | None, dict[str, Any]]:
    rewards: dict[str, Any] = {}
    txt_marker = "__HARBOR_REWARD_TXT__:"
    json_marker = "__HARBOR_REWARD_JSON__:"
    if json_marker in text:
        blob = text.split(json_marker, 1)[1].strip().splitlines()[0].strip()
        if blob and blob != "MISSING":
            try:
                parsed = json.loads(blob)
                if isinstance(parsed, dict):
                    rewards.update(parsed)
            except json.JSONDecodeError:
                pass
    if txt_marker in text:
        after = text.split(txt_marker, 1)[1]
        if json_marker in after:
            after = after.split(json_marker, 1)[0]
        val_str = after.strip().splitlines()[0].strip() if after.strip() else ""
        if val_str and val_str != "MISSING":
            try:
                rewards.setdefault("reward", float(val_str))
            except ValueError:
                pass
    r = rewards.get("reward")
    if isinstance(r, (int, float)):
        return float(r), rewards
    return None, rewards


def _extract_pytest_summary(log_text: str) -> str:
    matches = _PYTEST_SUMMARY_RE.findall(log_text)
    if matches:
        return matches[-1].strip()[:240]
    for line in reversed(log_text.splitlines()):
        s = line.strip()
        if "passed" in s or "failed" in s or "error" in s.lower():
            return s[:240]
    return ""


def _parse_task_toml(task_toml_text: str) -> dict[str, Any]:
    """Extract artifacts (str or dict), collect hooks, mode, and resource hints from task.toml."""
    out: dict[str, Any] = {
        "artifacts": [],
        "artifact_specs": [],
        "verifier_env_mode": "",
        "verifier_collect": [],
        "memory_mb": None,
        "cpus": None,
        "docker_image": "",
    }
    if not task_toml_text or not task_toml_text.strip():
        return out
    try:
        parsed = tomllib.loads(task_toml_text)
    except Exception:  # noqa: BLE001
        return out
    if not isinstance(parsed, dict):
        return out
    raw_artifacts = parsed.get("artifacts")
    if isinstance(raw_artifacts, list):
        for item in raw_artifacts:
            if isinstance(item, str):
                src = item.strip()
                if src:
                    out["artifacts"].append(src)
                    out["artifact_specs"].append({"source": src, "exclude": []})
            elif isinstance(item, dict):
                src = str(item.get("source") or "").strip()
                raw_exc = item.get("exclude") or []
                excludes = [str(e).strip() for e in raw_exc if str(e).strip()] if isinstance(raw_exc, list) else []
                if src:
                    out["artifacts"].append(src)
                    out["artifact_specs"].append({"source": src, "exclude": excludes})
    verifier = parsed.get("verifier")
    if isinstance(verifier, dict):
        out["verifier_env_mode"] = str(verifier.get("environment_mode") or "").strip().lower()
        raw_collect = verifier.get("collect")
        if isinstance(raw_collect, list):
            for entry in raw_collect:
                if isinstance(entry, dict) and str(entry.get("command") or "").strip():
                    out["verifier_collect"].append(str(entry["command"]).strip())
                elif isinstance(entry, str) and entry.strip():
                    out["verifier_collect"].append(entry.strip())
    env = parsed.get("environment")
    if isinstance(env, dict):
        if env.get("memory_mb") is not None:
            try:
                out["memory_mb"] = int(env["memory_mb"])
            except (TypeError, ValueError):
                pass
        if env.get("cpus") is not None:
            try:
                out["cpus"] = float(env["cpus"])
            except (TypeError, ValueError):
                pass
        if env.get("docker_image"):
            out["docker_image"] = str(env["docker_image"]).strip()
    return out


def _parse_ctrf_json(raw_text: str) -> tuple[dict[str, Any], list[dict[str, str]]]:
    """Parse CTRF JSON report into summary counts and capped per-test statuses."""
    if not raw_text or not raw_text.strip() or raw_text.strip() == "MISSING":
        return {}, []
    try:
        data = json.loads(raw_text)
    except json.JSONDecodeError:
        return {}, []
    if not isinstance(data, dict):
        return {}, []
    results = data.get("results")
    if not isinstance(results, dict):
        return {}, []
    summary_raw = results.get("summary")
    summary: dict[str, Any] = {}
    if isinstance(summary_raw, dict):
        for key in ("tests", "passed", "failed", "skipped", "pending", "other"):
            if key in summary_raw and summary_raw[key] is not None:
                try:
                    summary[key] = int(summary_raw[key])
                except (TypeError, ValueError):
                    pass
    tests_raw = results.get("tests")
    tests_out: list[dict[str, str]] = []
    if isinstance(tests_raw, list):
        for entry in tests_raw[:50]:
            if isinstance(entry, dict):
                tests_out.append({
                    "name": str(entry.get("name") or "")[:200],
                    "status": str(entry.get("status") or ""),
                })
    return summary, tests_out


def _build_artifact_pack_cmd(artifacts: list[Any], tar_dest: str) -> str:
    """Build a POSIX sh command that packs existing artifact specs (with excludes) into tar_dest."""
    specs: list[dict[str, Any]] = []
    for item in artifacts:
        if isinstance(item, dict):
            src = str(item.get("source") or "").strip()
            exc = [str(e).strip() for e in (item.get("exclude") or []) if str(e).strip()]
            if src.startswith("/"):
                specs.append({"source": src, "exclude": exc})
        elif isinstance(item, str) and item.strip().startswith("/"):
            specs.append({"source": item.strip(), "exclude": []})
    if not specs:
        specs = [{"source": "/app", "exclude": []}]

    parts = [f"rm -f {shlex.quote(tar_dest)}"]
    td_q = shlex.quote(tar_dest)
    for spec in specs:
        src = spec["source"]
        rel = src.lstrip("/").rstrip("/") or "."
        src_q = shlex.quote(src)
        rel_q = shlex.quote(rel)
        exc_flags: list[str] = []
        for pat in spec["exclude"]:
            clean_pat = pat[2:] if pat.startswith("./") else pat
            if "/" in clean_pat or "*" in clean_pat or clean_pat in ("__pycache__", ".git", ".venv", "node_modules"):
                exc_flags.append(f"--exclude={shlex.quote(clean_pat)}")
            if rel != "." and not clean_pat.startswith("*"):
                exc_flags.append(f"--exclude={shlex.quote(f'{rel}/{clean_pat}')}")
        exc_str = (" " + " ".join(dict.fromkeys(exc_flags))) if exc_flags else ""
        parts.append(
            f"if [ -e {src_q} ]; then "
            f"printf '__ARTIFACT_PRESENT__:%s\\n' {src_q}; "
            f"tar -C / -rf {td_q}{exc_str} {rel_q}; "
            f"else "
            f"printf '__ARTIFACT_MISSING__:%s\\n' {src_q}; "
            f"fi"
        )
    return "; ".join(parts)


def _parse_artifact_markers(stdout: str) -> tuple[list[str], list[str]]:
    present: list[str] = []
    missing: list[str] = []
    for line in stdout.splitlines():
        s = line.strip()
        if s.startswith("__ARTIFACT_PRESENT__:"):
            present.append(s.split(":", 1)[1])
        elif s.startswith("__ARTIFACT_MISSING__:"):
            missing.append(s.split(":", 1)[1])
    return present, missing


def _collect_verifier_outputs(
    active_sb: Any,
    meta: dict[str, Any],
    verifier_timeout_s: int,
    log_tail_chars: int,
) -> tuple[float | None, dict[str, Any]]:
    lim = max(500, log_tail_chars)
    log_res = active_sb.run(f"tail -c {lim + 1} {TEST_STDOUT} 2>/dev/null || true", deadline_s=30)
    ver_log = _tail(str(getattr(log_res, "stdout", "") or ""), lim)
    meta["verifier_log"] = ver_log
    meta["verifier_summary"] = _extract_pytest_summary(ver_log)

    ctrf_res = active_sb.run(
        f"if [ -f {CTRF_JSON} ]; then cat {CTRF_JSON}; else echo MISSING; fi",
        deadline_s=30,
    )
    ctrf_summary, ctrf_tests = _parse_ctrf_json(str(getattr(ctrf_res, "stdout", "") or ""))
    if ctrf_summary:
        meta["ctrf_summary"] = ctrf_summary
    if ctrf_tests:
        meta["ctrf_tests"] = ctrf_tests

    if meta.get("verifier_timed_out"):
        diag = active_sb.run(
            "echo py=$(which python3 2>/dev/null || echo none) pytest=$(which pytest 2>/dev/null || echo none) "
            "proxy_set=$( [ -n \"${http_proxy:-}${HTTP_PROXY:-}\" ] && echo yes || echo no )",
            deadline_s=15,
        )
        meta["verifier_env_diag"] = str(getattr(diag, "stdout", "") or "").strip()

    rew_res = active_sb.run(
        f"printf '__HARBOR_REWARD_TXT__:'; "
        f"if [ -f {REWARD_TEXT} ]; then cat {REWARD_TEXT}; else echo MISSING; fi; "
        f"printf '\\n__HARBOR_REWARD_JSON__:'; "
        f"if [ -f {REWARD_JSON} ]; then cat {REWARD_JSON}; else echo MISSING; fi; echo",
        deadline_s=30,
    )
    return _parse_reward(str(getattr(rew_res, "stdout", "") or ""))


def parse_aflock_ndjson(
    raw_stdout: str,
    instruction: str,
    model: str,
    *,
    session_id: str = "",
) -> dict[str, Any]:
    """Parse ``aflock --json`` NDJSON stream into an ATIF-v2.0 trajectory + counters."""
    steps: list[dict[str, Any]] = [
        {"step_id": 1, "source": "user", "message": instruction},
    ]
    event_types: dict[str, int] = {}
    prompt_tokens = 0
    completion_tokens = 0
    cached_tokens = 0
    n_turns = 0
    n_tool_calls = 0
    stop_reason = ""
    final_text = ""
    pending_tool_calls: list[dict[str, Any]] = []
    pending_observations: list[dict[str, Any]] = []
    assistant_buf: list[str] = []
    thinking_buf: list[str] = []
    error_msgs: list[str] = []
    meta_events: list[dict[str, Any]] = []
    sample_events: list[dict[str, Any]] = []

    def flush_agent_step() -> None:
        nonlocal n_turns, final_text
        if not assistant_buf and not pending_tool_calls and not pending_observations and not thinking_buf:
            return
        msg_text = "".join(assistant_buf).strip()[:4000]
        if msg_text:
            final_text = msg_text
        step: dict[str, Any] = {
            "step_id": len(steps) + 1,
            "source": "agent",
            "model_name": model,
            "message": msg_text,
        }
        if thinking_buf:
            step["reasoning_content"] = "".join(thinking_buf).strip()[:2000]
        if pending_tool_calls:
            step["tool_calls"] = list(pending_tool_calls)
        if pending_observations:
            step["observation"] = {"results": list(pending_observations)}
        steps.append(step)
        n_turns += 1
        assistant_buf.clear()
        thinking_buf.clear()
        pending_tool_calls.clear()
        pending_observations.clear()

    def add_usage(u: Any) -> None:
        nonlocal prompt_tokens, completion_tokens, cached_tokens
        if not isinstance(u, dict):
            return
        prompt_tokens += int(u.get("input_tokens") or u.get("prompt_tokens") or 0)
        completion_tokens += int(u.get("output_tokens") or u.get("completion_tokens") or 0)
        cached_tokens += int(u.get("cached_tokens") or u.get("cache_read_input_tokens") or 0)

    for line in raw_stdout.splitlines():
        s = line.strip()
        if not s or not s.startswith("{"):
            continue
        try:
            ev = json.loads(s)
        except json.JSONDecodeError:
            continue
        if not isinstance(ev, dict):
            continue
        etype = str(ev.get("type") or ev.get("event") or ev.get("kind") or "unknown")
        event_types[etype] = event_types.get(etype, 0) + 1
        if len(sample_events) < 5:
            sample_events.append({k: (v[:160] if isinstance(v, str) else v) for k, v in list(ev.items())[:8]})

        if isinstance(ev.get("usage"), dict):
            add_usage(ev["usage"])

        low = etype.lower()
        if low in ("assistant", "message", "text", "text_delta", "assistant_message", "content"):
            txt = ev.get("text") or ev.get("content") or ev.get("delta") or ""
            if isinstance(txt, str) and txt:
                assistant_buf.append(txt)
                final_text = txt if low in ("assistant", "message", "assistant_message") else final_text
            elif isinstance(txt, list):
                for part in txt:
                    if isinstance(part, dict) and part.get("type") == "text" and part.get("text"):
                        assistant_buf.append(str(part["text"]))
        elif low in ("thinking", "reasoning", "thinking_delta"):
            txt = ev.get("text") or ev.get("content") or ev.get("thinking") or ev.get("delta") or ""
            if isinstance(txt, str) and txt:
                thinking_buf.append(txt)
        elif low in ("tool_call", "tool_use", "tool.call", "tool_start", "function_call"):
            n_tool_calls += 1
            tc_id = str(ev.get("id") or ev.get("call_id") or ev.get("tool_call_id") or f"tc_{n_tool_calls}")
            fname = str(ev.get("name") or ev.get("tool") or ev.get("function") or "tool")
            args = ev.get("arguments") or ev.get("input") or ev.get("args") or {}
            pending_tool_calls.append({
                "tool_call_id": tc_id,
                "function_name": fname,
                "arguments": args if isinstance(args, (dict, str)) else str(args)[:1000],
            })
        elif low in ("tool_result", "tool.result", "tool_output", "tool_end", "function_result"):
            out = ev.get("output") or ev.get("result") or ev.get("content") or ""
            pending_observations.append({
                "tool_call_id": str(ev.get("id") or ev.get("call_id") or ev.get("tool_call_id") or ""),
                "output": (out if isinstance(out, str) else json.dumps(out, ensure_ascii=False))[:1500],
                "is_error": bool(ev.get("is_error") or ev.get("error")),
            })
            flush_agent_step()
        elif low in ("turn_end", "step_end", "message_stop"):
            flush_agent_step()
        elif low in ("chat_meta", "meta", "usage", "stats"):
            meta_events.append({k: v for k, v in ev.items() if k != "raw"})
            for key in ("tokens", "total_usage", "stats", "metrics"):
                if isinstance(ev.get(key), dict):
                    add_usage(ev[key])
            if any(k in ev for k in ("input_tokens", "prompt_tokens", "output_tokens", "completion_tokens")):
                add_usage(ev)
        elif low in ("done", "result", "final", "session.result", "end"):
            flush_agent_step()
            meta_events.append({k: (v[:300] if isinstance(v, str) else v) for k, v in ev.items()})
            stop_reason = str(ev.get("stop_reason") or ev.get("reason") or ev.get("status") or stop_reason)
            if isinstance(ev.get("result"), str) and ev["result"]:
                final_text = ev["result"]
            if isinstance(ev.get("text"), str) and ev["text"]:
                final_text = ev["text"]
            for key in ("tokens", "total_usage", "stats", "metrics"):
                if isinstance(ev.get(key), dict):
                    add_usage(ev[key])
            if any(k in ev for k in ("input_tokens", "prompt_tokens", "output_tokens", "completion_tokens")):
                add_usage(ev)
        elif low == "error":
            error_msgs.append(str(ev.get("message") or ev.get("error") or ev)[:500])

    flush_agent_step()

    trajectory = {
        "schema_version": "ATIF-v2.0",
        "session_id": session_id or uuid.uuid4().hex[:12],
        "agent": {"name": "aflock", "mode": "cli", "model_name": model},
        "steps": steps,
        "final_metrics": {
            "total_prompt_tokens": prompt_tokens,
            "total_completion_tokens": completion_tokens,
            "total_cached_tokens": cached_tokens,
            "total_tool_calls": n_tool_calls,
            "total_agent_steps": n_turns,
            "stop_reason": stop_reason,
        },
    }
    return {
        "trajectory": trajectory,
        "event_types": event_types,
        "n_turns": n_turns,
        "n_tool_calls": n_tool_calls,
        "atif_steps": len(steps),
        "n_input_tokens": prompt_tokens,
        "n_output_tokens": completion_tokens,
        "n_cached_tokens": cached_tokens,
        "stop_reason": stop_reason,
        "final_text": final_text[:2000],
        "event_errors": error_msgs,
        "meta_events": meta_events[:6],
        "sample_events": sample_events if not n_tool_calls else [],
    }


def _merge_info(raw_info: Any, harbor_meta: dict[str, Any]) -> str:
    base: dict[str, Any] = {}
    if isinstance(raw_info, str) and raw_info.strip():
        try:
            parsed = json.loads(raw_info)
            if isinstance(parsed, dict):
                base = parsed
        except json.JSONDecodeError:
            base = {"raw_info": raw_info}
    elif isinstance(raw_info, dict):
        base = dict(raw_info)
    base["harbor"] = harbor_meta
    return json.dumps(base, ensure_ascii=False)


def _sleep_with_heartbeat(seconds: float, lifecycle: Any) -> None:
    """Sleep in <=5s slices while heartbeating so long pull staggers/backoffs stay alive."""
    deadline = time.monotonic() + max(0.0, seconds)
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        time.sleep(min(5.0, remaining))
        if lifecycle is not None:
            try:
                lifecycle.heartbeat()
            except Exception:  # noqa: BLE001
                pass


def _stagger_delay_s(worker_index: int, num_workers: int, pull_stagger_s: float) -> float:
    """Spread initial image pulls across workers to avoid registry proxy EOF storms."""
    if pull_stagger_s <= 0 or num_workers <= 1:
        return 0.0
    base = (worker_index % num_workers) / float(num_workers) * pull_stagger_s
    jitter = random.uniform(0.0, min(3.0, pull_stagger_s * 0.05))
    return round(base + jitter, 3)


def _pull_with_retry(
    ctx: PipeContext,
    image: str,
    *,
    max_attempts: int,
    label: str,
    row_id: str,
) -> int:
    """Pull a sandbox image with exponential backoff + jitter; returns attempt count used."""
    attempts = max(1, int(max_attempts))
    for attempt in range(1, attempts + 1):
        try:
            ctx.sandbox.pull(image, lifecycle=ctx.lifecycle)
            return attempt
        except Exception as exc:  # noqa: BLE001
            if attempt >= attempts:
                raise
            wait_s = min(60.0, 5.0 * (2 ** (attempt - 1))) + random.uniform(0.5, 4.0)
            ctx.reporter.log(
                f"[harbor_real] {row_id}: {label} pull attempt {attempt}/{attempts} failed "
                f"({type(exc).__name__}: {str(exc)[:180]}); retrying in {wait_s:.1f}s"
            )
            _sleep_with_heartbeat(wait_s, ctx.lifecycle)
    return attempts


_COMPACTION_RE_MARKERS = ("Primary Request and Intent",)
_CLI_FATAL_ERR_MARKERS = (
    "unknown flag",
    "unknown option",
    "unrecognized option",
    "unrecognized argument",
    "invalid config",
    "invalid profile",
    "unknown component",
    "no such option",
    "unexpected argument",
    "--config",
    "profile.toml",
    "an instance is",
)


def _build_aflock_profile(reasoning_effort: str) -> str | None:
    """Build a raw format-3 aflock profile TOML without a bare [comp] header."""
    eff = str(reasoning_effort or "").strip()
    if not eff:
        return None
    return (
        "[mode]\n"
        "format = 3\n\n"
        "[comp.sampling]\n"
        'use = "d.sampling"\n\n'
        "[comp.sampling.config]\n"
        f"reasoning_effort = {json.dumps(eff)}\n"
    )


def _is_compaction_exit(final_text: str) -> bool:
    """Detect when aflock emitted a compaction summary as its final response instead of finishing."""
    if not final_text:
        return False
    if "<analysis>" in final_text and "<summary>" in final_text:
        return True
    return any(marker in final_text for marker in _COMPACTION_RE_MARKERS)


def _extract_chat_id(meta_events: list[dict[str, Any]]) -> str:
    """Extract the aflock session chat_id from captured chat_meta events."""
    for ev in meta_events or []:
        if isinstance(ev, dict):
            cid = ev.get("chat_id")
            if isinstance(cid, str) and cid.strip():
                return cid.strip()
    return ""


def _classify_resume_reason(
    parsed_atif: dict[str, Any],
    exit_code: Any,
    timed_out: bool,
    cancelled: bool,
    stderr_text: str = "",
) -> str:
    """Return 'api_error', 'continuation_cap', 'compaction_exit', or '' (clean/non-retryable)."""
    if timed_out or cancelled:
        return ""
    err_low = (stderr_text or "").lower()
    if any(m in err_low for m in _CLI_FATAL_ERR_MARKERS):
        return ""
    stop_reason = str(parsed_atif.get("stop_reason") or "").strip().lower()
    if stop_reason == "error":
        return "api_error"
    if exit_code not in (0, None) and int(parsed_atif.get("n_tool_calls") or 0) == 0:
        return "api_error"
    if exit_code not in (0, None) and not stop_reason:
        return "api_error"
    if stop_reason == "continuation_cap":
        return "continuation_cap"
    if _is_compaction_exit(str(parsed_atif.get("final_text") or "")):
        return "compaction_exit"
    return ""


def _resume_prompt_for(reason: str) -> str:
    if reason == "compaction_exit":
        return (
            "Your previous turn emitted a compaction summary instead of completing the task. "
            "Continue executing the task using tools from your current workspace state, verify "
            "your work against all requirements, and finish cleanly."
        )
    if reason == "continuation_cap":
        return (
            "Continue executing the remaining steps from the current workspace state to finish "
            "and verify the task cleanly."
        )
    return (
        "Continue from where you left off. Complete the task and verify your solution against "
        "all requirements. Do not restart from scratch if work is already in place."
    )


def _run_one_real_task(
    row_id: str,
    row_data: Any,
    ctx: PipeContext,
    harbor_bin: Path,
    harbor_version: str,
    model: str,
    mode: str,
    agent_timeout_s: int,
    verifier_timeout_s: int,
    container_memory_mb: int,
    container_cpus: float,
    keep_trajectory: bool,
    log_tail_chars: int,
    pull_retries: int = 6,
    pull_stagger_s: float = 0.0,
    reasoning_effort: str = "xhigh",
    solve_stagger_s: float = 0.0,
    max_agent_resumes: int = 6,
) -> dict[str, Any]:
    t_total = time.monotonic()
    pod_host = socket.gethostname()
    meta: dict[str, Any] = {
        "task_id": row_id,
        "status": "error",
        "reward": None,
        "rewards": {},
        "rollout_error": "",
        "harbor_version": harbor_version,
        "agent": "aflock",
        "agent_mode": mode,
        "model": model,
        "worker_index": ctx.job.worker_index,
        "num_workers": ctx.job.num_workers,
        "pod_hostname": pod_host,
    }
    scratch = Path(tempfile.mkdtemp(prefix=f"hb_real_{os.getpid()}_"))
    try:
        payload = json.loads(row_data) if isinstance(row_data, str) else dict(row_data)
        task_toml = str(payload.get("task_toml") or "")
        instruction = str(payload.get("instruction_md") or "")
        env_files: dict[str, str] = dict(payload.get("environment_files") or {})
        test_files: dict[str, str] = dict(payload.get("test_files") or {})
        meta["title"] = payload.get("title") or instruction.splitlines()[0][:120] if instruction else row_id
        meta["source_task"] = payload.get("source_task", row_id)

        if not instruction or "Dockerfile" not in env_files or "test.sh" not in test_files:
            raise ValueError(f"Task {row_id} missing required instruction_md / Dockerfile / test.sh")

        # 1. Materialize verbatim Harbor task dir & validate with native Rust `harbor lint --json`
        task_dir = scratch / "task"
        (task_dir / "environment").mkdir(parents=True, exist_ok=True)
        (task_dir / "tests").mkdir(parents=True, exist_ok=True)
        (task_dir / "task.toml").write_text(task_toml, encoding="utf-8")
        (task_dir / "instruction.md").write_text(instruction, encoding="utf-8")
        _write_b64_tree(task_dir / "environment", env_files)
        _write_b64_tree(task_dir / "tests", test_files)

        df_text = (task_dir / "environment" / "Dockerfile").read_text(encoding="utf-8", errors="replace")
        meta["base_image"] = _extract_base_image(df_text)
        task_cfg = _parse_task_toml(task_toml)
        environment_image = str(payload.get("environment_image") or "").strip() or task_cfg["docker_image"]
        verifier_image = str(payload.get("verifier_image") or "").strip()
        use_separate_verifier = (
            task_cfg["verifier_env_mode"] == "separate"
            and (bool(verifier_image) or (task_dir / "tests" / "Dockerfile").is_file())
        )
        meta["verifier_env_mode"] = task_cfg["verifier_env_mode"] or "shared"
        t_lint = time.monotonic()
        lint_ok, lint_issues, lint_rc = _run_harbor_lint(harbor_bin, task_dir)
        meta["lint_ms"] = round((time.monotonic() - t_lint) * 1000.0, 2)
        meta["lint_ok"] = lint_ok
        meta["lint_rc"] = lint_rc
        meta["lint_issue_count"] = len(lint_issues)
        meta["lint_issues"] = lint_issues[:10]

        # 2. Pull prebuilt official image OR build verbatim environment/Dockerfile
        stagger_s = _stagger_delay_s(ctx.job.worker_index, ctx.job.num_workers, pull_stagger_s)
        meta["pull_stagger_s"] = stagger_s
        if environment_image and stagger_s > 0:
            ctx.reporter.log(f"[harbor_real] {row_id}: staggering env pull by {stagger_s:.1f}s")
            _sleep_with_heartbeat(stagger_s, ctx.lifecycle)
        t_build = time.monotonic()
        if environment_image:
            meta["env_pull_attempts"] = _pull_with_retry(
                ctx,
                environment_image,
                max_attempts=pull_retries,
                label="env",
                row_id=row_id,
            )
            built_tag = environment_image
            meta["base_image"] = environment_image
            meta["image_source"] = "prebuilt_pull"
        else:
            image_tag = f"harbor-real-{_safe_tag_slug(row_id)}:latest"
            with ctx.sandbox.workspace(prefix="hb-build-") as ws:
                shutil.copytree(task_dir / "environment", ws.path, dirs_exist_ok=True)
                built_tag = ctx.sandbox.build(ws.path, image_tag, lifecycle=ctx.lifecycle)
            meta["image_source"] = "dockerfile_build"
        meta["build_s"] = round(time.monotonic() - t_build, 3)
        meta["built_image"] = str(built_tag)
        ctx.reporter.log(
            f"[harbor_real] {row_id}: ready {built_tag} ({meta['image_source']}) in {meta['build_s']}s"
        )
        ctx.lifecycle.heartbeat()

        # 3. Start isolated DinD container & stage aflock + CA bundle
        ca_bundle = _worker_ca_bundle()
        eff_mem_mb = min(max(container_memory_mb, task_cfg["memory_mb"] or 0), 16384)
        eff_cpus = min(max(container_cpus, float(task_cfg["cpus"] or 0)), 4.0)
        mem_bytes = eff_mem_mb * 1024 * 1024 if eff_mem_mb > 0 else None
        cpus = eff_cpus if eff_cpus > 0 else None
        meta["container_memory_mb"] = eff_mem_mb
        meta["container_cpus"] = eff_cpus
        artifacts_tar_local = scratch / "artifacts.tar"
        artifacts_present: list[str] = []
        artifacts_missing: list[str] = []
        reward: float | None = None
        rewards_dict: dict[str, Any] = {}
        with ctx.sandbox.create(
            str(built_tag),
            memory_bytes=mem_bytes,
            cpus=cpus,
            network=True,
            lifecycle=ctx.lifecycle,
        ) as sb:
            mk = sb.run(f"mkdir -p {LOGS_DIRS} {CA_DATA_DIR} && chmod 777 {LOGS_DIRS}", user="0", deadline_s=60)
            if _sb_rc(mk) != 0:
                raise RuntimeError(f"mkdir /logs failed: {_sb_out(mk)[:400]}")

            pwd_res = sb.run("pwd", deadline_s=30)
            workdir = (getattr(pwd_res, "stdout", "") or "").strip() or "/app"
            meta["workdir"] = workdir

            t_stage = time.monotonic()
            ctx.agent.stage_binary(sb, verify=True)
            if ca_bundle is not None:
                sb.copy_in(ca_bundle, CA_BUNDLE_IN_CONTAINER)
                sb.run(f"chmod -R a+rX {CA_DATA_DIR}", user="0", deadline_s=30)
            meta["stage_s"] = round(time.monotonic() - t_stage, 3)

            # 4. Solve phase: real aflock agent -> built-in DCD DeepSeek (with stagger, effort profile & --chat resume)
            solve_delay = _stagger_delay_s(ctx.job.worker_index, ctx.job.num_workers, solve_stagger_s)
            meta["solve_stagger_s"] = solve_delay
            if solve_delay > 0:
                ctx.reporter.log(f"[harbor_real] {row_id}: staggering aflock launch by {solve_delay:.1f}s")
                _sleep_with_heartbeat(solve_delay, ctx.lifecycle)

            profile = _build_aflock_profile(reasoning_effort)
            meta["reasoning_effort"] = reasoning_effort
            ctx.reporter.log(
                f"[harbor_real] {row_id}: starting aflock ({model}, mode={mode}, "
                f"effort={reasoning_effort or 'default'}, max_resumes={max_agent_resumes}) in {workdir}"
            )
            t_solve = time.monotonic()
            solve_deadline = t_solve + agent_timeout_s
            agent_env: dict[str, str] = {}
            if ca_bundle is not None:
                agent_env["SSL_CERT_FILE"] = CA_BUNDLE_IN_CONTAINER

            session_id = f"{row_id}-{uuid.uuid4().hex[:8]}"
            chat_id = ""
            resume_events: list[dict[str, Any]] = []
            merged_steps: list[dict[str, Any]] = []
            merged_event_types: dict[str, int] = {}
            merged_event_errors: list[str] = []
            merged_meta_events: list[dict[str, Any]] = []
            merged_sample_events: list[dict[str, Any]] = []
            tot_turns = 0
            tot_tool_calls = 0
            tot_in_tok = 0
            tot_out_tok = 0
            tot_cache_tok = 0
            last_exit_code: Any = None
            last_timed_out = False
            last_cancelled = False
            last_stop_reason = ""
            last_final_text = ""
            last_stderr = ""
            last_stdout = ""
            next_prompt = instruction
            next_resume_reason = ""

            for attempt_idx in range(0, max(0, int(max_agent_resumes)) + 1):
                remaining_s = int(solve_deadline - time.monotonic())
                if attempt_idx > 0 and remaining_s < 90:
                    ctx.reporter.log(
                        f"[harbor_real] {row_id}: skipping resume #{attempt_idx} ({remaining_s}s left < 90s)"
                    )
                    break
                turn_timeout_s = max(30, remaining_s if attempt_idx > 0 else agent_timeout_s)
                if attempt_idx > 0 and chat_id:
                    flags: tuple[str, ...] = ("--json", "--verbatim", "--chat", chat_id)
                else:
                    flags = ("--json", "--verbatim")
                run_kwargs: dict[str, Any] = {
                    "session": sb,
                    "model": model,
                    "mode": mode,
                    "flags": flags,
                    "cwd": workdir,
                    "env": agent_env,
                    "timeout_s": turn_timeout_s,
                    "lifecycle": ctx.lifecycle,
                }
                if profile is not None and mode:
                    run_kwargs["profile"] = profile

                if attempt_idx > 0:
                    ctx.reporter.log(
                        f"[harbor_real] {row_id}: resume #{attempt_idx}/{max_agent_resumes} "
                        f"reason={next_resume_reason} chat_id={chat_id or 'none'} timeout={turn_timeout_s}s"
                    )
                t_att = time.monotonic()
                turn = ctx.agent.run(next_prompt, **run_kwargs)
                att_s = round(time.monotonic() - t_att, 3)

                last_exit_code = getattr(turn, "exit_code", None)
                last_timed_out = bool(getattr(turn, "timed_out", False))
                last_cancelled = bool(getattr(turn, "cancelled", False))
                last_stdout = str(getattr(turn, "answer", "") or getattr(turn, "stdout", "") or "")
                last_stderr = str(getattr(turn, "stderr_tail", "") or getattr(turn, "stderr", "") or "")

                parsed_atif = parse_aflock_ndjson(
                    last_stdout,
                    next_prompt,
                    model,
                    session_id=session_id,
                )
                att_chat_id = _extract_chat_id(parsed_atif.get("meta_events", []))
                if att_chat_id and not chat_id:
                    chat_id = att_chat_id

                # Merge trajectory steps with contiguous step_ids
                for st in parsed_atif["trajectory"]["steps"]:
                    step_copy = dict(st)
                    step_copy["step_id"] = len(merged_steps) + 1
                    merged_steps.append(step_copy)
                tot_turns += parsed_atif["n_turns"]
                tot_tool_calls += parsed_atif["n_tool_calls"]
                tot_in_tok += parsed_atif["n_input_tokens"]
                tot_out_tok += parsed_atif["n_output_tokens"]
                tot_cache_tok += parsed_atif["n_cached_tokens"]
                for k, v in parsed_atif["event_types"].items():
                    merged_event_types[k] = merged_event_types.get(k, 0) + v
                merged_event_errors.extend(parsed_atif["event_errors"])
                merged_meta_events.extend(parsed_atif.get("meta_events", []))
                if not merged_sample_events and parsed_atif["sample_events"]:
                    merged_sample_events = parsed_atif["sample_events"]
                last_stop_reason = parsed_atif["stop_reason"]
                if parsed_atif["final_text"]:
                    last_final_text = parsed_atif["final_text"]

                if attempt_idx > 0:
                    resume_events.append({
                        "attempt": attempt_idx,
                        "reason": next_resume_reason,
                        "used_chat_id": bool(chat_id),
                        "duration_s": att_s,
                        "exit_code": last_exit_code,
                        "stop_reason": last_stop_reason,
                        "n_turns": parsed_atif["n_turns"],
                        "n_tool_calls": parsed_atif["n_tool_calls"],
                    })

                resume_reason = _classify_resume_reason(
                    parsed_atif,
                    last_exit_code,
                    last_timed_out,
                    last_cancelled,
                    last_stderr,
                )
                if not resume_reason or attempt_idx >= max(0, int(max_agent_resumes)):
                    break
                if int(solve_deadline - time.monotonic()) < 90:
                    break
                if resume_reason == "api_error":
                    wait_s = min(60.0, 8.0 * (2 ** attempt_idx)) + random.uniform(1.0, 5.0)
                else:
                    wait_s = 2.0 + random.uniform(0.0, 2.0)
                ctx.reporter.log(
                    f"[harbor_real] {row_id}: attempt {attempt_idx} ended with {resume_reason} "
                    f"(rc={last_exit_code}, stop={last_stop_reason!r}, tools={parsed_atif['n_tool_calls']}); "
                    f"backing off {wait_s:.1f}s before resume"
                )
                _sleep_with_heartbeat(wait_s, ctx.lifecycle)
                next_resume_reason = resume_reason
                next_prompt = _resume_prompt_for(resume_reason)

            meta["solve_s"] = round(time.monotonic() - t_solve, 3)
            meta["agent_exit_code"] = last_exit_code
            meta["agent_timed_out"] = last_timed_out
            meta["agent_cancelled"] = last_cancelled
            meta["chat_id"] = chat_id
            meta["agent_resumes"] = len(resume_events)
            meta["agent_resume_events"] = resume_events
            meta["atif_steps"] = len(merged_steps)
            meta["n_turns"] = tot_turns
            meta["n_tool_calls"] = tot_tool_calls
            meta["n_input_tokens"] = tot_in_tok
            meta["n_output_tokens"] = tot_out_tok
            meta["n_cached_tokens"] = tot_cache_tok
            meta["stop_reason"] = last_stop_reason
            meta["event_types"] = merged_event_types
            meta["agent_event_errors"] = merged_event_errors[:10]
            meta["agent_meta_events"] = merged_meta_events[:12]
            meta["agent_stderr_tail"] = _tail(last_stderr, 2000)
            meta["agent_final_text"] = last_final_text[:2000]
            if merged_sample_events and not tot_tool_calls:
                meta["agent_sample_events"] = merged_sample_events
            if keep_trajectory:
                meta["trajectory"] = {
                    "schema_version": "ATIF-v2.0",
                    "session_id": session_id,
                    "agent": {
                        "name": "aflock",
                        "mode": mode,
                        "model_name": model,
                        "reasoning_effort": reasoning_effort,
                    },
                    "steps": merged_steps,
                    "final_metrics": {
                        "total_prompt_tokens": tot_in_tok,
                        "total_completion_tokens": tot_out_tok,
                        "total_cached_tokens": tot_cache_tok,
                        "total_tool_calls": tot_tool_calls,
                        "total_agent_steps": tot_turns,
                        "stop_reason": last_stop_reason,
                        "agent_resumes": len(resume_events),
                    },
                }
                if not merged_event_types:
                    meta["agent_stdout_tail"] = _tail(last_stdout, 4000)

            ctx.reporter.log(
                f"[harbor_real] {row_id}: aflock finished in {meta['solve_s']}s "
                f"rc={meta['agent_exit_code']} timed_out={meta['agent_timed_out']} "
                f"resumes={meta['agent_resumes']} stop={meta['stop_reason']!r} "
                f"turns={meta['n_turns']} tools={meta['n_tool_calls']} "
                f"tok={meta['n_input_tokens']}/{meta['n_output_tokens']}"
            )
            ctx.lifecycle.heartbeat()

            # Snapshot container workspace after aflock finishes
            ws_snap = sb.run(f"ls -la {workdir} 2>&1 | head -n 40", deadline_s=15)
            meta["workspace_after_solve"] = _tail(str(getattr(ws_snap, "stdout", "") or ""), 2000)

            # 5. Verifier phase: separate container or single-container verbatim test.sh
            if use_separate_verifier:
                collect_cmds = list(task_cfg.get("verifier_collect") or [])
                if collect_cmds:
                    collect_results: list[dict[str, Any]] = []
                    for c_cmd in collect_cmds:
                        c_res = sb.run(f"sh -c {shlex.quote(c_cmd)}", user="0", deadline_s=120, lifecycle=ctx.lifecycle)
                        collect_results.append({
                            "rc": _sb_rc(c_res),
                            "out": _tail(_sb_out(c_res), 400),
                        })
                    meta["collect_hooks_ran"] = collect_results
                pack_cmd = _build_artifact_pack_cmd(task_cfg.get("artifact_specs") or task_cfg["artifacts"], "/tmp/harbor_artifacts.tar")
                pack_res = sb.run(pack_cmd, user="0", deadline_s=120, lifecycle=ctx.lifecycle)
                artifacts_present, artifacts_missing = _parse_artifact_markers(
                    str(getattr(pack_res, "stdout", "") or "")
                )
                meta["artifacts_present"] = artifacts_present
                meta["artifacts_missing"] = artifacts_missing
                if artifacts_present:
                    sb.copy_out("/tmp/harbor_artifacts.tar", artifacts_tar_local)
            else:
                t_ver = time.monotonic()
                sb.run(f"rm -f -- {REWARD_TEXT} {REWARD_JSON} {CTRF_JSON} && mkdir -p {TESTS_DIR}", user="0", deadline_s=30)
                sb.copy_in(task_dir / "tests", TESTS_DIR)
                sb.run(f"chmod +x {TEST_SCRIPT}", user="0", deadline_s=30)

                test_sh_text = (task_dir / "tests" / "test.sh").read_text(encoding="utf-8", errors="replace")
                has_pytest_outputs = (task_dir / "tests" / "test_outputs.py").is_file()
                is_uv_boilerplate = (
                    has_pytest_outputs
                    and "astral.sh/uv" in test_sh_text
                    and "uv run pytest /tests/test_outputs.py" in test_sh_text
                )
                has_local_pytest = sb.run("which pytest >/dev/null 2>&1", deadline_s=10)
                if is_uv_boilerplate and _sb_rc(has_local_pytest) != 0 and BUNDLED_PYTEST_TAR.is_file():
                    meta["verifier_mode"] = "offline_pytest_verbatim_tests"
                    sb.copy_in(BUNDLED_PYTEST_TAR, "/tmp/pytest-verifier.tar.gz")
                    ver_cmd = (
                        f"set -u; "
                        f"mkdir -p /opt /logs/verifier && "
                        f"tar -xzf /tmp/pytest-verifier.tar.gz -C /opt && "
                        f"rm -f /tmp/pytest-verifier.tar.gz && "
                        f"cd {workdir} && "
                        f"/opt/py/bin/python3 -m pytest /tests/test_outputs.py -rA > {TEST_STDOUT} 2>&1; "
                        f"RC=$?; "
                        f"if [ $RC -eq 0 ]; then echo 1 > {REWARD_TEXT}; else echo 0 > {REWARD_TEXT}; fi; "
                        f"exit $RC"
                    )
                else:
                    meta["verifier_mode"] = "test_sh_verbatim"
                    ver_cmd = (
                        f"cd {workdir} && DEBIAN_FRONTEND=noninteractive bash {TEST_SCRIPT} "
                        f"> {TEST_STDOUT} 2>&1"
                    )
                ver_res = sb.run(ver_cmd, user="0", deadline_s=verifier_timeout_s, lifecycle=ctx.lifecycle)
                meta["verify_s"] = round(time.monotonic() - t_ver, 3)
                meta["verifier_exit_code"] = _sb_rc(ver_res)
                meta["verifier_timed_out"] = bool(getattr(ver_res, "timed_out", False))
                reward, rewards_dict = _collect_verifier_outputs(sb, meta, verifier_timeout_s, log_tail_chars)

        if use_separate_verifier:
            # 5b. Separate-mode verifier: pull official prebuilt image OR build tests/Dockerfile
            t_ver_build = time.monotonic()
            if verifier_image:
                meta["ver_pull_attempts"] = _pull_with_retry(
                    ctx,
                    verifier_image,
                    max_attempts=pull_retries,
                    label="verifier",
                    row_id=row_id,
                )
                ver_built_tag = verifier_image
                meta["verifier_image_source"] = "prebuilt_pull"
            else:
                ver_image_tag = f"harbor-real-ver-{_safe_tag_slug(row_id)}:latest"
                with ctx.sandbox.workspace(prefix="hb-ver-build-") as vws:
                    shutil.copytree(task_dir / "tests", vws.path, dirs_exist_ok=True)
                    ver_built_tag = ctx.sandbox.build(vws.path, ver_image_tag, lifecycle=ctx.lifecycle)
                meta["verifier_image_source"] = "dockerfile_build"
            meta["verifier_build_s"] = round(time.monotonic() - t_ver_build, 3)
            meta["verifier_image"] = str(ver_built_tag)
            ctx.reporter.log(
                f"[harbor_real] {row_id}: verifier ready {ver_built_tag} "
                f"({meta['verifier_image_source']}) in {meta['verifier_build_s']}s"
            )
            ctx.lifecycle.heartbeat()

            t_ver = time.monotonic()
            with ctx.sandbox.create(
                str(ver_built_tag),
                memory_bytes=mem_bytes,
                cpus=cpus,
                network=True,
                lifecycle=ctx.lifecycle,
            ) as ver_sb:
                ver_sb.run(
                    f"mkdir -p /logs/verifier /logs/artifacts && chmod 700 /logs/verifier "
                    f"&& rm -f -- {REWARD_TEXT} {REWARD_JSON} {CTRF_JSON}",
                    user="0",
                    deadline_s=30,
                )
                if artifacts_tar_local.is_file() and artifacts_tar_local.stat().st_size > 0:
                    ver_sb.copy_in(artifacts_tar_local, "/tmp/harbor_artifacts.tar")
                    ext_res = ver_sb.run(
                        "rm -rf /tmp/hb_art_stage && mkdir -p /tmp/hb_art_stage "
                        "&& tar -C /tmp/hb_art_stage -xf /tmp/harbor_artifacts.tar --no-same-owner "
                        "&& cp -af --remove-destination /tmp/hb_art_stage/. / "
                        "&& rm -rf /tmp/hb_art_stage /tmp/harbor_artifacts.tar "
                        "&& if [ -d /app ]; then chmod -R a+rX /app; fi",
                        user="0",
                        deadline_s=120,
                    )
                    if _sb_rc(ext_res) != 0:
                        raise RuntimeError(f"artifact extract failed: {_sb_out(ext_res)[:400]}")
                ver_sb.run(f"chmod +x {TEST_SCRIPT}", user="0", deadline_s=30)
                meta["verifier_mode"] = "separate_container_test_sh"
                ver_cmd = f"DEBIAN_FRONTEND=noninteractive bash {TEST_SCRIPT} > {TEST_STDOUT} 2>&1"
                ver_res = ver_sb.run(ver_cmd, user="0", deadline_s=verifier_timeout_s, lifecycle=ctx.lifecycle)
                meta["verify_s"] = round(time.monotonic() - t_ver, 3)
                meta["verifier_exit_code"] = _sb_rc(ver_res)
                meta["verifier_timed_out"] = bool(getattr(ver_res, "timed_out", False))
                reward, rewards_dict = _collect_verifier_outputs(ver_sb, meta, verifier_timeout_s, log_tail_chars)

        meta["reward"] = reward
        meta["rewards"] = rewards_dict
        meta["status"] = "ok" if reward is not None else "verifier_error"
        if reward is None:
            meta["rollout_error"] = (
                f"verifier timed out after {verifier_timeout_s}s"
                if meta.get("verifier_timed_out")
                else f"no reward file written (exit={meta.get('verifier_exit_code')})"
            )

        ctx.reporter.log(
            f"[harbor_real] {row_id}: verify finished in {meta.get('verify_s')}s "
            f"reward={reward} ctrf={meta.get('ctrf_summary')} summary={meta.get('verifier_summary')!r}"
        )
    except Exception as exc:  # noqa: BLE001
        meta["status"] = "error"
        meta["rollout_error"] = f"{type(exc).__name__}: {str(exc)[:1000]}"
        ctx.reporter.log(f"[harbor_real] {row_id}: ERROR {meta['rollout_error']}")
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
        meta["total_s"] = round(time.monotonic() - t_total, 3)
    return meta


def map(batch: dict[str, list], ctx: PipeContext) -> dict[str, list]:  # noqa: A001
    """Execute each Harbor task row end-to-end with harbor-rs + aflock + DeepSeek."""
    ids = list(batch.get("id", []))
    datas = list(batch.get("data", [""] * len(ids)))
    infos = list(batch.get("info", ["{}"] * len(ids)))
    if not ids:
        return {"id": [], "data": [], "info": []}

    model = str(ctx.inputs.get_config("model", "deepseek-v4.1-flash-1214-main") or "deepseek-v4.1-flash-1214-main")
    mode = str(ctx.inputs.get_config("mode", "cli") or "")
    agent_timeout_s = max(30, int(ctx.inputs.get_config("agent_timeout_s", 600) or 600))
    verifier_timeout_s = max(30, int(ctx.inputs.get_config("verifier_timeout_s", 300) or 300))
    container_memory_mb = max(0, int(ctx.inputs.get_config("container_memory_mb", 6144) or 0))
    container_cpus = float(str(ctx.inputs.get_config("container_cpus", "4.0") or "4.0"))
    keep_trajectory = bool(ctx.inputs.get_config("keep_trajectory", True))
    log_tail_chars = int(ctx.inputs.get_config("log_tail_chars", 8000) or 8000)
    bin_override = str(ctx.inputs.get_config("harbor_bin_override", "") or "")
    pull_retries = max(1, int(ctx.inputs.get_config("pull_retries", 8) or 8))
    pull_stagger_s = max(0.0, float(str(ctx.inputs.get_config("pull_stagger_s", "0") or "0")))
    reasoning_effort = str(ctx.inputs.get_config("reasoning_effort", "xhigh") or "").strip()
    solve_stagger_s = max(0.0, float(str(ctx.inputs.get_config("solve_stagger_s", "0") or "0")))
    max_agent_resumes = max(0, int(ctx.inputs.get_config("max_agent_resumes", 6) or 0))

    harbor_bin, harbor_version = _stage_harbor_bin(bin_override)
    out_infos: list[str] = []
    for i, row_id in enumerate(ids):
        meta = _run_one_real_task(
            str(row_id),
            datas[i],
            ctx,
            harbor_bin,
            harbor_version,
            model,
            mode,
            agent_timeout_s,
            verifier_timeout_s,
            container_memory_mb,
            container_cpus,
            keep_trajectory,
            log_tail_chars,
            pull_retries=pull_retries,
            pull_stagger_s=pull_stagger_s,
            reasoning_effort=reasoning_effort,
            solve_stagger_s=solve_stagger_s,
            max_agent_resumes=max_agent_resumes,
        )
        out_infos.append(_merge_info(infos[i], meta))
    return {"id": ids, "data": datas, "info": out_infos}
