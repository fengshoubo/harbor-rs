# Changelog

## 0.31.0-rs.1 (2026-12-25)

Initial Rust rewrite of `harbor-framework/harbor v0.31.0` (`40e9424`):

- **Direct Docker Engine API driver** (`harbor-runtime`): pooled Unix-socket HTTP/1.1 client eliminating `docker compose` dependency and subprocess forks; breaks the 28–31 bridge network subnet exhaustion ceiling via default/shared `/16` bridge and `NetworkMode: "none"`.
- **High-density async orchestrator** (`harbor-orchestrator`): Tokio work-stealing `TrialQueue`, auto `RLIMIT_NOFILE` raise, bounded-FD async log actor (LRU capped at 128 FDs), scaling to **≥100,000 concurrent trials**.
- **High-throughput control plane server** (`harbor-server`): Axum + SQLite WAL write-coalescing batcher + concurrent read pool with exact upstream `SCHEMA_VERSION = 1` schema & public views, `Harbor-API-Version: 2026-11-21`, Bearer `HARBOR_API_KEY`, `Idempotency-Key`, RFC 9457 `application/problem+json`, and `/mcp` JSON-RPC tools.
- **Parallel static linter** (`harbor-lint`): rayon-parallelized checks matching upstream rules.
- **Standalone CLI & Python drop-in extension** (`harbor-cli`, `harbor-py` / `_harbor_rs`).
- **Release readiness**: POSIX `scripts/install.sh` with `--backup-python`/`--uninstall`, multi-stage `Dockerfile`, GitHub Actions CI & multi-platform release workflows, `docs/MIGRATION.md`, `docs/COMPATIBILITY.md`.
