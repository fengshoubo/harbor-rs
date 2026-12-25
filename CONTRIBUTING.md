# Contributing to `harbor-rs`

1. Install Rust stable (`rustup`), Python 3.12, and `maturin`.
2. Run formatting, lints, and tests before submitting a PR:
   ```bash
   cargo fmt --check
   cargo clippy --workspace --exclude harbor-py --all-targets
   cargo test --workspace --exclude harbor-py
   ```
3. For Python extension / compatibility changes:
   ```bash
   maturin develop --release
   pytest tests/compat/test_compat.py -v
   ```
4. Preserve wire compatibility with upstream `harbor-framework/harbor v0.31.0` (`Harbor-API-Version: 2026-11-21`, RFC 9457 `_tag` errors, SQLite `SCHEMA_VERSION = 1`).
