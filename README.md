# harbor-rs

[中文说明](README.zh-CN.md) | [Migration Guide](docs/MIGRATION.md) | [Compatibility Matrix](docs/COMPATIBILITY.md) | [Benchmark Report](docs/04-rust-vs-upstream-benchmark-report.md)

High-performance Rust rewrite and drop-in accelerator for [`harbor-framework/harbor`](https://github.com/harbor-framework/harbor) (`v0.31.0`, commit `40e9424`).

## Measured Performance (`harbor-rs` vs Python `harbor v0.31.0`)

Measured on Linux 6.8 (32 cores, 125 GiB RAM, Docker 29.1.3):

| Metric | Python Harbor (`v0.31.0`) | `harbor-rs` (Rust) | Speedup / Gain |
|---|---:|---:|---:|
| Orchestrator max concurrent trials | ~250–500 (lag >1.3–2.6s) | **100,000** (lag 84.8 ms, 0 errors) | **≥200–400×** |
| Orchestrator throughput (50ms mock) | 132.75 trials/s | **293,750.84 trials/s** | **2,213×** |
| Open FDs @ peak concurrency | 510 (@ n=500) | **12 FDs** (@ n=100,000) | **≥8,300×** |
| Orchestrator RSS | 107.8 MB (@ n=500) | **7.1 MB** (@ 500) / **42.8 MB** (@ 100k) | **15× less** |
| CLI cold start (`--version` / `--help`) | 900.66 / 927.16 ms | **3.12 / 3.09 ms** | **289–300× faster** |
| Parallel static lint (100 tasks) | 89.25 tasks/s | **12,087.0 tasks/s** | **135.4× faster** |
| `TrialResult` JSON parse (5,000 items) | 22,226.8 /s | **583,822.4 /s** | **26.3× faster** |
| `harbor serve` cold startup | 2,311.9 ms | **51.87 ms** | **44.6× faster** |
| `harbor serve` idle RSS | 172.2 MB | **10.5 MB** | **16.4× less** |
| `harbor serve` raw keep-alive (`GET /agents`) | 1,554.4 QPS (@ c=50) | **55,209.3 QPS** (@ c=100) | **35.5× faster** |
| `harbor serve` stability | Collapses @ c=100–250 | **0 errors @ c=1,000** | **≥10×** |
| Local Docker network ceiling | **28** networks (Compose) | **65,534** (shared `/16` / `none`) | **≥2,340×** |

## Seamless One-Command Install

```bash
curl -fsSL https://raw.githubusercontent.com/fengshoubo/harbor-rs/main/scripts/install.sh | sh -s -- --backup-python
```

### Other Install Methods

- **Cargo**: `cargo build --release --bin harbor`
- **Python accelerator wheel (`harbor-rs`)**: `pip install harbor-rs` (or `maturin build --release`)
- **Docker**: `docker build -t harbor-rs . && docker run -p 8390:8390 harbor-rs`

## Quick Start

```bash
# Inspect registries (3 ms cold start)
harbor agent list
harbor environment list

# Run local Docker trials without `docker compose`
harbor run --path benchmarks/tasks/tiny-echo --agent oracle --env docker --n-concurrent 32

# Start drop-in HTTP + MCP server (100% compatible with Python `Harbor` SDK)
export HARBOR_API_KEY="$(openssl rand -hex 32)"
harbor serve --data-dir .harbor --host 127.0.0.1 --port 8390

# Reproduce 100,000-trial orchestrator stress test
harbor bench-orchestrator --n-concurrent 100000 --total-trials 100000 --delay-ms 50
```

## Documentation

- [Upstream Feature Survey](docs/01-harbor-feature-survey.md)
- [Upstream Baseline Benchmarks](docs/02-baseline-benchmark-report.md)
- [Rust Architecture](docs/03-rust-architecture.md)
- [Rust vs Upstream Benchmark Report](docs/04-rust-vs-upstream-benchmark-report.md)
- [Test Parity Report](docs/05-test-parity-report.md)
- [Seamless Migration & Rollback Guide](docs/MIGRATION.md)
- [Compatibility Matrix](docs/COMPATIBILITY.md)

## License

Apache-2.0 — see [LICENSE](LICENSE) and [NOTICE](NOTICE).
