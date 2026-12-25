# Test Parity Report: `harbor-rs` vs `harbor-framework/harbor v0.31.0`

## 1. Native Rust Workspace Tests (`cargo test --workspace --exclude harbor-py`)

All native tests pass **100%** (0 failures):
- `harbor-core` (`tests/core_tests.rs`): **7/7 passed**
  - `test_pass_at_k_exact_formula`
  - `test_pass_at_k_by_evals_grouping`
  - `test_retry_policy_and_backoff`
  - `test_task_config_network_policy`
  - `test_atif_validation_and_upgrade`
  - `test_tar_data_filter_security` (SUID/g+w/o+w strip, escaping & absolute symlink drop, safe relative symlink preserved)
  - `test_redaction_and_digest`
- `harbor-agents` (`tests/agent_tests.rs`): **1/1 passed** (`53` agent names, options schema, unknown kwarg rejection)
- `harbor-lint` (`tests/lint_tests.rs`): **1/1 passed** (catches missing files, unpinned `FROM`, unpinned `pip install`, `privileged`, `cap_add`, verifier network download, verifier runtime install)
- `harbor-runtime` (`docker_client::tests`): **1/1 passed** (multiplexed stdout/stderr frame demuxer)
- `harbor-verifier` (`tests`): **1/1 passed** (RewardKit v0.31+ full-marks pass-style aggregations)
- `harbor-orchestrator` (`tests`): **1/1 passed** (agent concurrency pool conflict detection)
- `harbor-server` (`tests/server_tests.rs`): **1/1 passed** (auth 401 RFC 9457, API version 400 RFC 9457, dry_run, `Idempotency-Key`, read-only `/query` rejecting `DROP`, `/mcp` JSON-RPC)

**Total Native Rust**: **13/13 passed**.

---

## 2. Black-Box Compatibility & SDK Integration Tests (`tests/compat/test_compat.py`)

Command: `.upstream/harbor/.venv/bin/pytest tests/compat/test_compat.py -v`

**Result: 8/8 passed (2.21s)**

1. `test_version_and_cli_parity` — matches upstream `0.31.0`
2. `test_agents_list_superset_parity` — all built-in agents present (53)
3. `test_environments_list_parity` — all built-in environment types present (41)
4. `test_agent_and_env_schemas` — JSON Schema endpoints match
5. `test_init_and_lint_roundtrip` — scaffolds valid task & lints cleanly
6. `test_view_remote_guard` — refuses non-loopback `--host` without `--dangerously-allow-remote`
7. `test_docker_oracle_end_to_end` — runs real local Docker (`debian:trixie`, `oracle`, `n=2`) via Unix socket API without `docker compose`; verifies `job.lock`, `result.json`, `reward_valid == True`, `reward == 1.0`
8. `test_rust_server_with_upstream_python_sdk_and_api_contract` — **unmodified upstream Python `Harbor` SDK** connects to Rust `target/release/harbor serve` and passes auth, API version check, `submit(dry_run=True)`, `Idempotency-Key` deduplication, `get`, `pause`, `resume`, `rollouts.list`, `rollouts.retry`, `cancel`, `APIError(NotFound)`, `/mcp`, and `/query` on upstream `job` view!

---

## 3. Upstream Unit Test Parity (Core Baseline + `harbor_rs` Shim)

- Baseline (`.upstream/harbor`, excluding 20 optional cloud SDK files): **14,831 passed**, 604 skipped, 419 failed, 220 errors.
- Targeted core parity suite (`test_pass_at_k.py`, `test_redaction.py`, `test_path_safety.py`, `test_lint.py`, `test_trial_queue.py`, `test_server.py`, `test_server_errors.py`, `test_server_retries.py` — **697 tests**) with `harbor_rs.install_shim()` active:
  - **`test_pass_at_k.py`**: **30/30 passed** (after widening `rust_eligible_k_values` to accept signed `i64` for negative inputs matching Python semantics).
  - **Overall**: **695/697 passed** (the remaining 2 failures are unmodified upstream environment quirks: `test_written_file_is_readable_by_other_users` host umask, and `test_authentication_and_body_limit` expecting `ContentTooLarge` while Python 3.12's `http.client.responses[413]` returns `RequestEntityTooLarge`).
  - Full log saved in `benchmarks/results/upstream_shim_parity.txt`.
