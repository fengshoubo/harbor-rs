"""Harbor-rs Python drop-in bridge.

Importing `harbor_rs` exposes native Rust bindings (`_harbor_rs`).
Call `harbor_rs.install_shim()` to accelerate upstream `harbor` hot paths transparently.
"""
from __future__ import annotations

try:
    from . import _harbor_rs as _native
except ImportError:
    _native = None  # type: ignore[assignment]

__version__ = "0.31.0"


def is_native_available() -> bool:
    return _native is not None


def list_agents() -> list[str]:
    assert _native is not None, "_harbor_rs native extension not built"
    return _native.rust_list_agents()


def list_environments() -> list[str]:
    assert _native is not None, "_harbor_rs native extension not built"
    return _native.rust_list_environments()


def lint_path(path: str) -> list[dict]:
    import json
    assert _native is not None, "_harbor_rs native extension not built"
    return json.loads(_native.rust_lint_path_json(str(path)))


def pass_at_k(n: int, c: int, k: int) -> float:
    assert _native is not None, "_harbor_rs native extension not built"
    return _native.rust_pass_at_k(n, c, k)


def eligible_k_values(max_k: int) -> list[int]:
    assert _native is not None, "_harbor_rs native extension not built"
    return _native.rust_eligible_k_values(max_k)


def dir_digest(path: str) -> str:
    assert _native is not None, "_harbor_rs native extension not built"
    return _native.rust_dir_digest(str(path))


def redact_secrets(text: str) -> str:
    assert _native is not None, "_harbor_rs native extension not built"
    return _native.rust_redact_secrets(text)


def parse_trial_results_batch(raw_json_list: list[str]) -> int:
    assert _native is not None, "_harbor_rs native extension not built"
    return _native.rust_parse_trial_results_batch(raw_json_list)


def extract_tar_safe(tar_bytes: bytes, dest: str) -> tuple[int, int, list[str]]:
    assert _native is not None, "_harbor_rs native extension not built"
    return _native.rust_extract_tar_safe(tar_bytes, str(dest))


def bench_orchestrator(n_concurrent: int = 100_000, total_trials: int = 100_000, delay_ms: int = 50) -> dict:
    import json
    assert _native is not None, "_harbor_rs native extension not built"
    return json.loads(_native.rust_bench_orchestrator_json(n_concurrent, total_trials, delay_ms))


def install_shim() -> bool:
    """Wire native Rust implementations into an installed upstream `harbor` package."""
    if _native is None:
        return False
    try:
        from harbor.utils import pass_at_k as pk_mod
        pk_mod._pass_at_k_for_task = _native.rust_pass_at_k
        pk_mod._eligible_k_values = _native.rust_eligible_k_values
    except Exception:
        pass
    try:
        from harbor.utils import redaction as rd_mod
        rd_mod._harbor_rs_redact = _native.rust_redact_secrets
    except Exception:
        pass
    return True
