# 能借 QQ NT 的什么，不能借什么

## 先说结论：QQ 没有可借的 crate

QQ 的 NT 内核是 **C++、闭源、随客户端分发**，没有发布到 crates.io，也没有开源仓库。
网上流传的「QQ NT 内核」既不是库也不是 SDK，想直接 `cargo add` 是拿不到的。

但**设计**可以借，而且比代码更值钱：

| QQ NT 的做法 | 我们的等价实现 |
| --- | --- |
| UI 与内核分进程，UI 崩溃不带走路由/连接 | Electron 进程零业务；长任务在 Rust 进程 |
| 内核全平台一份 C++ | `kuake-protocol` + `moji-reader-core` 全平台一份 Rust |
| N-API 暴露原生能力 | C ABI（`libkuake_protocol.a`）+ 本机 HTTP |
| 三端差异留在适配层 | Electron 壳 / WebView 壳各自只管窗口、托盘、深链 |
| 大块数据不走 JSON | 只在小消息上走 JSON，页字节走二进制 |

## 生态选型（awesome-rust 里挑，附理由与许可证）

原则：**能在 lib.rs 上找到成熟实现的，绝不自己写**；许可证只收 MIT / Apache-2.0 / BSD。

## 调研数据（crates.io API 实测，非印象）

按技能要求「先查数据再选型」，2026-12-10 用 `crates.io/api/v1` 拉的真实数字：

| crate | 最新版 | 总下载 | 近 90 天 | 许可证 | 最近发布 | 直接依赖 |
| --- | --- | --- | --- | --- | --- | --- |
| str0m | 0.26.0 | 3,810,027 | 1,725,960 | MIT OR Apache-2.0 | 2026-11-22 | 18 |
| webrtc | 0.21.3 | 10,850,603 | 4,498,125 | MIT/Apache-2.0 | 2026-12-07 | 11 |
| rusqlite | 0.43.0 | 183,349,181 | 78,756,723 | MIT | 2026-11-15 | 20 |
| redb | 5.0.1 | 18,868,403 | 7,959,378 | MIT OR Apache-2.0 | 2026-12-02 | 4 |
| axum | 0.8.9 | 660,855,928 | 197,338,413 | MIT | 2026-04-14 | 33 |
| tokio | 1.54.1 | 1,318,456,956 | 363,295,479 | MIT | 2026-10-21 | 16 |
| tokio-tungstenite | 0.30.0 | 406,614,776 | 138,385,558 | MIT | 2026-07-11 | 11 |
| image | 0.25.10 | 286,528,224 | 100,736,001 | MIT OR Apache-2.0 | 2026-03-10 | 19 |
| tower-http | 0.7.1 | 712,178,049 | 266,060,095 | MIT | 2026-08-31 | 23 |

传递依赖实测（`cargo tree --prefix none | sort -u | wc -l`）：

| 依赖树 | crate 数 |
| --- | --- |
| `str0m = "0.26"` | **110** |
| `webrtc = "0.21"` | **231** |

**修正一处之前的说法**：我说过 str0m「体积小一个量级」，实测是 **2.1 倍**（110 vs 231），
不是十倍。量级说法收回，结论不变：DataChannel 够用、少一半依赖。

**修正版本**：之前探针写的是 `str0m = "0.9"`（2025-06 的旧版），
现在最新是 **0.26.0**。用旧版写代码会在 API 上踩坑。

DataChannel 能力在源码里确认过：`str0m-0.26.0/src/channel.rs`（`ChannelId`、`bufferedAmount`、
`negotiated`）+ 官方 `examples/chat.rs` 用 DataChannel 做聊天，正是我们需要的形态。

## 选型结论

| 能力 | 选定 | 为什么不用别的 |
| --- | --- | --- |
| 本机 HTTP | `axum` 0.8（MIT） | 与现有 `kuake-studio` 后端同栈，不用为阅读器再引一套框架 |
| 异步运行时 | `tokio` 1.x（MIT） | axum 默认；已有依赖，零增量 |
| 本地库 | `rusqlite` + `bundled`（MIT） | 单文件、可迁移、事务稳；比 `sled`/`redb` 生态成熟得多，`bundled` 免系统 sqlite 版本坑 |
| WebRTC | `str0m` 0.26（MIT/Apache） | 纯 Rust、无 tokio 强绑定、依赖树 110 vs `webrtc` 231；DataChannel 已确认可用。QQ 自己写 C++ 的那块，社区写好了 |
| 信令 | `tokio-tungstenite` 0.30（MIT） | 只转发 SDP/ICE，用标准 WebSocket 即可，不必上 axum 的 ws feature 拉一堆依赖 |
| 序列化 | `serde` + `serde_json`（MIT/Apache） | 只用于控制面消息；数据面走二进制 |
| 错误 | `thiserror`（MIT/Apache） | 库用 thiserror、应用用 anyhow，是 Rust 社区事实标准 |
| 配置 | `toml`（MIT/Apache） | 阈值外置到 `moji.toml`，不写死 |
| 日志 | `tracing` + `tracing-subscriber`（MIT） | 结构化字段，能按 book/page 过滤，比 `log` 好排查 |
| 加密 | `aes-gcm` / `hkdf` / `sha2`（MIT/Apache，RustCrypto） | 已有 KCS1 格式在用；不再引 `ring`（C 依赖，交叉编译麻烦） |
| 缓存淘汰 | **自己写**（`Cache::plan_evict`） | `lru` crate 只管键值，不管「字节配额 + 读过的页续命」，套上去更绕 |
| 图片解码（可选） | `image`（MIT/Apache） | 只在做缩略图时引；`webp` 走 `image` 的 feature |

## 明确不引的东西

- **`webrtc` crate**：功能全但重，且强绑 tokio；我们只需要 DataChannel + 少量音频，`str0m` 够。
- **`tauri`**：已经在 Electron 上定了，两套壳只会分裂测试矩阵。
- **`serde_json::Value`**：项目规范禁止（零信任强类型），控制面一律用结构体。
- **`anyhow` 在库 crate 里**：库要给调用方能 `match` 的错误，只有 bin 用它。

## 依赖预算

新增 crate 目标：**运行时依赖增量 ≤ 8 个**（axum、tokio、rusqlite、serde、serde_json、thiserror、toml、str0m）。
每加一个依赖前问三个问题：许可证？维护活跃度？能不能用标准库或已有依赖替代？
