# Upstream Harbor Full Feature Survey (`harbor-framework/harbor`)

- **Upstream Commit**: `40e9424` (`main`, `v0.31.0` + unreleased changes)
- **Survey Date**: 2026-12-25
- **License**: Apache-2.0
- **Repository Scale**: 3,904 files (`src/harbor`: 541 files, `tests`: 700 files, `adapters`: 1,599 files, `packages`: 106 files)

---

## 1. Architecture Overview

Harbor is the Laude Institute's Python framework for evaluating and optimizing AI agents and LLMs inside sandboxed environments (the official harness for Terminal-Bench 2.0/2.1). Its core pipeline is:

```
Job (config, lock, metrics, resume)
 └─ TrialQueue (asyncio.Semaphore global + per-agent concurrency pools, retries, hooks)
     └─ Trial (single-step | multi-step | simulated-user | regrade)
         ├─ Environment (Docker/Podman/Singularity/Apple/Kata + 30+ cloud sandboxes)
         ├─ Agent (nop | oracle | terminus-2 | 50+ installed CLI/SDK agents)
         ├─ Verifier (test.sh | separate verifier env | RewardKit)
         └─ Artifacts, ATIF v2 Trajectory, Workspace Recording, Result JSON
```

Alongside the CLI orchestrator, Harbor ships a single-process **FastAPI + SQLite control plane (`harbor serve`)**, a **FastMCP server (`/mcp`)**, a **React/Vite + FastAPI viewer (`harbor view`)**, a **Python SDK (`Harbor` / `AsyncHarbor`)**, and **static linter (`harbor lint`)**.

---

## 2. CLI Surface (`src/harbor/cli/main.py`)

Primary commands (plus hidden plural aliases for backwards compatibility):

| Command | Alias(es) | Purpose |
|---|---|---|
| `harbor run` | alias for `harbor job start` | Start evaluation job locally or remotely (`--server`) |
| `harbor job` | `jobs` | `start`, `status`, `list`, `diff`, `plan`, `resume`, `schema`, `init`, `share`, etc. |
| `harbor trial` | `trials` | `start`, `list`, `inspect`, `regrade`, etc. |
| `harbor task` | `tasks` | Manage local/remote tasks |
| `harbor dataset` | `datasets` | `list`, `add`, `remove`, `official-config show/schema` |
| `harbor agent` | `agents` | `list`, `schema <name>` (built-in `options_model` JSON Schema) |
| `harbor environment` | `environments` | `list`, `schema <name>` |
| `harbor serve` | — | Start HTTP/WebSocket/MCP control plane (default `127.0.0.1:8390`) |
| `harbor view` | — | Start web trajectory viewer (requires `--dangerously-allow-remote` for non-loopback) |
| `harbor exec` | — | Run commands inside an ad-hoc task environment |
| `harbor lint` | — | Static checks on `task.toml`, Dockerfile, `docker-compose.yaml`, scripts |
| `harbor check` | — | LLM rubric quality check for tasks |
| `harbor analyze` | — | LLM-powered trajectory analysis |
| `harbor init` | — | Scaffold a new task or dataset |
| `harbor download` | — | Download task/dataset from registry/hub |
| `harbor publish` | — | Publish task/dataset to Harbor registry |
| `harbor upload` | — | Upload job results to Harbor Hub |
| `harbor sync` | — | Update task digests in a dataset manifest |
| `harbor add` / `remove` | hidden | Aliases for `dataset add` / `remove` |
| `harbor cache` | — | Manage `~/.cache/harbor` |
| `harbor auth` | — | OAuth / API key authentication |
| `harbor hub` | — | View Harbor Hub jobs, collections, leaderboards |
| `harbor version` | — | Package version management |
| `harbor plugins` | — | Manage job plugins |
| `harbor adapter` | `adapters` | Benchmark adapters (85+ bundled under `adapters/`) |
| `harbor sweeps` / `traces` | hidden | Successive sweeps and trace export |
| `harbor admin` | — | Administrative utilities |
| Global flags | `-v`/`--version`, `-h`/`--help` | Version printing and help |

---

## 3. Core Data Models & Standards (`src/harbor/models/`)

51 model files covering:
- **Task (`task.toml`)**: timeouts, resources (CPUs, memory, storage, GPU/TPU), OS (`linux`/`windows`), network policy (`public`, `no-network`, `allowlist`, phase-level policies), multi-step configs (`MultiStepRewardStrategy`), separate verifier environments (`VerifierEnvironmentMode`), artifact declarations, MCP servers.
- **Job (`job.yaml` / `job.toml` / `official-config.yaml`)**: task/dataset selectors, agent list, environment config, `n_concurrent_trials`, `RetryConfig` (`max_retries`, `min_wait_sec`, `wait_multiplier`, `max_wait_sec`, include/exclude exception types), metrics, `source_jobs` (regrade), `record` (workspace recording).
- **Lockfiles (`job.lock`, `trial.lock`)**: deterministic content-addressed digests of tasks/datasets/configs.
- **Results (`JobResult`, `TrialResult`, `StepResult`, `VerifierResult`)**: per-trial rewards map, timings, exception info, token usage (`n_input_tokens`, `n_cached_input_tokens`, `n_output_tokens`, `cost_usd`), eval stats, `pass@k`.
- **ATIF v2 (`models/trajectories/`)**: Agent Trajectory Interchange Format v2 schema with v1→v2 conversion, validation, multimodal media blocks (images/audio confined to trajectory directory, 20 MB cap).
- **Registry (`registry.json`)**: 13.6 MB catalog of datasets/benchmarks with digests and versions.

---

## 4. Execution Environments (`src/harbor/environments/`)

43 top-level environment modules + 9 package dirs (41 `EnvironmentType` enum values):
- **Local / Self-hosted**: `docker`, `podman`, `singularity`, `apple-container`, `kata`, `dind_compose`, `kernel_docker`.
- **Cloud / Sandbox Providers**: `daytona` (`v0`/`v2`), `e2b`, `modal`, `runloop`, `langsmith`, `ec2`, `gke`, `ack`, `openshift`, `novita`, `islo`, `tensorlake`, `cwsandbox`, `use-computer`, `cua-cloud`, `blaxel`, `opensandbox`, `beam`, `skypilot`, `hf-sandbox`, `hyperbrowser`, `vercel`, `runta`, `prime`, `thunder`, `mosaic`, `smol`, `sail`, `kernel`, `snowflake`, `boxd`, `superserve`, `aca-sandbox`, `sbx`.
- **Docker specifics (`environments/docker/docker.py`)**:
  - Uses `docker compose` CLI subprocesses for **every** trial lifecycle step (up/down/exec/cp).
  - Supports **egress-control sidecar** (`harbor-docker-egress-control-sidecar` with `NET_ADMIN`/`NET_RAW` + `gost` + DNS filtering) for `no-network` and `allowlist` policies.
  - Content-addressed image tags (`hb__<env_id>`) with class-level `asyncio.Lock` per image name.
  - Directory downloads use tar streams extracted with Python's `data` filter (clears SUID/SGID/sticky, group/other write, drops devices/FIFOs/escaping symlinks with warning).
  - Compose env vars passed via generated env file (not host process environment).

---

## 5. Agents (`src/harbor/agents/`)

52 `AgentName` built-ins including:
- Built-in direct: `nop`, `oracle`, `terminus`, `terminus-1`, `terminus-2`, `computer-1`, `dspy-rlm`.
- Installed CLI/SDK agents: `claude-code`, `codex`, `aider`, `openhands`, `openhands-sdk`, `gemini-cli`, `goose`, `opencode`, `opencode-v2`, `cursor-cli`, `cline-cli`, `qwen-coder`, `kimi-cli`, `kimi-code`, `copilot-cli`, `copilot-sdk`, `swe-agent`, `mini-swe-agent`, `trae-agent`, `devin`, `hermes`, `grok-build`, `junie`, `kiro-cli`, `antigravity-cli`, `antigravity-sdk`, `deepseek-harness`, `zcode`, `mimo`, `mcode`, `pi`, `vibe`, `muse-code`, `strands`, `fabric`, `langgraph`, `deerflow`, `nemo-agent`, `openclaw`, `rovodev-cli`, `cortex-code`, `code-puppy`, `eve`, `fx`, `fx-dev`, `acp`.
- **Breaking in v0.31+**: Built-in agents declare `options_model` (Pydantic) validated at preflight; unknown kwargs fail before environment startup; no default reasoning effort pinning.

---

## 6. Verifier, RewardKit & Metrics

- **Verifier (`src/harbor/verifier/`)**: executes `tests/test.sh`, reads `/logs/verifier/reward.txt` or `reward.json`. Supports separate verifier container environments and artifact transfer.
- **RewardKit (`packages/rewardkit/`)**: programmatic + LLM-judge scoring framework. Criteria grouped per Python file stem. Aggregations: `all-pass`, `any-pass`, `required-pass` (now strictly require score `>= 1.0`), `weighted-mean`, `threshold`. Multimodal trajectory media forwarded to `LLMJudge`.
- **Metrics (`src/harbor/metrics/`)**: `mean`, `min`, `max`, `sum`, `uv_script`, plus `pass@k` utility (`utils/pass_at_k.py`).

---

## 7. Control Plane Server (`src/harbor/server/`)

- **Framework**: FastAPI + Uvicorn + SQLite (`internal_job`, `internal_rollout_request`, `internal_rollout`, `internal_artifact`, plus public scoped views `job`, `rollout`, `rollout_reward`, `rollout_step`, `rollout_error`, `rollout_artifact`, `SCHEMA_VERSION = 1`).
- **Default constants**: `HARBOR_API_VERSION = "2026-11-21"`, `DEFAULT_SERVER_PORT = 8390`, `DEFAULT_MAX_CONCURRENT = 8092`, `DEFAULT_PAGE_SIZE = 50`, `MAX_PAGE_SIZE = 100`, `MAX_REQUEST_BYTES = 16 MiB`.
- **Security & Protocol**:
  - Bearer auth via `HARBOR_API_KEY` (keyless restricted to loopback `127.0.0.1`/`localhost`/`::1`).
  - `Harbor-API-Version` header validation on every request.
  - `Idempotency-Key` deduplication on submit/retry.
  - RFC 9457 `application/problem+json` error payloads with `_tag`.
- **HTTP Endpoints (22 routes)**:
  - Discovery: `GET /agents`, `GET /agents/{name}/options`, `GET /sandboxes`, `GET /sandboxes/{name}/options`
  - Query: `POST /query`, `GET /query/schema`
  - Files: `GET /download`, `POST /hub/jobs/{job_id}/upload`
  - Jobs: `POST /jobs/submit`, `GET /jobs/filters`, `GET /jobs/{job_id}`, `GET /jobs`, `POST /jobs/{job_id}/pause`, `POST /jobs/{job_id}/resume`, `POST /jobs/{job_id}/cancel`
  - Rollouts: `GET /rollouts/filters`, `GET /rollouts/{rollout_id}`, `GET /rollouts`, `POST /rollouts/{rollout_id}/pause`, `POST /rollouts/{rollout_id}/resume`, `POST /rollouts/{rollout_id}/cancel`, `POST /rollouts/{rollout_id}/retry`
- **MCP**: FastMCP mounted with `list_agents`, `get_agent_options`, `list_sandboxes`, `get_sandbox_options`, and job/rollout tools.
- **Inference Relay**: `/relay/...` proxy support with billing flags (`harbor` / `byok`).

---

## 8. Companion Packages & Features

- `packages/harbor-atif2otel`: Export ATIF trajectories to OpenTelemetry spans.
- `packages/harbor-langsmith`: LangSmith sandbox integration.
- `packages/rewardkit`: Scoring/judge library.
- **Workspace Record & Replay**: `--record` / `environment.record: true` captures workspace diffs per trajectory step (`trial/workspace_recording.py`, `trial/workspace_watcher.py`).
- **Security hardening in v0.31+**: tar `data` filter, symlink escape stripping, `harbor view --dangerously-allow-remote` guard, egress-control `NET_RAW` drop and strict DNS/ICMP filtering.

---

## 9. Structural Performance & Scaling Bottlenecks (Preview for Step 2)

1. **Per-trial `docker compose` subprocess forks**: Each Docker trial spawns multiple Python -> `docker compose` -> `docker` subprocess chains for build, up, exec, cp, down.
2. **Per-trial Docker bridge networks**: Default `docker compose` creates 1 bridge network per project, hitting Docker's default ~29–31 subnet pool exhaustion ceiling!
3. **Single-threaded Python `asyncio` + GIL**: Heavy Pydantic validation, JSON serialization, tar extraction, and hook dispatch share one OS thread.
4. **SQLite single-process serialization (`FileLock` + synchronous `sqlite3` writes)**: High-concurrency `harbor serve` submissions and rollout updates contend on a single DB lock without write coalescing.
5. **Unbounded file descriptors per active trial**: Logging handlers, subprocess pipes, and HTTP sockets quickly hit Linux default `ulimit -Sn 1024`.
6. **Python interpreter cold-start**: Importing `typer`, `pydantic`, `litellm`, `fastapi`, `fastmcp` adds substantial latency to every CLI invocation.
