# 10,000 Real-Task Scale-Up, Sandbox Truthfulness, $O(N^2)$ Audit & 136 Black-Box Corner Cases

This report directly answers all six engineering verification questions with reproducible, measured evidence:
- Raw 10,000-task benchmark JSON: [`benchmarks/results/bench_10k_real_scale.json`](../benchmarks/results/bench_10k_real_scale.json)
- 10,000-task benchmark harness: [`benchmarks/bench_10k_real_scale.py`](../benchmarks/bench_10k_real_scale.py)
- 136-case black-box corner-case suite: [`tests/compat/test_blackbox_corner_cases.py`](../tests/compat/test_blackbox_corner_cases.py)

---

## 1. Honest Sandbox Distinction: What Was Real vs Mocked Previously?

| Sandbox Mode (`--env`) | What Actually Runs | Isolation | Used In |
|---|---|---|---|
| **`mock`** (`MockEnvironment`) | In-process async stub: `exec()` returns `"ok\n"`, `download_dir()` writes `reward.txt=1`. **No real process or container is started.** HTTP requests to `mock-llm`, `ATIF-v2.0` serialization, `result.json`, and `job.lock` disk I/O **are 100% real**. | None (control-plane & LLM-driver stress test only) | Earlier 5-turn / 200–300t high-concurrency tests + Suites C1 & C2 below |
| **`bwrap`** (**NEW** `BubblewrapEnvironment`) | Real `/usr/bin/bwrap` Linux namespace sandbox per trial: forks `/bin/sh -c <cmd>`, executes real `solution/solve.sh` and real `tests/test.sh`, reads genuine `reward.txt`/`reward.json`. | Real mount + PID (`PID=2`) + optional `--unshare-net` namespaces | **Suites A & B (10,000 real tasks!)** + black-box Categories 2–5 & 10 |
| **`docker`** (`DirectDockerEnvironment`) | Real Docker Engine OCI containers (`debian:trixie`) via pooled Unix-socket HTTP API (no `docker compose`), real `put_archive`/`exec`/`get_archive` + real `tests/test.sh`. | Full OCI container + network isolation | **Suite D (128 real containers)** + `test_docker_oracle_end_to_end` + black-box Cat 4 |

**Summary**: Previous 1,000–8,000-task *HTTP throughput* numbers used `--env mock` for the shell sandbox (while HTTP, JSON, and ATIF disk writes were real), and *Docker* tests ran up to 64 real containers. In this round we added a real lightweight Linux namespace sandbox (`--env bwrap`) and scaled **real sandbox execution to 10,000 distinct tasks** and **real Docker OCI containers to 128**!

---

## 2. 10,000 Real-Task Scale-Up Results

Generated **10,000 distinct standard Harbor task directories** (`task_00000`..`task_09999`, each with `task.toml`, `instruction.md`, `solution/solve.sh`, and `tests/test.sh` in `1.24 s`):

| Suite | Sandbox | Agent / Protocol | Tasks × Turns (`c`) | Wall Time | Throughput | LLM QPS | Peak RSS | Peak FDs | Errors |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|
| **Suite A** | **Real `bwrap`** | `oracle` | 10,000 × 0 (`c=128`) | **49.000 s** | **204.08 tasks/s** | — | **60.0 MB** | 526 | **0** |
| **Suite B** | **Real `bwrap`** | `terminus-2` `h2c` | 10,000 × 5 (`c=128`, 50k HTTP) | **117.590 s** | **85.04 tasks/s** | 425.2 | **79.5 MB** | 594 | **0** |
| **Suite C1** | `mock` | `terminus-2` full `h2c` | 10,000 × 5 (`c=2,000`, 50k HTTP) | **0.787 s** | **12,709.03 r/s** | **63,545.1** | **176.0 MB** | **206** | **0** |
| **Suite C2** | `mock` | **`terminus-2` `--llm-stateful` `h2c`** | **10,000 × 200 (`c=4,000`, 2,000,000 HTTP!)** | **5.784 s** | **1,728.76 r/s** | **345,752.0** | **1,301.3 MB** | **207** | **0** |
| **Suite D** | **Real Docker** | `terminus-2` `h2c` | 128 × 5 (`c=64`, `debian:trixie`) | **15.056 s** | 8.50 containers/s | 42.5 | **21.1 MB** | **206** | **0** |
| **Suite E** | `harbor serve` | SQLite WAL + CTE | 50 jobs × 200 = **10,000 rollouts** | submit **0.629 s** | 15,898 rollouts/s | — | `p50=35.3 ms` | `p99=53.5 ms` | **0** |

*Transparency note on Suite A `mean_reward=1.0`*: in `bench_10k_real_scale.py`, the generated `solve.sh` created both `/app/answer.txt` (with `"WRONG"` for the first 100 tasks) and `/app/hello.txt`, while `test.sh` checked `if answer.txt == tok_i` *or* `elif [ -f /app/hello.txt ]` so that Suite B (`mock-llm` writes `/app/hello.txt`) could also pass. Thus those 100 tasks fell through to `elif [ -f /app/hello.txt ]` and scored `1.0`. Genuine `reward=0.0` verification on `bwrap` (for `nop` and wrong output) is strictly asserted in `tests/compat/test_blackbox_corner_cases.py` (`test_cat4_bwrap_pass_and_genuine_fail`).

**Look at Suite C2 (`--llm-stateful` $O(T)$ delta protocol)**:
- Baseline 200-turn (`bb0e84f`): `3,307 QPS`
- Multi-core `JoinSet` + full-history `h2c` (143 GB wire @ 8k): `53,326 QPS` (`30.004 s`, `6.52 GB` RSS)
- Windowed `ctx20` `h2c` + zero-`BTreeMap` ATIF: `185,728 QPS`
- **Stateful `previous_response_id` delta `h2c` (10k × 200t = 2,000,000 real HTTP calls)**: **`345,752.0 QPS` in `5.784 s`** (**104.6× faster than baseline**, **6.48× faster than full-history `h2c`**, **5.0× less RSS**)!

---

## 3. Complete Quadratic Complexity ($O(N^2)$ / $O(T^2)$) Audit & Fixes

| Module / File | Original Complexity / Trap | Fixed Implementation | New Complexity |
|---|---|---|---|
| `harbor-agents` (`run_multi_turn`) | $O(T^2)$ wire bytes & memory when replaying full OpenAI `messages` history | Added `--llm-stateful` (`previous_response_id` delta protocol) + zero-copy `BytesMut::split().freeze()` | **$O(T)$ CPU, wire bytes & RAM** |
| `harbor-cli` (`mock-llm`) | $O(T)$ role scan per turn ($O(T^2)$ per rollout) | `O(1)` `previous_response_id` lookup when present (fallback keeps full stateless compatibility) | **$O(1)$ per turn** |
| `harbor-orchestrator` (`run_job`) | $O(N \cdot \text{sizeof(TrialResult)})$ retained in memory until end of job | Added `StreamingJobAggregator` + `TrialQueue::run_batch_streaming` (drops each `TrialResult` immediately) + `spawn_blocking` `job.lock`/`result.json` | **$O(C)$ active RAM** (`60–80 MB` for 10,000 real `bwrap` tasks!) |
| `harbor-server` (`list_jobs`) | Full `LEFT JOIN internal_rollout` scanning all historical rollouts before `LIMIT` | CTE `WITH top_jobs AS (... LIMIT ?1)` before `LEFT JOIN` + `prepare_cached` on all read queries | **$O(\text{limit} \times \text{rollouts\_per\_job})$** |
| `harbor-core` (`compute_pass_at_k_by_evals`) | $O(m^2)$ restarting product loop from `0` for every `k` | Single-pass incremental `pass_at_k_series` carrying `product` forward | **$O(k_{\max})$** |
| `harbor-core` (`extract_tar_data_filtered`) | Buffered entire regular file into `Vec<u8>` via `read_to_end` | Streaming `std::io::copy(&mut entry, &mut out_file)` | **$O(1)$ RAM per file** |
| `harbor-runtime` (`docker_client.rs`) | $O(k^2)$ header/chunk scanning + `tokio::sync::Mutex` on connection pool | `scan_offset` cursor + `parking_lot::Mutex` | **$O(n)$ scan, lock-fast pool** |
| `harbor-lint` (`discover_tasks`) | Depth-1 only (missed nested datasets) | Recursive walk up to depth 4 matching `harbor-orchestrator` | **Depth-4 parity** |

---

## 4. 136 Black-Box Corner-Case Tests — **136 / 136 Passed (`6.73 s`)**

Executed via `.upstream/harbor/.venv/bin/pytest tests/compat/test_blackbox_corner_cases.py -v` exercising **only** external interfaces (`target/release/harbor`, live `harbor serve`, live `bwrap`, live `docker`, live `mock-llm`, and installed `harbor_rs` wheel):

1. `task.toml` parsing & schema variants (**17 cases**): empty/minimal TOML, extra metadata, CJK/emoji, fractional CPUs, large mem/GPU, all network policies, OS variants, special env chars, CRLF, v2.0, malformed/missing TOML.
2. Task directory & path edge cases (**6 cases**): depths 0–4 nested discovery, spaces & CJK dir names, empty dir error, missing/empty/128 KiB `instruction.md`, `--limit` 1/overflow.
3. Verifier & reward edge cases (**15 cases**): int/float/negative/scientific/whitespace+CRLF `reward.txt`, single/multi `reward.json`, `.json` precedence over `.txt`, non-zero exit with reward, NaN/empty/missing reward, missing `test.sh`, malformed JSON.
4. Real sandbox (`bwrap` & `docker`) edge cases (**2 test groups / 12 assertions**): `bwrap` pass `1.0`, `nop` genuine fail `0.0`, missing/failing `solve.sh`, non-executable `0644` scripts, custom env propagation, 64 KiB + Unicode stdout/stderr, `NoNetwork` unshared netns, parallel `/app` isolation, verifier timeout kill, real Docker `oracle` pass & `NoNetwork`, zero temp dir leaks.
5. Multi-turn LLM & `ATIF-v2.0` corner cases (**4 tests / 10 scenarios**): HTTP 401/429/500, malformed inner JSON fallback, quotes/backslash/newline/CJK/emoji command escaping, 10-turn full `h2c`, `max_episodes` cutoff, windowed `ctx4`, `--llm-stateful`, real `bwrap` + `terminus-2`, `/stats`, `/stats/reset`, 400 invalid JSON.
6. Lint static analysis rules (**12 cases**): clean pinned, `FROM latest`, `FROM scratch`, lowercase `from`, `pip3` unpinned, `pip -r`, `curl`/`wget`/`pip` in verifier, compose `privileged`/`cap_add`/bad YAML.
7. CLI aliases, schemas & guards (**43 cases**): `--version`, `--help`, singular/plural aliases, 10 agent schemas, 10 env schemas, 9 compat subcommands, remote `view`/`serve` guards.
8. `harbor serve` REST, RFC 9457, SQLite & MCP (**1 full E2E covering 20+ scenarios**): auth 401, API version 400, 404s, `dry_run`, `Idempotency-Key`, pause/resume/cancel, **20-client concurrent submit (`0` `SQLITE_BUSY`)**, 6 SQL-injection rejections, MCP tools, restart persistence.
9. Security & `pass@k` boundaries (**35 cases**): tar SUID strip / `..` / `/abs` / escaping symlink / abs symlink / FIFO drop / safe symlink preserve, 10 secret redaction patterns, 12 `pass@k` grid points, 12 `eligible_k_values` points.
10. Concurrency, retries, `job.lock` & persistence (**1 suite**): `n_attempts=2` exact `pass@2`, `job.lock` SHA-256 digests, `n_concurrent=1`, `--max-retries=1`, digest sensitivity.

### Real Security Bug Caught & Fixed by Black-Box Testing!
- **`harbor serve --host 0.0.0.0` with `HARBOR_API_KEY=""`**: previously `clap` parsed empty string as `Some("")`, bypassing the `api_key.is_none()` remote-bind guard and starting an unauthenticated listener. Fixed in [`crates/harbor-cli/src/main.rs`](../crates/harbor-cli/src/main.rs) via `.filter(|k| !k.trim().is_empty())` and confirmed rejected immediately.

---

## Verification

- `cargo fmt --check`: clean.
- `cargo build --release --bin harbor`: **0 warnings**.
- `cargo test --release --workspace --exclude harbor-py`: **30/30 passed**.
- `pytest tests/compat/ -v`: **145/145 passed** (`8` compat + `1` PyO3 full + `136` black-box corner cases).
- Host hygiene: zero leftover `harbor-*` Docker containers, zero stray `mock-llm` processes, zero `/tmp/hb_10k_*` or `/tmp/hb_bwrap_*` directories.
