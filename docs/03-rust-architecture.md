# Harbor-rs Architecture: Achieving ≥100x Single-Instance Scaling

## 1. Design Principles

1. **Wire & Data Compatibility First**: Exact parity with `harbor-framework/harbor v0.31.0` (`40e9424`) across:
   - CLI tree, flags, aliases, exit codes, output schemas (`task.toml`, `job.yaml`, `job.lock`, `result.json`, `ATIF v2`)
   - `harbor serve` REST API (`Harbor-API-Version: 2026-11-21`, RFC 9457 `application/problem+json` with `_tag`, `Idempotency-Key`, Bearer `HARBOR_API_KEY` + localhost guard, `/mcp` JSON-RPC)
   - SQLite storage schema (`SCHEMA_VERSION = 1`, exact table names and scoped public views with `current_owner_id()`)
   - Python SDK compatibility (`Harbor`, `AsyncHarbor`) and PyO3 drop-in module (`_harbor_rs` / `harbor_rs`)
2. **Eliminate Every Upstream Bottleneck**:
   - Replace `docker compose` CLI subprocess chains with a **pooled async Unix-socket Docker Engine API client** (`DirectDockerEnvironment`).
   - Replace per-trial bridge networks (Docker's ~29–31 subnet pool ceiling) with **`NetworkMode: "none"`** (for `no-network`) and a **shared `/16` bridge network** (`harbor-shared-net`, 65,534 IPs) for `public`, plus shared egress proxy support.
   - Replace single-threaded Python `asyncio` + GIL with **Tokio multi-threaded work-stealing runtime**.
   - Replace unbounded per-trial file handles with **automatic `RLIMIT_NOFILE` raise** + **bounded-FD async log actor** (LRU cache capped at 128 open FDs).
   - Replace `FileLock` + synchronous `sqlite3` writes with **SQLite WAL + dedicated write-coalescing batcher actor + concurrent read pool + lock-free `DashMap` hot state**.
   - Replace ~900 ms Python cold-start with a **single native Rust binary (~5 ms cold-start)**.

---

## 2. Crate Layout (`Cargo.toml` workspace)

```
harbor_rust/
├── Cargo.toml
├── crates/
│   ├── harbor-core/          # Domain models, schemas, ATIF v2, metrics/pass@k, tar data-filter, redaction, templating
│   ├── harbor-runtime/       # DirectDockerEnvironment (Unix socket HTTP/1.1 pool), MockEnvironment, CloudHttpEnvironment
│   ├── harbor-agents/        # All 52 AgentName schemas, nop, oracle, terminus-2 (async reqwest), installed templates
│   ├── harbor-verifier/      # test.sh runner, reward.txt/reward.json parser, RewardKit aggregations
│   ├── harbor-orchestrator/  # TrialQueue, Trial, Job, bounded-FD log actor, RLIMIT_NOFILE guard
│   ├── harbor-lint/          # Parallel (rayon) static task/Dockerfile/compose linter
│   ├── harbor-server/        # Axum REST API (22 routes), SQLite WAL batcher, MCP JSON-RPC, Viewer server
│   ├── harbor-cli/           # Standalone `harbor` binary (clap, all 28+ commands + plural aliases)
│   └── harbor-py/            # PyO3 native extension `_harbor_rs` + maturin packaging
├── python/harbor_rs/         # Drop-in Python acceleration shim
├── benchmarks/               # Reproducible upstream vs Rust benchmark suite
└── tests/compat/             # Differential CLI + upstream Harbor/AsyncHarbor SDK tests
```

---

## 3. Core Scaling Innovations

### 3.1 Pooled Direct Docker Engine API (`harbor-runtime`)
- Communicates directly over `/var/run/docker.sock` (or `DOCKER_HOST` / Podman rootless socket) using persistent HTTP/1.1 keep-alive connections (`tokio::net::UnixStream`).
- Zero `docker compose` plugin dependency and zero process forks per trial.
- Full Docker multiplexed stream frame decoder (`[stream_type: u8, 0, 0, 0, length: u32be]`).
- Built-in single-flight image pull/build locking via `DashMap<String, Arc<tokio::sync::Mutex<()>>>`.
- Optional **pre-warmed container pool** (`pool_size`) for sub-20 ms trial checkout.
- Breaks the 29–31 bridge network ceiling:
  - `public` → Docker default `bridge` or managed shared `/16` bridge (`harbor-shared-net`).
  - `no-network` → native Docker `NetworkMode: "none"`.
  - `allowlist` → structured egress policy hook (compatible with sidecar or shared proxy).

### 3.2 Bounded-FD Async Log Actor & `RLIMIT_NOFILE` Guard (`harbor-orchestrator`)
- On startup, automatically raises `RLIMIT_NOFILE` soft limit to `min(hard_limit, 1_048_576)`.
- Routes all trial log writes through an async bounded MPSC actor owning an LRU cache of **at most 128 open file descriptors**.
- Result: running **100,000 concurrent trials** keeps total open FDs well below 250 — eliminating `EMFILE` crashes entirely.

### 3.3 Write-Coalesced SQLite WAL Server (`harbor-server`)
- Exact upstream `SCHEMA_VERSION = 1` tables & public views (`job`, `rollout`, `rollout_reward`, `rollout_step`, `rollout_error`, `rollout_artifact`) with `current_owner_id()` registered on every connection.
- `PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA mmap_size=268435456; PRAGMA busy_timeout=5000;`.
- Dedicated async writer thread coalesces concurrent mutations into batched transactions (up to 64 ops or 2 ms window).
- Pool of concurrent read-only SQLite connections handles `GET /jobs`, `GET /rollouts`, `POST /query` without blocking writers.
- Lock-free `DashMap` caches live job/rollout counts and idempotency keys.

### 3.4 Target Quantitative SLOs (vs Upstream Baseline)

| Metric | Upstream Python (`v0.31.0`) | Rust Target (`harbor-rs`) | Improvement Target |
|---|---:|---:|---:|
| CLI cold start (`--version` / `--help`) | 900–927 ms | < 10 ms | **≥90–150x** |
| Static lint (100 tasks) | 89.25 tasks/s | > 10,000 tasks/s | **≥100x** |
| Orchestrator concurrent trials | ~250–500 (lag >1.3–2.6s, ~132 t/s) | **≥100,000** (< 50 ms lag) | **≥200x** |
| Orchestrator throughput (50ms mock) | 132.75 trials/s | > 50,000 trials/s | **≥300x** |
| `harbor serve` startup | 2,312 ms | < 50 ms | **≥45x** |
| `harbor serve` idle RSS | 172.2 MB | < 20 MB | **≥8x less** |
| `harbor serve` HTTP saturation | c=100 (77.6 QPS, errors) | c=1,000+ (0 errors) | **≥10–100x** |
| `harbor serve` `GET /agents` QPS | 1,331 QPS (peak @ c=50) | > 50,000 QPS | **≥35x** |
| Local Docker network ceiling | ~29–31 bridge networks | 65,534 (shared `/16` / `none`) | **≥2,000x** |
