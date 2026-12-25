# Real 1,000+ Harbor Tasks + Mock-LLM + ATIF v2 Trajectory Storage Benchmark

Unlike synthetic sleep-only micro-benchmarks, this benchmark exercises the **full multi-turn rollout & persistence pipeline** against **real Harbor tasks** and a **real local HTTP OpenAI-compatible Mock-LLM endpoint** (`harbor mock-llm`).

## 1. Test Setup

- **Real Harbor Dataset**: [`camel-ai/seta-env`](https://github.com/camel-ai/seta-env) (`Harbor-Dataset/`, official Harbor registry dataset) — **1,376/1,376 real tasks** validated (`task.toml`, `instruction.md`, `tests/test.sh`, **0 parse errors**).
- **Local Mock-LLM Endpoint** (`127.0.0.1:18500/v1/chat/completions`, no model inference, real HTTP JSON serialization/deserialization over TCP keep-alive):
  - Anonymized turn/payload/token profile extracted from a real local multi-turn trajectory (`307` assistant turns, `1.75 MB`, mean `644 B`, p95 `4,635 B`) and upstream Harbor's golden `terminus_2` trajectory (`ATIF-v1.8`, `10` steps).
  - Configured to **5 turns/rollout**, **10 ms simulated LLM latency per turn**, **4,635 B JSON response payload**, **3,900 prompt tokens / 1,070 completion tokens per rollout**.
  - **Zero proprietary text** was copied into this repository (`benchmarks/results/trajectory_profile.json` holds aggregate statistics only).
- **Real Disk Persistence Verified**: Every rollout writes `agent/trajectory.json` (`ATIF-v2.0`, 6 steps), `result.json`, `verifier/reward.txt`, and `trial.log` to disk, verified after every run.

---

## 2. Head-to-Head Results: Real `seta-env` Tasks (Python `v0.31.0` vs Rust `harbor-rs`)

| Engine | Run | Real Tasks | Rollouts | Conc. | Errors | Wall (s) | Rollouts/s | Real HTTP LLM Calls | LLM QPS | Peak RSS | Peak FDs | Disk Stored | ATIF v2 Valid |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| Python `v0.31.0` | `py-200-c50` | 200 | 200 | 50 | 0 | 7.438 | 26.89 | 1,000 | 134.4 | 327.7 MB | 117 | 5.49 MB | ✅ (200/200) |
| Python `v0.31.0` | `py-500-c250` | 500 | 500 | 250 | 0 | 18.005 | 27.77 | 2,500 | 138.9 | 349.6 MB | 512 | 13.69 MB | ✅ (500/500) |
| Python `v0.31.0` | `py-1000-c500` | **1,000** | **1,000** | **500** | 0 | **33.256** | **30.07** | **5,000** | **150.4** | **389.7 MB** | **1,012** | **27.33 MB** | ✅ (1,000/1,000) |
| **Rust `harbor-rs`** | `rs-1000-c100` | 1,000 | 1,000 | 100 | 0 | **0.959** | **1,043.24** | 5,000 | **5,216.2** | **35.2 MB** | 239 | 26.96 MB | ✅ (1,000/1,000) |
| **Rust `harbor-rs`** | `rs-1000-c500` | **1,000** | **1,000** | **500** | 0 | **0.608** | **1,645.41** | **5,000** | **8,227.1** | **99.8 MB** | **639** | **26.96 MB** | ✅ (1,000/1,000) |
| **Rust `harbor-rs`** | `rs-1000-c1000` | 1,000 | 1,000 | 1,000 | 0 | **0.712** | **1,405.11** | 5,000 | **7,025.5** | 167.0 MB | 1,138 | 26.97 MB | ✅ (1,000/1,000) |
| **Rust `harbor-rs`** | `rs-all1376-c1376` | **1,376** | **1,376** | **1,376** | 0 | **0.918** | **1,499.37** | **6,880** | **7,496.9** | 226.0 MB | 1,513 | 37.21 MB | ✅ (1,376/1,376) |
| **Rust `harbor-rs`** | `rs-5000rollouts-c2000` | 1,000 × 5 | **5,000** | **2,000** | 0 | **2.525** | **1,980.04** | **25,000** | **9,900.2** | **366.9 MB** | **2,140** | **134.98 MB** | ✅ (5,000/5,000) |

### Key Real-Workload Takeaways
- **Exact same 1,000 real tasks @ `c=500`**:
  - Wall time: `33.256 s` (Python) → **`0.608 s` (Rust)** (**54.7× faster**)
  - Real HTTP LLM QPS: `150.4` → **`8,227.1`** (**54.7× faster**)
  - Peak RSS: `389.7 MB` → **`99.8 MB`** (**3.9× lower memory**)
- **Python `ulimit -Sn 1024` wall**: At `c=500`, Python already hit **`1,012` open FDs** (one step away from `EMFILE`). Rust automatically raises `RLIMIT_NOFILE` up to `min(hard_limit, 1_048_576)` and cleanly ran **`c=2,000` (5,000 real rollouts, 25,000 HTTP LLM calls, 134.98 MB of real ATIF v2 trajectories on disk) in 2.525 seconds with 0 errors!**
- **Total tokens accounted across 5,000 rollouts**: `19,500,000` prompt tokens + `5,350,000` completion tokens.

---

## 3. Real Docker Containers + Real 5-Turn Mock-LLM + ATIF v2 Storage

| Engine | Label | Real Containers | Conc. | Errors | Wall (s) | Rollouts/s | LLM Calls | Peak RSS | Disk Stored | ATIF v2 Valid |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---|
| **Rust `harbor-rs`** | `rs-docker-32` | 32 (`debian:trixie`) | 32 | 0 | 4.778 | 6.70 | 160 | **10.6 MB** | 0.82 MB | ✅ (32/32) |
| **Rust `harbor-rs`** | `rs-docker-64` | 64 (`debian:trixie`) | 64 | 0 | 8.803 | **7.27** | 320 | **11.4 MB** | 1.64 MB | ✅ (64/64) |

*Every container executed real multi-turn shell commands returned by `127.0.0.1:18500/v1/chat/completions`, passed real `tests/test.sh` (`reward == 1.0`), and persisted valid `ATIF-v2.0` `agent/trajectory.json` on disk. All 8 pre-existing host containers (`ags-*`, `rsi-*`) remained untouched.*

---

## 4. Reproducing

```bash
# Terminal 1: start stateless mock LLM
harbor mock-llm --port 18500 --turns 5 --latency-ms 10 --payload-bytes 4635

# Terminal 2: run 1,000+ real Harbor tasks with real ATIF v2 trajectory storage
harbor run --path .upstream/seta-env/Harbor-Dataset --limit 1000 \
  --agent terminus-2 --model mock/terminus-2 --api-base http://127.0.0.1:18500/v1 \
  --env mock --n-concurrent 500 --quiet --json
```
