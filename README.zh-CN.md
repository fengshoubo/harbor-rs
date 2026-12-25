# harbor-rs

[English](README.md) | [平滑切换指南](docs/MIGRATION.md) | [兼容性矩阵](docs/COMPATIBILITY.md) | [千级真实任务 Mock-LLM 压测报告](docs/06-real-llm-1000-tasks-benchmark.md)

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
