# harbor_rs_rollout

DCD `map` pipe that executes standard Harbor tasks using the native Rust
`harbor-rs` engine inside DCD `sandbox: true` worker pods.

## Architecture

- **Data plane**: `harbor` binary staged once per pod from a versioned DCD
  Lake (`raw_inputs: [harbor_rs_runtime_v1]`) into `/tmp/harbor_rs_runtime/`.
- **Container sandbox**: connects directly to the pod-local DinD sidecar via
  `DCD_PIPE_SANDBOX_HOST` (`tcp://127.0.0.1:2375`) using `harbor-rs`'s native
  pooled TCP HTTP/1.1 Engine API client (no `docker compose`, no CLI forks).
- **Offline image preload**: loads `harbor-bench-alpine.tar` from the Lake raw
  input directly into DinD once per pod via `POST /images/load`.
- **LLM rollout benchmarking**: when `agent: terminus-2`, spawns a persistent
  pod-local `harbor mock-llm` (`h1+h2c`) server reused across all batches on the
  pod, with optional `--llm-stateful` O(T) delta mode.
- **Output**: preserves exact 1-to-1 row alignment and writes per-task reward,
  timing, ATIF step count, pod hostname, and batch throughput metrics to
  `info.harbor`.
