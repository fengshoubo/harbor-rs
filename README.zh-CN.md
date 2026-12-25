# harbor-rs

[English](README.md) | [平滑切换指南](docs/MIGRATION.md) | [兼容性矩阵](docs/COMPATIBILITY.md) | [压测对比报告](docs/04-rust-vs-upstream-benchmark-report.md)

`harbor-framework/harbor`（`v0.31.0`，commit `40e9424`）的高性能 Rust 重写版本与无缝加速引擎。

## 实测性能对比（`harbor-rs` vs 原版 Python `harbor v0.31.0`）

测试环境：Linux 6.8，32 核 CPU，125 GiB RAM，Docker 29.1.3：

| 指标 | 原版 Python (`v0.31.0`) | `harbor-rs` (Rust) | 提升倍数 |
|---|---:|---:|---:|
| 编排器单实例最大并发 | ~250–500（事件循环延迟 >1.3–2.6s） | **100,000**（延迟 84.8 ms，0 失败） | **≥200–400×** |
| 编排器吞吐（50ms 模拟沙箱） | 132.75 trials/s | **293,750.84 trials/s** | **2,213×** |
| 峰值打开文件句柄 (FD) | 510 (@ n=500) | **12** (@ n=100,000) | **≥8,300×** |
| 编排器内存 (RSS) | 107.8 MB (@ n=500) | **7.1 MB** (@ 500) / **42.8 MB** (@ 100k) | **降低 15×** |
| CLI 冷启动 (`--version` / `--help`) | 900.66 / 927.16 ms | **3.12 / 3.09 ms** | **289–300×** |
| 并行静态 Lint (100 任务) | 89.25 tasks/s | **12,087.0 tasks/s** | **135.4×** |
| `TrialResult` JSON 解析 (5,000 条) | 22,226.8 /s | **583,822.4 /s** | **26.3×** |
| `harbor serve` 冷启动 | 2,311.9 ms | **51.87 ms** | **44.6×** |
| `harbor serve` 空闲内存 | 172.2 MB | **10.5 MB** | **降低 16.4×** |
| `harbor serve` 原始 keep-alive QPS | 1,554.4 QPS (@ c=50) | **55,209.3 QPS** (@ c=100) | **35.5×** |
| `harbor serve` 高并发稳定性 | c=100–250 崩盘报错 | **c=1,000 零错误** | **≥10×** |
| 本地 Docker 网络上限 | **28** 个桥接网络 | **65,534**（共享 `/16` / `none`，免 Compose） | **≥2,340×** |

## 一键平滑安装与回滚

```bash
# 安装并自动备份现有 Python harbor
curl -fsSL https://raw.githubusercontent.com/fengshoubo/harbor-rs/main/scripts/install.sh | sh -s -- --backup-python

# 如需回滚
curl -fsSL https://raw.githubusercontent.com/fengshoubo/harbor-rs/main/scripts/install.sh | sh -s -- --uninstall
```

## 核心特性

1. **直连 Docker/Podman Socket 池化引擎**：彻底摆脱 `docker compose` CLI 子进程依赖，突破 Docker 默认 28–31 个桥接子网池上限。
2. **十万级并发编排器**：Tokio 多线程 work-stealing + 自动提升 `RLIMIT_NOFILE` + 有界 FD 异步日志 Actor（LRU 上限 128 FD）。
3. **100% 协议兼容控制面 (`harbor serve`)**：Axum + SQLite WAL 批量合并写入 + 并发读连接池，复用原版 `SCHEMA_VERSION = 1` 表结构与视图，原版 Python `Harbor` SDK 无需任何改动即可直连（已通过 8/8 黑盒兼容测试）。
4. **Python 混合加速扩展 (`harbor-rs`)**：基于 PyO3 构建原生 wheel，支持 `harbor_rs.install_shim()` 无缝加速原版热路径。

## 许可证

Apache-2.0（详见 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)）。
