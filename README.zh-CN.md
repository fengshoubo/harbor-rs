# harbor-rs

[English](README.md) | [平滑切换指南](docs/MIGRATION.md) | [兼容性矩阵](docs/COMPATIBILITY.md) | [千级真实任务 Mock-LLM 压测报告](docs/06-real-llm-1000-tasks-benchmark.md) | [200–300 轮高并发瓶颈分析与优化](docs/07-200turn-bottleneck-and-optimization.md) | [上游功能树与测试案例树](docs/08-upstream-feature-and-test-tree.md) | [覆盖率与最低下界速度报告](docs/09-coverage-and-floor-speed-report.md) | [万级真实任务与 136 项黑盒边界测试](docs/10-10k-real-scale-complexity-and-corner-cases.md)

`harbor-framework/harbor`（`v0.31.0`，commit `40e9424`）的高性能 Rust 重写版本与无缝加速引擎。

## 1. 真实千级 Harbor 任务 + HTTP Mock-LLM + ATIF v2 轨迹落盘压测

使用官方注册表中的真实数据集 [`camel-ai/seta-env`](https://github.com/camel-ai/seta-env)（**1,376 个真实 Harbor 任务**，0 解析错误），直连本地 HTTP OpenAI 兼容 Mock-LLM（`harbor mock-llm`：5 轮对话/任务，10 ms/轮延迟，4,635 B 响应体，统计特征提取自本机真实轨迹但不含任何私有文本），真实执行多轮 Terminus-2 HTTP 请求、沙箱命令及 **`ATIF-v2.0` `agent/trajectory.json` + `result.json` + `reward.txt` 落盘**：

| 测试场景 | 原版 Python (`v0.31.0`) | `harbor-rs` (Rust) | 实测提升 |
|---|---:|---:|---:|
| **1,000 真实任务 @ `c=500`**（5,000 次 LLM 请求，27 MB 落盘） | 33.256 s（30.1 r/s，150.4 QPS） | **0.608 s（1,645.4 r/s，8,227.1 QPS）** | **54.7× 提速** |
| 峰值内存 RSS（1,000 任务 @ `c=500`） | 389.7 MB | **99.8 MB** | **省 3.9× 内存** |
| **全量 1,376 真实任务 @ `c=1,376`**（6,880 次 LLM 请求，37 MB 落盘） | `c=500` 已达 1,012 FD 逼近上限 | **0.918 s（1,499.4 r/s，7,496.9 QPS，0 错）** | **自动提升 FD** |
| **5,000 真实 rollout @ `c=2,000`**（25,000 次 LLM 请求，135 MB 落盘） | 触及 FD 上限 | **2.525 s（1,980.0 r/s，9,900.2 QPS，0 错）** | **2,485 万 Token 记账** |
| **64 个真实 Docker 容器 + 5 轮 Mock-LLM + `test.sh`** | 无 `docker compose` 失败（28 网络上限） | **8.803 s（64/64 reward=1.0，11.4 MB RSS）** | **免 Compose** |

## 1b. 200–300 轮长轨迹高并发压测与瓶颈突破（`c = 1,000 → 8,000`）

通过多核 `JoinSet` 调度、零克隆增量 JSON/ATIF 缓冲、任务元数据缓存及 64 分片 `h2c`（`--llm-http2`），在 200–300 轮真实任务压测上再次获得 **16.9× – 18.9×** 提速（完整瓶颈分析见 [07-200turn-bottleneck-and-optimization.md](docs/07-200turn-bottleneck-and-optimization.md)）：

| 压测场景（真实 `seta-env` + HTTP Mock-LLM + ATIF v2 落盘） | 优化前基线 (`bb0e84f`) | 优化后 `harbor-rs` | 提升 / 关键指标 |
|---|---:|---:|---:|
| `500 × 200 轮`，`644 B`，`HTTP/1.1`（10 万次请求） | 30.346 s（3,295 QPS，948 MB） | **1.679 s（59,545 QPS，544 MB）** | **18.1× 提速**，5.33 GB/s |
| `1,000 × 200 轮`，`644 B`，`h2c` 64 分片（20 万次请求） | 60.486 s（3,307 QPS，1,889 MB） | **3.579 s（55,886 QPS，829 MB）** | **16.9× 提速**，204/75 FD，0 错 |
| `1,000 × 300 轮`，`644 B`，`h2c`（30 万次请求，40 GB 流量） | — | **6.826 s（43,950 QPS，5.87 GB/s）** | **0 错**，261 MB 落盘 |
| `500 × 200 轮`，`4,635 B` p95，`h2c`（10 万次请求，46 GB 流量） | — | **8.121 s（12,314 QPS，5.70 GB/s）** | **0 错**，64 MiB 请求上限 |
| **`8,000 × 200 轮`，`644 B`，`h2c`（160 万次请求，143 GB 流量）** | — | **30.004 s（53,326 QPS，4.77 GB/s）** | **0 错**，212/75 FD，1.40 GB 落盘 |
| **`8,000 × 200 轮`，`644 B`，`h2c`，`ctx20`（160 万次请求）** | — | **9.536 s（167,791 QPS，2.59 GB RSS）** | **比全量 $O(T^2)$ 再快 3.15×**，0 错 |
| **`2,000 × 200 轮`，`644 B`，`h2c`，`ctx20`（零 `BTreeMap` ATIF）** | 2.261 s（176,946 QPS） | **2.154 s（185,728 QPS，929 r/s）** | **+5.0%**，0 错 |

## 1c. 覆盖率（`llvm-cov`）与最低下界速度报告

- **上游完整树**：[`docs/08-upstream-feature-and-test-tree.md`](docs/08-upstream-feature-and-test-tree.md)（`479` 个 `.py` 源码文件、`29` 个子系统、`643` 个测试文件、`11,125` 个 `test_*` 函数 / `16,492` 条 pytest 用例）。
- **Rust 测试与 LLVM 覆盖率**：[`docs/09-coverage-and-floor-speed-report.md`](docs/09-coverage-and-floor-speed-report.md) — **29/29** Release Rust 测试、**9/9** 兼容 + PyO3 测试、**695/697** 上游核心回归测试；实测 LLVM 源码级覆盖率 **87.50% 行 / 88.35% 函数**（5 个模块 100%）。
- **最低下界速度**：并行 `rayon` PyO3 `TrialResult` 解析 **86.4 万–118.3 万条/s**（**38.9×–53.2×** vs Pydantic），`1,376` 真实任务并行 Lint **60,225 tasks/s**（`22.8 ms`），`harbor serve` 批量 500 任务提交 **`22.11 ms`**，`200t h2c ctx20` 峰值 **`185,728 QPS`**。

## 1d. 10,000 真实任务压测、`bwrap` 隔离沙箱、`--llm-stateful` $O(T)$ 与 136 项黑盒边界测试

详见 [`docs/10-10k-real-scale-complexity-and-corner-cases.md`](docs/10-10k-real-scale-complexity-and-corner-cases.md)：

- **10,000 独立任务 × 真实 `bwrap` Linux 命名空间沙箱（`oracle`，`c=128`）**：**`49.0 s`**（`204.1` 任务/s，仅 `60.0 MB` RSS，`0` 错）。
- **10,000 独立任务 × 5 轮 HTTP Mock-LLM `h2c` × 真实 `bwrap`（`terminus-2`，`c=128`）**：**`117.6 s`**（5 万次请求，`79.5 MB` RSS，`0` 错）。
- **10,000 任务 × 200 轮 `--llm-stateful` `h2c`（`c=4,000`，200 万次真实 HTTP 请求！）**：**`5.784 s`（`345,752 QPS`，`1,728.8` r/s，`1.30 GB` RSS，`207` FD，`0` 错）** — 相比基线提速 **104.6×**！
- **128 个真实 Docker OCI 容器（`debian:trixie`，`c=64`，5 轮 Mock-LLM）**：**`15.056 s`**，128/128 `reward=1.0`，`21.1 MB` RSS，`0` 错。
- **`harbor serve` 10,000 rollout SQLite CTE 查询**：批量写入 **`0.629 s`**，`GET /jobs?limit=20` `p50=35.3 ms` / `p99=53.5 ms`。
- **136/136 黑盒 Corner Case 全过（`6.73 s`）**：覆盖 `task.toml`、路径、奖励、真实 `bwrap`/`docker`、LLM/ATIF、Lint、CLI 守卫（实测发现并修复空 `HARBOR_API_KEY=""` 绕过问题）、REST/SQL 注入/MCP、安全与重试。

## 2. 合成控制面与 CLI 微基准对比

| 指标 | 原版 Python (`v0.31.0`) | `harbor-rs` (Rust) | 提升倍数 |
|---|---:|---:|---:|
| 编排器纯调度并发（50ms 模拟沙箱） | ~250–500（延迟 >1.3–2.6s） | **100,000**（延迟 84.8 ms，0 错，12 FDs） | **≥200–400×** |
| 编排器纯调度峰值吞吐 | 132.75 trials/s | **293,750.84 trials/s** | **2,213×** |
| CLI 冷启动（`--version` / `--help`） | 900.66 / 927.16 ms | **3.12 / 3.09 ms** | **289–300×** |
| 并行静态 Lint（100 任务） | 89.25 tasks/s | **12,087.0 tasks/s** | **135.4×** |
| `TrialResult` JSON 解析（5,000 条） | 22,226.8 /s | **583,822.4 /s** | **26.3×** |
| `harbor serve` 冷启动 / 空闲内存 | 2,311.9 ms / 172.2 MB | **51.87 ms / 10.5 MB** | **44.6× / 省 16.4×** |
| `harbor serve` 原始 keep-alive QPS | 1,554.4 QPS（@ c=50） | **55,209.3 QPS**（@ c=100；c=1,000 零错） | **35.5×** |
| 本地 Docker 网络上限 | **28** 个桥接网络 | **65,534**（共享 `/16` / `none`） | **≥2,340×** |

## 坦诚的功能完备度与边界说明

- **原生 Rust 已实现并实测通过 ✅**：核心 CLI（`run`、`job`、`init`、`lint`、`agent`、`environment`、`serve`、`view`、`mock-llm`、`bench-orchestrator`）、多轮 `terminus-2`（OpenAI 兼容 HTTP 接口）、真实 `ATIF-v2.0` 轨迹落盘、`oracle` / `nop`、直连 Unix Socket 的 Docker/Podman API（免 `docker compose`）、`harbor serve`（RFC 9457、`Idempotency-Key`、`/query`、`/mcp`、SQLite WAL `SCHEMA_VERSION = 1`）、`tar` 安全过滤、`pass@k`、RewardKit v0.31+ 聚合、PyO3 加速轮子。
- **暂走 Python 桥接 / 后续路线图 🔌**：从 Dockerfile 现场 `/build` 镜像、多服务 `docker-compose.yaml` 与 egress sidecar、35+ 第三方云沙箱 Python SDK、45+ 已安装 CLI Agent 包装器（`claude-code`、`codex` 等）。如需上述能力，可保留 Python `harbor` 并调用 `harbor_rs.install_shim()`。

## 一键平滑安装与回滚

```bash
curl -fsSL https://raw.githubusercontent.com/fengshoubo/harbor-rs/main/scripts/install.sh | sh -s -- --backup-python
# 回滚
curl -fsSL https://raw.githubusercontent.com/fengshoubo/harbor-rs/main/scripts/install.sh | sh -s -- --uninstall
```

## 许可证

Apache-2.0（详见 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)）。
