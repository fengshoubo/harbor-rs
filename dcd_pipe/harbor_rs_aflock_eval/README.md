# harbor_rs_aflock_eval

Real end-to-end Harbor evaluation pipe on DCD (`sandbox: true`, `agent: true`, `network: true`).

- **Schema & lint**: Stages the native Rust `harbor` binary once per pod and runs `harbor lint --json` on each materialized verbatim task directory.
- **Container isolation**: Builds the task's verbatim `environment/Dockerfile` via `ctx.sandbox.build()` and launches a dedicated DinD container via `ctx.sandbox.create()`.
- **Real solving agent**: Stages `aflock` into the task container (`ctx.agent.stage_binary`) and runs `ctx.agent.run(..., mode="cli", model="deepseek-v4.1-flash-1214-main")` with the job-scoped credential injected by DCD.
- **Real grading**: Copies verbatim `tests/*` into `/tests`, runs `tests/test.sh` (pytest) inside the task container, reads `/logs/verifier/reward.txt`, and writes reward + verifier log + `ATIF-v2.0` trajectory into `info.harbor`.
