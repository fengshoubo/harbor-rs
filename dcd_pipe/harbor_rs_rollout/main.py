"""DCD ``map`` pipe executing Harbor tasks with the native Rust ``harbor`` binary.

Supports:
- ``env=docker`` against a pod-local DinD sidecar (``DCD_PIPE_SANDBOX_HOST=tcp://127.0.0.1:2375``)
  or local Unix socket (``DOCKER_HOST`` / ``/var/run/docker.sock``).
- ``env=bwrap`` (Linux user-namespace sandbox).
- ``env=mock`` (in-process Rust mock sandbox for orchestrator/LLM stress tests).
- ``agent=oracle | nop | terminus-2`` (spawns a reusable pod-local ``harbor mock-llm``).
"""

from __future__ import annotations

import atexit
import hashlib
import json
import os
import re
import shutil
import socket
import stat
import subprocess
import tarfile
import tempfile
import threading
import time
import urllib.parse
import uuid
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path
from typing import Any
import urllib.request

from dcd_cli.pipe import PipeContext

PIPE_ROOT = Path(__file__).resolve().parent
BUNDLED_RUNTIME_TAR = PIPE_ROOT / "assets" / "harbor-runtime.tar.gz"
RUNTIME_DIR = Path("/tmp/harbor_rs_runtime")
_INIT_LOCK = threading.Lock()
_CACHED_HARBOR_BIN: Path | None = None
_CACHED_HARBOR_VERSION: str = ""
_LOADED_IMAGES: set[str] = set()
_IMAGE_LOAD_TIMES: dict[str, float] = {}
_BUILT_SANDBOX_IMAGES: dict[str, float] = {}
_MOCK_LLM_PROCS: dict[tuple[str, int, int, int], tuple[subprocess.Popen[bytes], int]] = {}

_SAFE_NAME_RE = re.compile(r"[^A-Za-z0-9_.-]+")


def _cleanup_mock_llm() -> None:
    for proc, _port in list(_MOCK_LLM_PROCS.values()):
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
    _MOCK_LLM_PROCS.clear()


atexit.register(_cleanup_mock_llm)


def _sanitize_name(raw: str, idx: int) -> str:
    cleaned = _SAFE_NAME_RE.sub("_", str(raw).strip()).strip("._-")
    if not cleaned:
        cleaned = f"task_{idx:06d}"
    # Guarantee uniqueness within a batch even if two IDs sanitize identically.
    suffix = hashlib.sha1(f"{idx}:{raw}".encode("utf-8")).hexdigest()[:6]
    return f"{cleaned[:60]}_{suffix}"


def _probe_ping(endpoint: str, timeout_s: float = 2.0) -> bool:
    try:
        st, _ = _docker_http_request(endpoint, "GET", "/_ping", timeout_s=timeout_s)
        return st == 200
    except Exception:  # noqa: BLE001
        return False


def _detect_docker_endpoint(ctx: PipeContext | None = None) -> str:
    candidates: list[str] = []
    for key in ("DOCKER_HOST", "DCD_PIPE_SANDBOX_HOST"):
        val = (os.environ.get(key) or "").strip()
        if val:
            candidates.append(val)
    if ctx is not None and getattr(ctx, "sandbox", None) is not None:
        for attr in ("host", "_host"):
            val = str(getattr(ctx.sandbox, attr, "") or "").strip()
            if val and val not in candidates:
                candidates.append(val)
    for fallback in ("tcp://127.0.0.1:2375", "unix:///var/run/docker.sock"):
        if fallback not in candidates:
            candidates.append(fallback)
    for cand in candidates:
        if _probe_ping(cand, timeout_s=1.5):
            return cand
    return candidates[0]


def _docker_diag(ctx: PipeContext | None) -> str:
    env_keys = sorted(k for k in os.environ if any(t in k.upper() for t in ("DOCKER", "SANDBOX", "DCD")))
    env_map = {k: os.environ.get(k, "") for k in env_keys if "TOKEN" not in k.upper() and "KEY" not in k.upper() and "SECRET" not in k.upper()}
    ports = []
    try:
        for line in Path("/proc/net/tcp").read_text().splitlines()[1:]:
            parts = line.split()
            if len(parts) > 3 and parts[3] == "0A":  # LISTEN
                ip_hex, port_hex = parts[1].split(":")
                ports.append(f"{int(port_hex, 16)}")
    except OSError:
        pass
    sb_host = getattr(getattr(ctx, "sandbox", None), "host", None) if ctx else None
    sb_granted = getattr(getattr(ctx, "sandbox", None), "granted", None) if ctx else None
    return f"env={env_map} listen_ports={sorted(set(ports))} ctx.sandbox={{granted:{sb_granted},host:{sb_host!r}}}"


def _connect_endpoint(endpoint: str, timeout_s: float = 5.0) -> tuple[socket.socket, str]:
    ep = endpoint.strip()
    if ep.startswith("unix://"):
        sock_path = ep[len("unix://"):]
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(timeout_s)
        s.connect(sock_path)
        return s, "docker"
    if ep.startswith("tcp://") or ep.startswith("http://"):
        addr = ep.split("://", 1)[1].rstrip("/")
        host, port_str = addr.rsplit(":", 1)
        s = socket.create_connection((host, int(port_str)), timeout=timeout_s)
        s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        s.settimeout(timeout_s)
        return s, addr
    raise ValueError(f"Unsupported Docker endpoint: {endpoint!r}")


def _docker_http_request(
    endpoint: str,
    method: str,
    path: str,
    *,
    body_path: Path | None = None,
    content_type: str | None = None,
    timeout_s: float = 60.0,
) -> tuple[int, bytes]:
    """Raw HTTP/1.1 client over Unix socket or TCP loopback (zero proxy interference)."""
    sock, host_hdr = _connect_endpoint(endpoint, timeout_s=timeout_s)
    try:
        content_len = body_path.stat().st_size if body_path is not None else 0
        headers = [
            f"{method} {path} HTTP/1.1",
            f"Host: {host_hdr}",
            "Connection: close",
        ]
        if content_type:
            headers.append(f"Content-Type: {content_type}")
        if body_path is not None or method in ("POST", "PUT"):
            headers.append(f"Content-Length: {content_len}")
        head = ("\r\n".join(headers) + "\r\n\r\n").encode("ascii")
        sock.sendall(head)
        if body_path is not None:
            with body_path.open("rb") as f:
                while True:
                    chunk = f.read(1 << 20)
                    if not chunk:
                        break
                    sock.sendall(chunk)

        buf = bytearray()
        while True:
            chunk = sock.recv(65536)
            if not chunk:
                break
            buf.extend(chunk)
        sep = buf.find(b"\r\n\r\n")
        if sep < 0:
            raise RuntimeError(f"Malformed HTTP response from {endpoint}: {bytes(buf[:120])!r}")
        raw_hdr = buf[:sep].decode("latin-1")
        status_line = raw_hdr.split("\r\n", 1)[0]
        status = int(status_line.split()[1])
        return status, bytes(buf[sep + 4:])
    finally:
        sock.close()


def _wait_for_docker(endpoint: str, ctx: PipeContext, timeout_s: float = 90.0) -> str:
    deadline = time.monotonic() + timeout_s
    last_err: Exception | None = None
    while time.monotonic() < deadline:
        for cand in dict.fromkeys([endpoint, "tcp://127.0.0.1:2375", "unix:///var/run/docker.sock"]):
            try:
                st, body = _docker_http_request(cand, "GET", "/_ping", timeout_s=3.0)
                if st == 200:
                    ctx.reporter.log(
                        f"[harbor_rs] Docker daemon ready at {cand} "
                        f"({body.decode(errors='ignore').strip()}) | {_docker_diag(ctx)}"
                    )
                    return cand
            except Exception as exc:  # noqa: BLE001
                last_err = exc
        ctx.lifecycle.heartbeat()
        time.sleep(0.5)
    raise RuntimeError(
        f"Docker daemon at {endpoint} did not become ready within {timeout_s}s: {last_err} | {_docker_diag(ctx)}"
    )


def _extract_bundled_runtime(ctx: PipeContext) -> None:
    if not BUNDLED_RUNTIME_TAR.is_file():
        return
    dst_bin = RUNTIME_DIR / "harbor"
    if dst_bin.is_file():
        return
    RUNTIME_DIR.mkdir(parents=True, exist_ok=True)
    t0 = time.monotonic()
    with tarfile.open(BUNDLED_RUNTIME_TAR, "r:gz") as tf:
        for member in tf.getmembers():
            # Reject absolute paths or parent escapes
            rel = Path(member.name)
            if rel.is_absolute() or ".." in rel.parts or not member.isfile():
                continue
            target = RUNTIME_DIR / rel.name
            tmp = RUNTIME_DIR / f"{rel.name}.{os.getpid()}.{uuid.uuid4().hex[:6]}.tmp"
            src = tf.extractfile(member)
            if src is None:
                continue
            with src, tmp.open("wb") as out:
                shutil.copyfileobj(src, out, length=1 << 20)
            if rel.name in ("harbor", "busybox"):
                tmp.chmod(0o755)
            else:
                tmp.chmod(0o644)
            tmp.replace(target)
    ctx.reporter.log(
        f"[harbor_rs] Extracted bundled runtime ({BUNDLED_RUNTIME_TAR.stat().st_size}B) "
        f"into {RUNTIME_DIR} in {time.monotonic() - t0:.2f}s"
    )


def _stage_harbor_binary(ctx: PipeContext, slot: str, override: str) -> tuple[Path, str]:
    global _CACHED_HARBOR_BIN, _CACHED_HARBOR_VERSION
    if override:
        p = Path(override)
        if not p.exists():
            raise FileNotFoundError(f"harbor_bin_override not found: {p}")
        out = subprocess.check_output([str(p), "--version"], text=True, timeout=10).strip()
        return p, out

    with _INIT_LOCK:
        if _CACHED_HARBOR_BIN is not None and _CACHED_HARBOR_BIN.exists():
            return _CACHED_HARBOR_BIN, _CACHED_HARBOR_VERSION

        RUNTIME_DIR.mkdir(parents=True, exist_ok=True)
        dst = RUNTIME_DIR / "harbor"
        t0 = time.monotonic()
        source_label = ""
        raw = ctx.io.get_raw_input(slot) if slot else None
        if raw is not None and raw.has_file("harbor"):
            tmp = RUNTIME_DIR / f"harbor.{os.getpid()}.{uuid.uuid4().hex[:6]}.tmp"
            raw.read_file("harbor", tmp)
            tmp.chmod(tmp.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
            tmp.replace(dst)
            source_label = f"raw_input:{slot}"
        elif BUNDLED_RUNTIME_TAR.is_file():
            _extract_bundled_runtime(ctx)
            source_label = "bundled:assets/harbor-runtime.tar.gz"
        else:
            raise FileNotFoundError(
                f"No harbor binary available (override empty, raw_input={slot!r} missing, "
                f"and {BUNDLED_RUNTIME_TAR} absent)"
            )
        dl_s = time.monotonic() - t0
        ver = subprocess.check_output([str(dst), "--version"], text=True, timeout=15).strip()
        _CACHED_HARBOR_BIN = dst
        _CACHED_HARBOR_VERSION = ver
        ctx.reporter.log(
            f"[harbor_rs] Staged {ver} ({dst.stat().st_size} bytes) from {source_label} in {dl_s:.2f}s"
        )
        return dst, ver


def _ensure_docker_image_loaded(
    ctx: PipeContext,
    endpoint: str,
    docker_image: str,
    image_tar: str,
    slot: str,
) -> float:
    key = f"{endpoint}|{docker_image}"
    with _INIT_LOCK:
        if key in _LOADED_IMAGES:
            return _IMAGE_LOAD_TIMES.get(key, 0.0)

        encoded = urllib.parse.quote(docker_image, safe="")
        st, _ = _docker_http_request(endpoint, "GET", f"/images/{encoded}/json", timeout_s=15.0)
        if st == 200:
            _LOADED_IMAGES.add(key)
            _IMAGE_LOAD_TIMES[key] = 0.0
            ctx.reporter.log(f"[harbor_rs] Image {docker_image} already present in {endpoint}")
            return 0.0

        if not image_tar:
            return 0.0

        RUNTIME_DIR.mkdir(parents=True, exist_ok=True)
        tar_path = RUNTIME_DIR / image_tar
        t0 = time.monotonic()
        if not tar_path.exists():
            raw = ctx.io.get_raw_input(slot) if slot else None
            if raw is not None and raw.has_file(image_tar):
                tmp_tar = RUNTIME_DIR / f"{image_tar}.{os.getpid()}.tmp"
                raw.read_file(image_tar, tmp_tar)
                tmp_tar.replace(tar_path)
            elif BUNDLED_RUNTIME_TAR.is_file():
                _extract_bundled_runtime(ctx)
        if not tar_path.exists():
            ctx.reporter.log(
                f"[harbor_rs] Tarball {image_tar} not found in raw input {slot!r} or bundle; "
                "harbor-rs will pull on demand"
            )
            return 0.0
        dl_s = time.monotonic() - t0

        t1 = time.monotonic()
        st, body = _docker_http_request(
            endpoint,
            "POST",
            "/images/load",
            body_path=tar_path,
            content_type="application/x-tar",
            timeout_s=180.0,
        )
        load_s = time.monotonic() - t1
        if st != 200:
            raise RuntimeError(f"POST /images/load failed (HTTP {st}): {body.decode(errors='replace')[:500]}")
        _LOADED_IMAGES.add(key)
        _IMAGE_LOAD_TIMES[key] = load_s
        ctx.reporter.log(
            f"[harbor_rs] Loaded {image_tar} ({tar_path.stat().st_size}B) into {endpoint} "
            f"(fetch={dl_s:.2f}s, load={load_s:.2f}s)"
        )
        return load_s


def _pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def _ensure_mock_llm(
    harbor_bin: Path,
    turns: int,
    latency_ms: int,
    payload_bytes: int,
    ctx: PipeContext,
) -> str:
    key = (str(harbor_bin), turns, latency_ms, payload_bytes)
    with _INIT_LOCK:
        existing = _MOCK_LLM_PROCS.get(key)
        if existing is not None:
            proc, port = existing
            if proc.poll() is None:
                return f"http://127.0.0.1:{port}/v1"

        port = _pick_free_port()
        cmd = [
            str(harbor_bin),
            "mock-llm",
            "--host",
            "127.0.0.1",
            "--port",
            str(port),
            "--turns",
            str(max(1, turns)),
            "--latency-ms",
            str(max(0, latency_ms)),
            "--payload-bytes",
            str(max(1, payload_bytes)),
        ]
        env = os.environ.copy()
        env["NO_PROXY"] = "127.0.0.1,localhost"
        env["no_proxy"] = "127.0.0.1,localhost"
        proc = subprocess.Popen(
            cmd,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            env=env,
        )
        deadline = time.monotonic() + 15.0
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                err = (proc.stderr.read() if proc.stderr else b"").decode(errors="replace")
                raise RuntimeError(f"harbor mock-llm exited early (rc={proc.returncode}): {err}")
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.5):
                    _MOCK_LLM_PROCS[key] = (proc, port)
                    ctx.reporter.log(
                        f"[harbor_rs] Started pod-local mock-llm on 127.0.0.1:{port} "
                        f"(turns={turns}, latency_ms={latency_ms}, payload_bytes={payload_bytes})"
                    )
                    return f"http://127.0.0.1:{port}/v1"
            except OSError:
                time.sleep(0.05)
        proc.kill()
        raise RuntimeError(f"harbor mock-llm failed to listen on 127.0.0.1:{port}")


def _parse_task_spec(row_id: str, row_data: Any, default_image: str, disable_internet: bool) -> dict[str, Any]:
    spec: dict[str, Any] = {}
    if isinstance(row_data, str):
        stripped = row_data.strip()
        if stripped.startswith("{"):
            try:
                parsed = json.loads(stripped)
                if isinstance(parsed, dict):
                    spec = parsed
            except json.JSONDecodeError:
                spec = {"instruction": stripped}
        else:
            spec = {"instruction": stripped}
    elif isinstance(row_data, dict):
        spec = row_data

    token = hashlib.sha256(str(row_id).encode("utf-8")).hexdigest()[:16]
    default_solve = (
        "#!/bin/sh\n"
        "set -eu\n"
        "mkdir -p /workspace /logs/verifier\n"
        f"printf '%s\\n' '{token}' > /workspace/answer.txt\n"
    )
    default_test = (
        "#!/bin/sh\n"
        "set -eu\n"
        "mkdir -p /logs/verifier\n"
        f"if [ -f /workspace/answer.txt ] && [ \"$(cat /workspace/answer.txt)\" = '{token}' ]; then\n"
        "  printf '1\\n' > /logs/verifier/reward.txt\n"
        "else\n"
        "  printf '0\\n' > /logs/verifier/reward.txt\n"
        "fi\n"
    )
    return {
        "instruction": spec.get("instruction") or f"Solve Harbor task {row_id} by writing {token} to /workspace/answer.txt.",
        "solve_sh": spec.get("solve_sh") or default_solve,
        "test_sh": spec.get("test_sh") or default_test,
        "docker_image": spec.get("docker_image") or default_image,
        "cpus": spec.get("cpus"),
        "memory_mb": spec.get("memory_mb"),
        "network_mode": "none" if disable_internet else spec.get("network_mode", "public"),
        "agent_timeout_sec": float(spec.get("agent_timeout_sec", 60.0)),
        "verifier_timeout_sec": float(spec.get("verifier_timeout_sec", 30.0)),
    }


def _write_task_dir(task_dir: Path, spec: dict[str, Any]) -> None:
    (task_dir / "solution").mkdir(parents=True, exist_ok=True)
    (task_dir / "tests").mkdir(parents=True, exist_ok=True)

    env_lines = [
        f'docker_image = "{spec["docker_image"]}"',
        f'network_mode = "{spec["network_mode"]}"',
    ]
    if spec.get("cpus"):
        env_lines.append(f'cpus = {float(spec["cpus"])}')
    if spec.get("memory_mb"):
        env_lines.append(f'memory_mb = {int(spec["memory_mb"])}')

    toml_text = "\n".join([
        'version = "1.0"',
        "",
        "[agent]",
        f'timeout_sec = {spec["agent_timeout_sec"]}',
        "",
        "[verifier]",
        f'timeout_sec = {spec["verifier_timeout_sec"]}',
        "",
        "[environment]",
        *env_lines,
        "",
    ])
    (task_dir / "task.toml").write_text(toml_text, encoding="utf-8")
    (task_dir / "instruction.md").write_text(str(spec["instruction"]) + "\n", encoding="utf-8")

    solve_path = task_dir / "solution" / "solve.sh"
    solve_path.write_text(str(spec["solve_sh"]), encoding="utf-8")
    solve_path.chmod(0o755)

    test_path = task_dir / "tests" / "test.sh"
    test_path.write_text(str(spec["test_sh"]), encoding="utf-8")
    test_path.chmod(0o755)


def _extract_reward(trial_json: dict[str, Any]) -> float | None:
    vr = trial_json.get("verifier_result") or {}
    rewards = vr.get("rewards") or {}
    if isinstance(rewards, dict):
        if "reward" in rewards and rewards["reward"] is not None:
            try:
                return float(rewards["reward"])
            except (TypeError, ValueError):
                pass
        for v in rewards.values():
            if isinstance(v, (int, float)):
                return float(v)
    return None


def _duration_ms(trial_json: dict[str, Any]) -> float | None:
    s = trial_json.get("started_at")
    e = trial_json.get("finished_at")
    if not s or not e:
        return None
    try:
        from datetime import datetime
        dt_s = datetime.fromisoformat(str(s).replace("Z", "+00:00"))
        dt_e = datetime.fromisoformat(str(e).replace("Z", "+00:00"))
        return round((dt_e - dt_s).total_seconds() * 1000.0, 2)
    except ValueError:
        return None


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


def _run_capability_probe(
    ctx: PipeContext,
    harbor_bin: Path,
    harbor_version: str,
    docker_image: str,
) -> dict[str, Any]:
    probe: dict[str, Any] = {
        "harbor_version": harbor_version,
        "pod_hostname": socket.gethostname(),
        "diag": _docker_diag(ctx),
    }

    # 1) Probe DCD_PIPE_SANDBOX_BROKER as Docker Engine HTTP-over-Unix-socket
    broker_path = (os.environ.get("DCD_PIPE_SANDBOX_BROKER") or "").strip()
    broker_info: dict[str, Any] = {"env_path": broker_path}
    if broker_path:
        bp = Path(broker_path)
        broker_info["exists"] = bp.exists()
        if bp.exists():
            ep = broker_path if broker_path.startswith("unix://") else f"unix://{broker_path}"
            try:
                st, body = _docker_http_request(ep, "GET", "/_ping", timeout_s=5.0)
                broker_info["ping_status"] = st
                broker_info["ping_body"] = body.decode(errors="replace")[:200]
            except Exception as exc:  # noqa: BLE001
                broker_info["ping_error"] = repr(exc)[:300]
            try:
                st_v, body_v = _docker_http_request(ep, "GET", "/version", timeout_s=5.0)
                broker_info["version_status"] = st_v
                broker_info["version_body"] = body_v.decode(errors="replace")[:300]
            except Exception as exc:  # noqa: BLE001
                broker_info["version_error"] = repr(exc)[:300]
    probe["broker_http"] = broker_info

    # 2) Probe ctx.sandbox.build() + ctx.sandbox.run() using bundled static busybox
    sb_info: dict[str, Any] = {}
    import inspect
    for mname in ("build", "run", "session", "pull", "workspace"):
        fn = getattr(ctx.sandbox, mname, None)
        if callable(fn):
            sb_info[f"sig_{mname}"] = str(inspect.signature(fn))
    busybox_path = RUNTIME_DIR / "busybox"
    sb_info["busybox_exists"] = busybox_path.is_file()
    try:
        t0 = time.monotonic()
        with ctx.sandbox.workspace(prefix="harbor-probe-") as ws:
            if busybox_path.is_file():
                (ws.path / "bin").mkdir(parents=True, exist_ok=True)
                (ws.path / "tmp").mkdir(parents=True, exist_ok=True)
                (ws.path / "workspace").mkdir(parents=True, exist_ok=True)
                (ws.path / "logs" / "verifier").mkdir(parents=True, exist_ok=True)
                shutil.copy2(busybox_path, ws.path / "bin" / "busybox")
                (ws.path / "bin" / "busybox").chmod(0o755)
                for app in ("sh", "ash", "mkdir", "cat", "echo", "sleep", "grep", "sha256sum", "chmod", "ls", "rm", "cp", "mv", "test", "[", "printf"):
                    link = ws.path / "bin" / app
                    if not link.exists() and not link.is_symlink():
                        link.symlink_to("busybox")
                (ws.path / "Dockerfile").write_text(
                    "FROM scratch\n"
                    "COPY bin/ /bin/\n"
                    "COPY tmp /tmp\n"
                    "COPY workspace /workspace\n"
                    "COPY logs /logs\n"
                    "ENV PATH=/bin:/usr/bin\n"
                    'CMD ["/bin/busybox", "sh", "-c", "sleep infinity"]\n',
                    encoding="utf-8",
                )
                tag = ctx.sandbox.build(ws.path, docker_image)
                sb_info["build_ok"] = True
                sb_info["build_tag"] = str(tag)
                sb_info["build_s"] = round(time.monotonic() - t0, 3)
                t1 = time.monotonic()
                res = ctx.sandbox.run(tag, ["sh", "-c", "echo SANDBOX_OK && ls /bin/sh"], network=False)
                sb_info["run_s"] = round(time.monotonic() - t1, 3)
                sb_info["run_exit_code"] = getattr(res, "exit_code", None)
                sb_info["run_stdout"] = (getattr(res, "stdout", "") or "")[:300]
                sb_info["run_stderr"] = (getattr(res, "stderr", "") or "")[:300]
            else:
                sb_info["build_ok"] = False
                sb_info["error"] = "bundled busybox missing"
    except Exception as exc:  # noqa: BLE001
        sb_info["error"] = f"{type(exc).__name__}: {str(exc)[:800]}"
    probe["ctx_sandbox"] = sb_info

    # 3) Probe bwrap directly + harbor --env mock
    bwrap_info: dict[str, Any] = {"which": shutil.which("bwrap")}
    if bwrap_info["which"]:
        try:
            bp = subprocess.run(
                ["bwrap", "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin", "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib64", "/lib64", "--unshare-all", "/bin/true"],
                capture_output=True, text=True, timeout=5,
            )
            bwrap_info["direct_rc"] = bp.returncode
            bwrap_info["direct_stderr"] = bp.stderr[:400]
        except Exception as exc:  # noqa: BLE001
            bwrap_info["direct_err"] = repr(exc)[:300]
    tmp_dir = Path(tempfile.mkdtemp(prefix="harbor_probe_"))
    try:
        tdir = tmp_dir / "tasks" / "probe_t0"
        spec = _parse_task_spec("probe_t0", "probe", docker_image, True)
        _write_task_dir(tdir, spec)
        for mode in ("mock",):
            jdir = tmp_dir / f"jobs_{mode}"
            jdir.mkdir(parents=True, exist_ok=True)
            t0 = time.monotonic()
            proc = subprocess.run(
                [
                    str(harbor_bin), "run",
                    "--path", str(tmp_dir / "tasks"),
                    "--env", mode,
                    "--agent", "oracle",
                    "--n-concurrent", "1",
                    "--jobs-dir", str(jdir),
                    "--job-name", f"p_{mode}",
                    "--quiet", "--json",
                ],
                capture_output=True, text=True, timeout=20,
            )
            wall_s = round(time.monotonic() - t0, 3)
            trial_res: dict[str, Any] = {}
            jp = jdir / f"p_{mode}"
            if jp.is_dir():
                for ent in jp.iterdir():
                    rf = ent / "result.json"
                    if rf.is_file():
                        tj = json.loads(rf.read_text(encoding="utf-8"))
                        trial_res = {
                            "reward": _extract_reward(tj),
                            "exception": tj.get("exception_info"),
                        }
                        break
            probe["harbor_mock"] = {
                "rc": proc.returncode,
                "wall_s": wall_s,
                "trial": trial_res,
                "stderr": proc.stderr[:300],
            }
    except Exception as exc:  # noqa: BLE001
        probe["cli_probe_error"] = f"{type(exc).__name__}: {str(exc)[:400]}"
    finally:
        shutil.rmtree(tmp_dir, ignore_errors=True)
    probe["bwrap"] = bwrap_info

    # 4) Read broker protocol hint from live sandbox module
    try:
        import dcd_cli.pipe.sandbox as sb_mod
        probe["sandbox_mod_path"] = sb_mod.__file__
        probe["sandbox_mod_dir"] = sorted(p.name for p in Path(sb_mod.__file__).parent.iterdir())
        for fn in ("broker.py", "client.py", "protocol.py"):
            fp = Path(sb_mod.__file__).parent / fn
            if fp.is_file():
                probe[f"src_{fn}_head"] = fp.read_text(encoding="utf-8", errors="replace")[:1500]
    except Exception:  # noqa: BLE001
        pass

    return probe


def _ensure_sandbox_image_built(ctx: PipeContext, docker_image: str) -> tuple[str, float]:
    """Build the minimal static BusyBox image once per worker pod via ctx.sandbox.build()."""
    with _INIT_LOCK:
        if docker_image in _BUILT_SANDBOX_IMAGES:
            return docker_image, _BUILT_SANDBOX_IMAGES[docker_image]

        busybox_path = RUNTIME_DIR / "busybox"
        if not busybox_path.is_file():
            _extract_bundled_runtime(ctx)
        if not busybox_path.is_file():
            raise FileNotFoundError(f"Bundled static busybox missing at {busybox_path}")

        t0 = time.monotonic()
        with ctx.sandbox.workspace(prefix="harbor-img-") as ws:
            (ws.path / "bin").mkdir(parents=True, exist_ok=True)
            (ws.path / "tmp").mkdir(parents=True, exist_ok=True)
            (ws.path / "workspace").mkdir(parents=True, exist_ok=True)
            (ws.path / "logs" / "verifier").mkdir(parents=True, exist_ok=True)
            shutil.copy2(busybox_path, ws.path / "bin" / "busybox")
            (ws.path / "bin" / "busybox").chmod(0o755)
            for app in (
                "sh", "ash", "mkdir", "cat", "echo", "sleep", "grep",
                "sha256sum", "chmod", "ls", "rm", "cp", "mv", "tr", "cut",
                "head", "tail", "wc", "seq", "printf", "test", "[", "expr",
                "env", "true", "false", "pwd",
            ):
                link = ws.path / "bin" / app
                if not link.exists() and not link.is_symlink():
                    link.symlink_to("busybox")
            (ws.path / "Dockerfile").write_text(
                "FROM scratch\n"
                "COPY bin/ /bin/\n"
                "COPY tmp /tmp\n"
                "COPY workspace /workspace\n"
                "COPY logs /logs\n"
                "ENV PATH=/bin:/usr/bin\n"
                'CMD ["/bin/busybox", "sh", "-c", "sleep infinity"]\n',
                encoding="utf-8",
            )
            tag = str(ctx.sandbox.build(ws.path, docker_image))
        build_s = time.monotonic() - t0
        _BUILT_SANDBOX_IMAGES[tag] = build_s
        _BUILT_SANDBOX_IMAGES[docker_image] = build_s
        ctx.reporter.log(f"[harbor_rs] Built sandbox image {tag} via ctx.sandbox.build() in {build_s:.3f}s")
        return tag, build_s


def _run_llm_turns_http(
    api_base: str,
    instruction: str,
    turns: int,
    stateful: bool,
) -> tuple[list[str], int, int, list[dict[str, Any]]]:
    """Drive real HTTP turns against pod-local harbor mock-llm (proxy-bypassed)."""
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    url = f"{api_base.rstrip('/')}/chat/completions"
    messages: list[dict[str, str]] = [{"role": "user", "content": instruction}]
    commands: list[str] = []
    prompt_tokens = 0
    comp_tokens = 0
    atif_steps: list[dict[str, Any]] = [
        {"step_id": 1, "source": "user", "message": instruction},
    ]
    prev_id: str | None = None
    for turn_idx in range(turns):
        payload: dict[str, Any] = {
            "model": "mock/terminus-2",
            "messages": [{"role": "user", "content": "continue"}] if (stateful and prev_id) else messages,
        }
        if stateful and prev_id:
            payload["previous_response_id"] = prev_id
        req = urllib.request.Request(
            url,
            data=json.dumps(payload).encode("utf-8"),
            headers={"Content-Type": "application/json", "Authorization": "Bearer mock-key"},
            method="POST",
        )
        with opener.open(req, timeout=30) as resp:
            body = json.loads(resp.read().decode("utf-8"))
        prev_id = body.get("id")
        usage = body.get("usage") or {}
        prompt_tokens += int(usage.get("prompt_tokens", 0))
        comp_tokens += int(usage.get("completion_tokens", 0))
        msg_content = ((body.get("choices") or [{}])[0].get("message") or {}).get("content", "")
        step_cmds: list[str] = []
        done = False
        try:
            parsed = json.loads(msg_content)
            for c in parsed.get("commands") or []:
                ks = str(c.get("keystrokes", "")).strip()
                if ks:
                    step_cmds.append(ks)
                    commands.append(ks)
            done = bool(parsed.get("task_complete", False))
        except json.JSONDecodeError:
            pass
        atif_steps.append({
            "step_id": len(atif_steps) + 1,
            "source": "agent",
            "model_name": "mock/terminus-2",
            "message": msg_content[:256],
            "metrics": {
                "prompt_tokens": int(usage.get("prompt_tokens", 0)),
                "completion_tokens": int(usage.get("completion_tokens", 0)),
            },
        })
        if not stateful:
            messages.append({"role": "assistant", "content": msg_content})
            if not done:
                messages.append({"role": "user", "content": "ok"})
        if done:
            break
    return commands, prompt_tokens, comp_tokens, atif_steps


def _exec_one_dcd_sandbox_task(
    ctx: PipeContext,
    image_tag: str,
    spec: dict[str, Any],
    agent_name: str,
    disable_internet: bool,
    api_base: str | None,
    turns: int,
    llm_stateful: bool,
    keep_trajectory: bool,
    container_memory_bytes: int | None,
    container_cpus: float | None,
) -> dict[str, Any]:
    t0 = time.monotonic()
    marker = uuid.uuid4().hex[:12]
    llm_cmds: list[str] = []
    prompt_tokens = 0
    comp_tokens = 0
    atif_steps: list[dict[str, Any]] = []
    try:
        if agent_name == "terminus-2" and api_base:
            llm_cmds, prompt_tokens, comp_tokens, atif_steps = _run_llm_turns_http(
                api_base, spec["instruction"], turns, llm_stateful
            )

        parts = [
            "set -u",
            "mkdir -p /workspace /logs/verifier /tmp/hb",
        ]
        if agent_name == "oracle":
            parts.append(f"cat <<'__HSOLVE_{marker}__' > /tmp/hb/solve.sh\n{spec['solve_sh']}\n__HSOLVE_{marker}__")
            parts.append("sh /tmp/hb/solve.sh")
        elif agent_name == "terminus-2" and llm_cmds:
            cmd_blob = "\n".join(llm_cmds)
            parts.append(f"cat <<'__HCMD_{marker}__' > /tmp/hb/agent_cmds.sh\n{cmd_blob}\n__HCMD_{marker}__")
            parts.append("sh /tmp/hb/agent_cmds.sh")

        parts.append(f"cat <<'__HTEST_{marker}__' > /tmp/hb/test.sh\n{spec['test_sh']}\n__HTEST_{marker}__")
        parts.append("sh /tmp/hb/test.sh")
        parts.append(f"printf '\\n__HARBOR_REWARD_{marker}__:'")
        parts.append("if [ -f /logs/verifier/reward.txt ]; then cat /logs/verifier/reward.txt; else echo MISSING; fi")
        script = "\n".join(parts)

        run_kwargs: dict[str, Any] = {
            "network": not disable_internet,
            "deadline_s": max(10.0, float(spec.get("agent_timeout_sec", 60.0)) + float(spec.get("verifier_timeout_sec", 30.0))),
            "lifecycle": ctx.lifecycle,
        }
        if container_memory_bytes is not None and container_memory_bytes > 0:
            run_kwargs["memory_bytes"] = container_memory_bytes
        if container_cpus is not None and container_cpus > 0:
            run_kwargs["cpus"] = container_cpus

        res = ctx.sandbox.run(
            image_tag,
            ["sh", "-c", script],
            **run_kwargs,
        )
        stdout = str(getattr(res, "stdout", "") or "")
        stderr = str(getattr(res, "stderr", "") or "")
        rc = getattr(res, "returncode", getattr(res, "exit_code", 0))
        reward: float | None = None
        delim = f"__HARBOR_REWARD_{marker}__:"
        if delim in stdout:
            tail = stdout.split(delim, 1)[1].strip().splitlines()[0].strip()
            try:
                reward = float(tail)
            except ValueError:
                reward = None
        dur_ms = round((time.monotonic() - t0) * 1000.0, 2)
        out: dict[str, Any] = {
            "reward": reward,
            "status": "ok" if reward is not None else "error",
            "exception_type": None if reward is not None else f"SandboxExit{rc}",
            "exception_message": None if reward is not None else (stderr or stdout)[-400:],
            "duration_ms": dur_ms,
            "atif_steps": len(atif_steps),
            "llm_turns_completed": max(0, len(atif_steps) - 1),
            "n_input_tokens": prompt_tokens if agent_name == "terminus-2" else None,
            "n_output_tokens": comp_tokens if agent_name == "terminus-2" else None,
            "sandbox_rc": rc,
        }
        if keep_trajectory and atif_steps:
            out["trajectory"] = {
                "schema_version": "ATIF-v2.0",
                "session_id": marker,
                "agent": {"name": agent_name, "version": "0.31.0"},
                "steps": atif_steps,
            }
        return out
    except Exception as exc:  # noqa: BLE001
        return {
            "reward": None,
            "status": "error",
            "exception_type": type(exc).__name__,
            "exception_message": str(exc)[:500],
            "duration_ms": round((time.monotonic() - t0) * 1000.0, 2),
            "atif_steps": len(atif_steps),
        }


def _run_dcd_sandbox_batch(
    ids: list[Any],
    datas: list[Any],
    infos: list[Any],
    ctx: PipeContext,
    harbor_bin: Path,
    harbor_version: str,
    docker_image: str,
    agent_name: str,
    n_concurrent: int,
    turns: int,
    llm_stateful: bool,
    mock_latency_ms: int,
    payload_bytes: int,
    disable_internet: bool,
    keep_trajectory: bool,
    container_memory_bytes: int | None,
    container_cpus: float | None,
    batch_t0: float,
    pod_hostname: str,
) -> dict[str, list]:
    n = len(ids)
    image_tag, build_s = _ensure_sandbox_image_built(ctx, docker_image)
    api_base: str | None = None
    if agent_name == "terminus-2":
        api_base = _ensure_mock_llm(harbor_bin, turns, mock_latency_ms, payload_bytes, ctx)

    specs = [_parse_task_spec(str(ids[i]), datas[i], image_tag, disable_internet) for i in range(n)]
    results_by_idx: dict[int, dict[str, Any]] = {}
    exec_t0 = time.monotonic()
    max_workers = min(max(1, n_concurrent), max(1, n))
    with ThreadPoolExecutor(max_workers=max_workers) as pool:
        futs = {
            pool.submit(
                _exec_one_dcd_sandbox_task,
                ctx, image_tag, specs[i], agent_name, disable_internet,
                api_base, turns, llm_stateful, keep_trajectory,
                container_memory_bytes, container_cpus,
            ): i
            for i in range(n)
        }
        done_cnt = 0
        for fut in as_completed(futs):
            idx = futs[fut]
            results_by_idx[idx] = fut.result()
            done_cnt += 1
            if done_cnt % 8 == 0 or done_cnt == n:
                ctx.lifecycle.heartbeat()

    exec_wall_s = time.monotonic() - exec_t0
    batch_wall_s = time.monotonic() - batch_t0
    exec_tps = round(n / max(exec_wall_s, 1e-6), 2)
    batch_tps = round(n / max(batch_wall_s, 1e-6), 2)
    ok_cnt = sum(1 for r in results_by_idx.values() if r["status"] == "ok")
    pass_cnt = sum(1 for r in results_by_idx.values() if (r.get("reward") or 0.0) >= 1.0)
    ctx.reporter.log(
        f"[harbor_rs] w={ctx.job.worker_index}/{ctx.job.num_workers} host={pod_hostname} "
        f"env=dcd-sandbox agent={agent_name} n={n} conc={max_workers} ok={ok_cnt} pass={pass_cnt} "
        f"build={build_s:.3f}s exec={exec_wall_s:.3f}s ({exec_tps} tps) batch={batch_wall_s:.3f}s ({batch_tps} tps)"
    )

    out_infos: list[str] = []
    for i in range(n):
        meta = {
            **results_by_idx[i],
            "env": "dcd-sandbox",
            "agent": agent_name,
            "turns": turns if agent_name == "terminus-2" else 0,
            "llm_stateful": llm_stateful if agent_name == "terminus-2" else False,
            "n_concurrent": max_workers,
            "harbor_version": harbor_version,
            "docker_endpoint": os.environ.get("DCD_PIPE_SANDBOX_BROKER", "ctx.sandbox"),
            "docker_load_s": round(build_s, 3),
            "worker_index": ctx.job.worker_index,
            "num_workers": ctx.job.num_workers,
            "pod_hostname": pod_hostname,
            "batch_size": n,
            "harbor_wall_s": round(exec_wall_s, 4),
            "harbor_throughput_tps": exec_tps,
            "batch_wall_s": round(batch_wall_s, 4),
            "batch_throughput_tps": batch_tps,
            "harbor_exit_code": 0,
        }
        out_infos.append(_merge_info(infos[i], meta))
    return {"id": ids, "data": datas, "info": out_infos}


def map(batch: dict[str, list], ctx: PipeContext) -> dict[str, list]:  # noqa: A001
    """Execute a batch of Harbor task rows via ``harbor-rs``."""
    ids = list(batch.get("id", []))
    datas = list(batch.get("data", [""] * len(ids)))
    infos = list(batch.get("info", ["{}"] * len(ids)))
    n = len(ids)
    if n == 0:
        return {"id": [], "data": [], "info": []}

    env_mode = str(ctx.inputs.get_config("env", "docker"))
    agent_name = str(ctx.inputs.get_config("agent", "oracle"))
    n_concurrent = max(1, int(ctx.inputs.get_config("n_concurrent", 16)))
    docker_image = str(ctx.inputs.get_config("docker_image", "harbor-bench:alpine"))
    docker_image_tar = str(ctx.inputs.get_config("docker_image_tar", "harbor-bench-alpine.tar"))
    turns = max(1, int(ctx.inputs.get_config("turns", 5)))
    llm_http2 = bool(ctx.inputs.get_config("llm_http2", True))
    llm_stateful = bool(ctx.inputs.get_config("llm_stateful", False))
    mock_latency_ms = max(0, int(ctx.inputs.get_config("mock_latency_ms", 0)))
    payload_bytes = max(1, int(ctx.inputs.get_config("payload_bytes", 256)))
    disable_internet = bool(ctx.inputs.get_config("disable_internet", True))
    keep_trajectory = bool(ctx.inputs.get_config("keep_trajectory", False))
    raw_slot = str(ctx.inputs.get_config("raw_input_slot", "") or "")
    bin_override = str(ctx.inputs.get_config("harbor_bin_override", "") or "")

    batch_t0 = time.monotonic()
    pod_hostname = socket.gethostname()
    harbor_bin, harbor_version = _stage_harbor_binary(ctx, raw_slot, bin_override)

    if env_mode == "probe":
        probe_data = _run_capability_probe(ctx, harbor_bin, harbor_version, docker_image)
        ctx.reporter.log(f"[harbor_rs] PROBE={json.dumps(probe_data)}")
        out_infos = []
        for i in range(n):
            meta = {
                "reward": 1.0,
                "status": "ok",
                "env": "probe",
                "worker_index": ctx.job.worker_index,
                "num_workers": ctx.job.num_workers,
                "pod_hostname": pod_hostname,
                "batch_size": n,
                **({"probe": probe_data} if i == 0 else {}),
            }
            out_infos.append(_merge_info(infos[i], meta))
        return {"id": ids, "data": datas, "info": out_infos}

    if env_mode == "dcd-sandbox":
        mem_mb = int(ctx.inputs.get_config("container_memory_mb", 64) or 0)
        cpus_raw = str(ctx.inputs.get_config("container_cpus", "0.25") or "").strip()
        c_mem = mem_mb * 1024 * 1024 if mem_mb > 0 else None
        c_cpus = float(cpus_raw) if cpus_raw else None
        return _run_dcd_sandbox_batch(
            ids, datas, infos, ctx, harbor_bin, harbor_version,
            docker_image, agent_name, n_concurrent, turns, llm_stateful,
            mock_latency_ms, payload_bytes, disable_internet, keep_trajectory,
            c_mem, c_cpus, batch_t0, pod_hostname,
        )

    docker_endpoint = ""
    docker_load_s = 0.0
    if env_mode == "docker":
        docker_endpoint = _detect_docker_endpoint(ctx)
        docker_endpoint = _wait_for_docker(docker_endpoint, ctx)
        docker_load_s = _ensure_docker_image_loaded(
            ctx, docker_endpoint, docker_image, docker_image_tar, raw_slot
        )

    api_base: str | None = None
    if agent_name == "terminus-2":
        api_base = _ensure_mock_llm(harbor_bin, turns, mock_latency_ms, payload_bytes, ctx)

    work_dir = Path(tempfile.mkdtemp(prefix=f"harbor_batch_{os.getpid()}_"))
    tasks_dir = work_dir / "tasks"
    jobs_dir = work_dir / "jobs"
    job_name = f"dcd_w{ctx.job.worker_index}_{uuid.uuid4().hex[:8]}"
    tasks_dir.mkdir(parents=True, exist_ok=True)
    jobs_dir.mkdir(parents=True, exist_ok=True)

    task_name_to_idx: dict[str, int] = {}
    try:
        for i in range(n):
            tname = _sanitize_name(str(ids[i]), i)
            task_name_to_idx[tname] = i
            spec = _parse_task_spec(str(ids[i]), datas[i], docker_image, disable_internet)
            _write_task_dir(tasks_dir / tname, spec)

        cmd = [
            str(harbor_bin),
            "run",
            "--path",
            str(tasks_dir),
            "--env",
            env_mode,
            "--agent",
            agent_name,
            "--n-concurrent",
            str(min(n_concurrent, max(1, n))),
            "--jobs-dir",
            str(jobs_dir),
            "--job-name",
            job_name,
            "--shared-network",
            "bridge",
            "--quiet",
            "--json",
        ]
        if agent_name == "terminus-2" and api_base:
            cmd.extend([
                "--model",
                "mock/terminus-2",
                "--api-base",
                api_base,
                "--max-episodes",
                str(turns),
            ])
            if llm_http2:
                cmd.append("--llm-http2")
            if llm_stateful:
                cmd.append("--llm-stateful")

        sub_env = os.environ.copy()
        sub_env["NO_PROXY"] = "127.0.0.1,localhost"
        sub_env["no_proxy"] = "127.0.0.1,localhost"
        if env_mode == "docker" and docker_endpoint:
            sub_env["DOCKER_HOST"] = docker_endpoint
            sub_env["DCD_PIPE_SANDBOX_HOST"] = docker_endpoint

        stdout_file = work_dir / "harbor_stdout.json"
        stderr_file = work_dir / "harbor_stderr.log"
        harbor_t0 = time.monotonic()
        with stdout_file.open("wb") as out_f, stderr_file.open("wb") as err_f:
            proc = subprocess.Popen(cmd, stdout=out_f, stderr=err_f, env=sub_env)
            while proc.poll() is None:
                ctx.lifecycle.heartbeat()
                if ctx.lifecycle.is_cancelled():
                    proc.terminate()
                    break
                time.sleep(0.25)
        harbor_wall_s = time.monotonic() - harbor_t0
        rc = proc.returncode if proc.returncode is not None else -1
        stderr_text = stderr_file.read_text(encoding="utf-8", errors="replace").strip()

        results_by_idx: dict[int, dict[str, Any]] = {}
        job_dir = jobs_dir / job_name
        if job_dir.is_dir():
            for entry in job_dir.iterdir():
                if not entry.is_dir():
                    continue
                res_file = entry / "result.json"
                if not res_file.is_file():
                    continue
                try:
                    tj = json.loads(res_file.read_text(encoding="utf-8"))
                except Exception:  # noqa: BLE001
                    continue
                tname = str(tj.get("task_name", ""))
                idx = task_name_to_idx.get(tname)
                if idx is None:
                    continue
                ar = tj.get("agent_result") or {}
                exc = tj.get("exception_info")
                traj_path = entry / "agent" / "trajectory.json"
                atif_steps = 0
                traj_obj = None
                if traj_path.is_file():
                    try:
                        traj_loaded = json.loads(traj_path.read_text(encoding="utf-8"))
                        if isinstance(traj_loaded, dict):
                            steps = traj_loaded.get("steps")
                            atif_steps = len(steps) if isinstance(steps, list) else 0
                            if keep_trajectory:
                                traj_obj = traj_loaded
                    except Exception:  # noqa: BLE001
                        pass
                results_by_idx[idx] = {
                    "reward": _extract_reward(tj),
                    "status": "error" if exc else "ok",
                    "exception_type": exc.get("exception_type") if isinstance(exc, dict) else None,
                    "exception_message": str(exc.get("exception_message", ""))[:500] if isinstance(exc, dict) else None,
                    "duration_ms": _duration_ms(tj),
                    "atif_steps": atif_steps,
                    "n_input_tokens": ar.get("n_input_tokens"),
                    "n_output_tokens": ar.get("n_output_tokens"),
                    "trial_name": tj.get("trial_name"),
                    **({"trajectory": traj_obj} if traj_obj is not None else {}),
                }

        batch_wall_s = time.monotonic() - batch_t0
        batch_tps = round(n / max(batch_wall_s, 1e-6), 2)
        harbor_tps = round(n / max(harbor_wall_s, 1e-6), 2)
        ok_count = sum(1 for r in results_by_idx.values() if r["status"] == "ok")
        pass_count = sum(1 for r in results_by_idx.values() if (r.get("reward") or 0.0) >= 1.0)
        ctx.reporter.log(
            f"[harbor_rs] w={ctx.job.worker_index}/{ctx.job.num_workers} host={pod_hostname} "
            f"env={env_mode} agent={agent_name} n={n} conc={n_concurrent} rc={rc} "
            f"ok={ok_count} pass={pass_count} harbor={harbor_wall_s:.3f}s ({harbor_tps} tps) "
            f"batch={batch_wall_s:.3f}s ({batch_tps} tps)"
        )

        out_infos: list[str] = []
        for i in range(n):
            row_res = results_by_idx.get(i)
            if row_res is None:
                row_res = {
                    "reward": None,
                    "status": "missing_result",
                    "exception_type": f"HarborExitCode{rc}",
                    "exception_message": stderr_text[:500] or "trial result.json not produced",
                    "duration_ms": None,
                    "atif_steps": 0,
                }
            meta = {
                **row_res,
                "env": env_mode,
                "agent": agent_name,
                "turns": turns if agent_name == "terminus-2" else 0,
                "llm_stateful": llm_stateful if agent_name == "terminus-2" else False,
                "n_concurrent": n_concurrent,
                "harbor_version": harbor_version,
                "docker_endpoint": docker_endpoint,
                "docker_load_s": round(docker_load_s, 3),
                "worker_index": ctx.job.worker_index,
                "num_workers": ctx.job.num_workers,
                "pod_hostname": pod_hostname,
                "batch_size": n,
                "harbor_wall_s": round(harbor_wall_s, 4),
                "harbor_throughput_tps": harbor_tps,
                "batch_wall_s": round(batch_wall_s, 4),
                "batch_throughput_tps": batch_tps,
                "harbor_exit_code": rc,
            }
            out_infos.append(_merge_info(infos[i], meta))

        return {"id": ids, "data": datas, "info": out_infos}
    finally:
        shutil.rmtree(work_dir, ignore_errors=True)
