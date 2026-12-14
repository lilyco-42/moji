# moji

[下载阅读器、夸克转存与自动导入教程](docs/OFFLINE.md)

漫画阅读器。书架、进度、离线可读（含离线包 `moji.pack`）、P2P 直连换页——**独立的 app**，不依赖 kuake-studio。

```
crates/
  kuake-protocol/   深链协议（kuake://）与 C ABI：桌面/Android/iOS/鸿蒙四个宿主共用
  moji-reader-core/ 阅读器内核：书架 · 进度 · CBZ/CBR · 缓存淘汰 · 离线包 · OPDS · P2P(WebRTC) · STUN/TURN
  moji-server/      本机服务：axum 挂内核路由 + 喂前端静态文件 + 回环令牌闸
apps/electron/      Electron 壳（Windows / Linux / macOS）
android/            Android 壳：JNI + 系统 WebView
specs/openapi.json  HTTP 契约（由 Rust 类型派生，CI 查漂移）
```

## 跑起来

```bash
cargo test --workspace                       # 内核 + 服务，无外网
cargo run -p moji-server -- --port 8787      # 打开 http://127.0.0.1:8787
```

书架库默认落 `~/.config/moji/moji.db`；用 `MOJI_HOME` 换目录（测试/多实例各自一份）。

## 为什么单独一个仓库

它曾经长在 kuake-studio 里（网盘工具的一个 tab），结果是：一份阅读器内核拖着网盘/会员/授权
的依赖一起编，Android 壳反过来依赖网盘主 crate，打包体积和构建时间都被无关代码占着。
拆出来后两边都只编自己要的：moji 不装夸克 SDK，kuake-studio 不带 WebRTC。

## 文档

- `docs/READER.md` —— 内核设计与 HTTP 契约
- `docs/ELECTRON.md` —— 壳、打包、冒烟
- `docs/PROTOCOL.md` —— `kuake://` 深链
- `AGENTS.md` —— 给 AI/新人的硬规则与坑
