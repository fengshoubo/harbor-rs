# harbor-rs

[中文说明](README.zh-CN.md) | [Migration Guide](docs/MIGRATION.md) | [Compatibility Matrix](docs/COMPATIBILITY.md) | [Real 1,000+ Task LLM Benchmark](docs/06-real-llm-1000-tasks-benchmark.md) | [200–300 Turn Bottleneck & Optimization](docs/07-200turn-bottleneck-and-optimization.md) | [Upstream Feature & Test Trees](docs/08-upstream-feature-and-test-tree.md) | [Coverage & Floor Speed](docs/09-coverage-and-floor-speed-report.md) | [10k Real Scale & 136 Corner Cases](docs/10-10k-real-scale-complexity-and-corner-cases.md) | [DCD Deployment & DinD Stress Test](docs/11-dcd-deployment-and-stress-test.md)

High-performance Rust rewrite and drop-in accelerator for [`harbor-framework/harbor`](https://github.com/harbor-framework/harbor) (`v0.31.0`, commit `40e9424`).

## 1. Real 1,000+ Harbor Tasks + Real HTTP Mock-LLM + Real ATIF v2 Storage

Tested on [`camel-ai/seta-env`](https://github.com/camel-ai/seta-env) (**1,376 real Harbor tasks**, 0 parse errors) hitting a real local HTTP OpenAI-compatible Mock-LLM (`harbor mock-llm`: 5 turns/rollout, 10 ms/turn, 4,635 B JSON payload modeled on real local trajectory stats) and writing real `ATIF-v2.0` `agent/trajectory.json`, `result.json`, and `verifier/reward.txt` to disk:

| Workload | Python Harbor (`v0.31.0`) | `harbor-rs` (Rust) | Measured Gain |
|---|---:|---:|---:|
| **1,000 real tasks @ `c=500`** (5,000 LLM calls, 27 MB disk) | 33.256 s (30.1 r/s, 150.4 LLM QPS) | **0.608 s (1,645.4 r/s, 8,227.1 LLM QPS)** | **54.7× faster** |
| Peak RSS on 1,000 real tasks @ `c=500` | 389.7 MB | **99.8 MB** | **3.9× less RAM** |
| All **1,376 real tasks @ `c=1,376`** (6,880 LLM calls, 37 MB disk) | Hits `ulimit -Sn 1024` (1,012 FDs @ c=500!) | **0.918 s (1,499.4 r/s, 7,496.9 QPS, 0 err)** | **Auto FD raise** |
| **5,000 real rollouts @ `c=2,000`** (25,000 LLM calls, 135 MB disk) | Hits FD ceiling | **2.525 s (1,980.0 r/s, 9,900.2 QPS, 0 err)** | **24.85M tokens tracked** |
| **64 real Docker containers + 5-turn Mock-LLM + `test.sh`** | Fails w/o `docker compose` (28-net limit) | **8.803 s (64/64 reward=1.0, 11.4 MB RSS)** | **Zero Compose** |

## 1b. 200–300 Turn High-Concurrency Rollouts (`c = 1,000 → 8,000`)

Multi-core `JoinSet` scheduling, zero-clone incremental JSON/ATIF buffers, and 64-shard `h2c` (`--llm-http2`) unlocked another **16.9× – 18.9×** speedup on long multi-turn trajectories (see [full bottleneck analysis](docs/07-200turn-bottleneck-and-optimization.md)):

| Workload (Real `seta-env` + HTTP Mock-LLM + ATIF v2 Disk) | Baseline (`bb0e84f`) | Optimized `harbor-rs` | Speedup / Notes |
|---|---:|---:|---:|
| `500 × 200t`, `644 B`, `HTTP/1.1` (100k calls) | 30.346 s (3,295 QPS, 948 MB) | **1.679 s (59,545 QPS, 544 MB)** | **18.1× faster**, 5.33 GB/s |
| `1,000 × 200t`, `644 B`, `h2c` 64-shard (200k calls) | 60.486 s (3,307 QPS, 1,889 MB) | **3.579 s (55,886 QPS, 829 MB)** | **16.9× faster**, 204/75 FDs, 0 err |
| `1,000 × 300t`, `644 B`, `h2c` (300k calls, 40 GB wire) | — | **6.826 s (43,950 QPS, 5.87 GB/s)** | **0 err**, 261 MB disk |
| `500 × 200t`, `4,635 B` p95, `h2c` (100k calls, 46 GB wire) | — | **8.121 s (12,314 QPS, 5.70 GB/s)** | **0 err**, 64 MiB limit |
| **`8,000 × 200t`, `644 B`, `h2c` (1.6M calls, 143 GB wire)** | — | **30.004 s (53,326 QPS, 4.77 GB/s)** | **0 err**, 212/75 FDs, 1.40 GB disk |
| **`8,000 × 200t`, `644 B`, `h2c`, `ctx20` (1.6M calls)** | — | **9.536 s (167,791 QPS, 2.59 GB RSS)** | **3.15× vs full $O(T^2)$**, 0 err |
| **`2,000 × 200t`, `644 B`, `h2c`, `ctx20` (zero-`BTreeMap` ATIF)** | 2.261 s (176,946 QPS) | **2.154 s (185,728 QPS, 929 r/s)** | **+5.0%**, 0 err |

## 1c. Test Coverage (`llvm-cov`) & Lowest-Bound Speeds

- **Upstream inventory**: [`docs/08-upstream-feature-and-test-tree.md`](docs/08-upstream-feature-and-test-tree.md) (`479` `.py` files, `29` subsystems, `643` test files, `11,125` `test_*` functions / `16,492` pytest cases).
- **Rust tests & LLVM coverage**: [`docs/09-coverage-and-floor-speed-report.md`](docs/09-coverage-and-floor-speed-report.md) — **29/29** release Rust tests, **9/9** compat + PyO3 tests, **695/697** upstream core parity tests, **87.50% line / 88.35% function** real LLVM source-based coverage (5 modules at 100%).
- **Lowest-bound floors**: parallel `rayon` PyO3 `TrialResult` parse **864k–1.18M items/s** (**38.9×–53.2×** vs Pydantic), `1,376`-task parallel lint **60,225 tasks/s** (`22.8 ms`), `harbor serve` `bulk-500` submit **`22.11 ms`**, `200t h2c ctx20` peak **`185,728 QPS`**.

## 1d. 10,000 Real Tasks, `bwrap` Sandbox, `--llm-stateful` $O(T)$ & 136 Black-Box Corner Cases

See [`docs/10-10k-real-scale-complexity-and-corner-cases.md`](docs/10-10k-real-scale-complexity-and-corner-cases.md):

- **10,000 distinct tasks × real `bwrap` Linux namespace sandbox (`oracle`, `c=128`)**: **`49.0 s`** (`204.1` tasks/s, `60.0 MB` RSS, `0` errors).
- **10,000 distinct tasks × 5-turn HTTP Mock-LLM `h2c` × real `bwrap` (`terminus-2`, `c=128`)**: **`117.6 s`** (`50,000` HTTP calls, `79.5 MB` RSS, `0` errors).
- **10,000 tasks × 200 turns `--llm-stateful` `h2c` (`c=4,000`, 2,000,000 HTTP calls!)**: **`5.784 s` (`345,752 QPS`, `1,728.8` r/s, `1.30 GB` RSS, `207` FDs, `0` errors)** — **104.6× faster** than baseline!
- **128 real Docker OCI containers (`debian:trixie`, `c=64`, 5-turn Mock-LLM)**: **`15.056 s`**, 128/128 `reward=1.0`, `21.1 MB` RSS, `0` errors.
- **`harbor serve` 10,000-rollout SQLite CTE scaling**: submit in **`0.629 s`**, `GET /jobs?limit=20` `p50=35.3 ms` / `p99=53.5 ms`.
- **136/136 black-box corner cases passed (`6.73 s`)** across `task.toml`, paths, rewards, `bwrap`/`docker`, LLM/ATIF, lint, CLI guards (caught & fixed empty `HARBOR_API_KEY=""` bypass), REST/SQL-injection/MCP, security & retries.

## 1e. Distributed DCD Deployment & Live `k8s-dind-rsi-general` Stress Test

See [`docs/11-dcd-deployment-and-stress-test.md`](docs/11-dcd-deployment-and-stress-test.md) and [`dcd_pipe/harbor_rs_rollout/`](dcd_pipe/harbor_rs_rollout/):

- **TCP DinD Engine Client**: `DockerClient` supports `tcp://`, `http://`, and `unix://` (`DOCKER_HOST` / `DCD_PIPE_SANDBOX_HOST`), auto-pull on 404, `load_image()`, and `IPAM`-free bridge fallback.
- **Brokered DinD Pipe (`harbor_rs_rollout v7`)**: Embeds `harbor-rs` + static BusyBox (`7.1 MiB` gitignored asset) inside DCD `sandbox: true` worker pods using `ctx.sandbox.build/run` with explicit `memory_bytes=64 MiB` / `cpus=0.25` (**27×** container density vs broker's 1.72 GiB default).
- **1,000 real DinD containers** (`16w × 16c`): **`3.595 s`** max worker exec (**`278.2` c/s**, 1,000/1,000 `reward=1.0`, `0` errors).
- **1,000 real DinD containers** (`32w × 16c`): **`2.455 s`** max worker exec (**`407.4` c/s**, `660.5` c/s summed — `2.03×` scaling, `0` errors).
- **1,000 real DinD × 20-turn Mock-LLM** (`20,000` turns, `21,000` ATIF steps): **`3.611 s`** max worker exec (**`276.9` c/s**, `5,538` turns/s, `0` errors).
- **10,000 real DinD containers** (`64w × 16c` = **1,024 parallel**): **`25.357 s`** max worker exec (**`394.4` c/s**, 10,000/10,000 `reward=1.0`, `0` errors).
- **10,000 × 200-turn stateful `h2c` Mock-LLM** (`env=mock`, `16w × 128c`, **2,000,000 HTTP/2 turns**): **`3.252 s`** max worker exec (**`614,949 QPS`**, `3,074.8` r/s, 10,000/10,000 `reward=1.0`, `0` errors).

## 2. Synthetic Control-Plane & CLI Micro-Benchmarks

| Metric | Python Harbor (`v0.31.0`) | `harbor-rs` (Rust) | Speedup / Gain |
|---|---:|---:|---:|
| Synthetic orchestrator max concurrency (50ms mock) | ~250–500 (lag >1.3–2.6s) | **100,000** (lag 84.8 ms, 0 errors, 12 FDs) | **≥200–400×** |
| Synthetic orchestrator peak throughput | 132.75 trials/s | **293,750.84 trials/s** | **2,213×** |
| CLI cold start (`--version` / `--help`) | 900.66 / 927.16 ms | **3.12 / 3.09 ms** | **289–300× faster** |
| Parallel static lint (100 tasks) | 89.25 tasks/s | **12,087.0 tasks/s** | **135.4× faster** |
| `TrialResult` JSON parse (5,000 items) | 22,226.8 /s | **583,822.4 /s** | **26.3× faster** |
| `harbor serve` cold startup / idle RSS | 2,311.9 ms / 172.2 MB | **51.87 ms / 10.5 MB** | **44.6× / 16.4× less** |
| `harbor serve` raw keep-alive (`GET /agents`) | 1,554.4 QPS (@ c=50) | **55,209.3 QPS** (@ c=100; 0 err @ c=1,000) | **35.5× faster** |
| Local Docker network ceiling | **28** bridge networks | **65,534** (shared `/16` / `none`) | **≥2,340×** |

## Honest Feature Completeness & Boundaries

- **Native Rust & Real-Tested ✅**: CLI core (`run`, `job`, `init`, `lint`, `agent`, `environment`, `serve`, `view`, `mock-llm`, `bench-orchestrator`), multi-turn `terminus-2` (OpenAI-compatible `/v1/chat/completions`), real `ATIF-v2.0` trajectory disk storage, `oracle` & `nop` agents, direct pooled Unix-socket Docker/Podman API (no `docker compose`), `harbor serve` REST/RFC 9457/`Idempotency-Key`/`/query`/`/mcp` + SQLite WAL (`SCHEMA_VERSION = 1`), `tar` `data` filter, `pass@k`, RewardKit v0.31+ aggregations, PyO3 accelerator wheel (`harbor-rs`).
- **Hybrid Python Bridge / Roadmap 🔌**: Dockerfile `/build` from scratch, multi-service `docker-compose.yaml` + egress sidecar, 35+ third-party cloud SDK providers (Modal, SkyPilot, Daytona Python SDK, etc.), and 45+ installed CLI agent wrappers (`claude-code`, `codex`, etc.). Keep Python `harbor` installed alongside `harbor-rs` + `harbor_rs.install_shim()` if you need those.

## Seamless One-Command Install

```bash
curl -fsSL https://raw.githubusercontent.com/fengshoubo/harbor-rs/main/scripts/install.sh | sh -s -- --backup-python
```

- **Cargo**: `cargo build --release --bin harbor`
- **Python wheel**: `pip install harbor-rs` (or `maturin build --release`)
- **Docker**: `docker build -t harbor-rs . && docker run -p 8390:8390 harbor-rs`

## License

Apache-2.0 — see [LICENSE](LICENSE) and [NOTICE](NOTICE).
