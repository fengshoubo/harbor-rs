# 200–300 Turn High-Concurrency Rollout Stress Test, Bottleneck Analysis & Optimizations

This report documents empirical 200-turn and 300-turn stress tests of `harbor-rs` using real Harbor tasks from [`camel-ai/seta-env`](https://github.com/camel-ai/seta-env) (`1,376` validated tasks), a real local OpenAI-compatible HTTP endpoint (`harbor mock-llm`), and real `ATIF-v2.0` `agent/trajectory.json` + `result.json` + `verifier/reward.txt` persistence on disk.

All numbers below come directly from:
- Baseline (`bb0e84f`): [`benchmarks/results/bench_200turns_baseline.json`](../benchmarks/results/bench_200turns_baseline.json)
- Post-optimization 16-shard `h2c` & `HTTP/1.1` comparison: [`benchmarks/results/bench_200turns_after.json`](../benchmarks/results/bench_200turns_after.json)
- Post-optimization 64-shard `h2c` extreme scale (`c=1,000 → 8,000`): [`benchmarks/results/bench_200turns_h2_scale.json`](../benchmarks/results/bench_200turns_h2_scale.json)
- Reproducible harness: [`benchmarks/bench_200turns_scale.py`](../benchmarks/bench_200turns_scale.py)

Test host: 32 CPU cores, 125.3 GiB RAM (~77.5 GiB available), NVMe SSD, Linux 6.8, `net.core.somaxconn = 4096`, `net.ipv4.tcp_max_syn_backlog = 4096`, `net.ipv4.ip_local_port_range = 32768 60999`, `net.ipv4.tcp_tw_reuse = 2`.

---

## Executive Summary

1. **Could speed still be improved?** **Yes — massively.** Removing the single-task `join_all` bottleneck, eliminating per-turn `serde_json::Value` deep-cloning, streaming incremental JSON/ATIF buffers, caching task metadata, and switching high-concurrency local traffic to sharded HTTP/2 (`h2c`, 64 connections) yielded:
   - **18.1× – 18.9× speedup** on identical full-history 200-turn `HTTP/1.1` workloads (`500 × 200t`: `30.346 s → 1.679 s`; `100 × 200t`: `5.675 s → 0.301 s`).
   - **16.9× speedup & -56% RAM & -82% FDs** at `1,000 × 200t` (`h2c` 64-shard): `60.486 s → 3.579 s`, `1,888.6 MB → 828.7 MB` RSS, `1,138 → 204` client FDs, `0` errors.
   - **0 errors up to `8,000` concurrent 200-turn rollouts** (**1,600,000 real HTTP LLM calls**, **143.1 GB** loopback wire traffic, **1.40 GB** real `ATIF-v2.0` on disk) in **`30.004 s`** (`53,325.5` LLM QPS, `266.63` rollouts/s, `4.77 GB/s`, only `212` client FDs & `75` server FDs!).
   - **Another 3.15× speedup (up to `176,946` LLM QPS / `884.73` rollouts/s)** when breaking the $O(T^2)$ full-history replay via `--max-context-messages 20` (`8,000 × 200t` in **`9.536 s`**, `2.59 GB` RSS, `16.14 GB` wire).
2. **What were the original bottlenecks we eliminated?**
   - **1-core CPU wall** (`~120%` CPU on a 32-core box!) caused by `futures::future::join_all` polling all trials inside one Tokio task.
   - **$O(T^2)$ JSON DOM deep-cloning & re-serialization** (`json!({"messages": messages})`) and double-retaining `messages: Vec<Value>` + `steps: Vec<AtifStep>` in RAM.
   - **`mock-llm` `Json<Value>` full DOM parsing** & per-request JSON response serialization + Axum's default 2 MiB `DefaultBodyLimit` (raised to 64 MiB).
   - **HTTP/1.1 connection churn** at `c >= 1,000` (up to `9,464` client FDs and `54–389` socket errors).
   - **16-shard `h2c` stream ceiling** at `c = 4,000, lat = 0ms` (`4,000 / 16 = 250 > 200` hyper default `max_concurrent_streams`), fixed by increasing `H2_POOL_SHARDS` to `64`.
3. **Where are the *current* bottlenecks now?**
   - **Full-history OpenAI replay ($O(T^2)$ wire bytes)**: every single full-history run — across `c=100` to `8,000`, `644 B` to `4,635 B`, `200` to `300` turns, `HTTP/1.1` and `h2c` — hits a flat **`4.8 – 5.9 GB/s` single-host loopback & JSON copy wall** (`~25` of `32` CPU cores split ~14 cores client + ~11 cores server).
   - **Per-request HTTP/2 + JSON framing (under $O(T)$ `ctx20`)**: once redundant history replay is removed, wire rate drops 8.9× to `1.7–1.8 GB/s`, server CPU drops 42%, and throughput hits **`168k – 177k` LLM QPS** (`~18.2` cores client + `~6.5` cores server = `~24.7` cores total).
   - **In-flight context RAM**: ~`816 KB/rollout` at 200 turns full history (`6.52 GB` @ `c=8,000`), vs `~324 KB/rollout` under `ctx20` (`2.59 GB` @ `c=8,000`).
   - **Small-file `ATIF-v2.0` disk writes**: `1.40 GB` across `8,000` separate `trajectory.json` + `result.json` + `reward.txt` directories (`~24k` files per job).

---

## 1. Before vs After — 200 Turns, `644 B` Mean Payload, `latency = 0 ms`

Payload size `644 B` matches the anonymized mean assistant turn size measured from a real 307-turn local trajectory (`v4/trajectory.jsonl`; no private text stored).

| Workload | Version / Proto | Wall Time | Rollouts/s | LLM QPS | Wire (GB/s) | Cli CPU% | Srv CPU% | Cli RSS | Cli/Srv FDs | Errors | Speedup |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `100 × 200t` (20k req) | Baseline (`HTTP/1.1`) | 5.675 s | 17.62 | 3,524.3 | 1.79 (0.315) | 119.7% | 88.3% | 202.2 MB | 110 / 111 | 0 | 1.0× |
| `100 × 200t` (20k req) | After (`HTTP/1.1`) | **0.301 s** | **332.15** | **66,430.2** | 1.79 (**5.941**) | 936.6% | 1,017.3% | **87.7 MB** | 136 / 137 | 0 | **18.9×** |
| `500 × 200t` (100k req) | Baseline (`HTTP/1.1`) | 30.346 s | 16.48 | 3,295.3 | 8.94 (0.295) | 120.5% | 82.5% | 947.9 MB | 638 / 511 | 0 | 1.0× |
| `500 × 200t` (100k req) | After (`HTTP/1.1`) | **1.679 s** | **297.73** | **59,545.2** | 8.94 (**5.325**) | 1,167.3% | 1,034.5% | **543.9 MB** | 1,029 / 901 | 0 | **18.1×** |
| `1,000 × 200t` (200k req) | Baseline (`HTTP/1.1`) | 60.486 s | 16.53 | 3,306.6 | 17.89 (0.296) | 120.1% | 82.3% | 1,888.6 MB | 1,138 / 1,011 | 0 | 1.0× |
| `1,000 × 200t` (200k req) | After (`HTTP/1.1`) | 3.188 s | — | 61,121.0 | 17.43 (5.466) | 1,263.2% | 1,037.5% | 955.9 MB | 2,155 / 1,739 | 54 | (TCP churn) |
| `1,000 × 200t` (200k req) | **After (`h2c`, 64 shards)** | **3.579 s** | **279.43** | **55,886.3** | 17.89 (**4.998**) | 1,326.1% | 1,090.6% | **828.7 MB** | **204 / 75** | **0** | **16.9×** |

Notice how baseline client CPU stayed locked flat at **`119.7% – 120.5%`** (1 core out of 32!) across `c=100`, `c=500`, and `c=1,000` — zero horizontal CPU scaling until `TrialQueue::run_batch` moved from `join_all` to multi-core `tokio::task::JoinSet`.

---

## 2. Scaling to `c = 8,000` (1.6 Million Real HTTP Calls)

### A. HTTP/1.1 vs `h2c` (16 shards) vs `h2c` (64 shards) — `200` Turns, `644 B`, `latency = 0 ms`

| Rollouts / Conc | Protocol | Wall Time | Rollouts/s | LLM QPS | Wire (GB/s) | Cli RSS | Cli/Srv FDs | Disk (MB) | Errors |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `2,000` (`c=2,000`) | `HTTP/1.1` | 6.258 s | — | 61,036.6 | 34.16 (5.459) | 1,713.8 MB | 4,738 / 3,771 | 323.07 | 155 |
| `2,000` (`c=2,000`) | `h2c` (16 shards) | **6.648 s** | **300.84** | **60,168.6** | 35.77 (**5.381**) | 1,806.9 MB | **158 / 27** | 349.85 | **0** |
| `4,000` (`c=4,000`) | `HTTP/1.1` | 12.707 s | — | 58,835.4 | 66.86 (5.262) | 3,181.5 MB | 9,464 / 6,963 | 632.38 | 389 |
| `4,000` (`c=4,000`) | `h2c` (16 shards) | 11.182 s | — | 61,282.3 | 61.29 (5.481) | 2,831.8 MB | 159 / 27 | 597.17 | 593* |
| `4,000` (`c=4,000`) | **`h2c` (64 shards)** | **14.738 s** | **271.41** | **54,283.0** | 71.55 (**4.855**) | 3,383.2 MB | **205 / 75** | 699.58 | **0** |
| `6,000` (`c=6,000`) | **`h2c` (64 shards)** | **22.119 s** | **271.26** | **54,251.6** | 107.32 (**4.852**) | 4,966.7 MB | **207 / 75** | 1,049.30 | **0** |
| `8,000` (`c=8,000`) | **`h2c` (64 shards)** | **30.004 s** | **266.63** | **53,325.5** | 143.10 (**4.769**) | 6,524.1 MB | **212 / 75** | 1,399.02 | **0** |

\* Root cause of `h2c` (16 shards) errors at `c=4,000, lat=0ms`: `4,000 / 16 = 250` concurrent streams per TCP connection exceeded hyper's default `SETTINGS_MAX_CONCURRENT_STREAMS = 200`, triggering `RST_STREAM` (`error decoding response body` / `error sending request`). Increasing `H2_POOL_SHARDS` to `64` dropped load to `125` streams/conn even at `c=8,000`, giving **0 errors** across every run with only `64` sockets total.

### B. 300 Turns (Matching Real 307-Turn Trace), Heavy `4,635 B` Payload, and Realistic `20 ms` Latency

| Scenario | Proto | Wall Time | Rollouts/s | LLM QPS | Wire (GB/s) | Cli RSS | Cli/Srv FDs | Disk (MB) | Errors |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `1,000 × 300t, 644 B` (300k req) | `h2c` (16 shards) | **6.826 s** | 146.50 | 43,949.6 | 40.09 (**5.873**) | 1,330.7 MB | 159 / 27 | 260.75 | **0** |
| `10 × 200t, 4,635 B` (Baseline) | `HTTP/1.1` | 1.804 s | 5.54 | 1,108.5 | 0.93 (0.513) | 54.3 MB | 20 / 21 | 9.36 | 0 |
| `100 × 200t, 4,635 B` (20k req) | `h2c` (16 shards) | **1.682 s** | 59.44 | 11,888.9 | 9.26 (**5.504**) | 346.2 MB | 124 / 27 | 93.63 | **0** |
| `500 × 200t, 4,635 B` (100k req) | `h2c` (16 shards) | **8.121 s** | 61.57 | 12,313.7 | 46.30 (**5.701**) | 2,447.2 MB | 158 / 27 | 468.13 | **0** |
| `4,000 × 200t, 644 B, lat=20 ms` | `h2c` (16 shards) | **17.247 s** | 231.92 | 46,384.0 | 71.55 (4.148) | 3,352.2 MB | 162 / 27 | 699.58 | **0** |
| `8,000 × 200t, 644 B, lat=20 ms` | `h2c` (16 shards) | **35.125 s** | 227.76 | 45,551.6 | 143.10 (4.074) | 6,328.9 MB | 166 / 27 | 1,399.02 | **0** |

Note: the baseline `4,635 B × 200t` request body reaches ~`970 KB` on turn 200 (still below Axum's default 2 MiB limit, so it did not trigger `413` at 200 turns). Raising `DefaultBodyLimit::max(64 * 1024 * 1024)` in `mock-llm` protects 450–1,000+ turn heavy trajectories.

---

## 3. Protocol Isolation: Full $O(T^2)$ History vs Sliding Window (`--max-context-messages 20`)

Comparing identical 64-shard `h2c` runs at `200` turns, `644 B`, `latency = 0 ms`:

| Conc / Reqs | Mode | Wall Time | Rollouts/s | LLM QPS | Wire (GB/s) | Cli CPU% | Srv CPU% | Cli RSS | ATIF Valid |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `2,000` (400k req) | `ctx20` ($O(T)$) | **2.261 s** | **884.73** | **176,946.2** | **4.04** (1.785) | 1,652.8% | 605.4% | **619.8 MB** | 10/10 |
| `4,000` (800k req) | Full ($O(T^2)$) | 14.738 s | 271.41 | 54,283.0 | 71.55 (4.855) | 1,393.5% | 1,142.7% | 3,383.2 MB | 10/10 |
| `4,000` (800k req) | **`ctx20` ($O(T)$)** | **4.548 s** | **879.51** | **175,901.6** | **8.07** (1.775) | 1,823.7% | **617.7%** | **1,331.1 MB** | 10/10 |
| `8,000` (1.6M req) | Full ($O(T^2)$) | 30.004 s | 266.63 | 53,325.5 | 143.10 (4.769) | 1,390.4% | 1,114.5% | 6,524.1 MB | 10/10 |
| `8,000` (1.6M req) | **`ctx20` ($O(T)$)** | **9.536 s** | **838.96** | **167,791.4** | **16.14** (1.693) | 1,820.6% | **649.5%** | **2,588.3 MB** | 10/10 |

*(In the earlier 16-shard `after` run, `ctx20` used `--max-episodes 205` while `mock-llm` counts assistant messages visible in the request; with a 20-message window it ran all 205 episodes. In `h2_scale`, passing `--max-episodes 200` aligned it to exact `200` turns / `201` ATIF steps and `10/10` valid.)*

---

## 4. Quantitative Bottleneck Breakdown & What Comes Next

### Current Bottlenecks (Post-Optimization)

| Rank | Bottleneck | Measured Evidence | Who Owns It |
|---:|---|---|---|
| **1** | **$O(T^2)$ Stateless OpenAI Full-History Wire Replay** | Full history saturates at **`4.8 – 5.9 GB/s`** across every workload (`c=100 → 8,000`, `644 B → 4,635 B`, `200t → 300t`); cutting wire bytes 8.9× via `ctx20` jumps QPS **3.15×** (`53k → 168k–177k`) and cuts RSS **2.52×**. | LLM HTTP protocol |
| **2** | **HTTP/2 + JSON Framing CPU (~25 of 32 cores combined)** | Both full-history (`1,390% + 1,115% = 2,505%`) and `ctx20` (`1,821% + 650% = 2,471%`) plateau near ~25 cores when client and server share one 32-core host. | Transport & CPU |
| **3** | **Per-Rollout In-Flight Context Memory** | Full 200-turn history uses `~816 KB/rollout` (`6.52 GB` @ `c=8,000`); at 4.6 KB p95 payloads, `c=8,000` would need `~39 GB`. `ctx20` drops memory to `~324 KB/rollout`. | Protocol / Context |
| **4** | **Small-File `ATIF-v2.0` Disk Writes** | `8,000` rollouts produce `~24,000` files (`1.40 GB`). Fine on local NVMe, but becomes an inode/IOPS bottleneck above `50k–100k` short rollouts on networked storage. | Storage layout |

### Can Speed Go Even Further?

Yes — depending on whether the deployment is talking to real LLM backends or synthetic/local endpoints:

1. **Break $O(T^2)$ → $O(T)$ at the protocol layer**: adopt stateful **OpenAI Responses API (`previous_response_id`)** or prefix-cached delta endpoints so each turn sends only the new tool output/observation (~`150 B`) instead of replaying megabytes of prior turns. In real deployments this also reduces network egress and LLM prefill overhead.
2. **Context compaction / sliding window**: Harbor now exposes `--max-context-messages <N>` for `terminus-2` (when semantically valid for the agent benchmark).
3. **Separate client and LLM hosts / shard LLM endpoints**: on this single-host test, `mock-llm` consumed `6.5–11.4` cores out of `32`. With dedicated remote LLM inference clusters, `harbor-rs` itself retains >2× CPU headroom on a single node.
4. **Batched/streamed ATIF sink**: for massive `100k+` rollout jobs, append trajectories into sharded Parquet / SQLite WAL / tar-segment archives instead of creating 3–4 small files per trial.

---

## Summary of Code Optimizations Applied

- [`crates/harbor-orchestrator/src/lib.rs`](../crates/harbor-orchestrator/src/lib.rs): replaced single-task `futures::future::join_all` with multi-core `tokio::task::JoinSet` + `acquire_owned()` backpressure; added `DashMap` `task_cache` for `TaskConfig` + `instruction.md`; parallelized `compute_dir_digest` via `rayon` inside `spawn_blocking`.
- [`crates/harbor-agents/src/lib.rs`](../crates/harbor-agents/src/lib.rs): replaced per-turn `Vec<Value>` deep-cloning with zero-clone incremental `req_buf: Vec<u8>` ($O(T)$ serialization CPU while keeping 100% full-history JSON wire fidelity) + optional `--max-context-messages`; typed response deserialization; incremental `atif_buf: Vec<u8>` (no `Vec<AtifStep>` accumulation); tuned HTTP/1.1 pool (`tcp_nodelay`, `16,384` idle/host) + opt-in **64-shard `h2c`** pool (`--llm-http2` / `HARBOR_LLM_H2C=1`).
- [`crates/harbor-cli/src/main.rs`](../crates/harbor-cli/src/main.rs): added `--llm-http2` and `--max-context-messages`; set zero mock env exec/stop delays when `--mock-delay-ms 0`; raised `mock-llm` `DefaultBodyLimit` to 64 MiB; pre-serialized `Arc<Vec<Bytes>>` responses; zero-allocation `FastChatReq` deserialization ignoring `"content"`.
- [`crates/harbor-runtime/src/mock.rs`](../crates/harbor-runtime/src/mock.rs) & [`crates/harbor-verifier/src/lib.rs`](../crates/harbor-verifier/src/lib.rs): switched blocking `std::fs` calls to `tokio::fs` / `spawn_blocking`.
- [`Cargo.toml`](../Cargo.toml): enabled `reqwest` `http2` feature (zero new downloads) and removed unused `futures` workspace dependency.

## Verification

- `cargo fmt --check`: clean.
- `cargo build --release --bin harbor`: **0 warnings**.
- `cargo test --release --workspace --exclude harbor-py`: **14/14 passed** (including `test_incremental_atif_and_req_buf_multi_turn`).
- `pytest tests/compat/test_compat.py -v`: **8/8 passed** (including live Docker `oracle` end-to-end and unmodified upstream Python SDK hitting Rust `harbor serve`).
