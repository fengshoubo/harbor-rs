# Compatibility Matrix: `harbor-rs` vs `harbor-framework/harbor v0.31.0`

| Feature Area | Upstream v0.31.0 | `harbor-rs` Status | Notes |
|---|---|---|---|
| CLI `run`, `job start/list`, `init`, `lint`, `agent list/schema`, `environment list/schema`, `serve`, `view`, `version` | ✅ | ✅ Native Rust | ~289x faster cold start (3.1 ms vs 901 ms) |
| Hidden plural aliases (`agents`, `environments`, `jobs`, `trials`, `tasks`, `datasets`, `adapters`) | ✅ | ✅ Native Rust | Full CLI backwards compatibility |
| Built-in `oracle` and `nop` agents | ✅ | ✅ Native Rust | Real Docker end-to-end verified |
| Native `terminus-2` (OpenAI-compatible endpoint) | ✅ | ✅ Native Rust | Async `reqwest` driver |
| Agent registry & `options_model` validation | 52 agents | ✅ 53 entries | Unknown kwargs rejected preflight |
| Environment registry | 41 types | ✅ 41 entries | Schema discovery verified |
| Local Docker/Podman execution | `docker compose` CLI | ✅ Direct Unix Socket API | Zero Compose dependency; breaks 28-network ceiling |
| `network_mode`: `public`, `no-network` | ✅ | ✅ Native Rust | Shared `/16` bridge / `none` mode |
| `tar` `data` filter & escaping symlink removal | ✅ | ✅ Native Rust | Verified by unit tests |
| `ATIF v2` schema & v1→v2 upgrade | ✅ | ✅ Native Rust | Verified by unit tests |
| `pass@k` exact unbiased estimator | ✅ | ✅ Native Rust + PyO3 | Drop-in shim verified |
| RewardKit v0.31+ pass aggregations (`>= 1.0`) | ✅ | ✅ Native Rust | Verified by unit tests |
| `harbor serve` REST API (`Harbor-API-Version`, Bearer, RFC 9457, `Idempotency-Key`, `/query`, `/mcp`) | ✅ | ✅ Native Rust (Axum) | Upstream Python `Harbor` SDK passes 100% |
| SQLite `SCHEMA_VERSION = 1` + public views (`current_owner_id()`) | ✅ | ✅ Native Rust (WAL) | Cross-compatible `.harbor` data directory |
| `harbor view --dangerously-allow-remote` guard | ✅ | ✅ Native Rust | Verified by compat test |
| Optional Python cloud SDKs (Modal, SkyPilot, etc.) & custom `--agent-import-path` | Python extras | 🔌 Hybrid bridge | Keep Python `harbor` + `harbor_rs.install_shim()` |
