# Upstream Harbor Baseline Benchmark Report (`harbor-framework/harbor v0.31.0`)

- **Host**: Linux 6.8.0-138-generic, 32 CPU cores, 125.3 GiB RAM, 423 GB free NVMe, Docker 29.1.3 (overlayfs, cgroup v2, runc)
- **Host Limits**: `ulimit -Sn = 1024`, `ulimit -Hn = 1048576`
- **Upstream Commit**: `40e9424` (`harbor==0.31.0`, CPython 3.12.14)
- **Raw Data**: `benchmarks/results/baseline_*.json`, `benchmarks/results/upstream_pytest_baseline.txt`

---

## 1. Benchmark A — Local Docker Deployment Ceiling

- **Hard failure of upstream Harbor on this host**: `docker compose` CLI plugin is absent (`docker: unknown command: docker compose`). Because upstream `src/harbor/environments/docker/docker.py` unconditionally shells out to `docker compose`, **100% of local Docker trials fail**.
- **Empirical Docker per-trial bridge network ceiling**: Creating bridge networks (as `docker compose` does per trial project) hits a hard ceiling at **28 additional networks** on this host:
  ```
  Error response from daemon: all predefined address pools have been fully subnetted
  ```
  (31 total subnets default minus 3 pre-existing bridge networks = **28 max concurrent upstream Docker Compose trials** even with `docker compose` installed!)
- **Raw `docker` CLI subprocess baseline (`debian:trixie`, default bridge, labeled `harbor.bench=true`)**:

| Concurrency | Wall (s) | Succeeded | Failed | Throughput (trials/s) | p50 (s) | p99 (s) |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 0.520 | 1 | 0 | 1.92 | 0.303 | 0.303 |
| 4 | 0.756 | 4 | 0 | 5.29 | 0.442 | 0.479 |
| 8 | 1.400 | 8 | 0 | 5.71 | 0.643 | 1.158 |
| 16 | 2.411 | 16 | 0 | 6.63 | 1.571 | 2.117 |
| 32 | 4.682 | 32 | 0 | 6.83 | 2.704 | 4.429 |

*Throughput saturates at **~6.8 trials/s** due to CLI fork/exec overhead and per-call daemon serialization.*

---

## 2. Benchmark B — `TrialQueue` Orchestrator Concurrency Ceiling

Async `MockEnvironment` (50 ms start + 10 ms exec + 5 ms stop, `nop` agent, `ulimit -Sn 1024`):

| `n_concurrent` | Total Trials | Wall (s) | Throughput (trials/s) | Peak RSS (MB) | Delta RSS (MB) | Peak FDs | Max Event Loop Lag (ms) |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 10 | 100 | 1.365 | 73.26 | 68.2 | 7.7 | 20 | 95.57 |
| 50 | 250 | 1.918 | 130.37 | 74.0 | 5.8 | 60 | 259.84 |
| 100 | 500 | 3.786 | 132.08 | 81.6 | 7.6 | 110 | 481.41 |
| 250 | 1,000 | 7.918 | 126.30 | 98.3 | 16.7 | 260 | **1,297.10** |
| 500 | 1,000 | 7.533 | **132.75** | 107.8 | 9.5 | **510** | **2,650.18** |

**Key Bottlenecks**:
1. **Single-threaded Python `asyncio` + GIL**: Throughput flatlines at **~132 trials/s** regardless of concurrency from `n=50` to `n=500`.
2. **Linear event-loop stall**: ~5.2 ms stall per active trial — exceeds **1.3 s at n=250** and **2.65 s at n=500**.
3. **1:1 open FD growth**: `peak_fds = 10 + n_concurrent` → hits host default `ulimit -Sn 1024` around **~1,000 concurrent trials**.

---

## 3. Benchmark C — `harbor serve` Control Plane Ceiling

- **Cold startup time**: **2,311.9 ms** (2.3–2.5 s)
- **Idle RSS**: **172.2 MB**

| Endpoint | Concurrency | Total Reqs | Errors | QPS | p50 (ms) | p95 (ms) | p99 (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|
| `GET /agents` | 10 | 300 | 0 | 1,327.9 | 6.34 | 15.03 | 18.00 |
| `GET /agents` | 50 | 300 | 0 | 1,331.3 | 25.17 | 91.75 | 158.39 |
| `GET /agents` | 100 | 200 | 0 | 536.1 | 131.37 | 318.82 | 355.57 |
| `GET /agents` (overload run) | 100 | 500 | **81** | **77.6** | 67.90 | — | **5,219.0** |
| `GET /agents` (overload run) | 250 | 500 | **500** | **0.0** | **5,484.9** | — | **6,227.7** |
| `GET /jobs` | 10 | 200 | 0 | 629.9 | 12.17 | 32.09 | 67.00 |
| `GET /jobs` | 50 | 200 | 0 | 541.6 | 67.50 | 203.28 | 283.02 |
| `GET /jobs` | 100 | 150 | 0 | 509.2 | 137.59 | 268.40 | 280.39 |
| `POST /jobs/submit (dry_run)` | 10 | 50 | 0 | 80.6 | 115.56 | 159.30 | 160.25 |
| `POST /jobs/submit (dry_run)` | 50 | 50 | 0 | 88.6 | 431.53 | 555.07 | 558.34 |

**Key Ceiling**: Single-instance `harbor serve` collapses between **c=100 and c=250** concurrent HTTP clients under sustained load (and stops responding to clean SIGTERM).

---

## 4. Benchmark D — CLI Cold-Start, Linting & Data Parsing

| Benchmark | Measured Result |
|---|---:|
| `harbor --version` (10 runs) | **900.66 ms** median (min 888.09, p95 1,011.19) |
| `harbor --help` (10 runs) | **927.16 ms** median |
| `harbor agent list` (5 runs) | **914.50 ms** median |
| `harbor lint` (100 synthetic tasks) | **1.12 s** (**89.25 tasks/s**) |
| `TrialResult.model_validate_json` (5,000 items) | **0.225 s** (**22,226.8 parses/s**) |
| `compute_pass_at_k_by_evals` (10x over 10,000 trials) | **0.171 s** |

---

## 5. Upstream Unit Test Baseline (`tests/unit`, core deps)

Command: `pytest tests/unit -q -n auto` (excluding 20 optional cloud SDK test files whose extras are not installed):
- **14,831 passed**, 604 skipped, 419 failed (mostly optional SDK/network/provider-mock tests), 220 errors (e.g., `test_kernel.py` optional extra).
- Saved in `benchmarks/results/upstream_pytest_baseline.txt`.

---

## 6. Summary: Root Causes & ≥100x Rust Targets

| Dimension | Upstream Ceiling | Rust Target (≥100x) |
|---|---|---|
| Local Docker network pool | **28** concurrent Compose networks | **65,534** (shared `/16` / `none` mode, no Compose) |
| Orchestrator concurrent trials | **~250–500** (lag >1.3–2.6s, ~132 t/s) | **≥100,000** (<50 ms lag, >50k t/s) |
| `harbor serve` HTTP clients | **~50–100** (collapses at c=100–250) | **≥2,000+** concurrent, >50k QPS |
| CLI cold start | **900 ms** | **< 10 ms** (>90–150x faster) |
| Static lint throughput | **89 tasks/s** | **> 10,000 tasks/s** (>100x faster) |
| Open FDs per 1,000 active trials | **~1,010** (hits `ulimit -Sn 1024`) | **< 200** total (bounded-FD async log actor) |
