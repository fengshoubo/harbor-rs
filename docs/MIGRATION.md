# Migration Guide: Seamless Switch from Python Harbor to `harbor-rs`

`harbor-rs` is designed as a **drop-in replacement** for `harbor-framework/harbor v0.31.0`. You can switch incrementally or immediately, and roll back at any time without data loss.

---

## 1. CLI Drop-In Replacement

```bash
# Install standalone native binary (keeps backup if Python harbor is installed)
curl -fsSL https://raw.githubusercontent.com/<owner>/harbor-rs/main/scripts/install.sh | sh -s -- --backup-python

# Verify
harbor --version        # 0.31.0
harbor agent list       # All 53 built-in agents
harbor environment list # All 41 environment types
```

Your existing `task.toml`, `instruction.md`, `solution/solve.sh`, `tests/test.sh`, `jobs/`, `job.lock`, and `result.json` files work **unchanged**.

---

## 2. `harbor serve` Drop-In Replacement

Stop the Python server and point `harbor-rs` at the **same `--data-dir`**:

```bash
export HARBOR_API_KEY="your-secret"
harbor serve --data-dir .harbor --host 127.0.0.1 --port 8390
```

- Uses the exact upstream `SCHEMA_VERSION = 1` SQLite schema & public views (`job`, `rollout`, `rollout_reward`) in **WAL mode**.
- Enforces `Harbor-API-Version: 2026-11-21`, Bearer `HARBOR_API_KEY`, `Idempotency-Key`, and RFC 9457 `application/problem+json`.
- **Zero client changes required**: existing Python `Harbor` and `AsyncHarbor` SDK clients, CLI `--server` calls, and MCP clients connect transparently.

---

## 3. Python Accelerator Shim (Hybrid Mode)

If you rely on optional third-party Python cloud SDKs (e.g., Modal, SkyPilot) or custom `--agent-import-path` Python classes, keep Python `harbor` installed and enable the Rust native module:

```bash
pip install harbor-rs
python -c "import harbor_rs; harbor_rs.install_shim()"
```

---

## 4. Docker Scale-Out Without `docker compose`

By default, `harbor-rs` talks directly to `/var/run/docker.sock` (or Podman socket via `DOCKER_HOST`). No `docker compose` plugin is required!

To break Docker's default 28–31 bridge network subnet exhaustion limit:

```bash
# Default bridge (zero new networks created)
harbor run --path ./my-task --env docker --n-concurrent 100

# Or dedicated shared /16 bridge (65,534 container IPs)
harbor run --path ./my-task --env docker --shared-network harbor-shared-net --n-concurrent 256
```

---

## 5. Instant Rollback

```bash
curl -fsSL https://raw.githubusercontent.com/<owner>/harbor-rs/main/scripts/install.sh | sh -s -- --uninstall
```
Because the SQLite schema, `job.lock`, and `result.json` formats are identical, rolling back to Python `harbor` requires zero data conversion.
