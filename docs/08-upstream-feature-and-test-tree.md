# Upstream Harbor (`v0.31.0`) Feature Tree & Test Case Tree

> Generated automatically by [`scripts/generate_upstream_trees.py`](../scripts/generate_upstream_trees.py) from `.upstream/harbor` (`harbor-framework/harbor` `v0.31.0`, commit `40e9424`).  
> Full file-level machine-readable JSON: [`docs/upstream_tree_inventory.json`](upstream_tree_inventory.json).

## 1. Scale Summary

| Dimension | Upstream Python (`v0.31.0`) |
|---|---:|
| Source `.py` files (`src/harbor/`) | **479** |
| Source subsystems (top-level modules) | **29** |
| Source lines of code (LOC) | **214,124** |
| Source classes / functions | **829** / **6,409** |
| Test files (`tests/**/test_*.py`) | **643** |
| Static `test_*` functions (AST) | **11,125** |
| Pytest collected test cases (excl. 20 optional-SDK collection errors) | **16,492** |

## 2. Feature Tree (Mermaid)

Legend: 🟢 Native Rust (`harbor-rs`) | 🔵 Core Native + Python Bridge | 🟡 Python Bridge / Roadmap

```mermaid
flowchart LR
    ROOT["harbor v0.31.0 (479 files, 29 subsystems)"]
    G_CORE["Core & Execution Engine"]
    G_SRV["Server, API & Storage"]
    G_ECO["Cloud / Hub / Ecosystem"]
    ROOT --> G_CORE
    ROOT --> G_SRV
    ROOT --> G_ECO
    S_models["models (55f / 8,237L)"]
    G_CORE --> S_models
    style S_models fill:#d1fae5,stroke:#059669,color:#064e3b
    S_metrics["metrics (7f / 180L)"]
    G_CORE --> S_metrics
    style S_metrics fill:#d1fae5,stroke:#059669,color:#064e3b
    S_utils["utils (19f / 3,611L)"]
    G_CORE --> S_utils
    style S_utils fill:#d1fae5,stroke:#059669,color:#064e3b
    S_tasks["tasks (1f / 697L)"]
    G_CORE --> S_tasks
    style S_tasks fill:#d1fae5,stroke:#059669,color:#064e3b
    S_trial["trial (14f / 5,424L)"]
    G_CORE --> S_trial
    style S_trial fill:#d1fae5,stroke:#059669,color:#064e3b
    S_verifier["verifier (3f / 457L)"]
    G_CORE --> S_verifier
    style S_verifier fill:#d1fae5,stroke:#059669,color:#064e3b
    S_lint["lint (7f / 1,818L)"]
    G_CORE --> S_lint
    style S_lint fill:#d1fae5,stroke:#059669,color:#064e3b
    S_exec["exec (2f / 207L)"]
    G_CORE --> S_exec
    style S_exec fill:#d1fae5,stroke:#059669,color:#064e3b
    S_cli["cli (57f / 26,891L)"]
    G_CORE --> S_cli
    style S_cli fill:#d1fae5,stroke:#059669,color:#064e3b
    S_agents["agents (92f / 66,461L)"]
    G_CORE --> S_agents
    style S_agents fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
    S_environments["environments (99f / 69,491L)"]
    G_CORE --> S_environments
    style S_environments fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
    S_llms["llms (6f / 1,766L)"]
    G_CORE --> S_llms
    style S_llms fill:#d1fae5,stroke:#059669,color:#064e3b
    S_api["api (4f / 233L)"]
    G_SRV --> S_api
    style S_api fill:#d1fae5,stroke:#059669,color:#064e3b
    S_server["server (21f / 6,354L)"]
    G_SRV --> S_server
    style S_server fill:#d1fae5,stroke:#059669,color:#064e3b
    S_db["db (2f / 911L)"]
    G_SRV --> S_db
    style S_db fill:#d1fae5,stroke:#059669,color:#064e3b
    S_storage["storage (3f / 64L)"]
    G_SRV --> S_storage
    style S_storage fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
    S_viewer["viewer (17f / 5,947L)"]
    G_SRV --> S_viewer
    style S_viewer fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
    S_registry["registry (9f / 1,039L)"]
    G_SRV --> S_registry
    style S_registry fill:#dbeafe,stroke:#2563eb,color:#1e3a8a
    S_download["download (2f / 743L)"]
    G_SRV --> S_download
    style S_download fill:#fef3c7,stroke:#d97706,color:#78350f
    S_upload["upload (3f / 869L)"]
    G_SRV --> S_upload
    style S_upload fill:#fef3c7,stroke:#d97706,color:#78350f
    S__root_["(root) (8f / 4,812L)"]
    G_ECO --> S__root_
    style S__root_ fill:#d1fae5,stroke:#059669,color:#064e3b
    S_analyze["analyze (7f / 1,023L)"]
    G_ECO --> S_analyze
    style S_analyze fill:#fef3c7,stroke:#d97706,color:#78350f
    S_auth["auth (10f / 1,028L)"]
    G_ECO --> S_auth
    style S_auth fill:#fef3c7,stroke:#d97706,color:#78350f
    S_bridges["bridges (3f / 364L)"]
    G_ECO --> S_bridges
    style S_bridges fill:#fef3c7,stroke:#d97706,color:#78350f
    S_compile["compile (5f / 486L)"]
    G_ECO --> S_compile
    style S_compile fill:#fef3c7,stroke:#d97706,color:#78350f
    S_hosted["hosted (11f / 1,371L)"]
    G_ECO --> S_hosted
    style S_hosted fill:#fef3c7,stroke:#d97706,color:#78350f
    S_hub["hub (8f / 2,460L)"]
    G_ECO --> S_hub
    style S_hub fill:#fef3c7,stroke:#d97706,color:#78350f
    S_mappers["mappers (1f / 525L)"]
    G_ECO --> S_mappers
    style S_mappers fill:#fef3c7,stroke:#d97706,color:#78350f
    S_publisher["publisher (3f / 655L)"]
    G_ECO --> S_publisher
    style S_publisher fill:#fef3c7,stroke:#d97706,color:#78350f
```

## 3. Complete Feature Tree & `harbor-rs` Parity Mapping

| Subsystem | Files | LOC | Classes | Funcs | `harbor-rs` Status | Rust Crate | Coverage Notes |
|---|---:|---:|---:|---:|---|---|---|
| `(root)` | 8 | 4,812 | 11 | 158 | ✅ Native Rust | `harbor-core` | constants, version, top-level types |
| `agents` | 92 | 66,461 | 231 | 1925 | 🔌 Native Core + Bridge | `harbor-agents` | nop, oracle, multi-turn terminus-2, 53-agent registry/schema; 45+ CLI wrappers bridge Python |
| `analyze` | 7 | 1,023 | 4 | 28 | ⚠️ Python Bridge | `hybrid` | LLM task analysis/check templates via Python |
| `api` | 4 | 233 | 2 | 15 | ✅ Native Rust | `harbor-server` | Harbor REST API contract, RFC 9457, Idempotency-Key |
| `auth` | 10 | 1,028 | 10 | 45 | ⚠️ Python Bridge | `hybrid` | OAuth/browser auth flows & credential storage |
| `bridges` | 3 | 364 | 3 | 27 | ⚠️ Python Bridge | `hybrid` | ACP/external agent bridges |
| `cli` | 57 | 26,891 | 22 | 279 | ✅ Native Core + Compat Aliases | `harbor-cli` | run, job, init, lint, agent, env, serve, view, mock-llm, bench-orchestrator + hidden aliases |
| `compile` | 5 | 486 | 1 | 25 | ⚠️ Python Bridge | `hybrid` | Task compiler templates |
| `db` | 2 | 911 | 60 | 0 | ✅ Native Rust | `harbor-server` | SQLite SCHEMA_VERSION=1 WAL store & views |
| `download` | 2 | 743 | 6 | 31 | ⚠️ Python Bridge | `hybrid` | Remote dataset/task downloader |
| `environments` | 99 | 69,491 | 198 | 2389 | 🔌 Native Docker/Mock + Bridge | `harbor-runtime` | Pooled Unix-socket Docker/Podman (no Compose), Mock, 41-env registry/schema; cloud SDKs bridge Python |
| `exec` | 2 | 207 | 3 | 9 | ✅ Native Rust | `harbor-runtime` | Pooled exec stream demuxer |
| `hosted` | 11 | 1,371 | 19 | 42 | ⚠️ Python Bridge | `hybrid` | Hosted Harbor Cloud submit/preflight/secrets |
| `hub` | 8 | 2,460 | 7 | 19 | ⚠️ Python Bridge | `hybrid` | Hub collections/leaderboards/snapshots |
| `lint` | 7 | 1,818 | 12 | 62 | ✅ Native Rust | `harbor-lint` | Parallel rayon linter (7 core rules + compose checks) |
| `llms` | 6 | 1,766 | 8 | 51 | ✅ Native Core (OpenAI HTTP) | `harbor-agents` | OpenAI-compatible /v1/chat/completions, h2c 64-shard, incremental buffer |
| `mappers` | 1 | 525 | 4 | 21 | ⚠️ Python Bridge | `hybrid` | Terminal-Bench mapper |
| `metrics` | 7 | 180 | 6 | 7 | ✅ Native Rust | `harbor-core / harbor-verifier` | mean, min, max, sum, pass@k, RewardKit v0.31+ aggregations |
| `models` | 55 | 8,237 | 143 | 387 | ✅ Native Rust | `harbor-core` | TaskConfig, JobConfig, TrialConfig, TrialResult, ATIF-v2.0, NetworkPolicy, RetryConfig |
| `publisher` | 3 | 655 | 6 | 12 | ⚠️ Python Bridge | `hybrid` | Registry packager & publisher |
| `registry` | 9 | 1,039 | 10 | 49 | 🔌 Local + Bridge | `harbor-orchestrator` | Local dataset discovery & digests; remote Supabase/Hub bridge Python |
| `server` | 21 | 6,354 | 13 | 208 | ✅ Native Rust | `harbor-server` | Axum HTTP server, 20 routes, RFC 9457, /query, /mcp, SQLite WAL |
| `storage` | 3 | 64 | 0 | 3 | 🔌 Local + Bridge | `harbor-orchestrator` | Bounded-FD log actor, ATIF-v2.0 & result.json persistence; cloud object storage bridge Python |
| `tasks` | 1 | 697 | 5 | 18 | ✅ Native Core | `harbor-core / harbor-orchestrator` | task.toml parsing, TaskRefConfig, task_cache |
| `trial` | 14 | 5,424 | 19 | 241 | ✅ Native Rust | `harbor-orchestrator` | JoinSet multi-core TrialQueue, retries, backoff, agent pools, regrade short-circuit |
| `upload` | 3 | 869 | 4 | 20 | ⚠️ Python Bridge | `hybrid` | Remote result uploader |
| `utils` | 19 | 3,611 | 5 | 127 | ✅ Native Core + PyO3 | `harbor-core / harbor-py` | pass@k, redaction, safe tar filter, symlink cleanup, SHA-256 digest, templating |
| `verifier` | 3 | 457 | 2 | 4 | ✅ Native Rust | `harbor-verifier` | test.sh runner, reward.txt/json parser, RewardKit aggregations |
| `viewer` | 17 | 5,947 | 15 | 207 | 🔌 Guarded Stub + Bridge | `harbor-cli` | Loopback-guarded `harbor view`; full web UI bridges Python |

### Source Tree (`src/harbor/`)

```text
src/harbor/ (479 files, 214,124 LOC)
├── (root)/ [8 files, 4,812 LOC] — ✅ Native Rust (harbor-core)
│   ├── __init__.py
│   ├── client.py
│   ├── constants.py
│   ├── job.py
│   ├── job_diff.py
│   ├── job_plan.py
│   ├── skills.py
│   └── telemetry.py
├── agents/ [92 files, 66,461 LOC] — 🔌 Native Core + Bridge (harbor-agents)
│   ├── agents/agent_auth_resolution.py
│   ├── agents/base.py
│   ├── agents/capabilities.py
│   ├── agents/computer_1/__init__.py
│   ├── agents/computer_1/compaction.py
│   ├── agents/computer_1/computer_1.py
│   ├── agents/computer_1/providers/__init__.py
│   ├── agents/computer_1/providers/anthropic.py
│   └── ... (+84 more files in docs/upstream_tree_inventory.json)
├── analyze/ [7 files, 1,023 LOC] — ⚠️ Python Bridge (hybrid)
│   ├── analyze/__init__.py
│   ├── analyze/analyze-task-template/tests/validate.py
│   ├── analyze/analyzer.py
│   ├── analyze/check-task-template/tests/validate.py
│   ├── analyze/checker.py
│   ├── analyze/models.py
│   └── analyze/prompts/__init__.py
├── api/ [4 files, 233 LOC] — ✅ Native Rust (harbor-server)
│   ├── api/__init__.py
│   ├── api/client.py
│   ├── api/encoding.py
│   └── api/packages.py
├── auth/ [10 files, 1,028 LOC] — ⚠️ Python Bridge (hybrid)
│   ├── auth/__init__.py
│   ├── auth/client.py
│   ├── auth/constants.py
│   ├── auth/credentials.py
│   ├── auth/errors.py
│   ├── auth/flows.py
│   ├── auth/keys.py
│   ├── auth/oauth.py
│   └── ... (+2 more files in docs/upstream_tree_inventory.json)
├── bridges/ [3 files, 364 LOC] — ⚠️ Python Bridge (hybrid)
│   ├── bridges/__init__.py
│   ├── bridges/acp.py
│   └── bridges/base.py
├── cli/ [57 files, 26,891 LOC] — ✅ Native Core + Compat Aliases (harbor-cli)
│   ├── cli/adapter_review.py
│   ├── cli/adapter_wizard.py
│   ├── cli/adapters.py
│   ├── cli/add.py
│   ├── cli/admin/admin.py
│   ├── cli/agent_auth_resolution.py
│   ├── cli/agents.py
│   ├── cli/analyze.py
│   └── ... (+49 more files in docs/upstream_tree_inventory.json)
├── compile/ [5 files, 486 LOC] — ⚠️ Python Bridge (hybrid)
│   ├── compile/__init__.py
│   ├── compile/compiled-task-template/tests/promote_reward_artifact.py
│   ├── compile/compiled-task-template/tests/validate_artifact_schemas.py
│   ├── compile/compiler.py
│   └── compile/environment.py
├── db/ [2 files, 911 LOC] — ✅ Native Rust (harbor-server)
│   ├── db/__init__.py
│   └── db/types.py
├── download/ [2 files, 743 LOC] — ⚠️ Python Bridge (hybrid)
│   ├── download/__init__.py
│   └── download/downloader.py
├── environments/ [99 files, 69,491 LOC] — 🔌 Native Docker/Mock + Bridge (harbor-runtime)
│   ├── environments/aca_sandbox.py
│   ├── environments/ack.py
│   ├── environments/apple_container.py
│   ├── environments/base.py
│   ├── environments/beam.py
│   ├── environments/blaxel.py
│   ├── environments/boxd.py
│   ├── environments/capabilities.py
│   └── ... (+91 more files in docs/upstream_tree_inventory.json)
├── exec/ [2 files, 207 LOC] — ✅ Native Rust (harbor-runtime)
│   ├── exec/__init__.py
│   └── exec/executor.py
├── hosted/ [11 files, 1,371 LOC] — ⚠️ Python Bridge (hybrid)
│   ├── hosted/__init__.py
│   ├── hosted/api.py
│   ├── hosted/api_errors.py
│   ├── hosted/cancel.py
│   ├── hosted/config.py
│   ├── hosted/credential_proxy.py
│   ├── hosted/preflight.py
│   ├── hosted/registry_credentials.py
│   └── ... (+3 more files in docs/upstream_tree_inventory.json)
├── hub/ [8 files, 2,460 LOC] — ⚠️ Python Bridge (hybrid)
│   ├── hub/__init__.py
│   ├── hub/agent_catalog.py
│   ├── hub/collections.py
│   ├── hub/copy.py
│   ├── hub/leaderboards.py
│   ├── hub/models.py
│   ├── hub/share_links.py
│   └── hub/snapshots.py
├── lint/ [7 files, 1,818 LOC] — ✅ Native Rust (harbor-lint)
│   ├── lint/__init__.py
│   ├── lint/builtin.py
│   ├── lint/compose.py
│   ├── lint/models.py
│   ├── lint/rules.py
│   ├── lint/runner.py
│   └── lint/task.py
├── llms/ [6 files, 1,766 LOC] — ✅ Native Core (OpenAI HTTP) (harbor-agents)
│   ├── llms/base.py
│   ├── llms/chat.py
│   ├── llms/lite_llm.py
│   ├── llms/litellm_config.py
│   ├── llms/tinker.py
│   └── llms/utils.py
├── mappers/ [1 files, 525 LOC] — ⚠️ Python Bridge (hybrid)
│   └── mappers/terminal_bench.py
├── metrics/ [7 files, 180 LOC] — ✅ Native Rust (harbor-core / harbor-verifier)
│   ├── metrics/base.py
│   ├── metrics/factory.py
│   ├── metrics/max.py
│   ├── metrics/mean.py
│   ├── metrics/min.py
│   ├── metrics/sum.py
│   └── metrics/uv_script.py
├── models/ [55 files, 8,237 LOC] — ✅ Native Rust (harbor-core)
│   ├── models/agent/acp_source.py
│   ├── models/agent/context.py
│   ├── models/agent/name.py
│   ├── models/agent/rollout_detail.py
│   ├── models/agent/trajectory_config.py
│   ├── models/asp.py
│   ├── models/bridge.py
│   ├── models/compile/__init__.py
│   └── ... (+47 more files in docs/upstream_tree_inventory.json)
├── publisher/ [3 files, 655 LOC] — ⚠️ Python Bridge (hybrid)
│   ├── publisher/__init__.py
│   ├── publisher/packager.py
│   └── publisher/publisher.py
├── registry/ [9 files, 1,039 LOC] — 🔌 Local + Bridge (harbor-orchestrator)
│   ├── registry/__init__.py
│   ├── registry/client/__init__.py
│   ├── registry/client/base.py
│   ├── registry/client/factory.py
│   ├── registry/client/git_repo.py
│   ├── registry/client/harbor/harbor.py
│   ├── registry/client/json.py
│   ├── registry/client/package.py
│   └── ... (+1 more files in docs/upstream_tree_inventory.json)
├── server/ [21 files, 6,354 LOC] — ✅ Native Rust (harbor-server)
│   ├── server/__init__.py
│   ├── server/_telemetry_sender.py
│   ├── server/app.py
│   ├── server/database.py
│   ├── server/downloads.py
│   ├── server/errors.py
│   ├── server/executor.py
│   ├── server/listing.py
│   └── ... (+13 more files in docs/upstream_tree_inventory.json)
├── storage/ [3 files, 64 LOC] — 🔌 Local + Bridge (harbor-orchestrator)
│   ├── storage/__init__.py
│   ├── storage/api.py
│   └── storage/package_downloads.py
├── tasks/ [1 files, 697 LOC] — ✅ Native Core (harbor-core / harbor-orchestrator)
│   └── tasks/client.py
├── trial/ [14 files, 5,424 LOC] — ✅ Native Rust (harbor-orchestrator)
│   ├── trial/artifact_handler.py
│   ├── trial/deadline.py
│   ├── trial/errors.py
│   ├── trial/hooks.py
│   ├── trial/multi_step.py
│   ├── trial/network_policy.py
│   ├── trial/queue.py
│   ├── trial/regrade.py
│   └── ... (+6 more files in docs/upstream_tree_inventory.json)
├── upload/ [3 files, 869 LOC] — ⚠️ Python Bridge (hybrid)
│   ├── upload/__init__.py
│   ├── upload/auth.py
│   └── upload/uploader.py
├── utils/ [19 files, 3,611 LOC] — ✅ Native Core + PyO3 (harbor-core / harbor-py)
│   ├── utils/async_cleanup.py
│   ├── utils/atif_conversion.py
│   ├── utils/container_cache.py
│   ├── utils/env.py
│   ├── utils/file_selection.py
│   ├── utils/file_staging.py
│   ├── utils/git.py
│   ├── utils/import_path.py
│   └── ... (+11 more files in docs/upstream_tree_inventory.json)
├── verifier/ [3 files, 457 LOC] — ✅ Native Rust (harbor-verifier)
│   ├── verifier/base.py
│   ├── verifier/factory.py
│   └── verifier/verifier.py
└── viewer/ [17 files, 5,947 LOC] — 🔌 Guarded Stub + Bridge (harbor-cli)
    ├── viewer/__init__.py
    ├── viewer/api_adapter.py
    ├── viewer/artifacts.py
    ├── viewer/comparison.py
    ├── viewer/gateway.py
    ├── viewer/models.py
    ├── viewer/queries.py
    ├── viewer/scanner.py
    └── ... (+9 more files in docs/upstream_tree_inventory.json)
```

## 4. Test Case Tree (Mermaid)

```mermaid
flowchart LR
    TROOT["tests/ (643 files, 11,125 test_* funcs / 16,492 pytest cases)"]
    T_integration["integration/ (32 files, 141 funcs)"]
    TROOT --> T_integration
    TS_integration_environments["environments (15f / 53t)"]
    T_integration --> TS_integration_environments
    TS_integration_lint["lint (1f / 43t)"]
    T_integration --> TS_integration_lint
    TS_integration_trial["trial (1f / 26t)"]
    T_integration --> TS_integration_trial
    TS_integration_other["other (10f / 14t)"]
    T_integration --> TS_integration_other
    TS_integration_agent["agent (2f / 2t)"]
    T_integration --> TS_integration_agent
    TS_integration_windows["windows (2f / 2t)"]
    T_integration --> TS_integration_windows
    TS_integration_trajectory["trajectory (1f / 1t)"]
    T_integration --> TS_integration_trajectory
    T_runtime["runtime/ (12 files, 26 funcs)"]
    TROOT --> T_runtime
    TS_runtime_other["other (8f / 18t)"]
    T_runtime --> TS_runtime_other
    TS_runtime_agents["agents (2f / 4t)"]
    T_runtime --> TS_runtime_agents
    TS_runtime_agent["agent (1f / 3t)"]
    T_runtime --> TS_runtime_agent
    TS_runtime_regrade["regrade (1f / 1t)"]
    T_runtime --> TS_runtime_regrade
    T_unit["unit/ (599 files, 10,958 funcs)"]
    TROOT --> T_unit
    TS_unit_environments["environments (106f / 3,543t)"]
    T_unit --> TS_unit_environments
    TS_unit_agents["agents (195f / 3,361t)"]
    T_unit --> TS_unit_agents
    TS_unit_cli["cli (75f / 1,087t)"]
    T_unit --> TS_unit_cli
    TS_unit_models["models (48f / 589t)"]
    T_unit --> TS_unit_models
    TS_unit_trial["trial (28f / 322t)"]
    T_unit --> TS_unit_trial
    TS_unit_other["other (23f / 254t)"]
    T_unit --> TS_unit_other
    TS_unit_server["server (13f / 210t)"]
    T_unit --> TS_unit_server
    TS_unit_viewer["viewer (18f / 187t)"]
    T_unit --> TS_unit_viewer
    TS_unit_rest["+27 other groups (93f / 1,405t)"]
    T_unit --> TS_unit_rest
```

## 5. Complete Test Case Tree Breakdown (`tests/`)

### `integration/` — 32 files, 141 `test_*` functions, 9,318 LOC

| Subsystem Group | Test Files | `test_*` Functions | Mapped `harbor-rs` Test Suite |
|---|---:|---:|---|
| `environments` | 15 | 53 | `crates/harbor-runtime/tests/runtime_tests.rs` |
| `lint` | 1 | 43 | `crates/harbor-lint/tests/lint_tests.rs` |
| `trial` | 1 | 26 | `crates/harbor-orchestrator/tests/orchestrator_tests.rs` |
| `other` | 10 | 14 | `Python bridge / upstream pytest` |
| `agent` | 2 | 2 | `Python bridge / upstream pytest` |
| `windows` | 2 | 2 | `Python bridge / upstream pytest` |
| `trajectory` | 1 | 1 | `Python bridge / upstream pytest` |

### `runtime/` — 12 files, 26 `test_*` functions, 2,503 LOC

| Subsystem Group | Test Files | `test_*` Functions | Mapped `harbor-rs` Test Suite |
|---|---:|---:|---|
| `other` | 8 | 18 | `Python bridge / upstream pytest` |
| `agents` | 2 | 4 | `crates/harbor-agents/tests/agent_tests.rs` |
| `agent` | 1 | 3 | `Python bridge / upstream pytest` |
| `regrade` | 1 | 1 | `Python bridge / upstream pytest` |

### `unit/` — 599 files, 10,958 `test_*` functions, 258,396 LOC

| Subsystem Group | Test Files | `test_*` Functions | Mapped `harbor-rs` Test Suite |
|---|---:|---:|---|
| `environments` | 106 | 3,543 | `crates/harbor-runtime/tests/runtime_tests.rs` |
| `agents` | 195 | 3,361 | `crates/harbor-agents/tests/agent_tests.rs` |
| `cli` | 75 | 1,087 | `crates/harbor-cli/tests/cli_tests.rs` |
| `models` | 48 | 589 | `crates/harbor-core/tests/core_tests.rs` |
| `trial` | 28 | 322 | `crates/harbor-orchestrator/tests/orchestrator_tests.rs` |
| `other` | 23 | 254 | `Python bridge / upstream pytest` |
| `server` | 13 | 210 | `crates/harbor-server/tests/server_tests.rs` |
| `viewer` | 18 | 187 | `Python bridge / upstream pytest` |
| `env` | 7 | 154 | `Python bridge / upstream pytest` |
| `lint` | 3 | 139 | `crates/harbor-lint/tests/lint_tests.rs` |
| `agent` | 4 | 104 | `Python bridge / upstream pytest` |
| `regrade` | 3 | 103 | `Python bridge / upstream pytest` |
| `job` | 12 | 96 | `Python bridge / upstream pytest` |
| `hosted` | 8 | 92 | `Python bridge / upstream pytest` |
| `utils` | 10 | 83 | `crates/harbor-core/tests/core_tests.rs + tests/compat/test_pyo3_full.py` |
| `auth` | 8 | 82 | `Python bridge / upstream pytest` |
| `llms` | 7 | 67 | `Python bridge / upstream pytest` |
| `upload` | 2 | 66 | `Python bridge / upstream pytest` |
| `publish` | 3 | 55 | `Python bridge / upstream pytest` |
| `adapters` | 2 | 54 | `Python bridge / upstream pytest` |
| `hub` | 2 | 43 | `Python bridge / upstream pytest` |
| `registry` | 4 | 35 | `Python bridge / upstream pytest` |
| `atif` | 3 | 33 | `Python bridge / upstream pytest` |
| `step_path` | 1 | 31 | `Python bridge / upstream pytest` |
| `mappers` | 1 | 30 | `Python bridge / upstream pytest` |
| `trajectory` | 1 | 27 | `Python bridge / upstream pytest` |
| `verifier` | 3 | 25 | `crates/harbor-verifier/tests/verifier_tests.rs` |
| `download` | 1 | 24 | `Python bridge / upstream pytest` |
| `pass_at_k` | 1 | 17 | `Python bridge / upstream pytest` |
| `publisher` | 2 | 12 | `Python bridge / upstream pytest` |
| `compile` | 1 | 9 | `Python bridge / upstream pytest` |
| `min_reward` | 1 | 9 | `Python bridge / upstream pytest` |
| `templating` | 1 | 8 | `Python bridge / upstream pytest` |
| `adapter` | 1 | 4 | `Python bridge / upstream pytest` |
| `metric` | 1 | 3 | `Python bridge / upstream pytest` |

