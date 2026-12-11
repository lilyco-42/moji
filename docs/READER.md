# moji 阅读器：三端架构与进度

## 目标（按优先级）

1. **Windows / Linux / Android 先跑通**，同一份协议与同一份核心逻辑；
2. **离线可读**：读过的页留在本机，断网也能翻；
3. **P2P 分享 / 交换**：WebRTC 数据通道直连，不经过服务器带宽。

## 分工

```
┌─────────────────────── 一份 Rust 核心 ───────────────────────┐
│ crates/kuake-protocol   链接解析 + 资源定位 + C ABI            │
│ crates/moji-reader-core 书架 / 进度 / 离线缓存账本 / 交换状态机 │
└───────────┬───────────────────┬───────────────────┬──────────┘
            │ Electron 壳       │ Electron 壳       │ C ABI
       Windows             Linux              Android
   moji.exe              moji.AppImage      libkuake_protocol.a
   └ kuake-studio.exe    └ kuake-studio     + 系统 WebView 壳
     (axum 本机 HTTP)      (axum 本机 HTTP)   + Kotlin 薄壳
```

移动端不新写一套逻辑：`crates/kuake-protocol` 编成 `staticlib`，
Kotlin 通过 `System.loadLibrary` + JNI 调 `kuake_protocol_parse`，
JSON 结果用 `kotlinx.serialization` 解析。核心逻辑改一次，三端同时生效。

## 离线可读怎么算「可读」

`moji-reader-core::Cache` 只记账（页 + 字节 + 最近使用时间），字节由平台各自存
（桌面：`~/.local/share/moji/cache/<book>/<page>`；Android：app 私有目录）。
判据 `fully_offline(&book)`：该书的页数全部在账本里。

淘汰是 LRU，但**读过的页会 `touch` 续命**，否则用户刚翻回第 3 页就被清掉，
下次再读又得联网——这是离线阅读最常见的坏体验。

预取：`prefetch_plan(book, page, ahead)` 只返回「往后 ahead 页里还没缓存的」，
默认 ahead=5（`moji.toml` 可调）。不做「整本预取」，因为漫画单本可能几百 MB。

## P2P 交换

选型：**`str0m`**（MIT，纯 Rust，无 tokio 强绑定，编译体积比 `webrtc` 小一个量级）。
不用「服务器中转文件」：那等于把带宽成本搬回自己身上，而 WebRTC 直连的成本是 0。

会话状态机在 `moji-reader-core::SwapSession`，七个状态：

```
Idle ──Offer(Host)──► Offering ──Answer──► Connecting ──Open──► Connected ──Close──► Closed
Idle ──Answer(Peer)─► Answering ──IceDone─► Connecting
                    （任意状态）──Fail──► Failed
```

非法事件返回 `ReaderError::BadTransition`，不静默忽略——静默忽略会让「连不上」
变成「没有任何日志的连不上」。

信令走现有后端（`lain42.top` 的 WebSocket），只转发 SDP/ICE，**不转发内容**。
交换的是加密后的分卷（KCS1，每 1 MiB 块独立 nonce），
所以即使信令服务器被看到，也只有密文和元数据。

## 当前进度

| 项 | 状态 |
| --- | --- |
| 统一协议解析 + C ABI | ✅ 11 测试通过，`.so` 实测可调 |
| 书架 / 进度 / 缓存账本 / 交换状态机 | ✅ 11 测试通过 |
| 三端 scheme 注册（WiX / xdg / intent-filter） | ✅ 已写入，XML/脚本校验通过 |
| Electron 桌面壳（Windows/Linux）+ 深链 | ✅ 本机 xvfb 冒烟通过，深链已送达页面 |
| axum 本机 `/api/reader/*` 路由 | ✅ 17 条路径，70 测试通过（`p2p,sqlite,http,openapi` 全开） |
| 路由并进桌面宿主（真端口 + 令牌门） | ✅ 双进程 E2E：写书/记进度 → 重启进程仍读到 |
| SQLite 落盘（书架/进度/缓存账本） | ✅ 8 测试通过，跨进程验证不丢 |
| CBZ 导入 / 取页 / 离线缓存 / OPDS | ✅ 真页字节与账本按真实大小记 |
| 图书管理（扫目录 / 批量导入 / 删除 / 搜索 / 排序 / 封面） | ✅ 后端 3 条接口 + 前端 ScanPanel，8 条前端单测 |
| 阅读器前端（翻页 / 双页 / 右翻 / 适应方式 / 点击分区） | ✅ `reader-nav.ts` 14 条前端测试 |
| 系列分组（按书名推导卷号与系列名） | ✅ `series.ts` 16 条前端测试，组头显示「读到第几卷第几页」 |
| str0m 数据通道（P2P 换页） | ✅ 真 ICE/DTLS 握手，页字节走 DataChannel |
| STUN 打洞 / TURN 中继 | ✅ srflx 候选 + 中继候选（`swap.turn_servers`），对称 NAT 下也能换页 |
| Android JNI 薄壳 + WebView | ✅ 模拟器上跑通导入与翻页（APK 可装） |
| CBR（RAR） | ✅ 纯 Rust `rar-reader`（libarchive 移植，无 C 依赖）；扩展名撒谎时按文件头纠正 |
| 离线包 `moji.pack` | ✅ 一本书一个文件；导入后不需要源 CBZ 就能翻页（见下） |

## 离线包 `moji.pack`

「导出给朋友」应该是一个能发过去的东西，不是一个目录树。所以整本书打成一个 zip：

```text
manifest.json     格式版本、书的元数据、page → entry 映射、生成时间
pages/00001.jpg   页字节，扩展名跟着原 MIME
```

```bash
# 导出（缺省落 <home>/packs，书名做文件名）
curl -X POST localhost:8080/api/reader/export -H 'content-type: application/json' \
  -d '{"book":"onepiece-01"}'
# → {"path":"…/packs/海贼王 第01卷.moji.pack","bytes":52341221,"pages":18,"book_pages":18}

# 只导一部分（给了不存在的页直接 400，不会悄悄少导）
curl -X POST localhost:8080/api/reader/export -H 'content-type: application/json' \
  -d '{"book":"onepiece-01","pages":[1,2,3]}'

# 导入：书进书架、页进缓存
curl -X POST localhost:8080/api/reader/import-pack -H 'content-type: application/json' \
  -d '{"path":"/media/usb/海贼王 第01卷.moji.pack"}'
```

四个设计判断：

1. **不加密**。加密只会让人以为里面有秘密，而它本来就是公开的漫画页；真要私密，
   传输层（HTTPS / DTLS）已经在做，自制加密只会让「朋友打不开」变成常态。
2. **页序写进 manifest**，不靠文件名。导出再解压后文件系统顺序、大小写、重名都可能
   变化，显式记 `page → entry` 才稳。
3. **导入解出的页直接进缓存**（`library::page_cache_path` 同一套路径规则）。所以
   `GET /api/reader/page` 不用任何特殊分支就能命中——「离线可读」在实现上就是
   「缓存里有这些页」。解出的页同时写进缓存账本，否则 LRU 看不见它们，下次淘汰会把
   刚导进来的页删掉。
4. **清单撒谎就跳过**：`pages` 里越界的页号不写缓存（写了会让后面读取错位），
   返回的 `pages` 与 `declared` 不等就说明包不完整，界面据此提示。

## 换页限速

WebRTC 的拥塞控制管的是「网能不能承受」，不管「用户愿不愿意」。一台挂着换页的机器
可能同时在开会、在传文件，把上行跑满的后果不是慢一点，而是别人的语音卡成机器人。

```toml
[swap]
# 比特/秒，0 = 不限速（默认）
max_bitrate_bps = 8_000_000
```

**整页准入，不切片。** 页是整块发的（几百 KB 到几 MB），细粒度限速没有意义，有意义的是
「这一页能不能现在发」。额度不够就整页推迟到下一轮，不做分片——切片会把一页的发送时间
拖到几十秒，用户看到的只是「卡住」，还不如明确说「在排队」。

三个判断：

1. **不报 Miss。** 限速不是「没有」：发 Miss 等于告诉对端这页永远取不到，对端会把书标成缺页。
   推迟的请求留在 `deferred` 队列里，下一轮先发旧的（等得最久的是它）。
2. **单页大于整秒额度照发。** 2 MB 的页配 1 MB/s 的额度，不许它发就等于封死换页。
   限速的目的是摊平，不是封死。
3. **改额度要重置窗口。** 否则从「不限速」切到 1 MB/s 会因为上一秒用掉很多而立刻被卡住，
   用户会觉得「刚设完就卡了」。

`GET /api/reader/swap/state` 里能看到 `deferred`（排队页数）、`throttled`（累计推迟次数）、
`limit_bytes_per_sec`、`sent_this_window`；界面上排队中会显示「N 页因限速排队中」。

## 落盘（`sqlite` feature）

内存模型是唯一真相，SQLite 只是它的持久化副本。分工：

| 谁 | 负责 |
| --- | --- |
| `Shelf::mark` | 判断页码是否越界（越界返回 `PageOutOfRange`，**不夹取**） |
| `Cache::plan_evict` | 判断该淘汰哪几页（LRU） |
| `store::Store` | **只执行**：写进去、读出来、按 `last_used` 排序 |

表结构（`PRAGMA user_version = 1`）：

```sql
books(id TEXT PK, title, pages CHECK(pages>0), kind CHECK(kind IN ('comic','music')))
progress(book TEXT PK REFERENCES books(id) ON DELETE CASCADE, page CHECK(page>0), updated_at)
cache_entries(book REFERENCES books(id) ON DELETE CASCADE, page, bytes, last_used,
              PRIMARY KEY(book, page))
CREATE INDEX idx_cache_lru ON cache_entries(last_used)
```

三个设计点：

1. **WAL + `synchronous = NORMAL`**：断电时要么旧值要么新值，不会出现半截文件；
   `busy_timeout = 3000` 让并发写等一会儿而不是立刻报错。
2. **外键级联**：删书自动带走进度与缓存账本——靠数据库保证，不靠调用方记得。
3. **`load_cache` 按 `last_used ASC` 返回**：读出来直接就是淘汰顺序，不用再排一次。

常用 API：

```rust
let mut store = Store::open("/path/moji.db")?;   // 建库 + 迁移，幂等
let shelf = store.load_shelf()?;                 // 书 + 进度
store.sync_shelf(&shelf)?;                       // 内存 → 库（upsert + 删多余）
let cache = store.load_cache()?;                 // 按 LRU 升序
store.delete_cache_pages(&evicted)?;             // 淘汰结果落地
```

**跨进程验证**（不是单元测试自证，是三个独立进程）：

```bash
DB=target/tmp/demo/moji.db
cargo run -p moji-reader-core --features sqlite --example persist -- $DB add onepiece 1050
cargo run -p moji-reader-core --features sqlite --example persist -- $DB mark onepiece 42
cargo run -p moji-reader-core --features sqlite --example persist -- $DB show
# → 书架 2 本；onepiece 读到第 42 页（前两次是别的进程写的）
```

踩过的坑：

- `rusqlite` **没有 `u64` 的 `ToSql`/`FromSql`**。`bytes` 列走 `i64` 存取，
  非负由 `CHECK(bytes >= 0)` 保证，转换处写 `as i64` / `as u64`。
- `env!("CARGO_TARGET_TMPDIR")` 编译期取不到（它是运行期注入的），测试里要用
  `std::env::var` 并给 fallback。
- 带 feature 的 example 必须在 `Cargo.toml` 写 `required-features`，否则
  默认 feature 下 `cargo test` 会编译它并失败。

## 并进桌面宿主（`kuake-studio` 主进程）

阅读器路由不是单独起服务，而是 `merge` 进 `kuake-studio` 的本机 axum（`src/server.rs`
的 `build_reader_router()`），和网盘 API 共用同一个端口与同一套安全门。

| 项 | 取值 |
| --- | --- |
| 库文件 | `$KUAKE_STUDIO_MOJI_HOME/moji.db`，未设则 `~/.config/kuake-studio/moji/moji.db` |
| 挂载点 | `/api/reader/{shelf,progress,cache,prefetch}`（与网盘 API 同源同端口） |
| 安全门 | 回环 Host + `X-Kuake-Token`（`/api/reader/` 已加入 `PROTECTED_PREFIXES`） |
| 令牌来源 | `GET /api/boot` 的 `token` 字段（无 CORS 头，跨源读不到响应体） |
| 库打不开 | **不阻断启动**：打一行 `[moji] … 本次会话不落盘`，退回纯内存 |

双进程验证（真实二进制，不是单元测试）：

```bash
export KUAKE_STUDIO_MOJI_HOME=$PWD/target/tmp/moji-smoke KUAKE_STUDIO_NO_OPEN=1
./target/debug/kuake-studio --port 18907 &        # 进程 1
TOKEN=$(curl -s http://127.0.0.1:18907/api/boot | python3 -c 'import sys,json;print(json.load(sys.stdin)["token"])')
curl -X POST http://127.0.0.1:18907/api/reader/shelf -H "X-Kuake-Token: $TOKEN" \
     -H 'Content-Type: application/json' \
     -d '{"id":"onepiece","title":"海贼王","pages":1050,"kind":"comic"}'
curl -X POST http://127.0.0.1:18907/api/reader/progress -H "X-Kuake-Token: $TOKEN" \
     -H 'Content-Type: application/json' -d '{"book":"onepiece","page":42}'
kill %1
./target/debug/kuake-studio --port 18908 &        # 进程 2（重启）
curl -s http://127.0.0.1:18908/api/reader/shelf   # → 仍是 onepiece / 第 42 页
```

实测输出（2026-12-10）：

```
POST shelf: 204        POST progress: 204
POST 无令牌: 401       ← 安全门生效
进程 2: {"books":[{"id":"onepiece",…}],"progress":[{"book":"onepiece","page":42,…}]}
进程 2: /api/reader/prefetch?book=onepiece → {"pages":[42,43,44,45,46,47]}
```

三个挂载期踩到的坑：

1. **`merge` 要放在 `.with_state()` 之后**。链首 merge 会让 `Router::new()` 的状态类型被推断成
   `()`，后面的 `.route(..., get(api_boot))` 立即类型不匹配。
2. **合并进来的子 router 不继承外层 `.layer()`**。guard 必须给子 router 单独挂一份，
   否则 `/api/reader/*` 就是唯一绕过「回环 + 令牌」的入口。
3. 构造器里别把宿主 `state: Arc<AppState>` 和阅读器 `state: ReaderState` 同名——shadow 之后
   `from_fn_with_state(state, guard)` 传错类型，报的是看不懂的 `ReaderState: Clone` 未满足。

## 前端阅读器（`#moji`）

前端不是「后端调通后再说」的附属物：`frontend/src/components/views/moji-view.tsx` +
`frontend/src/lib/moji.ts` 就是这套 API 的第一个真实调用方。三个视图、两条链路：

| 视图 | 依赖 | 行为 |
| --- | --- | --- |
| 书架 | `GET /api/reader/shelf` + `GET /api/reader/cache`（每本一次） | 卡片显示「共 N 页 · 读到第 n 页」、进度条、缓存页数 |
| 阅读 | `POST /api/reader/progress` | 翻页先动 UI 再落盘，键盘 ← / → 同效；`跳到页` 回车直达 |
| 预取 | `GET /api/reader/prefetch` → 逐页 `POST /api/reader/cache` | 把「该缓存哪几页」交给后端算，平台层只负责写字节 |

浏览器实测（`ego-browser`，进程 `--port 18940`，库 `target/tmp/moji-smoke`）：

```
书架  → 海贼王 / 共 1050 页 · 读到第 42 页 / 缓存 0 / 1050 页
阅读  → 打开即第 42 页；按 ArrowRight → 第 43 页（UI 与落库同时到 43）
预取  → 本次预取页码：43, 44, 45, 46, 47, 48
直查库 → progress: onepiece|43|1796834761；cache_entries: 6 行 / 1,080,000 字节
重启进程 → 仍读到第 43 页、缓存 6 页
```

两条设计取舍：

1. **缓存接口两种粒度**：`/api/reader/cache` 不带 `book` 返回全库聚合（书架顶部额度条），
   带 `book` 返回单本明细（卡片的「缓存 n / m 页」）。书架页要整体额度、阅读页要单本页数，
   一个接口两种粒度，免得前端为了统计去遍历所有书。契约用 `cache_without_book_reports_whole_shelf` 钉住。
2. **预取时写的是占位字节**（`PLACEHOLDER_PAGE_BYTES = 180_000`）。真实页图像随 P4 的 CBZ 一起接，
   但**账本、额度、LRU 淘汰走的是真逻辑**——现在就把「缓存到底记在哪儿」跑通，比先做假页面更有价值。

文案全部走 `frontend/src/lib/i18n-dict.ts`（新增 33 行 `moji.*` / `nav.moji`），
漂移守卫测试会检查源码里每个静态 `t("…")` 都命中字典。

## 阅读器显示选项（双页 / 右翻 / 适应方式 / 点击分区）

四件事全在 `frontend/src/lib/reader-nav.ts` 里，配 14 条单测——因为它们是典型的
「差一」和「镜像」逻辑，写在组件里没人能验证：

| 函数 | 钉住的行为 |
| --- | --- |
| `spreadOf(page,total,double,dir)` | 双页按「一对」对齐，从偶数页进入也回到同一对；`rtl` 把较小页放视觉右侧；末页无配对就留空 |
| `nextPage` / `prevPage` | 单页步长 1、双页步长 2；从偶数页往回退落在**前一对的第一页**；两头不越界 |
| `hitZone(x,width,dir)` | 点左 1/3 是上一页（`rtl` 反过来）；中间区不翻，避免误触 |
| `keyToTurn(key,dir)` | `rtl` 时 → 是「上一页」，与纸漫一致 |

偏好按书存进 `localStorage`（`moji.view.<book>`）：日漫右翻、国漫左翻经常混着看，
一个全局开关会一直拧来拧去。读不到存储（隐私模式）就退回默认值，不影响打开。

## 书签

`bookmarks(book, page)` 是主键，`note` 最长 500 字（再长就该写成笔记文件）。三件事值得记：

- **幂等覆盖但保留 `created_at`**：再标同一页只是改备注，`created_at` 说的是「什么时候标的」，
  不是「最后一次改备注」。前端拿它排「最近标的」不会因为改个字就跳位。
- **删书要连带删内存里的书签**：库里是 `ON DELETE CASCADE`，但 `persist()` 的顺序是
  书架 → 账本 → 书签，书架那步把 `books` 行删掉后，内存里的书签再插回去就撞外键
  （`FOREIGN KEY constraint failed`）。所以 `delete_book` 处理器里必须先 `retain` 掉内存书签。
- **`user_version` 2 → 3**：`migrate()` 是「version < 当前版本就整段 `CREATE TABLE IF NOT EXISTS`」，
  老库升级时只补新表，不需要单独的迁移步骤。

阅读器里：工具条上的书签按钮切换**当前页**；页面下方的 `p.N` 条点一下跳页、点 ✕ 删除。

## 系列分组（按书名推导，不动 schema）

「第01卷、第02卷…」在书架里应该是一排卷而不是十几张互不相干的卡片。
分组**完全靠书名推导**（`frontend/src/lib/series.ts`，16 条单测），不加数据库字段：

- 现有库里已经有这些书名，加字段要迁移，收益与代价不匹配
- 推导错了好改：调 `series.ts` 就行，不必再迁一次库

代价是「同一系列写法不一致」会分成两组（`海贼王 第1卷` 与 `ONE PIECE 01`）。这可以接受——
总比猜错把两本书并成一本强。

| 函数 | 规则 |
| --- | --- |
| `parseNumber` | `7` / `07` / `十二` / `二十三` / `一百` 都能转；其他返回 `null` |
| `volumeOf` | 三种写法，按优先级：`第01卷｜第十二册｜第3话` → `Vol.3｜volume 12｜v2` → 分隔符 + 纯数字（`海贼王 03`、`Berserk_12`）。`1984` 这种标题本身是数字的**不算卷号** |
| `seriesKey` | 砍掉卷号尾巴得系列名；没有卷号、或砍完什么都不剩（书就叫 `第01卷`）返回 `null` → 自成一组 |
| `groupSeries` | 组内按卷号升序（2 在 10 前），组间按「最近在读」；`latest` 记录该系列读得最远那卷的页码与时间 |

界面「按系列」开关（`Layers` 图标）记住在 `localStorage["moji.groupSeries"]`——
这是「看书的习惯」，不是某本书的属性，所以全局一份而不是按书存。
组头显示「N 卷 · 读到 X 第 p 页 · 共 M 页」。

## 图书管理：扫描 / 批量导入 / 删除

书架不再只能「一本一本喂路径」。三条接口构成管理面：

| 能力 | 入口 | 说明 |
| --- | --- | --- |
| 扫目录 | `GET /api/reader/scan?dir=&depth=` | 递归找 `.cbz`/`.zip`，**每个都真打开一次数页数**；跳过隐藏目录、`__MACOSX`、打不开或没有图片的包 |
| 批量导入 | `POST /api/reader/import/batch {"paths": [...]}` | 逐条回执：一本坏包不影响其余；上限 200 本 |
| 书签 | `GET /api/reader/bookmarks?book=`、`POST /api/reader/bookmarks {book,page,note?}`、`DELETE /api/reader/bookmarks/{book}/{page}` | 同一页重复标是幂等覆盖（**保留最早的 created_at**）；页码越界 400、未知书 404；删书连带删书签 |
| 改名 | `PATCH /api/reader/book/{id} {"title": "..."}` | id 不动（进度与缓存都挂在 id 上）；改了名就按新名字重新归组 |
| 删除 | `DELETE /api/reader/book/{id}` | 书架 / 进度 / 缓存账本 / 缓存文件一起清，**源文件不动** |

两个刻意的决定：

1. **扫描时就解压目录、数出页数**。只读目录项最省事，但用户会在点「导入」的瞬间才发现
   那不是漫画包；多读一次 zip 中心目录（不解压图片）换「所见即所得」，值。
2. **改名而不是「删了重导」**。卷号写错是常事，重导会丢掉阅读进度与已缓存页；
   `PATCH` 只动 `title`，id 不变，顺带按新名字重新分组——修一个卷号不该付出读过的代价。
3. **打不开的包不列出来**。这条规则没变，但 `.cbr` 现在能读了，所以它和 `.cbz` 一起进列表；
   解不开的（加密 RAR、坏包）仍然在扫描阶段就跳过，而不是先列出来再报错。

前端对应 `frontend/src/components/views/moji-view.tsx` 的 `ScanPanel`：输入目录 → 扫描 →
勾选（**已在书架的默认不勾**，避免手滑重复导）→ 导入 → 自动重扫，刚导的那些变成「已在书架」。

书架本身还加了：按书名搜索（前端过滤，几百本规模不需要走后端）、三种排序（最近阅读 / 书名 /
页数）、封面（就是第 1 页，`loading="lazy"`，坏图自动退化成占位图标）、单本删除（带确认）。

## P4：CBZ 真页与 OPDS

后端不再只是「记账」：`library` feature 打开后能直接吃 CBZ（改了扩展名的 zip），
解出页序列、按需取字节，并把真页落到离线缓存里。

| 能力 | 入口 | 说明 |
| --- | --- | --- |
| 导入 | `POST /api/reader/import {"path": "..."}` | 扫容器里的图片条目，书名取文件名，页数即条目数，源路径写 `book_sources` |
| 取页 | `GET /api/reader/page?book=&page=` | 先查缓存文件（离线可读），未命中再从源包解压并**按真实字节**记账 |
| 目录 | `GET /opds` | Atom + OPDS 1.x，给 Moon+/KOReader 之类第三方阅读器当书源 |

三条设计要点：

1. **页序按文件名自然序**，不看 zip 条目顺序。打包工具常把顺序写在文件名里
   （`001.jpg`），条目顺序反而被打乱；`natural_key()` 用「数字段按数值比」实现，
   `2.jpg` 一定排在 `10.jpg` 前面。
2. **id 必须 ASCII，标题保留原文**。`kuake_protocol::Id` 只收 `[A-Za-z0-9_-]`，
   而中文书名几乎必然带汉字。规则：文件名全 ASCII 就做 slug（`One Piece Vol 1` → `one-piece-vol-1`），
   否则整体 FNV-1a 哈希兜底（`海贼王 第01卷` → `book-6c5b7adc`）。**只保留数字部分是错的**——
   `海贼王 第01卷` 与 `进击的巨人 第01卷` 会同时变成 `01`，两本书撞成一个 id。
3. **淘汰必须真的删**。`plan_evict()` 只算「该删谁」，`Cache::evict()` 才删账本；
   再加 `get_page` 里删缓存文件。只 plan 不 evict 的话额度会一直显示超额、账本无限增长。

浏览器实测（真 PNG 打包成 CBZ，`--port 18942`，库 `target/tmp/moji-e2e/home`）：

```
导入   → {"id":"book-6c5b7adc","title":"海贼王 第01卷","pages":3,"kind":"comic"}
取三页 → 200 image/png 6021 / 6021 / 6008 字节
缓存   → {"pages":3,"total":3,"offline":true,"used_bytes":18050}
落盘   → home/pages/book-6c5b7adc/00000{1,2,3}.png
前端   → <img naturalWidth=360>  ← 真页被浏览器解码并渲染，不是页码占位
重启   → 书架仍有这本书、缓存仍是 3/3（离线可读）
Electron 冒烟 → {"hasBridge":true,"reader":{"ok":true,"books":1,"progress":1}}
```

真页接通后前端也简化了：`<img src="/api/reader/page?book=..&page=..">`，解码交给浏览器；
`onError` 才回落成页码占位（没源文件的书仍然可读、可记进度）。预取从「写占位字节」改成
**真的 GET 每一页**——服务端解压一次就把真字节记进账本，比模拟更省事也更诚实。

## CBR（RAR）怎么读

`.cbr` 就是改了扩展名的 RAR。之前扫描直接跳过，因为「列出来只会让人点一次失望」。
现在接了 [`rar-reader`](https://crates.io/crates/rar-reader)：libarchive RAR 读端的
**纯 Rust 移植**，`#![forbid(unsafe_code)]`、不带 C 依赖，所以 Android 静态库也能编。
覆盖 RAR 1.5–4.x 与 RAR 5（stored / LZSS / PPMd / 常用 filter），多卷和自解压包也能认。

三条实现要点（`crates/moji-reader-core/src/library.rs`）：

1. **扩展名优先，文件头纠正**。`container()` 先看扩展名，再看前 4 字节：`Rar!` 是 RAR，
   `PK` 是 zip。两边不一致就按文件头走——把 `.cbr` 改名成 `.cbz`（或反过来）是常事，
   直接报「不是有效的 zip」对用户毫无用处。
2. **页序仍然按文件名自然序**。zip 和 RAR 走同一个 `sort_pages()`，所以
   `001.jpg` / `002.png` / `10.jpg` 在两个容器里顺序一致，不是条目顺序。
3. **加密包只识别不解密**。`rar-reader` 会返回明确的错误，这里原样带上去，
   让用户知道该去找无密码的包，而不是看到一个笼统的「解压失败」。

测试用**手工拼的 RAR 4 stored 包**（`make_cbr`）：环境里没有 rar 写入器
（7z 不支持 `-tRAR`，`unrar` 只读），但读端要测，所以按 RAR 1.5 格式自己写头——
`unrar t` 能验通，`rar-reader` 也能读出同样的条目。

## P5：P2P 换页（str0m / WebRTC DataChannel）

**不在服务器上转发一页字节**：两台机器各起一个本机 HTTP 服务，用 WebRTC DataChannel 直连，
对端要哪页就给哪页，收到的页直接进本机离线缓存 —— 之后断网也能翻。

| 能力 | 入口 | 说明 |
| --- | --- | --- |
| 生成邀请 | `POST /api/reader/swap/offer` | 返回一段 SDP（`{"type":"offer", ...}`），交给对端 |
| 接受邀请 | `POST /api/reader/swap/answer {"sdp":"..."}` | 吃 offer 回一段 answer，交回发起方 |
| 完成握手 | `POST /api/reader/swap/finish {"sdp":"..."}` | 发起方吃 answer，ICE/DTLS 开始跑 |
| 要一页 | `POST /api/reader/swap/want {"book","page"}` | 通道打开后才能发；对端收到就推页 |
| 状态/驱动 | `GET /api/reader/swap/state` | **每次轮询驱动一次 socket**，顺带处理对端请求与回包 |

三条设计要点：

1. **信令是手动的，故意的**。真要能互相 HTTP 调用，就不需要 P2P 了。两段 SDP 文本
   怎么过（复制粘贴 / `kuake://swap?d=` 深链 / 二维码）由外壳决定，后端只认字符串。
2. **轮询即驱动**。`str0m` 是纯状态机，没有自己的线程：`poll_output()` 给出 `Transmit`
   就发 UDP，`Timeout` 就记下下次调度时间，`Event` 就翻译成 `P2pEvent`。前端本来就在轮询
   缓存与进度，多这一个 `/swap/state` 不用额外线程，也不用 `Send + 'static` 的鬼门关。
3. **页 = 一段页头 + N 个二进制帧**。`SwapMsg::Page { book, page, mime, title, pages }`
   走 Text，随后按 32 KiB 切片走 Binary；接收端 `FrameAssembler` 拿页头记住「这堆字节属于谁」，
   拼完落盘 `pages/<book>/00000N.png` 并写进缓存账本。页头带 `title/pages` 是为了让从没导入过
   这本书的对端在收到第一页时就能自动建一条书架记录 —— 否则 `get_page` 拿不到总页数，直接 404。

只走 host 候选（`127.0.0.1` / 局域网地址），没有 STUN/TURN：同机、同网段、内网穿透场景够用；
跨 NAT 需要中继，那是另一件事（`AGENTS.md` 的 P6 候选）。

两进程实测（`19045`/`18946` 两台真进程，各用自己的库目录，CBZ 只导入 A 端）：

```
A 导入        → {"id":"book-6c5b7adc","pages":3}
offer/answer  → 645 / 647 字符
通道就绪      → True True
B Want=2      → {'sent': True}
A served: 3   → A log: 已发送 book-6c5b7adc 第 2 页（6021 字节）
B inbox       → [{page:1,6021},{page:2,6021},{page:3,6008}]
B 书架自动出现 → 海贼王 第01卷 / 3 页
B 缓存        → {"pages":3,"total":3,"offline":true,"used_bytes":18050}
B 本机取 page3 → 200 image/png 6008（与源页 sha256 一致）
```

## Android：同一份核心，真机/模拟器实测

`android/` 是独立 workspace 的 `cdylib`（JNI），依赖 `kuake-studio` 的 `desktop + p2p` 特性 ——
也就是说 **Android 版跑的就是桌面那份 axum 服务**，前端 dist 从 assets 解出来，WebView 指到
`http://127.0.0.1:8787`。书架、取页、OPDS、P2P 换页因此不用另写一遍。

实测（NDK 28.2 / `Medium_Phone_API_37.0` x86_64 模拟器，Android 17）：

```
交叉编译 → target/{aarch64,x86_64}-linux-android/release/libkuake_studio_jni.so（7.8M / 8.8M）
.so 字符串 → /api/reader/{shelf,page,import,prefetch,cache,swap/offer,swap/answer,swap/finish,swap/want,swap/state} 全在
APK      → pkg/kuake-studio-0.5.20-android.apk 17.2MB，v2+v3 签名，arm64-v8a + x86_64 双 ABI
安装启动 → adb install -r → am start → /api/boot 返回 {"backend":"native","version":"0.5.20"}
导入 CBZ → {"id":"onepiece","title":"onepiece","pages":3}（推到 …/Android/data/<pkg>/files/Download/ 下）
取页     → 200 image/png 6021 字节；cache 1/3 → offline 标记随页数走
P2P      → POST /api/reader/swap/offer 在设备上直接给出 str0m SDP（o=str0m-0.26.0 …）
界面     → 漫画书架 + 缓存 5.9 KB + P2P 换页面板（`.inspect/android-moji.png`）
```

两条移动端差异（桌面端没有）：

1. **外链必须交给系统浏览器**。`WebViewClient.shouldOverrideUrlLoading` 里除 `127.0.0.1/localhost`
   之外的 URL 一律 `ACTION_VIEW`：欢迎弹窗里有微信二维码与作者主页，点一下会把应用界面顶成网页
   （实测点了二维码直接进了 weixin.qq.com，返回键已经回不到书架）。
2. **导入路径只能落在应用自己的外部目录**。`/sdcard/Download/` 会被 scoped storage 挡掉
   （`Permission denied (os error 13)`），`/sdcard/Android/data/<pkg>/files/` 才是本进程可读可写的落点。

## 接口契约：OpenAPI 3.1（`openapi` feature）

路由之前只有手写文档，前端照 wiki 猜字段。现在契约由 Rust 类型派生：

```
GET /openapi.json          # 3.1，13 条路径 / 22 个 schema，字段带类型与注释
```

链路是单向的，任何一环漂移都会被门禁拦住：

```
Rust handler + #[utoipa::path] ──derive──▶ specs/openapi.json ──openapi-typescript──▶ frontend/src/lib/reader-api.types.ts
                                    ↑ 快照必须与代码一致                     ↑ 生成物必须与快照一致
```

```bash
# 改完后端：重新导出快照（CI 会 diff 它，过期就红）
cargo run -q -p moji-reader-core --features openapi --example dump_openapi > specs/openapi.json
# 改完后端或快照：重新生成前端类型
cd frontend && bun run api:types    # = bunx openapi-typescript ../specs/openapi.json -o src/lib/reader-api.types.ts
```

`frontend/src/lib/moji.ts` 不再手写接口：`Book` / `CacheBody` / `SwapStateView` 等全部是
`components["schemas"][...]` 的别名，后端加字段前端立刻看见。

`openapi` 是**编译期**开关（`openapi = ["http", "sqlite", "p2p", "dep:utoipa", "kuake-protocol/openapi"]`）：

- 桌面二进制默认带（`GET /openapi.json` 可用）；
- `--no-default-features --lib`（Android/iOS/OHOS 静态库）不编 utoipa，体积零增长；
- 契约里 `Id` 出现在 schema 上，是 `kuake-protocol` 的 `openapi` feature 把它导出的 newtype。

## 跨 NAT：STUN 拿 srflx 候选，TURN 兜底中继（`swap.stun_servers` / `swap.turn_servers` / `swap.bind`）

P5 之前只有 host candidate —— 两端在同一个 NAT 后面才能连上。家宽/移动网下这等于不可用。
现在补了最小一步：**问 STUN 要公网地址，登记成 srflx 候选**。

```
moji.toml
[swap]
bind = "127.0.0.1:0"                                        # 跨机换页改成 "0.0.0.0:0"
stun_servers = ["stun.l.google.com:19302"]                  # 留空 = 只发 host 候选
turn_servers = ["turn:turn.example.com:3478?user=me&pass=SECRET"]  # 对称 NAT 的唯一出路
```

实现要点（`crates/moji-reader-core/src/stun.rs` + `p2p.rs::gather_reflexive`）：

- **同一个 socket** 发 Binding Request：换 socket 拿到的公网端口是另一个，候选就废了。
- 只认 `XOR-MAPPED-ADDRESS`（旧 `MAPPED-ADDRESS` 兜底），校验 magic cookie 与事务 id（迟到包直接丢）。
- 绑定 `0.0.0.0` 时**不能**把 `0.0.0.0` 当候选（对端无法回连）：换成「默认路由出口 IP」
  （`connect` 一个公网地址让内核选接口，不发包）。
- 默认 `bind = 127.0.0.1:0`：换页端口一旦开到外网网卡，同局域网谁都能往里发包，
  所以「跨机」必须显式改配置，不默认敞开。
- 拿不到公网地址**不致命**：`log_reflexive` 在 `GET /api/reader/swap/state` 的 `log` 里写
  「STUN 没拿到公网地址（只发 host 候选，跨网会连不上）」，会话照常能起。

实测（本机假 STUN 服务器，`p2p::tests::stun_gathering_puts_srflx_candidate_in_offer`）：
gather 回来的地址进 `reflexive_addrs()`，且生成的 offer SDP 里出现 `a=candidate:… typ srflx`；
拿不到时 offer 只有 `typ host`，不 panic、不阻塞。

## TURN 中继（`swap.turn_servers`）

STUN 只在两端 NAT 都「好说话」时管用。对称 NAT / 企业防火墙下唯一的路是中继：

```
[swap]
turn_servers = ["turn:turn.example.com:3478?user=me&pass=SECRET"]
```

实现要点（`crates/moji-reader-core/src/turn.rs` + `p2p.rs`）：

- `TurnServer::parse` 只做**语法**解析，DNS 推迟到真正分配时——配置里写一个当前解析不了的
  域名不该让服务起不来（`ReaderConfig::validate` 同理，只查格式）。
- `Peer::allocate_relay` 走完整 Long-Term Credential 流程：401 + REALM/NONCE → 带
  MESSAGE-INTEGRITY 重发 → 拿 `XOR-RELAYED-ADDRESS`，再 `Candidate::relayed(...)` 登记。
  租约到期前 `refresh` 续。
- 收发路径：**只有对端地址等于中继候选时才装 ChannelData**。直连路径照旧走裸包，
  不然每帧都多一次 channel 绑定判断。首次往中继发东西时才绑 channel——绑定要一个往返，
  没流量时不必付这个钱。
- 入包侧：`source == TURN 服务器地址` 且是本客户端帧（前 2 字节在 channel 段，或
  magic cookie 对得上）才拆包，其余当普通 STUN/裸包放行。
- 分配失败**会显式写进** `GET /api/reader/swap/state` 的 `log`
  （`TURN 分配失败（host:port）：…`），不像 STUN 那样静默——因为这就是唯一的路，
  用户得知道为什么连不上。
- 多台 TURN 按配置顺序试，第一台成功即停。

实测（`p2p::tests::allocate_relay_registers_candidate_and_is_optional`、
`turn::tests::allocates_and_relays_through_fake_server`）：假 TURN 服务器上完成分配 +
channel 绑定 + ChannelData 回环，`relayed_addr()` 有值、offer 里出现 `typ relay`；
指向无人监听的端口时返回 Err 且会话不受影响（`relayed_addr()` 仍为 None）。

**仍未做的**：中继带宽配额、`XOR-PEER-ADDRESS` 白名单以外的权限刷新策略
（现在靠 `refresh` 顺带续 permission）。

## 多对端（`swap.max_peers`）

`max_peers` 从第一天就在配置里，但此前只被状态机用来挡「房间满」，实际永远只有
一条连接——**配置在说谎**。现在 `SwapRuntime.peers: Vec<SwapPeer>`，每个对端一份
`Peer` + 一份 `FrameAssembler`。

```toml
[swap]
max_peers = 4              # 1..=64，超了 swap/offer 与 swap/answer 报 RoomFull
```

三个必须按对端分开的东西：

| 东西 | 不分开会怎样 |
| --- | --- |
| `FrameAssembler` | 两个对端各发半页时，后到的 `Page` 头覆盖前一个的 target，收完整页就落到错的书/页号上。**这类 bug 单对端永远测不到** |
| 排队队列 | `deferred` 的元素是 `(对端 id, 书, 页)`：限速挡下的是「谁要的那一页」，只记书/页会导致解禁后发给错的连接 |
| 日志 | 每行带 `[对端 id]` 前缀。多对端时「谁发来的」是排障第一问 |

`swap/finish` 挑的是 `peers.last_mut()`（刚发出 offer 的那个），不能用「优先已连上的」
策略——握手完成前没有任何对端是 connected，那样会挑到上一个已经连好的会话。

## 导入路径不再写死（`GET /api/reader/env`）

界面上「CBZ 路径，例如 `/home/me/漫画/海贼王 第01卷.cbz`」这句在 Android 上是错的：
沙箱里根本看不到 `/home`。现在启动时取一次真实环境：

```
GET /api/reader/env
{"platform":"android","home":"/storage/emulated/0/Android/data/dev.lilyco.kuakestudio/files",
 "import_example":"/storage/emulated/0/Android/data/dev.lilyco.kuakestudio/files/onepiece.cbz"}
```

- `platform` 取 `std::env::consts::OS`（`linux`/`windows`/`macos`/`android`/`ios`/`ohos`）。
- `home` 就是库目录（书架库、页缓存、CBZ 相对它解析），没配时为空串。
- 前端拿到后把输入框的 placeholder 换成 `CBZ：<import_example>`；接口失败就退回 i18n 文案，
  不为一个提示语阻塞界面。
- 桌面端实测：`/home/lilyco/code/kuake-studio/target/tmp/moji-e2e/home/onepiece.cbz`。
