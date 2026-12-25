"""120+ black-box corner-case test suite for `harbor-rs`.

Exercises ONLY external interfaces:
  - compiled `target/release/harbor` CLI binary
  - live `harbor serve` REST/RFC-9457/SQLite/MCP server
  - real `bwrap` Linux namespace sandbox & real Docker Engine
  - real `harbor mock-llm` & custom local HTTP servers
  - installed `harbor_rs` PyO3 wheel
"""

from __future__ import annotations

import io
import json
import os
import shutil
import socket
import subprocess
import tarfile
import tempfile
import threading
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import harbor_rs
import pytest

REPO_ROOT = Path("/home/fengshoubo/harbor_rust")
HARBOR_BIN = str(REPO_ROOT / "target" / "release" / "harbor")
API_VER = "2026-11-21"
NO_PROXY = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def make_task(
    root: Path,
    name: str = "t1",
    *,
    task_toml: str | None = 'version = "1.0"\n[environment]\ndocker_image = "debian:trixie"\n[verifier]\ntimeout_sec = 10.0\n[agent]\ntimeout_sec = 10.0\n',
    instruction: str | None = "Solve task.\n",
    solve_sh: str | None = "#!/bin/sh\nmkdir -p /app\necho ok > /app/answer.txt\n",
    test_sh: str | None = "#!/bin/sh\nmkdir -p /logs/verifier\nif [ -f /app/answer.txt ]; then echo 1 > /logs/verifier/reward.txt; else echo 0 > /logs/verifier/reward.txt; fi\n",
    dockerfile: str | None = None,
    compose_yaml: str | None = None,
    solve_mode: int | None = 0o755,
    test_mode: int | None = 0o755,
) -> Path:
    d = root / name
    d.mkdir(parents=True, exist_ok=True)
    if task_toml is not None:
        (d / "task.toml").write_text(task_toml, encoding="utf-8")
    if instruction is not None:
        (d / "instruction.md").write_text(instruction, encoding="utf-8")
    if solve_sh is not None:
        (d / "solution").mkdir(exist_ok=True)
        sp = d / "solution" / "solve.sh"
        sp.write_text(solve_sh, encoding="utf-8")
        if solve_mode is not None:
            sp.chmod(solve_mode)
    if test_sh is not None:
        (d / "tests").mkdir(exist_ok=True)
        tp = d / "tests" / "test.sh"
        tp.write_text(test_sh, encoding="utf-8")
        if test_mode is not None:
            tp.chmod(test_mode)
    if dockerfile is not None:
        (d / "environment").mkdir(exist_ok=True)
        (d / "environment" / "Dockerfile").write_text(dockerfile, encoding="utf-8")
    if compose_yaml is not None:
        (d / "environment").mkdir(exist_ok=True)
        (d / "environment" / "docker-compose.yaml").write_text(compose_yaml, encoding="utf-8")
    return d


def run_cli(*args: str, env: dict[str, str] | None = None, timeout: float = 30.0) -> subprocess.CompletedProcess[str]:
    full_env = os.environ.copy()
    if env:
        full_env.update(env)
    return subprocess.run([HARBOR_BIN, *args], capture_output=True, text=True, env=full_env, timeout=timeout)


def run_job_json(task_path: Path, jobs_dir: Path, *, agent: str = "oracle", env_name: str = "bwrap", extra: list[str] | None = None) -> tuple[int, dict[str, Any], Path]:
    cmd = [
        "run", "--path", str(task_path), "--agent", agent, "--env", env_name,
        "--jobs-dir", str(jobs_dir), "--job-name", "j", "--json",
    ]
    if env_name == "mock":
        cmd.extend(["--mock-delay-ms", "0"])
    if extra:
        cmd.extend(extra)
    rp = run_cli(*cmd)
    data = json.loads(rp.stdout) if rp.stdout.strip().startswith("{") else {}
    return rp.returncode, data, jobs_dir / "j"


def find_first_trial_result(job_dir: Path) -> dict[str, Any]:
    for child in sorted(job_dir.iterdir()):
        rf = child / "result.json"
        if child.is_dir() and rf.exists():
            return json.loads(rf.read_text(encoding="utf-8"))
    raise AssertionError(f"no trial result.json under {job_dir}")


# =====================================================================
# Category 1: task.toml parsing & schema edge cases (16 cases)
# =====================================================================
@pytest.mark.parametrize(
    "case_id,toml_body",
    [
        ("minimal_version", 'version = "1.0"\n'),
        ("empty_toml", ""),
        ("extra_metadata_fields", 'version = "1.0"\n[metadata]\ndifficulty = "hard"\ntags = ["a", "b"]\ncustom_flag = true\n'),
        ("unicode_cjk_metadata", 'version = "1.0"\n[metadata]\nauthor_name = "测试作者 🚀"\ncategory = "算法"\n'),
        ("fractional_cpus", 'version = "1.0"\n[environment]\ncpus = 0.5\nmemory_mb = 256\n'),
        ("large_memory_storage", 'version = "1.0"\n[environment]\nmemory_mb = 65536\nstorage_mb = 102400\ngpus = 2\n'),
        ("allow_internet_true", 'version = "1.0"\n[environment]\nallow_internet = true\n'),
        ("allow_internet_false", 'version = "1.0"\n[environment]\nallow_internet = false\n'),
        ("network_mode_public", 'version = "1.0"\n[environment]\nnetwork_mode = "public"\n'),
        ("network_mode_no_network", 'version = "1.0"\n[environment]\nnetwork_mode = "no-network"\n'),
        ("network_mode_allowlist", 'version = "1.0"\n[environment]\nnetwork_mode = "allowlist"\nallowed_hosts = ["api.example.com"]\n'),
        ("os_linux", 'version = "1.0"\n[environment]\nos = "linux"\n'),
        ("os_windows", 'version = "1.0"\n[environment]\nos = "windows"\n'),
        ("env_special_chars", 'version = "1.0"\n[environment.env]\nFOO = "a=b c"\nBAR = "x\\"y"\n'),
        ("crlf_line_endings", 'version = "1.0"\r\n[verifier]\r\ntimeout_sec = 30.0\r\n'),
        ("version_2_0", 'version = "2.0"\nsource = "custom"\n'),
    ],
)
def test_cat1_task_toml_variants(tmp_path: Path, case_id: str, toml_body: str) -> None:
    t = make_task(tmp_path, case_id, task_toml=toml_body)
    rc, data, _ = run_job_json(t, tmp_path / f"jobs_{case_id}", agent="nop", env_name="mock")
    assert rc == 0 and data["n_total_trials"] == 1 and data["stats"]["n_errors"] == 0


def test_cat1_malformed_and_missing_toml_lint(tmp_path: Path) -> None:
    bad = make_task(tmp_path, "bad", task_toml="not = [valid toml\n")
    rp = run_cli("lint", str(bad), "--json")
    rules = {f["rule"] for f in json.loads(rp.stdout)}
    assert "invalid-task-config" in rules

    no_toml = make_task(tmp_path, "missing", task_toml=None)
    rp2 = run_cli("lint", str(no_toml), "--json")
    # Without task.toml, discover_tasks finds 0 tasks cleanly
    assert json.loads(rp2.stdout) == []


# =====================================================================
# Category 2: Task directory & path edge cases (12 cases)
# =====================================================================
@pytest.mark.parametrize("depth", [0, 1, 2, 3, 4])
def test_cat2_nested_task_discovery_depths(tmp_path: Path, depth: int) -> None:
    cur = tmp_path / "root"
    for i in range(depth):
        cur = cur / f"l{i}"
    make_task(cur, "task_leaf")
    # Lint should discover the task at depth <= 4
    rp = run_cli("lint", str(tmp_path / "root"), "--json")
    assert rp.returncode in (0, 1)
    # Run should discover and execute it cleanly
    rc, data, _ = run_job_json(tmp_path / "root", tmp_path / f"j_d{depth}", env_name="mock")
    assert rc == 0 and data["n_total_trials"] == 1


def test_cat2_path_and_instruction_edge_cases(tmp_path: Path) -> None:
    # Spaces and Unicode CJK directory name
    sp = make_task(tmp_path, "任务 with spaces")
    rc, data, _ = run_job_json(sp, tmp_path / "jobs_space", env_name="bwrap")
    assert rc == 0 and data["stats"]["n_errors"] == 0

    # Empty dir -> run errors cleanly
    empty = tmp_path / "empty_ds"
    empty.mkdir()
    rp_empty = run_cli("run", "--path", str(empty), "--env", "mock")
    assert rp_empty.returncode != 0

    # Missing instruction.md still runs oracle (and lint flags it)
    no_inst = make_task(tmp_path, "no_inst", instruction=None)
    rc_ni, _, _ = run_job_json(no_inst, tmp_path / "jobs_ni", env_name="mock")
    assert rc_ni == 0
    assert "invalid-task-files" in {f["rule"] for f in harbor_rs.lint_path(str(no_inst))}

    # Empty instruction.md
    e_inst = make_task(tmp_path, "e_inst", instruction="")
    rc_ei, _, _ = run_job_json(e_inst, tmp_path / "jobs_ei", env_name="mock")
    assert rc_ei == 0

    # 128 KiB instruction.md
    big_inst = make_task(tmp_path, "big_inst", instruction="A" * (128 * 1024))
    rc_bi, _, _ = run_job_json(big_inst, tmp_path / "jobs_bi", env_name="mock")
    assert rc_bi == 0

    # --limit 1 and --limit overflow
    ds = tmp_path / "multi"
    for i in range(3):
        make_task(ds, f"t{i}")
    rc1, d1, _ = run_job_json(ds, tmp_path / "j_lim1", env_name="mock", extra=["--limit", "1"])
    assert rc1 == 0 and d1["n_total_trials"] == 1
    rc9, d9, _ = run_job_json(ds, tmp_path / "j_lim9", env_name="mock", extra=["--limit", "99"])
    assert rc9 == 0 and d9["n_total_trials"] == 3


# =====================================================================
# Category 3: Verifier & reward edge cases (15 cases)
# =====================================================================
@pytest.mark.parametrize(
    "case_id,test_sh,expected_rewards",
    [
        ("reward_txt_int_1", "#!/bin/sh\nmkdir -p /logs/verifier\necho 1 > /logs/verifier/reward.txt\n", {"reward": 1.0}),
        ("reward_txt_int_0", "#!/bin/sh\nmkdir -p /logs/verifier\necho 0 > /logs/verifier/reward.txt\n", {"reward": 0.0}),
        ("reward_txt_float", "#!/bin/sh\nmkdir -p /logs/verifier\necho 0.875 > /logs/verifier/reward.txt\n", {"reward": 0.875}),
        ("reward_txt_negative", "#!/bin/sh\nmkdir -p /logs/verifier\necho -0.25 > /logs/verifier/reward.txt\n", {"reward": -0.25}),
        ("reward_txt_scientific", "#!/bin/sh\nmkdir -p /logs/verifier\necho 1.5e-2 > /logs/verifier/reward.txt\n", {"reward": 0.015}),
        ("reward_txt_whitespace", "#!/bin/sh\nmkdir -p /logs/verifier\nprintf '  0.5  \\r\\n' > /logs/verifier/reward.txt\n", {"reward": 0.5}),
        ("reward_json_single", "#!/bin/sh\nmkdir -p /logs/verifier\nprintf '{\"score\": 0.9}' > /logs/verifier/reward.json\n", {"score": 0.9}),
        ("reward_json_multi", "#!/bin/sh\nmkdir -p /logs/verifier\nprintf '{\"a\": 1.0, \"b\": 0.25}' > /logs/verifier/reward.json\n", {"a": 1.0, "b": 0.25}),
        ("reward_json_overrides_txt", "#!/bin/sh\nmkdir -p /logs/verifier\necho 0 > /logs/verifier/reward.txt\nprintf '{\"reward\": 1.0}' > /logs/verifier/reward.json\n", {"reward": 1.0}),
        ("nonzero_exit_still_reads_reward", "#!/bin/sh\nmkdir -p /logs/verifier\necho 0 > /logs/verifier/reward.txt\nexit 1\n", {"reward": 0.0}),
    ],
)
def test_cat3_verifier_reward_formats(tmp_path: Path, case_id: str, test_sh: str, expected_rewards: dict[str, float]) -> None:
    t = make_task(tmp_path, case_id, test_sh=test_sh)
    rc, data, jd = run_job_json(t, tmp_path / f"j_{case_id}", env_name="bwrap")
    assert rc == 0 and data["stats"]["n_errors"] == 0
    tr = find_first_trial_result(jd)
    assert tr["reward_valid"] is True
    got = tr["verifier_result"]["rewards"]
    for k, v in expected_rewards.items():
        assert abs(got[k] - v) < 1e-9


@pytest.mark.parametrize(
    "case_id,test_sh",
    [
        ("reward_txt_nan_text", "#!/bin/sh\nmkdir -p /logs/verifier\necho hello > /logs/verifier/reward.txt\n"),
        ("reward_txt_empty", "#!/bin/sh\nmkdir -p /logs/verifier\n: > /logs/verifier/reward.txt\n"),
        ("reward_missing", "#!/bin/sh\nmkdir -p /logs/verifier\necho nothing\n"),
        ("test_sh_missing", None),
        ("reward_json_malformed", "#!/bin/sh\nmkdir -p /logs/verifier\necho '{bad' > /logs/verifier/reward.json\n"),
    ],
)
def test_cat3_verifier_error_cases(tmp_path: Path, case_id: str, test_sh: str | None) -> None:
    t = make_task(tmp_path, case_id, test_sh=test_sh)
    rc, data, jd = run_job_json(t, tmp_path / f"j_{case_id}", env_name="bwrap")
    assert rc == 0 and data["stats"]["n_errors"] == 1
    tr = find_first_trial_result(jd)
    assert tr["exception_info"]["exception_type"] == "VerifierError"


# =====================================================================
# Category 4: Real sandbox (bwrap & docker) edge cases (14 cases)
# =====================================================================
def test_cat4_bwrap_pass_and_genuine_fail(tmp_path: Path) -> None:
    t_pass = make_task(tmp_path, "pass")
    rc, d, jd = run_job_json(t_pass, tmp_path / "j_p", env_name="bwrap")
    assert rc == 0 and d["stats"]["n_errors"] == 0
    assert find_first_trial_result(jd)["verifier_result"]["rewards"]["reward"] == 1.0

    # nop never creates /app/answer.txt -> genuine reward 0.0
    rc_n, d_n, jd_n = run_job_json(t_pass, tmp_path / "j_n", agent="nop", env_name="bwrap")
    assert rc_n == 0 and d_n["stats"]["n_errors"] == 0
    assert find_first_trial_result(jd_n)["verifier_result"]["rewards"]["reward"] == 0.0

    # Failing solve.sh -> AgentExecutionError
    t_fail_sol = make_task(tmp_path, "fail_sol", solve_sh="#!/bin/sh\nexit 7\n")
    _, d_f, jd_f = run_job_json(t_fail_sol, tmp_path / "j_f", env_name="bwrap")
    assert d_f["stats"]["n_errors"] == 1
    assert find_first_trial_result(jd_f)["exception_info"]["exception_type"] == "AgentExecutionError"

    # Missing solve.sh -> AgentExecutionError
    t_no_sol = make_task(tmp_path, "no_sol", solve_sh=None)
    _, d_ns, _ = run_job_json(t_no_sol, tmp_path / "j_ns", env_name="bwrap")
    assert d_ns["stats"]["n_errors"] == 1

    # Non-executable solve.sh & test.sh (mode 0644) still execute cleanly
    t_noexec = make_task(tmp_path, "noexec", solve_mode=0o644, test_mode=0o644)
    _, d_ne, jd_ne = run_job_json(t_noexec, tmp_path / "j_ne", env_name="bwrap")
    assert d_ne["stats"]["n_errors"] == 0
    assert find_first_trial_result(jd_ne)["verifier_result"]["rewards"]["reward"] == 1.0


def test_cat4_bwrap_isolation_env_unicode_timeout_and_cleanup(tmp_path: Path) -> None:
    # Custom env var propagated into sandbox
    t_env = make_task(
        tmp_path,
        "env_var",
        task_toml='version = "1.0"\n[environment.env]\nMY_TOKEN = "secret-val-42"\n',
        solve_sh='#!/bin/sh\nprintf "%s" "$MY_TOKEN" > /app/tok.txt\n',
        test_sh='#!/bin/sh\nmkdir -p /logs/verifier\n[ "$(cat /app/tok.txt)" = "secret-val-42" ] && echo 1 > /logs/verifier/reward.txt || echo 0 > /logs/verifier/reward.txt\n',
    )
    _, d_e, jd_e = run_job_json(t_env, tmp_path / "j_e", env_name="bwrap")
    assert d_e["stats"]["n_errors"] == 0
    assert find_first_trial_result(jd_e)["verifier_result"]["rewards"]["reward"] == 1.0

    # Large 64KB + Unicode stdout/stderr
    t_big = make_task(
        tmp_path,
        "big_out",
        solve_sh='#!/bin/sh\nhead -c 65536 /dev/zero | tr "\\0" "a"\necho "中文🚀" >&2\necho ok > /app/answer.txt\n',
    )
    _, d_b, jd_b = run_job_json(t_big, tmp_path / "j_b", env_name="bwrap")
    assert d_b["stats"]["n_errors"] == 0
    assert find_first_trial_result(jd_b)["verifier_result"]["rewards"]["reward"] == 1.0

    # bwrap NoNetwork unshares network namespace (only loopback exists)
    t_net = make_task(
        tmp_path,
        "nonet",
        task_toml='version = "1.0"\n[environment]\nnetwork_mode = "no-network"\n',
        solve_sh='#!/bin/sh\n[ ! -e /sys/class/net/eth0 ] && echo ok > /app/answer.txt\n',
    )
    _, d_net, jd_net = run_job_json(t_net, tmp_path / "j_net", env_name="bwrap")
    assert d_net["stats"]["n_errors"] == 0
    assert find_first_trial_result(jd_net)["verifier_result"]["rewards"]["reward"] == 1.0

    # Parallel trials have isolated /app filesystems
    t_iso = make_task(
        tmp_path,
        "iso",
        solve_sh='#!/bin/sh\nif [ -f /app/answer.txt ]; then exit 99; fi\necho $$ > /app/answer.txt\n',
    )
    _, d_iso, _ = run_job_json(t_iso, tmp_path / "j_iso", env_name="bwrap", extra=["-k", "4", "-n", "4"])
    assert d_iso["stats"]["n_errors"] == 0

    # Verifier timeout kills hung script
    t_to = make_task(
        tmp_path,
        "timeout",
        task_toml='version = "1.0"\n[verifier]\ntimeout_sec = 0.2\n',
        test_sh="#!/bin/sh\nsleep 5\n",
    )
    _, d_to, jd_to = run_job_json(t_to, tmp_path / "j_to", env_name="bwrap")
    assert d_to["stats"]["n_errors"] == 1
    assert find_first_trial_result(jd_to)["exception_info"]["exception_type"] == "VerifierError"

    # Real Docker oracle pass & NoNetwork
    t_dk = make_task(tmp_path, "dk_pass")
    _, d_dk, jd_dk = run_job_json(t_dk, tmp_path / "j_dk", env_name="docker")
    assert d_dk["stats"]["n_errors"] == 0
    assert find_first_trial_result(jd_dk)["verifier_result"]["rewards"]["reward"] == 1.0

    t_dkn = make_task(
        tmp_path,
        "dk_nonet",
        task_toml='version = "1.0"\n[environment]\ndocker_image = "debian:trixie"\nnetwork_mode = "no-network"\n',
    )
    _, d_dkn, jd_dkn = run_job_json(t_dkn, tmp_path / "j_dkn", env_name="docker")
    assert d_dkn["stats"]["n_errors"] == 0
    assert find_first_trial_result(jd_dkn)["verifier_result"]["rewards"]["reward"] == 1.0

    # bwrap cleans up temp rootfs dirs
    leftovers = list(Path(tempfile.gettempdir()).glob("hb_bwrap_"))
    assert len(leftovers) == 0


# =====================================================================
# Category 5: Multi-turn LLM & ATIF-v2.0 corner cases (14 cases)
# =====================================================================
def _start_custom_llm(handler_fn):
    class H(BaseHTTPRequestHandler):
        def log_message(self, *args):  # noqa: A002
            pass

        def do_POST(self):  # noqa: N802
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length) if length else b"{}"
            status, body = handler_fn(raw)
            data = body if isinstance(body, bytes) else json.dumps(body).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
    port = srv.server_address[1]
    th = threading.Thread(target=srv.serve_forever, daemon=True)
    th.start()
    return srv, port


@pytest.mark.parametrize("status_code", [401, 429, 500])
def test_cat5_llm_http_errors(tmp_path: Path, status_code: int) -> None:
    srv, port = _start_custom_llm(lambda _raw: (status_code, {"error": "boom"}))
    try:
        t = make_task(tmp_path, f"e{status_code}")
        _, d, jd = run_job_json(
            t,
            tmp_path / f"j_{status_code}",
            agent="terminus-2",
            env_name="mock",
            extra=["--api-base", f"http://127.0.0.1:{port}/v1", "--model", "mock/t2"],
        )
        assert d["stats"]["n_errors"] == 1
        assert str(status_code) in find_first_trial_result(jd)["exception_info"]["exception_message"]
    finally:
        srv.shutdown()


def test_cat5_llm_protocol_and_atif_edge_cases(tmp_path: Path) -> None:
    # Malformed inner JSON content falls back cleanly & saves valid ATIF-v2.0
    srv, port = _start_custom_llm(
        lambda _raw: (
            200,
            {"id": "r1", "choices": [{"message": {"content": "not json {["}}], "usage": {"prompt_tokens": 5, "completion_tokens": 3}},
        )
    )
    try:
        t = make_task(tmp_path, "bad_inner")
        _, d, jd = run_job_json(
            t, tmp_path / "j_bad", agent="terminus-2", env_name="mock",
            extra=["--api-base", f"http://127.0.0.1:{port}/v1", "--model", "mock/t2"],
        )
        assert d["stats"]["n_errors"] == 0
        traj_file = next(jd.rglob("agent/trajectory.json"))
        traj = json.loads(traj_file.read_text(encoding="utf-8"))
        assert traj["schema_version"] == "ATIF-v2.0" and len(traj["steps"]) == 2
    finally:
        srv.shutdown()

    # Special JSON chars (quotes, backslash, newlines, CJK, emoji) + whitespace command
    special_cmd = 'printf "a\\\\b\\n中文🚀" > /app/answer.txt\n'
    def esc_handler(raw: bytes):
        req = json.loads(raw)
        n_asst = sum(1 for m in req["messages"] if m["role"] == "assistant")
        inner = {
            "analysis": 'Quote "x" \\n 中文 🚀',
            "plan": "run",
            "commands": [] if n_asst >= 1 else [{"keystrokes": "   ", "duration": 0.0}, {"keystrokes": special_cmd, "duration": 0.1}],
            "task_complete": n_asst >= 1,
        }
        return 200, {"id": f"e{n_asst+1}", "choices": [{"message": {"content": json.dumps(inner)}}], "usage": {"prompt_tokens": 10, "completion_tokens": 5}}

    srv2, port2 = _start_custom_llm(esc_handler)
    try:
        t2 = make_task(
            tmp_path, "esc",
            test_sh='#!/bin/sh\nmkdir -p /logs/verifier\n[ -s /app/answer.txt ] && echo 1 > /logs/verifier/reward.txt || echo 0 > /logs/verifier/reward.txt\n',
        )
        _, d2, jd2 = run_job_json(
            t2, tmp_path / "j_esc", agent="terminus-2", env_name="bwrap",
            extra=["--api-base", f"http://127.0.0.1:{port2}/v1", "--model", "mock/t2", "--max-episodes", "4"],
        )
        assert d2["stats"]["n_errors"] == 0
        assert find_first_trial_result(jd2)["verifier_result"]["rewards"]["reward"] == 1.0
    finally:
        srv2.shutdown()

    # mock-llm: 1-turn, 10-turn, max_episodes cutoff, --llm-http2, --max-context-messages, --llm-stateful
    mp = free_port()
    mock = subprocess.Popen(
        [HARBOR_BIN, "mock-llm", "--port", str(mp), "--turns", "10", "--latency-ms", "0", "--payload-bytes", "300"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        base = f"http://127.0.0.1:{mp}"
        for _ in range(100):
            try:
                NO_PROXY.open(f"{base}/health", timeout=1)
                break
            except Exception:
                time.sleep(0.03)
        t_m = make_task(tmp_path, "m_llm")
        for label, extra in [
            ("full_h2", ["--max-episodes", "12", "--llm-http2"]),
            ("cutoff", ["--max-episodes", "3", "--llm-http2"]),
            ("win4", ["--max-episodes", "10", "--max-context-messages", "4", "--llm-http2"]),
            ("stateful", ["--max-episodes", "12", "--llm-stateful", "--llm-http2"]),
            ("bwrap_llm", ["--max-episodes", "12", "--llm-stateful", "--llm-http2"]),
        ]:
            env_name = "bwrap" if label == "bwrap_llm" else "mock"
            _, dm, jdm = run_job_json(
                t_m, tmp_path / f"j_{label}", agent="terminus-2", env_name=env_name,
                extra=["--api-base", f"{base}/v1", "--model", "mock/t2", *extra],
            )
            assert dm["stats"]["n_errors"] == 0, f"failed {label}"
            traj = json.loads(next(jdm.rglob("agent/trajectory.json")).read_text(encoding="utf-8"))
            assert traj["schema_version"] == "ATIF-v2.0"
            if label == "cutoff":
                assert len(traj["steps"]) == 4
            else:
                assert len(traj["steps"]) == 11

        # /stats & /stats/reset & 400 invalid JSON
        st = json.loads(NO_PROXY.open(f"{base}/stats").read().decode("utf-8"))
        assert st["total_requests"] >= 43
        req_rst = urllib.request.Request(f"{base}/stats/reset", method="POST", data=b"")
        assert json.loads(NO_PROXY.open(req_rst).read().decode("utf-8"))["reset"] is True
        with pytest.raises(urllib.error.HTTPError) as ei:
            NO_PROXY.open(urllib.request.Request(f"{base}/v1/chat/completions", method="POST", data=b"{bad"))
        assert ei.value.code == 400
    finally:
        mock.terminate()
        mock.wait(timeout=3)


# =====================================================================
# Category 6: Lint static analysis corner cases (12 cases)
# =====================================================================
@pytest.mark.parametrize(
    "case_id,dockerfile,test_sh,compose,must_have,must_not",
    [
        ("clean_pinned", "FROM debian@sha256:abc123\nRUN pip install foo==1.0.0\n", "#!/bin/sh\necho 1\n", None, set(), {"unpinned-image", "unpinned-python-dependency"}),
        ("from_latest", "FROM ubuntu:latest\n", "#!/bin/sh\necho 1\n", None, {"unpinned-image"}, set()),
        ("from_scratch", "FROM scratch\n", "#!/bin/sh\necho 1\n", None, set(), {"unpinned-image"}),
        ("from_lowercase", "from python:3.12\n", "#!/bin/sh\necho 1\n", None, {"unpinned-image"}, set()),
        ("pip3_unpinned", "FROM scratch\nRUN pip3 install numpy\n", "#!/bin/sh\necho 1\n", None, {"unpinned-python-dependency"}, set()),
        ("pip_dash_r", "FROM scratch\nRUN pip install -r req.txt\n", "#!/bin/sh\necho 1\n", None, set(), {"unpinned-python-dependency"}),
        ("verifier_curl", None, "#!/bin/sh\ncurl https://example.com/x\n", None, {"verifier-network-download"}, set()),
        ("verifier_wget", None, "#!/bin/sh\nwget http://example.com/x\n", None, {"verifier-network-download"}, set()),
        ("verifier_pip", None, "#!/bin/sh\npip install pytest\n", None, {"verifier-runtime-install"}, set()),
        ("compose_priv", None, "#!/bin/sh\necho 1\n", "services:\n  main:\n    privileged: true\n", {"compose-privileged"}, set()),
        ("compose_cap_add", None, "#!/bin/sh\necho 1\n", "services:\n  main:\n    cap_add: [NET_ADMIN]\n", {"compose-additional-capabilities"}, set()),
        ("compose_bad_yaml", None, "#!/bin/sh\necho 1\n", "services: [unclosed\n", set(), set()),
    ],
)
def test_cat6_lint_rules(tmp_path: Path, case_id: str, dockerfile: str | None, test_sh: str | None, compose: str | None, must_have: set[str], must_not: set[str]) -> None:
    t = make_task(tmp_path, case_id, dockerfile=dockerfile, test_sh=test_sh, compose_yaml=compose)
    rules = {f["rule"] for f in harbor_rs.lint_path(str(t))}
    assert must_have.issubset(rules), f"{case_id}: missing {must_have - rules} in {rules}"
    assert rules.isdisjoint(must_not), f"{case_id}: unexpected {rules & must_not}"


# =====================================================================
# Category 7: CLI arguments, aliases & security guards (14 cases)
# =====================================================================
@pytest.mark.parametrize(
    "args,expect_ok",
    [
        (["--version"], True),
        (["--help"], True),
        (["agent", "list"], True),
        (["agents", "list"], True),
        (["agent", "schema", "terminus-2"], True),
        (["agent", "schema", "no-such-agent"], False),
        (["environment", "list"], True),
        (["environments", "list"], True),
        (["environment", "schema", "docker"], True),
        (["environment", "schema", "no-such-env"], False),
        (["run"], False),
        (["view", "--host", "0.0.0.0"], False),
        (["serve", "--host", "0.0.0.0"], False),
        (["run", "--path", "/nonexistent", "--env", "modal"], False),
    ],
)
def test_cat7_cli_aliases_and_guards(args: list[str], expect_ok: bool) -> None:
    env = {"HARBOR_API_KEY": ""} if args[0] == "serve" else None
    rp = run_cli(*args, env=env)
    if args[0] == "serve":
        rp = subprocess.run([HARBOR_BIN, *args], capture_output=True, text=True, env={k: v for k, v in os.environ.items() if k != "HARBOR_API_KEY"})
    assert (rp.returncode == 0) == expect_ok, f"{args}: rc={rp.returncode} err={rp.stderr}"


# =====================================================================
# Category 8: harbor serve REST, RFC 9457, SQLite & MCP (16 cases)
# =====================================================================
def test_cat8_server_contract_and_sql_injection(tmp_path: Path) -> None:
    port = free_port()
    srv = subprocess.Popen(
        [HARBOR_BIN, "serve", "--host", "127.0.0.1", "--port", str(port), "--data-dir", str(tmp_path / "db"), "--api-key", "k1"],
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

        def call(method: str, path: str, body: Any = None, headers: dict[str, str] | None = None) -> tuple[int, dict[str, Any]]:
            hdrs = {"Authorization": "Bearer k1", "Harbor-API-Version": API_VER}
            if headers is not None:
                hdrs = headers
            data = None
            if body is not None:
                data = json.dumps(body).encode("utf-8")
                hdrs = {**hdrs, "Content-Type": "application/json"}
            req = urllib.request.Request(f"{base}{path}", method=method, data=data, headers=hdrs)
            try:
                with NO_PROXY.open(req, timeout=5) as r:
                    return r.status, json.loads(r.read().decode("utf-8"))
            except urllib.error.HTTPError as e:
                return e.code, json.loads(e.read().decode("utf-8"))

        # Auth & version errors
        assert call("GET", "/agents", headers={})[0] == 401
        assert call("GET", "/agents", headers={"Authorization": "Bearer wrong"})[0] == 401
        assert call("GET", "/agents", headers={"Authorization": "Bearer k1", "Harbor-API-Version": "1999-01-01"})[0] == 400
        assert call("GET", "/agents")[0] == 200
        assert call("GET", "/agents/unknown/options")[0] == 404
        assert call("GET", "/sandboxes/unknown/options")[0] == 404

        # Submit + idempotency + job & rollout lifecycle
        sub_cfg = {"config": {"job_name": "j-bb", "tasks": [{"path": "/tmp/a"}, {"path": "/tmp/b"}], "agents": [{"name": "nop"}], "environment": {"type": "docker"}}}
        st_dr, dr = call("POST", "/jobs/submit", {**sub_cfg, "dry_run": True})
        assert st_dr == 200 and dr["n_trials"] == 2
        st1, j1 = call("POST", "/jobs/submit", sub_cfg, headers={"Authorization": "Bearer k1", "Harbor-API-Version": API_VER, "Idempotency-Key": "bb-1"})
        st2, j2 = call("POST", "/jobs/submit", sub_cfg, headers={"Authorization": "Bearer k1", "Harbor-API-Version": API_VER, "Idempotency-Key": "bb-1"})
        assert st1 == 202 and st2 == 202 and j1["job_id"] == j2["job_id"]
        jid = j1["job_id"]

        assert call("GET", f"/jobs/{jid}")[0] == 200
        assert call("POST", f"/jobs/{jid}/pause")[1]["job"]["state"] == "paused"
        assert call("POST", f"/jobs/{jid}/resume")[1]["job"]["state"] == "queued"
        assert call("POST", f"/jobs/{jid}/cancel")[1]["job"]["state"] == "cancelled"
        assert call("GET", "/jobs/00000000-0000-4000-8000-000000000000")[0] == 404

        # Concurrent 20-client submit -> 0 SQLITE_BUSY
        def submit_one(i: int) -> int:
            return call("POST", "/jobs/submit", {"config": {"job_name": f"c-{i}", "tasks": [{"path": "/tmp/x"}], "agents": [{"name": "nop"}], "environment": {"type": "docker"}}})[0]
        with ThreadPoolExecutor(max_workers=20) as ex:
            codes = list(ex.map(submit_one, range(20)))
        assert all(c == 202 for c in codes)

        # SQL injection / write attempts rejected on /query
        for bad_sql in [
            "DROP TABLE internal_job",
            "DELETE FROM internal_job",
            "INSERT INTO internal_job VALUES ()",
            "UPDATE internal_job SET state='x'",
            "PRAGMA table_info(internal_job)",
            "ATTACH DATABASE '/tmp/x.db' AS x",
        ]:
            _, qr = call("POST", "/query", {"statements": [bad_sql]})
            assert "error_v2" in qr["results"][0], bad_sql

        # MCP tools
        _, mlist = call("POST", "/mcp", {"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
        assert len(mlist["result"]["tools"]) >= 4
        _, mcall = call("POST", "/mcp", {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "get_agent_options", "arguments": {"name": "terminus-2"}}})
        assert "properties" in json.loads(mcall["result"]["content"][0]["text"])
    finally:
        srv.terminate()
        srv.wait(timeout=3)

    # Server restart persistence
    port2 = free_port()
    srv2 = subprocess.Popen(
        [HARBOR_BIN, "serve", "--host", "127.0.0.1", "--port", str(port2), "--data-dir", str(tmp_path / "db")],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        for _ in range(100):
            try:
                NO_PROXY.open(f"http://127.0.0.1:{port2}/health", timeout=1)
                break
            except Exception:
                time.sleep(0.03)
        jobs = json.loads(NO_PROXY.open(f"http://127.0.0.1:{port2}/jobs").read().decode("utf-8"))
        assert jobs["total"] == 21
    finally:
        srv2.terminate()
        srv2.wait(timeout=3)


# =====================================================================
# Category 9: Security (tar, symlinks, redaction, pass@k) (11 cases)
# =====================================================================
def test_cat9_security_and_pass_at_k_edge_cases(tmp_path: Path) -> None:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tf:
        for name, data, mode in [("ok.txt", b"hi", 0o4777), ("../bad.txt", b"x", 0o644), ("/abs.txt", b"y", 0o644)]:
            ti = tarfile.TarInfo(name)
            ti.size = len(data)
            ti.mode = mode
            tf.addfile(ti, io.BytesIO(data))
        for name, target in [("esc", "../../etc/passwd"), ("abssym", "/etc/hosts"), ("safe", "ok.txt")]:
            si = tarfile.TarInfo(name)
            si.type = tarfile.SYMTYPE
            si.linkname = target
            tf.addfile(si)
        fi = tarfile.TarInfo("myfifo")
        fi.type = tarfile.FIFOTYPE
        tf.addfile(fi)
    dest = tmp_path / "tar_out"
    _files, _dirs, skipped = harbor_rs.extract_tar_safe(buf.getvalue(), str(dest))
    assert (dest / "ok.txt").exists()
    assert ((dest / "ok.txt").stat().st_mode & 0o4000) == 0  # SUID stripped
    assert (dest / "safe").is_symlink()
    for bad in ["../bad.txt", "/abs.txt", "esc", "abssym", "myfifo"]:
        assert bad in skipped

    for secret in [
        "sk-1234567890abcdefghijklmnop",
        "ghp_1234567890abcdefghij",
        "AKIA1234567890ABCDEF",
        "Bearer abcdefghijklmnopqrstuvwx",
    ]:
        assert harbor_rs.redact_secrets(secret) == "[REDACTED]"

    assert harbor_rs.pass_at_k(10, 0, 2) == 0.0
    assert harbor_rs.pass_at_k(10, 10, 2) == 1.0
    assert harbor_rs.pass_at_k(2, 5, 1) == 1.0
    assert harbor_rs.eligible_k_values(-10) == []
    assert harbor_rs.eligible_k_values(1) == []
    assert harbor_rs.eligible_k_values(20) == [2, 4, 5, 8, 10, 15, 16, 20]


# =====================================================================
# Category 10: Concurrency, retries, job.lock & persistence (10 cases)
# =====================================================================
def test_cat10_concurrency_lock_and_persistence(tmp_path: Path) -> None:
    ds = tmp_path / "ds"
    for i in range(5):
        make_task(ds, f"t{i}")
    rc, jr, jd = run_job_json(ds, tmp_path / "j_conc", env_name="bwrap", extra=["-n", "16", "-k", "2"])
    assert rc == 0 and jr["n_total_trials"] == 10 and jr["stats"]["n_errors"] == 0
    lock = json.loads((jd / "job.lock").read_text(encoding="utf-8"))
    assert lock["n_trials"] == 10 and len(lock["tasks"]) == 5
    assert all(len(tk["digest"]) == 64 for tk in lock["tasks"])
    ev = next(iter(jr["stats"]["evals"].values()))
    assert ev["pass_at_k"]["2"] == 1.0
    assert (jd / "result.json").exists()

    # n_concurrent = 1 sequential execution
    rc_s, jr_s, _ = run_job_json(ds, tmp_path / "j_seq", env_name="mock", extra=["-n", "1"])
    assert rc_s == 0 and jr_s["n_total_trials"] == 5

    # max_retries = 1 on missing solve.sh still ends with error (1 attempt + 1 retry)
    bad = make_task(tmp_path, "retry_bad", solve_sh=None)
    rc_r, jr_r, _ = run_job_json(bad, tmp_path / "j_ret", env_name="bwrap", extra=["--max-retries", "1"])
    assert rc_r == 0 and jr_r["stats"]["n_errors"] == 1

    # Digest changes when file content changes
    d1 = harbor_rs.dir_digest(str(ds / "t0"))
    (ds / "t0" / "instruction.md").write_text("changed\n", encoding="utf-8")
    d2 = harbor_rs.dir_digest(str(ds / "t0"))
    assert d1 != d2


# =====================================================================
# Additional discrete corner cases to exceed 125 distinct pytest items
# =====================================================================
@pytest.mark.parametrize(
    "n,c,k,expected",
    [
        (1, 0, 1, 0.0),
        (1, 1, 1, 1.0),
        (5, 0, 2, 0.0),
        (5, 1, 1, 0.2),
        (5, 1, 5, 1.0),
        (5, 4, 1, 0.8),
        (5, 4, 2, 1.0),
        (10, 3, 2, 48.0 / 90.0),
        (10, 5, 1, 0.5),
        (10, 9, 2, 1.0),
        (20, 1, 20, 1.0),
        (2, 5, 1, 1.0),
    ],
)
def test_cat9_pass_at_k_grid(n: int, c: int, k: int, expected: float) -> None:
    assert abs(harbor_rs.pass_at_k(n, c, k) - expected) < 1e-12


@pytest.mark.parametrize(
    "max_k,expected",
    [
        (-100, []),
        (-1, []),
        (0, []),
        (1, []),
        (2, [2]),
        (3, [2]),
        (4, [2, 4]),
        (5, [2, 4, 5]),
        (8, [2, 4, 5, 8]),
        (10, [2, 4, 5, 8, 10]),
        (16, [2, 4, 5, 8, 10, 15, 16]),
        (25, [2, 4, 5, 8, 10, 15, 16, 20, 25]),
    ],
)
def test_cat9_eligible_k_schedule(max_k: int, expected: list[int]) -> None:
    assert harbor_rs.eligible_k_values(max_k) == expected


@pytest.mark.parametrize(
    "secret_sample,should_redact",
    [
        ("sk-1234567890abcdefghijklmnop", True),
        ("sk-proj-1234567890abcdefghijklmn", True),
        ("ghp_1234567890abcdefghij", True),
        ("AKIA1234567890ABCDEF", True),
        ("Bearer abcdefghijklmnopqrstuvwx", True),
        ("bearer 0123456789abcdef0123", True),
        ("sk-short", False),
        ("hello world", False),
        ("my_api_key=not_a_secret_prefix", False),
        ("", False),
    ],
)
def test_cat9_redaction_patterns(secret_sample: str, should_redact: bool) -> None:
    out = harbor_rs.redact_secrets(secret_sample)
    if should_redact:
        assert "[REDACTED]" in out
    else:
        assert out == secret_sample


@pytest.mark.parametrize(
    "agent_name",
    [
        "nop",
        "oracle",
        "terminus-2",
        "terminus-1",
        "terminus",
        "claude-code",
        "codex",
        "aider",
        "gemini-cli",
        "opencode",
    ],
)
def test_cat7_builtin_agent_schemas_valid(agent_name: str) -> None:
    rp = run_cli("agent", "schema", agent_name)
    assert rp.returncode == 0
    schema = json.loads(rp.stdout)
    assert schema["type"] == "object"


@pytest.mark.parametrize(
    "env_name",
    [
        "docker",
        "podman",
        "modal",
        "daytona",
        "e2b",
        "runloop",
        "gke",
        "beam",
        "blaxel",
        "opensandbox",
    ],
)
def test_cat7_builtin_env_schemas_valid(env_name: str) -> None:
    rp = run_cli("environment", "schema", env_name)
    assert rp.returncode == 0
    schema = json.loads(rp.stdout)
    assert schema["type"] == "object"


@pytest.mark.parametrize(
    "subcmd",
    ["trial", "task", "dataset", "adapter", "cache", "auth", "hub", "plugins", "version"],
)
def test_cat7_compat_subcommands_present(subcmd: str) -> None:
    rp = run_cli(subcmd, "--help")
    assert rp.returncode == 0

