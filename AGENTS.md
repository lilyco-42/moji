# AGENTS.md —— moji 仓库硬规则

## 仓库边界（最重要）

**moji 是独立 app，不是 kuake-studio 的一个 tab。**

- 这个仓库里**禁止**出现对 kuake-studio 的依赖：`kuake-studio` 的 crate、它的 `AppState`、
  夸克网盘 SDK、会员/授权/商业化代码，一律不进 moji。
- 反过来也一样：kuake-studio 不该再把阅读器塞进自己的 tab；它要提供漫画能力就走
  「用户装 moji」。
- 共用协议（`kuake://` 深链、C ABI）放在 `crates/kuake-protocol`，改它等于改四个宿主的
  二进制接口，动手前先看 `docs/PROTOCOL.md`。

历史原因说明：这套代码原在 kuake-studio 里，Android 壳的 JNI crate 直接依赖网盘主 crate，
打包要把夸克 SDK 一起编进去。拆分就是为了断掉这条路——别再把两条产品线缝回去。

## 工作目录

**禁止把产物写进 `/tmp`。** 本机 `/tmp` 是 12G 的 tmpfs（内存盘），写满之后连 `bash` 都
起不来（`ENOSPC: no space left on device`）。下载、解包、编译中间产物、分片一律写到
本仓库子目录（`target/`、`.inspect/`）或 `/var/tmp`。

## 构建与门禁

```bash
cargo fmt --all
cargo test --workspace                                     # 83 项（8 + 70 + 5）
cargo test -p moji-reader-core --features p2p,sqlite,http,openapi   # 70 项
cargo clippy --workspace --all-targets -- -D warnings
```

前端（`frontend/`）：

```bash
bun run typecheck && bun run test && bun run build         # 8 项纯函数测试
bun run i18n:check                                        # 生成物与 messages.toml 一致
bun run api:check                                         # 类型与 specs/openapi.json 一致
```

前端（`frontend/`）改完必须重建再验：`moji-server` 喂的是构建产物，不是源码。

改了 HTTP 契约（`crates/moji-reader-core/src/http.rs`）要重导 `specs/openapi.json`，
否则 `openapi::tests::committed_spec_is_up_to_date` 会红：

```bash
cargo run -p moji-reader-core --features openapi --example dump_openapi > specs/openapi.json
```

## 已知的坑（踩过的，别再踩）

1. **`0.0.0.0` 不能当 ICE 候选**。绑 `0.0.0.0` 时用默认路由出口 IP 替换，否则对端回连不了。
2. **SDP 里 `a=candidate` 的地址**，别拿本机 `local_addr()` 直接塞——多网卡机器会选错网卡。
3. **打包后的 Electron 把未知开关当参数错**：冒烟用 `MOJI_SMOKE=1`，别用 `--smoke`。
4. **`extraResources` 漏 `frontend/dist`** → 装出来的包是白窗口（后端找不到静态资源）。
5. **假服务器/假 STUN 的测试**：socket 一定要设读超时，否则线程挂死、`cargo test` 不返回
   （不是失败，是卡住）。
6. **Windows 上 `cp a.exe a`** 会被判 `are the same file`；资源文件用两条并列的
   `extraResources`，源不存在只警告不失败。
7. **改 `tools/` 里的脚本**要先在真机/模拟器上跑一遍再提交——`adb` 路径、scoped storage
   这些在 CI 里看不出来。

## 目录导航

| 想改 | 改这里 |
| --- | --- |
| 书架/进度/缓存账本 | `crates/moji-reader-core/src/store.rs`（改表要升 `SCHEMA_VERSION`） |
| CBZ/OPDS 导入、目录扫描 | `crates/moji-reader-core/src/library.rs`（`scan` 列页 / `scan_dir` 找包） |
| 缓存淘汰 | `crates/moji-reader-core/src/lib.rs::Cache::plan_evict` |
| P2P 换页 | `crates/moji-reader-core/src/p2p.rs` |
| NAT 穿透（STUN/TURN） | `crates/moji-reader-core/src/stun.rs`、`turn.rs` |
| HTTP 契约 | `crates/moji-reader-core/src/http.rs` + 重导 spec |
| 书架前端（搜索/排序/封面/删除） | `frontend/src/components/views/moji-view.tsx` |
| 本机服务/令牌闸 | `crates/moji-server/src/lib.rs` |
| 深链协议 | `crates/kuake-protocol/src/lib.rs` + `include/kuake_protocol.h` |
| Electron 壳 | `apps/electron/src/main.js`、`electron-builder.yml` |
| Android 壳 | `android/src/lib.rs`（JNI）、`android/app/src/main/AndroidManifest.xml` |
