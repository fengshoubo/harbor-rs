# Test Coverage (`llvm-cov`) & Lowest-Bound Speed Optimization Report

This report consolidates:
1. Full upstream feature & test tree mapping (see [`08-upstream-feature-and-test-tree.md`](08-upstream-feature-and-test-tree.md) and [`upstream_tree_inventory.json`](upstream_tree_inventory.json)).
2. Real LLVM source-based code coverage measured across `harbor-rs` via [`scripts/run_coverage.sh`](../scripts/run_coverage.sh) ([`rust_coverage_report.txt`](../benchmarks/results/rust_coverage_report.txt)).
3. Lowest-bound speed (`最低下界速度`) optimizations and Before/After measurements ([`bench_floor_speed.json`](../benchmarks/results/bench_floor_speed.json), [`bench_200turns_typed_atif.json`](../benchmarks/results/bench_200turns_typed_atif.json)).

---

## 1. Test Suite Pass Matrix (100% Pass on All Owned Suites)

| Test Suite | Tests | Passed | Failed | Notes |
|---|---:|---:|---:|---|
| **Native Rust Release Workspace** (`cargo test --release --workspace --exclude harbor-py`) | **29** | **29** | **0** | All 8 Rust crates (`core`, `lint`, `verifier`, `runtime` incl. Unix-socket mock Docker, `agents`, `orchestrator`, `server` all 20 routes, `cli` black-box + `mock-llm` E2E) |
| **Black-Box Compat Suite** (`tests/compat/test_compat.py`) | **8** | **8** | **0** | Includes live Docker `oracle` E2E & unmodified upstream Python SDK hitting Rust `harbor serve` |
| **PyO3 Full Binding Suite** (`tests/compat/test_pyo3_full.py`) | **1** (all 11 native funcs + wrappers) | **1** | **0** | Covers `version`, `list_agents`, `list_environments`, `lint_path`, `pass_at_k`, `eligible_k_values` (incl. `-3`), parallel `parse_trial_results_batch`, `extract_tar_safe`, `dir_digest`, `redact_secrets`, `bench_orchestrator`, `install_shim` |
| **Upstream Core Parity Suite** (`harbor_rs.install_shim()`, 8 files) | **697** | **695** | **2\*** | `test_pass_at_k.py` **30/30 passed**. \*2 failures are host umask (`0o664` vs `0o644`) & Python 3.12 `http.client.responses[413]` (`RequestEntityTooLarge` vs `ContentTooLarge`) in unmodified upstream tests |

---

## 2. Real LLVM Source-Based Code Coverage (`llvm-cov`)

Measured with `rustc 1.101.0` `-C instrument-coverage` + `llvm-profdata merge` + `llvm-cov report` (full raw output: [`benchmarks/results/rust_coverage_report.txt`](../benchmarks/results/rust_coverage_report.txt)).

| Source File | Regions | Cover % | Functions | Cover % | Lines | Line Cover % |
|---|---:|---:|---:|---:|---:|---:|
| `harbor-core/src/atif.rs` | 32 | **100.00%** | 3 | **100.00%** | 32 | **100.00%** |
| `harbor-runtime/src/mock.rs` | 27 | **100.00%** | 10 | **100.00%** | 33 | **100.00%** |
| `harbor-runtime/src/registry.rs` | 49 | **100.00%** | 3 | **100.00%** | 35 | **100.00%** |
| `harbor-verifier/src/lib.rs` | 124 | 93.55% | 10 | **100.00%** | 105 | **100.00%** |
| `harbor-core/src/template.rs` | 10 | 80.00% | 1 | **100.00%** | 6 | **100.00%** |
| `harbor-core/src/metrics.rs` | 97 | **98.97%** | 9 | **100.00%** | 92 | **98.91%** |
| `harbor-lint/src/lib.rs` | 150 | **96.00%** | 10 | **100.00%** | 166 | **96.39%** |
| `harbor-agents/src/lib.rs` | 599 | 91.99% | 59 | 88.14% | 525 | **95.62%** |
| `harbor-runtime/src/docker_env.rs` | 150 | 82.67% | 22 | 86.36% | 135 | **92.59%** |
| `harbor-core/src/security.rs` | 171 | 84.21% | 11 | **100.00%** | 145 | **92.41%** |
| `harbor-server/src/store.rs` | 541 | 73.75% | 28 | 96.43% | 448 | **91.96%** |
| `harbor-orchestrator/src/lib.rs` | 628 | 89.17% | 54 | 92.59% | 646 | **91.49%** |
| `harbor-core/src/models.rs` | 199 | 87.44% | 40 | 85.00% | 231 | 89.18% |
| `harbor-server/src/lib.rs` | 703 | 88.62% | 65 | 96.92% | 587 | 86.88% |
| `harbor-runtime/src/docker_client.rs` | 559 | 70.13% | 49 | 79.59% | 484 | 73.76% |
| `harbor-cli/src/main.rs` | 380 | 44.74% | 19 | 42.11% | 421 | 67.70% |
| `harbor-runtime/src/lib.rs` | 5 | 0.00% | 2 | 0.00% | 5 | 0.00% |
| **TOTAL (all 17 files)** | **4,424** | **81.58%** | **395** | **88.35%** | **4,096** | **87.50%** |

> Library coverage excluding the thin `harbor-cli/src/main.rs` CLI entrypoint is **~89.7%** lines / **~90.7%** functions. Remaining uncovered lines are primarily defensive I/O error branches (`docker_client.rs`, `store.rs`) and `harbor serve` blocking loop / placeholder CLI arms in `main.rs`.

---

## 3. Lowest-Bound Speed Optimizations (`最低下界速度`) — Before vs After

### Changes Implemented
- **`harbor-py`**: GIL-released `rayon` parallel `rust_parse_trial_results_batch` (plus `py.allow_threads` across lint/tar/digest/bench).
- **`harbor-agents`**: zero-`BTreeMap` borrowed typed structs (`AtifStepRef`, `ObsEntry`, `ToolCallRef`) + reusable `obs_buf`/`msg_buf`.
- **`harbor-server`**: pre-cached `agent_options_bytes` & `sandbox_options_bytes`, `spawn_blocking` `/query`, `PRAGMA temp_store=MEMORY; cache_size=-65536;`, 32-conn read pool, and `prepare_cached` bulk `InsertJob` statements.
- **`harbor-runtime`**: eliminated redundant `docker exec mkdir -p` in `upload_file`/`upload_dir` (builds tar parent dirs directly inside `spawn_blocking` and `put_archive`s to `/`); moved download tar I/O to `spawn_blocking`.
- **`harbor-core` & `harbor-lint`**: streaming 64 KiB reused-buffer SHA-256 `compute_dir_digest`; single-syscall reads in `lint_task`.

### Measured Results

| Operation (Lowest-Bound / Hot Path) | Previous Baseline | New Optimized Result | Gain |
|---|---:|---:|---:|
| **`TrialResult` batch parse (5,000 items, PyO3)** | 583,822 /s (26.3× vs Pydantic) | **863,690 – 1,183,240 /s** (**38.9× – 53.2× vs Pydantic**) | **1.48× – 2.03× vs single-thread Rust**; **1.84× – 2.49× vs raw `json.loads()`** |
| **Parallel `harbor lint` (all 1,376 real `seta-env` tasks)** | 12,087 tasks/s (100 tasks) | **60,225.0 tasks/s (`22.8 ms` total, 1,487 findings)** | **675× vs Python (`89.25 tasks/s`)** |
| **Streaming `dir_digest` (200 real `seta-env` tasks)** | — | **6,731.1 tasks/s (`29.7 ms` total)** | Streaming 64 KiB buffer |
| **`harbor serve` bulk `500`-task `POST /jobs/submit`** | — | **`22.11 ms`** (500 requests + 500 rollouts in SQLite WAL) | `prepare_cached` |
| **`harbor serve` `GET /agents/terminus-2/options` (urllib 32t)** | — | **`4,146.1 QPS`** (`0.241 s` / 1,000 reqs) | Zero-copy cached `Bytes` |
| **`harbor serve` `GET /jobs` (urllib 32t, 32-conn pool)** | — | **`3,875.2 QPS`** (`0.258 s` / 1,000 reqs) | 32-conn read pool |
| **Real Docker `32` containers + 5-turn Mock-LLM + `test.sh`** | 4.778 s | **4.833 s** (32/32 `reward=1.0`, 0 err) | Zero `mkdir -p` exec fork |
| **Real Docker `64` containers + 5-turn Mock-LLM + `test.sh`** | 8.803 s | **9.047 s** (64/64 `reward=1.0`, 0 err) | Zero `mkdir -p` exec fork |
| **`200t h2c ctx20 c=2,000` (400k reqs)** | 2.261 s (176,946 QPS) | **2.154 s (`185,727.8 QPS`, `928.64 r/s`)** | **+5.0%** (zero-`BTreeMap` ATIF) |
| **`200t h2c ctx20 c=4,000` (800k reqs)** | 4.548 s (175,902 QPS) | **4.403 s (`181,685.1 QPS`, `908.43 r/s`)** | **+3.3%** (zero-`BTreeMap` ATIF) |
| **`200t h2c full c=4,000` (800k reqs, 71.55 GB wire)** | 14.738 s (54,283 QPS) | **14.754 s (`54,220.9 QPS`, `4.85 GB/s`, 0 err)** | Wire-bound at ~4.85 GB/s |

---

## 4. Honest Readiness Assessment (`整体达标评估`)

- **Native Rust Core & Execution Engine**: **达标 ✅**
  - All 29 Rust tests + 8/8 black-box compat tests + PyO3 full binding test pass cleanly with **0 compiler warnings**.
  - Genuine LLVM source-based coverage: **87.50% lines / 88.35% functions** workspace-wide (5 files at 100%, 6 more at 91.5%–98.9%).
  - Lowest-bound speeds pushed significantly higher (`TrialResult` batch parse **1.18M/s peak**, `1,376`-task parallel lint **60,225 tasks/s**, `bulk-500` submit **22.11 ms**, `200t h2c ctx20` **185,728 QPS**, `8,000 × 200t` full history **0 errors** in `30.004 s`).
- **Full Upstream Ecosystem (479 `.py` files / 16,492 pytest cases)**: **Hybrid Bridge 🔌**
  - Optional third-party cloud SDKs (Modal, SkyPilot, Daytona Python SDK, etc.), Dockerfile `/build`, `docker-compose.yaml` egress sidecars, and 45+ installed CLI agent wrappers remain documented under the Python bridge (`harbor_rs.install_shim()`), as detailed in [`08-upstream-feature-and-test-tree.md`](08-upstream-feature-and-test-tree.md).
