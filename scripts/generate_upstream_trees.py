#!/usr/bin/env python3
"""Introspect upstream harbor-framework/harbor v0.31.0 and generate:
  1. docs/upstream_tree_inventory.json (complete structured inventory)
  2. docs/08-upstream-feature-and-test-tree.md (visual Mermaid + full trees)
"""

from __future__ import annotations

import ast
import json
from collections import defaultdict
from pathlib import Path
from typing import Any

REPO_ROOT = Path("/home/fengshoubo/harbor_rust")
UPSTREAM_ROOT = REPO_ROOT / ".upstream" / "harbor"
SRC_ROOT = UPSTREAM_ROOT / "src" / "harbor"
TEST_ROOT = UPSTREAM_ROOT / "tests"
DOCS_DIR = REPO_ROOT / "docs"

# Parity mapping from upstream src/harbor subsystem -> harbor-rs status
PARITY_MAP: dict[str, tuple[str, str, str]] = {
    "(root)": ("✅ Native Rust", "harbor-core", "constants, version, top-level types"),
    "agents": ("🔌 Native Core + Bridge", "harbor-agents", "nop, oracle, multi-turn terminus-2, 53-agent registry/schema; 45+ CLI wrappers bridge Python"),
    "analyze": ("⚠️ Python Bridge", "hybrid", "LLM task analysis/check templates via Python"),
    "api": ("✅ Native Rust", "harbor-server", "Harbor REST API contract, RFC 9457, Idempotency-Key"),
    "auth": ("⚠️ Python Bridge", "hybrid", "OAuth/browser auth flows & credential storage"),
    "bridges": ("⚠️ Python Bridge", "hybrid", "ACP/external agent bridges"),
    "cli": ("✅ Native Core + Compat Aliases", "harbor-cli", "run, job, init, lint, agent, env, serve, view, mock-llm, bench-orchestrator + hidden aliases"),
    "compile": ("⚠️ Python Bridge", "hybrid", "Task compiler templates"),
    "db": ("✅ Native Rust", "harbor-server", "SQLite SCHEMA_VERSION=1 WAL store & views"),
    "download": ("⚠️ Python Bridge", "hybrid", "Remote dataset/task downloader"),
    "environments": ("🔌 Native Docker/Mock + Bridge", "harbor-runtime", "Pooled Unix-socket Docker/Podman (no Compose), Mock, 41-env registry/schema; cloud SDKs bridge Python"),
    "exec": ("✅ Native Rust", "harbor-runtime", "Pooled exec stream demuxer"),
    "hosted": ("⚠️ Python Bridge", "hybrid", "Hosted Harbor Cloud submit/preflight/secrets"),
    "hub": ("⚠️ Python Bridge", "hybrid", "Hub collections/leaderboards/snapshots"),
    "lint": ("✅ Native Rust", "harbor-lint", "Parallel rayon linter (7 core rules + compose checks)"),
    "llms": ("✅ Native Core (OpenAI HTTP)", "harbor-agents", "OpenAI-compatible /v1/chat/completions, h2c 64-shard, incremental buffer"),
    "mappers": ("⚠️ Python Bridge", "hybrid", "Terminal-Bench mapper"),
    "metrics": ("✅ Native Rust", "harbor-core / harbor-verifier", "mean, min, max, sum, pass@k, RewardKit v0.31+ aggregations"),
    "models": ("✅ Native Rust", "harbor-core", "TaskConfig, JobConfig, TrialConfig, TrialResult, ATIF-v2.0, NetworkPolicy, RetryConfig"),
    "publisher": ("⚠️ Python Bridge", "hybrid", "Registry packager & publisher"),
    "registry": ("🔌 Local + Bridge", "harbor-orchestrator", "Local dataset discovery & digests; remote Supabase/Hub bridge Python"),
    "server": ("✅ Native Rust", "harbor-server", "Axum HTTP server, 20 routes, RFC 9457, /query, /mcp, SQLite WAL"),
    "storage": ("🔌 Local + Bridge", "harbor-orchestrator", "Bounded-FD log actor, ATIF-v2.0 & result.json persistence; cloud object storage bridge Python"),
    "tasks": ("✅ Native Core", "harbor-core / harbor-orchestrator", "task.toml parsing, TaskRefConfig, task_cache"),
    "trial": ("✅ Native Rust", "harbor-orchestrator", "JoinSet multi-core TrialQueue, retries, backoff, agent pools, regrade short-circuit"),
    "upload": ("⚠️ Python Bridge", "hybrid", "Remote result uploader"),
    "utils": ("✅ Native Core + PyO3", "harbor-core / harbor-py", "pass@k, redaction, safe tar filter, symlink cleanup, SHA-256 digest, templating"),
    "verifier": ("✅ Native Rust", "harbor-verifier", "test.sh runner, reward.txt/json parser, RewardKit aggregations"),
    "viewer": ("🔌 Guarded Stub + Bridge", "harbor-cli", "Loopback-guarded `harbor view`; full web UI bridges Python"),
}

# Mapping from upstream tests category/area -> harbor-rs test suites
RUST_TEST_MAP: dict[str, str] = {
    "agents": "crates/harbor-agents/tests/agent_tests.rs",
    "cli": "crates/harbor-cli/tests/cli_tests.rs",
    "environments": "crates/harbor-runtime/tests/runtime_tests.rs",
    "lint": "crates/harbor-lint/tests/lint_tests.rs",
    "metrics": "crates/harbor-core/tests/core_tests.rs + harbor-verifier",
    "models": "crates/harbor-core/tests/core_tests.rs",
    "server": "crates/harbor-server/tests/server_tests.rs",
    "trial": "crates/harbor-orchestrator/tests/orchestrator_tests.rs",
    "utils": "crates/harbor-core/tests/core_tests.rs + tests/compat/test_pyo3_full.py",
    "verifier": "crates/harbor-verifier/tests/verifier_tests.rs",
    "compat": "tests/compat/test_compat.py + tests/compat/test_pyo3_full.py",
}


def analyze_py_file(path: Path) -> dict[str, Any]:
    text = path.read_text(encoding="utf-8", errors="replace")
    loc = text.count("\n") + 1
    classes: list[str] = []
    funcs: list[str] = []
    test_funcs: list[str] = []
    parse_err = None
    try:
        tree = ast.parse(text)
        for node in ast.walk(tree):
            if isinstance(node, ast.ClassDef):
                classes.append(node.name)
            elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                funcs.append(node.name)
                if node.name.startswith("test_"):
                    test_funcs.append(node.name)
    except SyntaxError as e:
        parse_err = str(e)
    return {
        "loc": loc,
        "n_classes": len(classes),
        "n_functions": len(funcs),
        "n_test_functions": len(test_funcs),
        "parse_err": parse_err,
    }


def classify_test_subsystem(rel: Path) -> str:
    parts = rel.parts
    # e.g., unit/agents/..., unit/environments/..., unit/test_server.py
    if len(parts) >= 3:
        return parts[1]
    stem = rel.stem
    for key in [
        "agent",
        "env",
        "environment",
        "lint",
        "server",
        "trial",
        "job",
        "verifier",
        "pass_at_k",
        "metric",
        "min_reward",
        "regrade",
        "cli",
        "auth",
        "hub",
        "hosted",
        "viewer",
        "upload",
        "publish",
        "registry",
        "compile",
        "analyze",
        "download",
        "adapter",
        "trajectory",
        "atif",
        "step_path",
        "redaction",
        "template",
        "templating",
    ]:
        if key in stem:
            return key
    return "other"


def build_inventory() -> dict[str, Any]:
    src_entries: list[dict[str, Any]] = []
    src_groups: dict[str, dict[str, Any]] = defaultdict(
        lambda: {"files": 0, "loc": 0, "classes": 0, "functions": 0, "sample_files": []}
    )

    for p in sorted(SRC_ROOT.rglob("*.py")):
        if "__pycache__" in p.parts:
            continue
        rel = p.relative_to(SRC_ROOT)
        top = rel.parts[0] if len(rel.parts) > 1 else "(root)"
        info = analyze_py_file(p)
        src_entries.append({"path": str(rel), "subsystem": top, **info})
        g = src_groups[top]
        g["files"] += 1
        g["loc"] += info["loc"]
        g["classes"] += info["n_classes"]
        g["functions"] += info["n_functions"]
        if len(g["sample_files"]) < 8:
            g["sample_files"].append(str(rel))

    test_entries: list[dict[str, Any]] = []
    test_tiers: dict[str, dict[str, Any]] = defaultdict(
        lambda: {"files": 0, "loc": 0, "test_funcs": 0, "subsystems": defaultdict(lambda: {"files": 0, "test_funcs": 0})}
    )

    for p in sorted(TEST_ROOT.rglob("test_*.py")):
        if "__pycache__" in p.parts:
            continue
        rel = p.relative_to(TEST_ROOT)
        tier = rel.parts[0] if len(rel.parts) > 1 else "(root)"
        sub = classify_test_subsystem(rel)
        info = analyze_py_file(p)
        test_entries.append({"path": str(rel), "tier": tier, "subsystem": sub, **info})
        t = test_tiers[tier]
        t["files"] += 1
        t["loc"] += info["loc"]
        t["test_funcs"] += info["n_test_functions"]
        t["subsystems"][sub]["files"] += 1
        t["subsystems"][sub]["test_funcs"] += info["n_test_functions"]

    # Convert defaultdicts for JSON serialization
    tiers_json = {}
    for tier, data in sorted(test_tiers.items()):
        tiers_json[tier] = {
            "files": data["files"],
            "loc": data["loc"],
            "test_funcs": data["test_funcs"],
            "subsystems": dict(sorted(data["subsystems"].items())),
        }

    src_summary = {}
    for k, v in sorted(src_groups.items()):
        status, crate, note = PARITY_MAP.get(k, ("⚠️ Python Bridge", "hybrid", ""))
        src_summary[k] = {
            **v,
            "harbor_rs_status": status,
            "harbor_rs_crate": crate,
            "notes": note,
        }

    return {
        "upstream": {
            "repo": "harbor-framework/harbor",
            "version": "0.31.0",
            "commit": "40e9424",
            "pytest_collected_total": 16492,
            "pytest_collection_errors_optional_sdks": 20,
        },
        "totals": {
            "src_files": len(src_entries),
            "src_subsystems": len(src_summary),
            "src_loc": sum(e["loc"] for e in src_entries),
            "src_classes": sum(e["n_classes"] for e in src_entries),
            "src_functions": sum(e["n_functions"] for e in src_entries),
            "test_files": len(test_entries),
            "test_loc": sum(e["loc"] for e in test_entries),
            "test_functions": sum(e["n_test_functions"] for e in test_entries),
        },
        "src_subsystems": src_summary,
        "test_tiers": tiers_json,
        "src_files": src_entries,
        "test_files": test_entries,
    }


def render_markdown(inv: dict[str, Any]) -> str:
    tot = inv["totals"]
    lines: list[str] = []
    lines.append("# Upstream Harbor (`v0.31.0`) Feature Tree & Test Case Tree")
    lines.append("")
    lines.append(
        "> Generated automatically by [`scripts/generate_upstream_trees.py`](../scripts/generate_upstream_trees.py) "
        "from `.upstream/harbor` (`harbor-framework/harbor` `v0.31.0`, commit `40e9424`).  "
    )
    lines.append("> Full file-level machine-readable JSON: [`docs/upstream_tree_inventory.json`](upstream_tree_inventory.json).")
    lines.append("")
    lines.append("## 1. Scale Summary")
    lines.append("")
    lines.append("| Dimension | Upstream Python (`v0.31.0`) |")
    lines.append("|---|---:|")
    lines.append(f"| Source `.py` files (`src/harbor/`) | **{tot['src_files']}** |")
    lines.append(f"| Source subsystems (top-level modules) | **{tot['src_subsystems']}** |")
    lines.append(f"| Source lines of code (LOC) | **{tot['src_loc']:,}** |")
    lines.append(f"| Source classes / functions | **{tot['src_classes']:,}** / **{tot['src_functions']:,}** |")
    lines.append(f"| Test files (`tests/**/test_*.py`) | **{tot['test_files']}** |")
    lines.append(f"| Static `test_*` functions (AST) | **{tot['test_functions']:,}** |")
    lines.append(f"| Pytest collected test cases (excl. 20 optional-SDK collection errors) | **{inv['upstream']['pytest_collected_total']:,}** |")
    lines.append("")

    # Feature Tree Mermaid
    lines.append("## 2. Feature Tree (Mermaid)")
    lines.append("")
    lines.append("Legend: 🟢 Native Rust (`harbor-rs`) | 🔵 Core Native + Python Bridge | 🟡 Python Bridge / Roadmap")
    lines.append("")
    lines.append("```mermaid")
    lines.append("flowchart LR")
    lines.append('    ROOT["harbor v0.31.0 (479 files, 29 subsystems)"]')
    lines.append('    G_CORE["Core & Execution Engine"]')
    lines.append('    G_SRV["Server, API & Storage"]')
    lines.append('    G_ECO["Cloud / Hub / Ecosystem"]')
    lines.append("    ROOT --> G_CORE")
    lines.append("    ROOT --> G_SRV")
    lines.append("    ROOT --> G_ECO")

    core_keys = ["models", "metrics", "utils", "tasks", "trial", "verifier", "lint", "exec", "cli", "agents", "environments", "llms"]
    srv_keys = ["api", "server", "db", "storage", "viewer", "registry", "download", "upload"]
    eco_keys = ["(root)", "analyze", "auth", "bridges", "compile", "hosted", "hub", "mappers", "publisher"]

    def node_id(prefix: str, k: str) -> str:
        safe = "".join(c if c.isalnum() else "_" for c in k)
        return f"{prefix}_{safe}"

    for parent, keys in [("G_CORE", core_keys), ("G_SRV", srv_keys), ("G_ECO", eco_keys)]:
        for k in keys:
            if k not in inv["src_subsystems"]:
                continue
            info = inv["src_subsystems"][k]
            nid = node_id("S", k)
            label = f"{k} ({info['files']}f / {info['loc']:,}L)"
            lines.append(f'    {nid}["{label}"]')
            lines.append(f"    {parent} --> {nid}")
            st = info["harbor_rs_status"]
            if st.startswith("✅"):
                lines.append(f"    style {nid} fill:#d1fae5,stroke:#059669,color:#064e3b")
            elif st.startswith("🔌"):
                lines.append(f"    style {nid} fill:#dbeafe,stroke:#2563eb,color:#1e3a8a")
            else:
                lines.append(f"    style {nid} fill:#fef3c7,stroke:#d97706,color:#78350f")
    lines.append("```")
    lines.append("")

    # Feature Tree table & directory breakdown
    lines.append("## 3. Complete Feature Tree & `harbor-rs` Parity Mapping")
    lines.append("")
    lines.append("| Subsystem | Files | LOC | Classes | Funcs | `harbor-rs` Status | Rust Crate | Coverage Notes |")
    lines.append("|---|---:|---:|---:|---:|---|---|---|")
    for k, info in sorted(inv["src_subsystems"].items()):
        lines.append(
            f"| `{k}` | {info['files']} | {info['loc']:,} | {info['classes']} | {info['functions']} "
            f"| {info['harbor_rs_status']} | `{info['harbor_rs_crate']}` | {info['notes']} |"
        )
    lines.append("")

    # Detailed text tree of src/harbor
    lines.append("### Source Tree (`src/harbor/`)")
    lines.append("")
    lines.append("```text")
    lines.append(f"src/harbor/ ({tot['src_files']} files, {tot['src_loc']:,} LOC)")
    sub_keys = sorted(inv["src_subsystems"].keys())
    for idx, k in enumerate(sub_keys):
        branch = "└──" if idx == len(sub_keys) - 1 else "├──"
        cont = "    " if idx == len(sub_keys) - 1 else "│   "
        info = inv["src_subsystems"][k]
        lines.append(f"{branch} {k}/ [{info['files']} files, {info['loc']:,} LOC] — {info['harbor_rs_status']} ({info['harbor_rs_crate']})")
        samples = info["sample_files"]
        for sidx, sf in enumerate(samples):
            sbranch = "└──" if sidx == len(samples) - 1 and info["files"] == len(samples) else "├──"
            lines.append(f"{cont}{sbranch} {sf}")
        if info["files"] > len(samples):
            lines.append(f"{cont}└── ... (+{info['files'] - len(samples)} more files in docs/upstream_tree_inventory.json)")
    lines.append("```")
    lines.append("")

    # Test Case Tree Mermaid
    lines.append("## 4. Test Case Tree (Mermaid)")
    lines.append("")
    lines.append("```mermaid")
    lines.append("flowchart LR")
    lines.append(f'    TROOT["tests/ ({tot["test_files"]} files, {tot["test_functions"]:,} test_* funcs / 16,492 pytest cases)"]')
    for tier, tdata in sorted(inv["test_tiers"].items()):
        tid = node_id("T", tier)
        lines.append(f'    {tid}["{tier}/ ({tdata["files"]} files, {tdata["test_funcs"]:,} funcs)"]')
        lines.append(f"    TROOT --> {tid}")
        # Show top 8 subsystems per tier by test func count
        subs = sorted(tdata["subsystems"].items(), key=lambda x: -x[1]["test_funcs"])
        top_subs = subs[:8]
        rest = subs[8:]
        for sub, sdata in top_subs:
            sid = node_id(f"TS_{tier}", sub)
            lines.append(f'    {sid}["{sub} ({sdata["files"]}f / {sdata["test_funcs"]:,}t)"]')
            lines.append(f"    {tid} --> {sid}")
        if rest:
            rest_f = sum(x[1]["files"] for x in rest)
            rest_t = sum(x[1]["test_funcs"] for x in rest)
            sid = node_id(f"TS_{tier}", "rest")
            lines.append(f'    {sid}["+{len(rest)} other groups ({rest_f}f / {rest_t:,}t)"]')
            lines.append(f"    {tid} --> {sid}")
    lines.append("```")
    lines.append("")

    # Complete test case tree breakdown
    lines.append("## 5. Complete Test Case Tree Breakdown (`tests/`)")
    lines.append("")
    for tier, tdata in sorted(inv["test_tiers"].items()):
        lines.append(f"### `{tier}/` — {tdata['files']} files, {tdata['test_funcs']:,} `test_*` functions, {tdata['loc']:,} LOC")
        lines.append("")
        lines.append("| Subsystem Group | Test Files | `test_*` Functions | Mapped `harbor-rs` Test Suite |")
        lines.append("|---|---:|---:|---|")
        for sub, sdata in sorted(tdata["subsystems"].items(), key=lambda x: (-x[1]["test_funcs"], x[0])):
            mapped = RUST_TEST_MAP.get(sub, "Python bridge / upstream pytest")
            lines.append(f"| `{sub}` | {sdata['files']} | {sdata['test_funcs']:,} | `{mapped}` |")
        lines.append("")

    return "\n".join(lines) + "\n"


def main() -> None:
    DOCS_DIR.mkdir(parents=True, exist_ok=True)
    inv = build_inventory()
    json_path = DOCS_DIR / "upstream_tree_inventory.json"
    md_path = DOCS_DIR / "08-upstream-feature-and-test-tree.md"
    json_path.write_text(json.dumps(inv, indent=2, ensure_ascii=False), encoding="utf-8")
    md_path.write_text(render_markdown(inv), encoding="utf-8")
    t = inv["totals"]
    print(
        f"Generated {md_path} and {json_path}: "
        f"{t['src_files']} src files ({t['src_subsystems']} subsystems, {t['src_loc']:,} LOC), "
        f"{t['test_files']} test files ({t['test_functions']:,} test_* funcs)"
    )


if __name__ == "__main__":
    main()
