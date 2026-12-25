# harbor-rs

[中文说明](README.zh-CN.md) | [Migration Guide](docs/MIGRATION.md) | [Compatibility Matrix](docs/COMPATIBILITY.md) | [Real 1,000+ Task LLM Benchmark](docs/06-real-llm-1000-tasks-benchmark.md)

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
