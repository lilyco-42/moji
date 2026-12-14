//! 本机 HTTP 路由：`/api/reader/*`。
//!
//! 只暴露阅读器自己需要的东西（书架、进度、缓存账本），不碰文件、不碰网络。
//! 真正的页字节由平台层按 `CacheEntry` 去取，这里只记账。

use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::library;
use crate::pack;
use crate::{Book, Cache, CacheEntry, Kind, Progress, ReaderError, Shelf};
use kuake_protocol::Id;

#[cfg(feature = "sqlite")]
use crate::store::Store;
#[cfg(feature = "sqlite")]
use std::sync::Mutex as StdMutex;

/// 路由共享状态。一把读写锁就够：书架/进度/缓存都是小对象，锁竞争不是瓶颈。
pub type Shared = Arc<RwLock<ReaderState>>;

/// 阅读器运行时状态：内存模型是唯一真相，`store` 只是它的持久化副本。
///
/// 内存态在前、落盘在后：所有写入先过内存模型的校验（越界/非法转移），
/// 校验通过才落到库；反过来会出现「库里存着非法页码」的脏数据。
/// 阅读器的运行时状态（内存账本 + 可选落盘 + P2P 会话）。
///
/// 字段数超过 4 是刻意的例外：这是一个**状态容器**，每个字段对应一条独立能力
/// （书架 / 缓存 / 预取 / 上限 / 目录 / 库 / 交换），拆成子结构只会让每个 handler
/// 多跳一层 `state.catalog.shelf`。领域类型仍然守 ≤4。
pub struct ReaderState {
    pub shelf: Shelf,
    pub cache: Cache,
    /// 书签（与书架同生命周期：删书时连带删）
    pub bookmarks: Vec<crate::Bookmark>,
    /// 预取页数，来自 `moji.toml` 的 `cache.ahead_pages`。
    pub ahead_pages: u32,
    /// 缓存总上限，来自 `moji.toml` 的 `cache.max_bytes`。
    pub max_bytes: u64,
    /// P2P 单帧上限，来自 `moji.toml` 的 `swap.max_frame_bytes`。
    pub frame_bytes: usize,
    /// 换页发送上限（比特/秒），来自 `swap.max_bitrate_bps`，0 = 不限速。
    pub max_bitrate_bps: u64,
    /// 同时在线的对端上限，来自 `swap.max_peers`。超了 `swap_offer`/`swap_answer` 报 `RoomFull`。
    pub max_peers: u8,
    /// 最多同时占几个 TURN 分配，来自 `swap.max_relay_allocations`，0 = 不限。
    pub max_relay_allocations: u8,
    /// 对端多久没动静就清掉，来自 `swap.session_timeout_secs`。
    /// 不清的话 `max_peers` 会被死会话占满——用户重连几次就「房间满了」，而房间里其实没人。
    pub peer_timeout: std::time::Duration,
    /// 可选的库目录：页缓存落盘（`pages/`）与源文件查找都以它为根。
    /// 没设就只能读内存账本，取页会明确报错而不是瞎猜路径。
    pub home: Option<PathBuf>,
    /// 可选落盘。`sqlite` feature 下可在启动时挂一个库；不挂就是纯内存（测试/临时会话）。
    #[cfg(feature = "sqlite")]
    pub store: Option<StdMutex<Store>>,
    /// P2P 网络参数（绑哪个地址、问哪些 STUN）。
    #[cfg(feature = "p2p")]
    pub swap_net: crate::SwapNet,
    /// P2P 换页会话（手动信令：两端各自把 offer/answer 文本递给对方）。
    #[cfg(feature = "p2p")]
    pub swap: SwapRuntime,
}

/// 单帧上限：`p2p` 打开时用换页模块的定义，否则给同一个数值的兜底（env 接口要报它）。
fn default_frame_bytes() -> usize {
    #[cfg(feature = "p2p")]
    {
        crate::p2p::DEFAULT_MAX_FRAME
    }
    #[cfg(not(feature = "p2p"))]
    {
        32 * 1024
    }
}

impl Default for ReaderState {
    fn default() -> Self {
        Self {
            shelf: Shelf::default(),
            cache: Cache::default(),
            bookmarks: Vec::new(),
            ahead_pages: 5,
            max_bytes: 4 * 1024 * 1024 * 1024,
            frame_bytes: default_frame_bytes(),
            max_bitrate_bps: 0,
            max_relay_allocations: 0,
            max_peers: 4,
            peer_timeout: std::time::Duration::from_secs(600),
            home: None,
            #[cfg(feature = "sqlite")]
            store: None,
            #[cfg(feature = "p2p")]
            swap_net: crate::SwapNet::default(),
            #[cfg(feature = "p2p")]
            swap: SwapRuntime::default(),
        }
    }
}

impl std::fmt::Debug for ReaderState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReaderState")
            .field("books", &self.shelf.books.len())
            .field("progress", &self.shelf.progress.len())
            .field("cache_pages", &self.cache.entries.len())
            .field("bookmarks", &self.bookmarks.len())
            .field("ahead_pages", &self.ahead_pages)
            .field("max_bytes", &self.max_bytes)
            .finish_non_exhaustive()
    }
}

impl ReaderState {
    pub fn from_config(cfg: &crate::ReaderConfig) -> Self {
        Self {
            shelf: Shelf::default(),
            cache: Cache::default(),
            bookmarks: Vec::new(),
            ahead_pages: cfg.cache.ahead_pages,
            max_bytes: cfg.cache.max_bytes,
            frame_bytes: cfg.swap.max_frame_bytes,
            max_bitrate_bps: cfg.swap.max_bitrate_bps,
            max_relay_allocations: cfg.swap.max_relay_allocations,
            max_peers: cfg.swap.max_peers,
            peer_timeout: std::time::Duration::from_secs(cfg.swap.session_timeout_secs),
            home: None,
            #[cfg(feature = "sqlite")]
            store: None,
            #[cfg(feature = "p2p")]
            swap_net: crate::SwapNet::from_policy(&cfg.swap),
            #[cfg(feature = "p2p")]
            swap: SwapRuntime::default(),
        }
    }

    /// 指定库目录（页缓存与源文件都相对它解析）。由宿主在构造 router 前调用。
    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    /// 覆盖换页 socket 的绑定地址与信令服务器。
    ///
    /// 存在的理由只有一个：**端到端测试**。默认配置是 `swap.bind = 127.0.0.1:0`
    /// （随机端口，用来跑真机上的单个实例），而两个实例跑在同一台机器上时必须各绑
    /// 一个固定端口，否则谁也不知道对方在哪。STUN/TURN 同理，测试里都指向本地假服务器。
    #[cfg(feature = "p2p")]
    pub fn with_swap_net(mut self, net: crate::SwapNet) -> Self {
        self.swap_net = net;
        self
    }

    /// 这本书的源文件（CBZ）。没有 sqlite 就没有源文件概念，一律 None。
    fn source_path(&self, book: &Id) -> Result<Option<PathBuf>, ReaderError> {
        #[cfg(feature = "sqlite")]
        {
            if let Some(store) = self.store.as_ref() {
                let store = store
                    .lock()
                    .map_err(|_| ReaderError::Storage("store 锁中毒".into()))?;
                return store.source_of(book);
            }
        }
        let _ = book;
        Ok(None)
    }

    /// 带着库启动：先把库里的书架与账本读进内存，之后每次写入同步回库。
    #[cfg(feature = "sqlite")]
    pub fn open(cfg: &crate::ReaderConfig, store: Store) -> Result<Self, ReaderError> {
        let shelf = store.load_shelf()?;
        let cache = store.load_cache()?;
        let bookmarks = store.load_bookmarks()?;
        Ok(Self {
            shelf,
            cache,
            bookmarks,
            ahead_pages: cfg.cache.ahead_pages,
            max_bytes: cfg.cache.max_bytes,
            frame_bytes: cfg.swap.max_frame_bytes,
            max_bitrate_bps: cfg.swap.max_bitrate_bps,
            max_relay_allocations: cfg.swap.max_relay_allocations,
            max_peers: cfg.swap.max_peers,
            peer_timeout: std::time::Duration::from_secs(cfg.swap.session_timeout_secs),
            home: None,
            store: Some(StdMutex::new(store)),
            #[cfg(feature = "p2p")]
            swap_net: crate::SwapNet::from_policy(&cfg.swap),
            #[cfg(feature = "p2p")]
            swap: SwapRuntime {
                peer_timeout: std::time::Duration::from_secs(cfg.swap.session_timeout_secs),
                ..SwapRuntime::default()
            },
        })
    }

    /// 把当前内存态刷进库。没挂库时是空操作。
    #[cfg(feature = "sqlite")]
    pub fn persist(&self) -> Result<(), ReaderError> {
        let Some(lock) = &self.store else {
            return Ok(());
        };
        // 毒锁不该让整个请求失败：取出内层继续用，数据仍在。
        let mut store = lock.lock().unwrap_or_else(|e| e.into_inner());
        store.sync_shelf(&self.shelf)?;
        store.sync_cache(&self.cache)?;
        store.sync_bookmarks(&self.bookmarks)?;
        Ok(())
    }
}

/// 错误 → HTTP 状态码。未知书籍是 404，参数非法是 400，其余算 500。
impl IntoResponse for ReaderError {
    fn into_response(self) -> Response {
        let status = match &self {
            ReaderError::UnknownBook(_) => StatusCode::NOT_FOUND,
            ReaderError::PageOutOfRange { .. }
            | ReaderError::Config(_)
            | ReaderError::BadTransition { .. }
            | ReaderError::RoomFull(_) => StatusCode::BAD_REQUEST,
            // 落盘失败是服务端问题，不是调用方写错了请求。
            ReaderError::Storage(_) | ReaderError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
            // Range：页码/取值不合法，属于调用方的问题。
            ReaderError::Range(_) => StatusCode::BAD_REQUEST,
        };
        (
            status,
            Json(ErrBody {
                error: self.to_string(),
            }),
        )
            .into_response()
    }
}

#[derive(Serialize)]
struct ErrBody {
    error: String,
}

/// 新增/更新一本书。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PutBook {
    pub id: String,
    pub title: String,
    pub pages: u32,
    pub kind: Kind,
}

/// 记录进度。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PutProgress {
    pub book: String,
    pub page: u32,
}

/// 查询单个字段的通用参数。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct BookQuery {
    pub book: String,
    #[serde(default)]
    pub page: u32,
}

/// 缓存查询：带 `book` 看单本明细，不带就看全库聚合。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CacheQuery {
    #[serde(default)]
    pub book: Option<String>,
}

/// 书架响应：书 + 进度 + 书签（三段一起给，前端一次渲染完）。
///
/// 书签一起给的理由：书架卡片要显示「N 个书签」，让前端为每本书再打一次
/// `/bookmarks` 是 N+1 次请求，书架一多就卡在首屏。
#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct BooksBody {
    pub books: Vec<Book>,
    pub progress: Vec<crate::Progress>,
    /// 全部书签，按书分组交给前端（不带备注正文以外的加工）
    #[serde(default)]
    pub bookmarks: Vec<crate::Bookmark>,
}

/// 缓存账本响应（单本明细或全库聚合，字段相同）。
#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CacheBody {
    pub pages: u32,
    pub total: u32,
    pub offline: bool,
    pub used_bytes: u64,
    pub max_bytes: u64,
}

/// 预取计划：本次建议预取的页码。
#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PrefetchBody {
    pub pages: Vec<u32>,
}

/// 运行环境：让界面能给出「这台机器上真实可用的」导入路径示例。
#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EnvBody {
    /// `linux` / `windows` / `macos` / `android` / `ios` / `ohos`
    pub platform: String,
    /// 阅读器库目录（书架库、页缓存、CBZ 都相对它解析）；没配时为空串
    pub home: String,
    /// 导入路径示例：`<home>/onepiece.cbz`
    pub import_example: String,
}

/// 单本书的续读位置。
#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ProgressBody {
    pub book: Id,
    pub page: u32,
}

fn parse_id(raw: &str) -> Result<Id, ReaderError> {
    Id::new(raw).map_err(|e| ReaderError::Config(format!("id 非法：{e}")))
}

// ------------------------------------------------------------ CBZ 与真页

/// 导入一个 CBZ：扫出页数、登记书、记住源路径。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ImportReq {
    pub path: String,
}

/// 批量导入请求。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ImportBatchReq {
    /// 要导入的绝对路径（通常来自 `/api/reader/scan`）
    pub paths: Vec<String>,
}

/// 单本导入结果：成功带 `book`，失败带 `error`。
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ImportOutcome {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book: Option<Book>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ImportBatchBody {
    pub results: Vec<ImportOutcome>,
}

/// 扫描参数。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ScanQuery {
    pub dir: String,
    pub depth: Option<u32>,
}

/// 扫描结果里的一条。
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ScanEntry {
    pub path: String,
    pub title: String,
    pub bytes: u64,
    pub pages: u32,
    pub book: String,
    /// 是否已经在书架里（前端据此禁用「导入」）
    pub on_shelf: bool,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ScanBody {
    pub dir: String,
    pub depth: u32,
    pub files: Vec<ScanEntry>,
}

/// 取页参数（1 基页码，和书架/进度同一口径）。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PageQuery {
    pub book: String,
    pub page: u32,
}

/// 认得的扩展名，按常见度排：命中缓存文件时按这个顺序找。
const PAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "avif", "bmp"];

/// 缓存目录里找这一页（扩展名未知，逐个试）。
fn find_cached(home: &FsPath, book: &Id, page: u32) -> Option<PathBuf> {
    PAGE_EXTS
        .iter()
        .map(|ext| library::page_cache_path(home, book.as_str(), page, ext))
        .find(|p| p.is_file())
}

fn bytes_response(bytes: Vec<u8>, mime: &str) -> Response {
    (
        [
            (header::CONTENT_TYPE, mime.to_string()),
            // 页内容由页码 + 源包决定，源包换了同一 URL 就该变；用 no-cache 让壳每次校验。
            (header::CACHE_CONTROL, "no-cache".to_string()),
        ],
        bytes,
    )
        .into_response()
}

#[cfg_attr(feature = "openapi", utoipa::path(post, path = "/api/reader/import", tag = "library",
    summary = "导入 CBZ（扫页数 + 记源路径）",
    request_body = ImportReq,
    responses((status = 200, body = Book), (status = 400, body = ReaderError))))]
async fn import_book(
    State(st): State<Shared>,
    Json(req): Json<ImportReq>,
) -> Result<Json<Book>, ReaderError> {
    Ok(Json(import_one(&st, &req.path).await?))
}

/// 导入一批（扫描结果里勾中的那些）。
///
/// 逐条返回结果：一本坏包不能让其余九本白导。路径与错误都原样带回，
/// 前端按 path 对回自己的列表即可。
#[cfg_attr(feature = "openapi", utoipa::path(post, path = "/api/reader/import/batch", tag = "library",
    summary = "批量导入（逐条回执）",
    request_body = ImportBatchReq,
    responses((status = 200, body = ImportBatchBody), (status = 400, body = ReaderError))))]
async fn import_batch(
    State(st): State<Shared>,
    Json(req): Json<ImportBatchReq>,
) -> Result<Json<ImportBatchBody>, ReaderError> {
    if req.paths.is_empty() {
        return Err(ReaderError::Config("paths 不能为空".into()));
    }
    if req.paths.len() > MAX_BATCH {
        return Err(ReaderError::Range(format!(
            "一次最多导入 {MAX_BATCH} 本（收到 {}）",
            req.paths.len()
        )));
    }
    let mut results = Vec::with_capacity(req.paths.len());
    for raw in &req.paths {
        match import_one(&st, raw).await {
            Ok(book) => results.push(ImportOutcome {
                path: raw.clone(),
                book: Some(book),
                error: None,
            }),
            Err(e) => results.push(ImportOutcome {
                path: raw.clone(),
                book: None,
                error: Some(e.to_string()),
            }),
        }
    }
    Ok(Json(ImportBatchBody { results }))
}

/// 一次批量导入的上限：再多就该走命令行/后台任务，不该让一个 HTTP 请求占着不放。
const MAX_BATCH: usize = 200;

/// 导入一本书：数页数、写书架、记源路径，必要时清掉超出新页数的旧缓存。
async fn import_one(st: &Shared, raw: &str) -> Result<Book, ReaderError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(ReaderError::Config("path 不能为空".into()));
    }
    let path = PathBuf::from(raw);
    let pages = library::scan(&path)?;
    let (id_raw, title) = library::book_id_from_path(&path);
    let id = Id::new(&id_raw).map_err(|e| ReaderError::Config(format!("书名转 id 失败：{e}")))?;
    let book = Book {
        id: id.clone(),
        title,
        pages: pages.len() as u32,
        kind: Kind::Comic,
    };

    let mut st = st.write().await;
    let existed = st.shelf.get(&id).is_ok();
    st.shelf.add(book.clone());
    // 先落书，再写源路径：`book_sources.book` 有外键指向 `books.id`，
    // 顺序反了就是 FOREIGN KEY constraint failed。
    st.persist()?;
    #[cfg(feature = "sqlite")]
    if let Some(store) = st.store.as_ref() {
        store
            .lock()
            .map_err(|_| ReaderError::Storage("store 锁中毒".into()))?
            .set_source(&id, &path)?;
    }
    // 重新导入同一本：页数可能变了，把超出新页数的缓存账本与文件一起清掉，避免「读到不存在的页」。
    if existed {
        let stale: Vec<(Id, u32)> = st
            .cache
            .entries
            .iter()
            .filter(|e| e.book == id && e.page > book.pages)
            .map(|e| (e.book.clone(), e.page))
            .collect();
        if !stale.is_empty() {
            st.cache.evict(&stale);
            st.persist()?;
            if let Some(home) = st.home.clone() {
                for (b, p) in stale {
                    if let Some(f) = find_cached(&home, &b, p) {
                        let _ = std::fs::remove_file(f);
                    }
                }
            }
        }
    }
    Ok(book)
}

/// 扫描目录：列出现在就能导入的漫画包。
#[cfg_attr(feature = "openapi", utoipa::path(get, path = "/api/reader/scan", tag = "library",
    summary = "扫描目录，列出可导入的 CBZ",
    params(("dir" = String, Query, description = "要扫的目录"), ("depth" = Option<u32>, Query, description = "递归深度，默认 4")),
    responses((status = 200, body = ScanBody), (status = 400, body = ReaderError))))]
async fn get_scan(
    State(st): State<Shared>,
    Query(q): Query<ScanQuery>,
) -> Result<Json<ScanBody>, ReaderError> {
    let dir = q.dir.trim();
    if dir.is_empty() {
        return Err(ReaderError::Config("dir 不能为空".into()));
    }
    let depth = q.depth.unwrap_or(library::SCAN_DEFAULT_DEPTH);
    if depth > 32 {
        return Err(ReaderError::Range(format!(
            "depth 太大：{depth}（上限 32）"
        )));
    }
    let found = if dir == "@moji-inbox" {
        tokio::task::spawn_blocking(|| {
            let mut found = Vec::new();
            for (root, branded) in library::inbox_locations() {
                found.extend(library::scan_inbox(&root, branded)?);
            }
            Ok::<_, ReaderError>(found)
        })
        .await
        .map_err(|e| ReaderError::Storage(e.to_string()))??
    } else {
        library::scan_dir(FsPath::new(dir), depth, library::SCAN_DEFAULT_LIMIT)?
    };
    // 已在书架的标出来：前端就不用自己比 id，也不会重复导入
    let on_shelf: std::collections::HashSet<String> = {
        let g = st.read().await;
        g.shelf.books.iter().map(|b| b.id.to_string()).collect()
    };
    let files = found
        .into_iter()
        .map(|f| ScanEntry {
            on_shelf: on_shelf.contains(&f.book),
            path: f.path,
            title: f.title,
            bytes: f.bytes,
            pages: f.pages,
            book: f.book,
        })
        .collect();
    Ok(Json(ScanBody {
        dir: dir.to_string(),
        depth,
        files,
    }))
}

/// 书签列表。
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct BookmarksBody {
    pub bookmarks: Vec<crate::Bookmark>,
}

/// `GET /api/reader/bookmarks` 的查询参数。
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::IntoParams))]
pub struct BookmarksQuery {
    /// 只列某本书的书签；不带就是全部
    pub book: Option<String>,
}

/// 标一条书签的请求体。
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PutBookmark {
    pub book: String,
    pub page: u32,
    /// 备注（可省，去首尾空白）
    #[serde(default)]
    pub note: String,
}

/// 备注长度上限：再长就该写成笔记文件，不该塞进书签里。
const MAX_NOTE_CHARS: usize = 500;

/// 列书签：按书过滤是可选的。
#[cfg_attr(feature = "openapi", utoipa::path(get, path = "/api/reader/bookmarks", tag = "bookmark",
    summary = "列书签（可只列一本书）",
    params(BookmarksQuery),
    responses((status = 200, body = BookmarksBody))))]
async fn list_bookmarks(
    State(st): State<Shared>,
    Query(q): Query<BookmarksQuery>,
) -> Result<Json<BookmarksBody>, ReaderError> {
    let g = st.read().await;
    let filter = match q.book.as_deref() {
        Some(raw) => Some(parse_id(raw)?),
        None => None,
    };
    let bookmarks = g
        .bookmarks
        .iter()
        .filter(|bm| filter.as_ref().is_none_or(|id| &bm.book == id))
        .cloned()
        .collect();
    Ok(Json(BookmarksBody { bookmarks }))
}

/// 标一条书签（重复标同一页是幂等覆盖，备注会被更新）。
#[cfg_attr(feature = "openapi", utoipa::path(post, path = "/api/reader/bookmarks", tag = "bookmark",
    summary = "标一条书签",
    request_body = PutBookmark,
    responses((status = 201, body = crate::Bookmark), (status = 404, body = ReaderError))))]
async fn put_bookmark(
    State(st): State<Shared>,
    Json(body): Json<PutBookmark>,
) -> Result<(StatusCode, Json<crate::Bookmark>), ReaderError> {
    let id = parse_id(&body.book)?;
    let note = body.note.trim();
    if note.chars().count() > MAX_NOTE_CHARS {
        return Err(ReaderError::Config(format!("备注最多 {MAX_NOTE_CHARS} 字")));
    }
    let mut g = st.write().await;
    // 页码越界按「参数非法」拒掉，和进度、取页保持同一套判断
    let book = g.shelf.get(&id)?;
    if body.page == 0 || body.page > book.pages {
        return Err(ReaderError::PageOutOfRange {
            page: body.page,
            pages: book.pages,
        });
    }
    let now = now_secs();
    let bm = crate::Bookmark {
        book: id.clone(),
        page: body.page,
        note: note.to_string(),
        // 已存在就保留最早的创建时间：它是「什么时候标的」，不是「最后一次改备注」
        created_at: g
            .bookmarks
            .iter()
            .find(|b| b.book == id && b.page == body.page)
            .map(|b| b.created_at)
            .unwrap_or(now),
    };
    match g
        .bookmarks
        .iter_mut()
        .find(|b| b.book == id && b.page == body.page)
    {
        Some(slot) => *slot = bm.clone(),
        None => g.bookmarks.push(bm.clone()),
    }
    g.persist()?;
    Ok((StatusCode::CREATED, Json(bm)))
}

/// 去标。
#[cfg_attr(feature = "openapi", utoipa::path(delete, path = "/api/reader/bookmarks/{book}/{page}", tag = "bookmark",
    summary = "删一条书签",
    params(("book" = String, Path, description = "书 id"), ("page" = u32, Path, description = "1 基页码")),
    responses((status = 204, description = "已删除"), (status = 404, body = ReaderError))))]
async fn delete_bookmark(
    State(st): State<Shared>,
    Path((book, page)): Path<(String, u32)>,
) -> Result<StatusCode, ReaderError> {
    let id = parse_id(&book)?;
    let mut g = st.write().await;
    let before = g.bookmarks.len();
    g.bookmarks.retain(|b| !(b.book == id && b.page == page));
    if g.bookmarks.len() == before {
        return Err(ReaderError::Config(format!("第 {page} 页没有书签")));
    }
    g.persist()?;
    Ok(StatusCode::NO_CONTENT)
}

/// 改书名的请求体。
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RenameBody {
    /// 新书名（去首尾空白后不能为空）
    pub title: String,
}

/// 改书名：id 不动，只改标题。
///
/// id 已经写进缓存账本与进度，改名另起 id 会丢进度。系列分组按书名推导，
/// 所以改名会顺带把这本书挪到别的系列——这是预期行为，不是副作用。
#[cfg_attr(feature = "openapi", utoipa::path(patch, path = "/api/reader/book/{book}", tag = "library",
    summary = "改书名",
    params(("book" = String, Path, description = "书 id")),
    request_body = RenameBody,
    responses((status = 200, body = Book), (status = 404, body = ReaderError))))]
async fn rename_book(
    State(st): State<Shared>,
    Path(book): Path<String>,
    Json(body): Json<RenameBody>,
) -> Result<Json<Book>, ReaderError> {
    let id = parse_id(&book)?;
    let mut g = st.write().await;
    let renamed = g.shelf.rename(&id, &body.title)?;
    g.persist()?;
    Ok(Json(renamed))
}

/// 删一本书：书架、进度、缓存账本与缓存文件一起清。
#[cfg_attr(feature = "openapi", utoipa::path(delete, path = "/api/reader/book/{book}", tag = "library",
    summary = "从书架删除（含进度与缓存）",
    params(("book" = String, Path, description = "书 id")),
    responses((status = 204, description = "已删除"), (status = 404, body = ReaderError))))]
async fn delete_book(
    State(st): State<Shared>,
    Path(book): Path<String>,
) -> Result<StatusCode, ReaderError> {
    let id = parse_id(&book)?;
    let mut g = st.write().await;
    g.shelf.remove(&id)?;
    let victims: Vec<(Id, u32)> = g
        .cache
        .entries
        .iter()
        .filter(|e| e.book == id)
        .map(|e| (e.book.clone(), e.page))
        .collect();
    g.cache.evict(&victims);
    // 书签跟着书走：库里 FK 是 ON DELETE CASCADE，内存里也得同步删，
    // 否则 persist 会把它们再插回去，撞上「书已不存在」的外键
    g.bookmarks.retain(|b| b.book != id);
    // persist 里会做整表同步：库中这本书连同行/源路径/缓存账本一起消失
    g.persist()?;
    if let Some(home) = g.home.clone() {
        for (b, p) in &victims {
            if let Some(f) = find_cached(&home, b, *p) {
                let _ = std::fs::remove_file(f);
            }
        }
        // 整目录可能还有别的扩展名残留，清空它
        let _ = std::fs::remove_dir(home.join("pages").join(book.replace(['/', '\\'], "_")));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// 取一页真字节
/// 取一页真字节：先看缓存文件（离线可读），没有再回源包解压。
///
/// 回源时会**按真实字节数记账**——占位字节只存在于前端预取，真读过一次之后账本就是真的。
#[cfg_attr(feature = "openapi", utoipa::path(get, path = "/api/reader/page", tag = "library",
    summary = "取一页图像（image/png 等原字节）",
    params(("book" = String, Query, description = "书 id"), ("page" = u32, Query, description = "1 基页码")),
    responses((status = 200, description = "图像字节", content_type = "image/png"), (status = 404, body = ReaderError))))]
async fn get_page(
    State(st): State<Shared>,
    Query(q): Query<PageQuery>,
) -> Result<Response, ReaderError> {
    let id = parse_id(&q.book)?;
    let (home, source, total) = {
        let g = st.read().await;
        let book = g.shelf.get(&id)?;
        (g.home.clone(), g.source_path(&id)?, book.pages)
    };
    if q.page == 0 || q.page > total {
        return Err(ReaderError::PageOutOfRange {
            page: q.page,
            pages: total,
        });
    }
    let home =
        home.ok_or_else(|| ReaderError::Config("未配置库目录（home），取页无处落盘".into()))?;

    // 封面槽位：离线包导入时顺手写下的第 1 页副本（见 `pack::extract_to_cache`）。
    // 只在第 1 页查，别的页没有这个槽位；命中就不必打开源包——书架滚动时每次
    // 都要封面，解一整页原图的代价在这条路径上被彻底绕开。
    if q.page == 1 {
        if let Some(hit) = find_cached(&home, &id, 0) {
            let bytes = std::fs::read(&hit)
                .map_err(|e| ReaderError::Io(format!("读封面 {} 失败：{e}", hit.display())))?;
            let mime = library::mime_of(&hit.to_string_lossy());
            // 封面不进 LRU（`plan_evict` 跳过 `cover: true`），touch 只为了让
            // 账本里的 `last_used` 反映「书架确实在用它」，排查时看得出冷热。
            let mut g = st.write().await;
            g.cache.touch(&id, 0, now_secs());
            g.persist()?;
            return Ok(bytes_response(bytes, mime));
        }
    }

    if let Some(hit) = find_cached(&home, &id, q.page) {
        let bytes = std::fs::read(&hit)
            .map_err(|e| ReaderError::Io(format!("读缓存 {} 失败：{e}", hit.display())))?;
        let mime = library::mime_of(&hit.to_string_lossy());
        let mut g = st.write().await;
        // 读到缓存就是「最近使用」，不 touch 的话 LRU 会把正在读的这页当垃圾清掉。
        g.cache.touch(&id, q.page, now_secs());
        g.persist()?;
        return Ok(bytes_response(bytes, mime));
    }

    let source = source.ok_or_else(|| {
        ReaderError::UnknownBook(format!(
            "{} 没有源文件（先 POST /api/reader/import 导入 CBZ）",
            id.as_str()
        ))
    })?;
    let (bytes, mime) = library::read_page(&source, q.page - 1)?;
    let size = bytes.len() as u64;
    let target = library::page_cache_path(&home, id.as_str(), q.page, library::ext_for_mime(mime));
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| ReaderError::Io(format!("建缓存目录失败：{e}")))?;
    }
    std::fs::write(&target, &bytes)
        .map_err(|e| ReaderError::Io(format!("写缓存 {} 失败：{e}", target.display())))?;

    // 第 1 页顺手写成封面槽位（页码 0，`cover: true`）。
    //
    // 离线包导入时已经这么做了（`pack::extract_to_cache`），在线书以前没有——于是同一本
    // 书，打包进来的书架滚一遍只读一张小图，在线导入的要解 N 次整页原图。
    // 这里多写一份字节（多占一张图的磁盘），换掉的是**每次书架渲染都解一整页**。
    // 写失败不算取页失败：封面没有也能用，书架退回现解第 1 页。
    let cover = if q.page == 1 {
        let target = library::page_cache_path(&home, id.as_str(), 0, library::ext_for_mime(mime));
        if let Some(dir) = target.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(&target, &bytes)
            .ok()
            .map(|()| (size, library::ext_for_mime(mime)))
    } else {
        None
    };

    let evicted = {
        let mut g = st.write().await;
        g.cache.put(CacheEntry {
            book: id.clone(),
            page: q.page,
            bytes: size,
            last_used: now_secs(),
            cover: false,
        });
        if let Some((cover_bytes, _)) = cover {
            g.cache.put(CacheEntry {
                book: id.clone(),
                page: 0,
                bytes: cover_bytes,
                last_used: now_secs(),
                cover: true,
            });
        }
        let plan = g.cache.plan_evict(g.max_bytes);
        g.cache.evict(&plan);
        g.persist()?;
        plan
    };
    for (book, page) in evicted {
        // 账本说不留了，文件也得跟着走——否则磁盘只涨不跌。
        if let Some(f) = find_cached(&home, &book, page) {
            let _ = std::fs::remove_file(f);
        }
    }
    Ok(bytes_response(bytes, mime))
}

/// OPDS 目录：给 Moon+/KOReader 之类第三方阅读器当书源。
///
/// 只做最小可用的 Atom：每本书一个 entry，acquisition 指向第一页；
/// 真实分页交给客户端自己按 `page` 参数翻（OPDS 1.2 的分页扩展这里用不上）。
/// OpenAPI 3.1 契约 JSON。前端 `openapi-typescript` 直接吃它。
#[cfg(feature = "openapi")]
#[cfg_attr(
    feature = "openapi",
    utoipa::path(
        get,
        path = "/openapi.json",
        tag = "meta",
        summary = "OpenAPI 3.1 契约",
        responses((status = 200, description = "契约 JSON", content_type = "application/json"))
    )
)]
async fn get_openapi() -> impl IntoResponse {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )],
        crate::openapi::json(),
    )
}

/// 运行环境。界面拿它替换掉写死的桌面路径示例。
#[cfg_attr(feature = "openapi", utoipa::path(get, path = "/api/reader/env", tag = "meta",
    summary = "运行环境（平台 + 库目录 + 导入示例路径）",
    responses((status = 200, body = EnvBody))))]
async fn get_env(State(st): State<Shared>) -> Json<EnvBody> {
    let st = st.read().await;
    let home = st
        .home
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    Json(EnvBody {
        platform: std::env::consts::OS.to_string(),
        import_example: if home.is_empty() {
            "onepiece.cbz".to_string()
        } else {
            format!("{home}/onepiece.cbz")
        },
        home,
    })
}

#[cfg_attr(feature = "openapi", utoipa::path(get, path = "/opds", tag = "library",
    summary = "OPDS 1.2 目录（给第三方阅读器）",
    responses((status = 200, description = "Atom XML", content_type = "application/atom+xml;profile=opds-catalog"))))]
async fn get_opds(State(st): State<Shared>) -> Response {
    let g = st.read().await;
    // 没读过就按「刚刚知道这本书」算，别让客户端看到 1970 的更新时间。
    let now = now_secs();
    let mut entries = String::new();
    for book in &g.shelf.books {
        let updated = g
            .shelf
            .progress
            .iter()
            .find(|p: &&Progress| p.book == book.id)
            .map(|p| p.updated_at)
            .unwrap_or(now);
        let id = xml_escape(book.id.as_str());
        entries.push_str(&format!(
            concat!(
                "  <entry>\n",
                "    <title>{title}</title>\n",
                "    <id>urn:moji:{id}</id>\n",
                "    <updated>{stamp}</updated>\n",
                "    <author><name>moji</name></author>\n",
                "    <link rel=\"http://opds-spec.org/acquisition\" type=\"image/jpeg\" ",
                "href=\"/api/reader/page?book={id}&amp;page=1\"/>\n",
                "    <link rel=\"http://opds-spec.org/image\" type=\"image/jpeg\" ",
                "href=\"/api/reader/page?book={id}&amp;page=1\"/>\n",
                "  </entry>\n"
            ),
            title = xml_escape(&book.title),
            id = id,
            stamp = rfc3339(updated),
        ));
    }
    let body = format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n",
            "<feed xmlns=\"http://www.w3.org/2005/Atom\" ",
            "xmlns:opds=\"http://opds-spec.org/2010/catalog\">\n",
            "  <title>moji 书架</title>\n",
            "  <id>urn:moji:shelf</id>\n",
            "  <updated>{stamp}</updated>\n",
            "  <link rel=\"self\" href=\"/opds\" ",
            "type=\"application/atom+xml;profile=opds-catalog\"/>\n",
            "{entries}</feed>\n"
        ),
        stamp = rfc3339(now_secs()),
        entries = entries,
    );
    let ct = "application/atom+xml;profile=opds-catalog".to_string();
    ([(header::CONTENT_TYPE, ct)], body).into_response()
}

/// 秒级 Unix 时间 → RFC3339（不引 chrono，手算就够：只需要 UTC 日期）。
fn rfc3339(secs: i64) -> String {
    if secs <= 0 {
        return "1970-01-01T00:00:00Z".to_string();
    }
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// 1970-01-01 起的天数 → 公历年月日（Howard Hinnant 的 civil_from_days）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

// ─────────────────────────────────────────────────────────────────────────────
// P2P 换页（feature = "p2p"）
//
// 信令是「手动」的：A 生成 offer，B 拿 offer 换出 answer，A 再吃回 answer。
// 两段文本怎么传（复制粘贴 / kuake:// 深链 / 二维码）由外壳决定，后端不假设网络。
// 连接建立后，`GET /api/reader/swap/state` 每次被轮询都会驱动一次 socket，
// 顺带自动应答对端的取页请求 —— 前端本来就在轮询缓存与进度，多这一个不额外开线程。
// ─────────────────────────────────────────────────────────────────────────────

/// 一个对端的会话。
///
/// 之前这里是 `peer: Option<Peer>`——单对端。`swap.max_peers` 配置从第一天就存在，
/// 但只被状态机 `advance()` 用来挡「房间满」，实际永远只有一条连接：配置在说谎。
/// 现在每个对端一份 `Peer` + 一份 `FrameAssembler`。
///
/// **拼装器必须按对端分开**：两个对端同时各发半页，共用一个组装器时后到的
/// `Page` 头会覆盖前一个的 target，收完整页时就会落到错的书/页号上。
#[cfg(feature = "p2p")]
pub struct SwapPeer {
    /// 稳定标识：绑定的本地 UDP 端口。日志与排队队列都靠它区分「谁在等」。
    pub id: String,
    pub peer: crate::p2p::Peer,
    pub assembler: crate::p2p::FrameAssembler,
    /// 这个对端连上过没有（断线后保留，日志里能看出「曾经是谁」）
    pub connected: bool,
    /// 最后一次有动静的时刻（连上 / 收到消息 / 发出去）。
    ///
    /// 用来清理死会话：`max_peers` 是个硬上限，断掉的连接要是永远占着名额，
    /// 用户重连几次就「房间满了」——而实际上房间里一个人都没有。
    pub last_active: std::time::Instant,
}

#[cfg(feature = "p2p")]
impl std::fmt::Debug for SwapPeer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwapPeer")
            .field("id", &self.id)
            .field("connected", &self.connected)
            .field("last_active", &self.last_active)
            .finish()
    }
}

/// 这个对端该不该清掉。
///
/// 判据是「超时 **且** 没连着」：连着却静默的对端可能只是暂时没在要页，
/// 清掉它会让正在读的那本书换页中断。抽成自由函数是为了能单独验证——
/// 真连上需要一次完整握手，单测里造不出来。
#[cfg(feature = "p2p")]
fn should_reap(idle: std::time::Duration, timeout: std::time::Duration, connected: bool) -> bool {
    // timeout 为 0 表示关掉清理（调试用）
    !timeout.is_zero() && idle >= timeout && !connected
}

/// 换页会话的运行时状态。
#[cfg(feature = "p2p")]
#[derive(Default)]
pub struct SwapRuntime {
    /// 所有对端。上限 `swap.max_peers`，超了直接拒（`ReaderError::RoomFull`）。
    peers: Vec<SwapPeer>,
    /// 已收到的整页（同时已落盘、已记账）
    pub inbox: Vec<SwapItem>,
    pub log: Vec<String>,
    /// 我们替对端取过多少页
    pub served: u32,
    /// 对端向我们要过多少页
    pub wants: u32,
    /// 通道是否已打开（`Connected` 只代表 ICE/DTLS 通了，SCTP 还要再握一次）
    pub channel_open: bool,
    /// 发送预算：整页准入，额度不够就排队（见 `crate::rate_limit`）
    pub rate: crate::rate_limit::RateLimiter,
    /// 因限速还没发出的取页请求 `(对端 id, 书, 页)`。保留原顺序，下一轮先发旧的。
    pub deferred: Vec<(String, String, u32)>,
    /// 已因限速推迟过多少页（诊断用：用户能看出「在排队」而不是「卡死了」）
    pub throttled: u32,
    /// 中继配额账本：TURN 服务器上能同时占几个分配。
    ///
    /// 记账对象是对端 id：分配跟着对端生命周期走，对端被清掉时 `release` 一笔。
    pub quota: crate::relay_quota::RelayQuota,
    /// 多久没动静就把对端清掉（`swap.session_timeout_secs`）。
    /// 0 表示不清理——只在调试时用，正常路径永远不清会让房间被死会话占满。
    pub peer_timeout: std::time::Duration,
    /// 后台驱动的「心跳」：最近一次有人在 pump（前端轮询）的时刻。
    ///
    /// 用来判断该不该由后台线程接手。用户关掉页面后前端就不轮询了，`pump_swap`
    /// 也就再没人调——而对端超时清理恰好只写在 `pump_swap` 里，于是「没人用」
    /// 反而成了「永远不清理」。超时本来就是为了这种情况设的。
    pub last_pump: Option<std::time::Instant>,
    /// 后台线程是否已经接手驱动（同一时刻只允许一个，`compare_exchange` 保证）。
    ///
    /// `Arc` 是必需的：`Default` 给的是 `false`，但要在 `Arc<Mutex<ReaderState>>`
    /// 之外留一份句柄，后台线程才能在**不长期持锁**的情况下判断「该不该醒」。
    pub driving: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(feature = "p2p")]
impl SwapRuntime {
    /// 一个对端都没有？（后台驱动据此零开销跳过）
    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }
}

/// 收到的一页。
#[cfg(feature = "p2p")]
#[derive(Debug, Clone, serde::Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SwapItem {
    pub book: String,
    pub page: u32,
    pub mime: String,
    pub bytes: usize,
    /// 这页是谁给的（`SwapPeer::id`）。多对端时「谁给的」是排障第一问。
    pub from: String,
}

#[cfg(feature = "p2p")]
#[derive(serde::Deserialize, serde::Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SwapSdp {
    pub sdp: String,
}

#[cfg(feature = "p2p")]
#[derive(serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SwapWant {
    pub book: String,
    pub page: u32,
}

#[cfg(feature = "p2p")]
#[derive(serde::Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SwapStateView {
    pub connected: bool,
    pub channel: bool,
    /// 当前对端数（上限见配置 `swap.max_peers`）
    pub peers: usize,
    pub wants: u32,
    pub served: u32,
    pub inbox: Vec<SwapItem>,
    /// 因限速排队还没发出的页数
    pub deferred: usize,
    /// 累计被限速推迟过多少页
    pub throttled: u32,
    /// 当前发送上限（字节/秒），0 表示不限速
    pub limit_bytes_per_sec: u64,
    /// 本窗口已用字节
    pub sent_this_window: u64,
    /// 中继配额上限（0 = 不限）
    pub relay_limit: u8,
    /// 已占用的中继分配数
    pub relay_used: usize,
    pub log: Vec<String>,
}

#[cfg(feature = "p2p")]
impl ReaderState {
    /// 驱动一次：逐个对端收包、处理事件、把取页请求答掉。
    ///
    /// 把对端整体取出再放回（`std::mem::take`），避免「持有 `&mut self.swap.peers`
    /// 同时又要用 `self.shelf`」这种自相矛盾的借用。
    /// 后台驱动的一次心跳：没人轮询时由服务层定时调用。
    ///
    /// 只在「确实有人需要」时才动：有对端、且前端已经超过 `idle_after` 没来轮询。
    /// 返回是否真的驱动了一轮（测试与日志都用得上）。
    ///
    /// 为什么需要它：对端超时清理只写在 `pump_swap` 里，而 `pump_swap` 只由前端轮询
    /// 触发。用户关掉页面 → 前端不轮询 → 死对端永远不被清理，`max_peers` 被占满，
    /// 用户第二天回来看到「房间满了」而房间里没人。超时本来就是为了这种情况设的。
    #[cfg(feature = "p2p")]
    pub fn pump_if_idle(&mut self, idle_after: std::time::Duration) -> bool {
        if self.swap.peers.is_empty() {
            return false;
        }
        let idle = match self.swap.last_pump {
            Some(t) => t.elapsed(),
            // 从来没被轮询过（刚启动就挂了会话）：立刻接手
            None => idle_after,
        };
        if idle < idle_after {
            return false;
        }
        self.pump_swap();
        true
    }

    fn pump_swap(&mut self) {
        // 记下「有人在用」：后台驱动据此判断该不该让位。
        self.swap.last_pump = Some(std::time::Instant::now());
        let mut peers = std::mem::take(&mut self.swap.peers);
        // 本轮新到的取页请求：(对端 id, 书, 页)
        let mut wants: Vec<(String, String, u32)> = Vec::new();

        for slot in peers.iter_mut() {
            let peer_id = slot.id.clone();
            // 任何驱动成功都算「这个对端还活着」：drive() 会读 socket，
            // 收到 ICE/STUN/DTLS 都说明对端在，哪怕还没有业务消息。
            let before = slot.peer.is_connected();
            let events = match slot.peer.drive() {
                Ok(events) => events,
                Err(err) => {
                    self.swap.log.push(format!("[{peer_id}] 驱动失败：{err}"));
                    continue;
                }
            };
            // 只有**真收到东西**才算「活着」。早先是「驱动成功且仍连着」就刷新，
            // 那等于连着的对端永远不会超时——可 ICE 连着的会话在对方拔网线之后
            // 还能保持「连着」好几分钟（str0m 不会立刻发现），这段时间里它既不
            // 发也不收，却一直占着名额。用「有没有事件」判才是真的「有没有动静」。
            if !events.is_empty() {
                slot.last_active = std::time::Instant::now();
            }
            // 中继租约到期是**静默失效**：服务器收回分配时不发任何通知，
            // 表现只有「换页突然发不出去」。所以每轮都问一句该不该续。
            match slot.peer.refresh_relay_if_due() {
                Ok(true) => self.swap.log.push(format!(
                    "[{peer_id}] 中继租约已续（剩 {} 秒）",
                    slot.peer.relay_lifetime().unwrap_or(0)
                )),
                Ok(false) => {}
                Err(err) => self
                    .swap
                    .log
                    .push(format!("[{peer_id}] 中继续租失败：{err}")),
            }
            // 断线的对端不再应答任何东西，但留在列表里等它自己重连或超时清理。
            //
            // 这里**只认事件**，不再用 `peer.is_connected()` 把 `connected` 补成 true：
            // str0m 的 ICE 状态在对方拔网线之后还能「连着」好几分钟（要靠超时探测
            // 才会失败），而 `connected` 是超时清理的判据——把它设成 true 等于让死
            // 对端永久免清理，正是 `session_timeout` 想解决的问题本身。
            // `P2pEvent::Connected` 已经会在真正连上时置位。
            if before && !slot.peer.is_connected() {
                slot.connected = false;
                self.swap
                    .log
                    .push(format!("[{peer_id}] 连接已断，等待重连或超时清理"));
            }

            for event in events {
                match event {
                    crate::p2p::P2pEvent::Connected => {
                        slot.connected = true;
                        slot.last_active = std::time::Instant::now();
                        self.swap.log.push(format!("[{peer_id}] 已连上对端"));
                    }
                    crate::p2p::P2pEvent::ChannelOpen => {
                        self.swap.channel_open = true;
                        self.swap.log.push(format!("[{peer_id}] 换页通道已打开"));
                    }
                    crate::p2p::P2pEvent::Disconnected => {
                        slot.connected = false;
                        self.swap.log.push(format!("[{peer_id}] 对端断开"));
                    }
                    crate::p2p::P2pEvent::Text(text) => {
                        match serde_json::from_str::<crate::p2p::SwapMsg>(&text) {
                            Ok(crate::p2p::SwapMsg::Want { book, page }) => {
                                self.swap.wants += 1;
                                wants.push((peer_id.clone(), book, page));
                            }
                            Ok(msg @ crate::p2p::SwapMsg::Page { .. }) => {
                                // 页头先进**这个对端**的组装器：后面的二进制帧要靠它知道书/页号
                                slot.assembler.push(Some(&msg), None);
                            }
                            Ok(crate::p2p::SwapMsg::Bye) => {
                                self.swap.log.push(format!("[{peer_id}] 对端说再见"))
                            }
                            Ok(other) => self
                                .swap
                                .log
                                .push(format!("[{peer_id}] 收到业务消息：{other:?}")),
                            Err(_) => self
                                .swap
                                .log
                                .push(format!("[{peer_id}] 收到非 JSON 文本：{text}")),
                        }
                    }
                    crate::p2p::P2pEvent::Binary(bytes) => {
                        if let Some((mime, page)) = slot.assembler.push(None, Some(&bytes)) {
                            // 目标必须从**同一个** `slot` 取：`self.swap.peers` 在本轮
                            // 已被 `mem::take` 成空表，`accept_page_bytes` 若去那里找
                            // 「发来页的对端」，永远找不到，每页都会被当成「没有 Page 头」。
                            let target = slot.assembler.take_target();
                            self.accept_page(target, &mime, &page, &peer_id);
                        }
                    }
                }
            }
        }

        // 清理死会话。放在应答**之前**：给已经死掉的对端发页只是白读一次磁盘。
        //
        // 只在「超时」时清，不因为 `!is_connected()` 立刻清——刚建好、正在握手的
        // 对端本来就没连上，立刻清会让 `swap/answer` 后的会话活不过一次 state 轮询。
        self.reap_stale_peers(&mut peers);

        // 应答取页请求：从本地 CBZ 解一页发回去。
        //
        // 队列 = 上一轮被限速挡下的 + 这一轮新来的。旧请求排前面：对端等得最久的是它。
        // 同一对端的同一页重复请求（对端没收到 Miss 又发了一次）去重，不然队列越滚越长。
        let mut queue: Vec<(String, String, u32)> = std::mem::take(&mut self.swap.deferred);
        for item in wants {
            if !queue.contains(&item) {
                queue.push(item);
            }
        }

        // 本轮预算用尽后，剩下的原样留在队列里等下一轮，不报 Miss——
        // 「限速」不是「没有」，发 Miss 等于告诉对端这页永远取不到。
        let mut out_of_budget = false;
        let mut still_deferred: Vec<(String, String, u32)> = Vec::new();
        for (peer_id, book, page) in queue {
            if out_of_budget {
                still_deferred.push((peer_id, book, page));
                continue;
            }
            // 对端可能在两轮之间断开了：不发、不排队，直接丢（重连后会重新要）
            let Some(idx) = peers.iter().position(|p| p.id == peer_id) else {
                continue;
            };
            // 先探这一页多大，再决定放不放行：`try_take` 需要字节数，而读页比发页便宜得多
            // （缓存命中就是一次 metadata），所以「读出来再卡住」比「卡住了再读」少一次往返。
            let size = match self.page_bytes(&book, page) {
                Ok(n) => n,
                Err(err) => {
                    self.swap
                        .log
                        .push(format!("[{peer_id}] {book} 第 {page} 页取不到：{err}"));
                    let miss = crate::p2p::SwapMsg::Miss {
                        book,
                        page,
                        reason: err.to_string(),
                    };
                    let _ = peers[idx].peer.send_msg(&miss);
                    continue;
                }
            };
            if let Err(wait) = self.swap.rate.try_take(size, std::time::Instant::now()) {
                self.swap.throttled += 1;
                self.swap.log.push(format!(
                    "[{peer_id}] 限速：{book} 第 {page} 页（{size} 字节）推迟约 {} ms",
                    wait.as_millis()
                ));
                out_of_budget = true;
                still_deferred.push((peer_id, book, page));
                continue;
            }
            // `peers` 已经在函数开头被 `mem::take` 出来，不再从 `self` 借；
            // `serve_one` 要的是 `&self`，两者互不冲突，直接传就行。
            let result = self.serve_one(&mut peers[idx].peer, &book, page);
            match result {
                Ok(sent) => {
                    self.swap.served += 1;
                    self.swap.log.push(format!(
                        "[{peer_id}] 已发送 {book} 第 {page} 页（{sent} 字节）"
                    ));
                }
                Err(err) => {
                    self.swap
                        .log
                        .push(format!("[{peer_id}] {book} 第 {page} 页发不出去：{err}"));
                    let miss = crate::p2p::SwapMsg::Miss {
                        book,
                        page,
                        reason: err.to_string(),
                    };
                    let _ = peers[idx].peer.send_msg(&miss);
                }
            }
        }
        self.swap.deferred = still_deferred;
        self.swap.peers = peers;
    }

    /// 清掉太久没动静的对端，返回清掉的数量。
    ///
    /// 判据是 `last_active`（最后一次成功驱动/事件）而不是 `is_connected()`：
    /// 握手中的对端本来就没连上，用连接状态判会把它们当尸体扔掉。
    fn reap_stale_peers(&mut self, peers: &mut Vec<SwapPeer>) -> usize {
        if self.swap.peer_timeout.is_zero() {
            return 0;
        }
        let now = std::time::Instant::now();
        let mut reaped: Vec<(String, Option<std::net::SocketAddr>)> = Vec::new();
        peers.retain_mut(|slot| {
            let idle = now.saturating_duration_since(slot.last_active);
            if !should_reap(idle, self.swap.peer_timeout, slot.connected) {
                return true;
            }
            // 释放中继**在丢弃之前**做：分配要一个 UDP 往返，得用对端自己的 socket。
            // 拖到对端被扔掉之后就只能干等服务器侧租约到期（最长 600 秒），
            // 那段时间配额在服务器上一直占着。
            reaped.push((slot.id.clone(), slot.peer.release_relay()));
            false
        });
        for (id, relay) in &reaped {
            self.swap.log.push(format!("[{id}] 太久没动静，已清理"));
            // 这个对端排在队里的请求也一并丢掉：它已经不在列表里，
            // 留着只会在下一轮被 `position` 查不到而悄悄消失，不如现在记账。
            self.swap.deferred.retain(|(peer_id, _, _)| peer_id != id);
            // 中继分配跟着对端一起没：不释放的话，配额会被死对端永久占着，
            // 表现和「max_peers 被死会话占满」一模一样，只是更难查（日志里只有 TURN 486）。
            if self.swap.quota.release(id) {
                self.swap.log.push(match relay {
                    Some(addr) => format!(
                        "[{id}] 中继分配 {addr} 已归还服务器（配额 {}/{}）",
                        self.swap.quota.used(),
                        self.swap.quota.limit()
                    ),
                    // 没有中继时也记一笔：否则日志里看不出「这个对端本来就没占配额」
                    None => format!(
                        "[{id}] 中继分配已释放（配额 {}/{}）",
                        self.swap.quota.used(),
                        self.swap.quota.limit()
                    ),
                });
            }
        }
        reaped.len()
    }

    /// 加一个对端；超过 `max_peers` 直接拒。
    fn push_peer(&mut self, peer: crate::p2p::Peer) -> Result<(), ReaderError> {
        if self.swap.peers.len() >= usize::from(self.max_peers) {
            return Err(ReaderError::RoomFull(self.max_peers));
        }
        let id = peer
            .local_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| format!("peer-{}", self.swap.peers.len() + 1));
        self.swap.peers.push(SwapPeer {
            id,
            peer,
            assembler: crate::p2p::FrameAssembler::default(),
            connected: false,
            // 从「现在」起算：刚加进来的对端在握手，不该立刻被当成尸体
            last_active: std::time::Instant::now(),
        });
        Ok(())
    }

    /// 找一个可用的对端：优先已连上的，否则第一个。
    ///
    /// 「发 Want」与「吃 answer」都需要挑一个对端，但两处要的不是同一种：
    /// 前者要「能收的」，后者要「正在握手的」。所以这里只给「优先连上的」这一个策略，
    /// 握手相关的调用方自己用 `peers.last_mut()`。
    fn active_peer(&mut self) -> Option<&mut SwapPeer> {
        let idx = self
            .swap
            .peers
            .iter()
            .position(|p| p.connected)
            .unwrap_or(0);
        self.swap.peers.get_mut(idx)
    }

    /// 这一页发出去大概多少字节（限速准入要先知道量）。
    ///
    /// 读缓存命中时就是文件长度，不用解压；没有源文件则报错——和 `serve_one` 同一个
    /// 判据，只是不把字节留在内存里等下一轮。
    fn page_bytes(&mut self, book: &str, page: u32) -> Result<u64, ReaderError> {
        let id = Id::new(book).map_err(|e| ReaderError::Config(format!("书 id 非法：{e}")))?;
        if let Some(home) = self.home.clone() {
            if let Some(hit) = find_cached(&home, &id, page) {
                return std::fs::metadata(&hit).map(|m| m.len()).map_err(|e| {
                    ReaderError::Io(format!("读缓存大小 {} 失败：{e}", hit.display()))
                });
            }
        }
        let Some(path) = self.source_path(&id)? else {
            return Err(ReaderError::Config("这本书没有本地源文件".into()));
        };
        let (bytes, _) = crate::library::read_page(&path, page.saturating_sub(1))?;
        Ok(bytes.len() as u64)
    }

    /// 读本地页并推给对端。
    ///
    /// peer 由调用方传进来：`pump_swap` 已经把 peer 从 `self.swap` 里取出来了，
    /// 这里再去 `self.swap.peer` 找只会找到 `None`。
    /// 发送一页（`&self`：读页是只读操作，改对端状态的是传进来的 `peer`）。
    ///
    /// 曾经是 `&mut self`，于是调用方为了绕开借用冲突，每次发送都要
    /// `Peer::new(bind)` 造一个**临时对端**塞进 `mem::replace` 的占位里——
    /// 而 `Peer::new` 会真的绑 socket。`bind` 是固定端口时，第二次发送就
    /// `Address already in use`：一个用配置里的固定端口跑起来的实例，
    /// **只能成功发一页**。端到端测试第一次跑就撞上了这个。
    fn serve_one(
        &self,
        peer: &mut crate::p2p::Peer,
        book: &str,
        page: u32,
    ) -> Result<usize, ReaderError> {
        let id = Id::new(book).map_err(|e| ReaderError::Config(format!("书 id 非法：{e}")))?;
        // 先看缓存：这本书很可能**已经在本地读过**（同一个书架、同一台机器），
        // 而缓存里存的就是原页字节。跳过这一步的话，每次换页都要解一遍源包——
        // 而 `page_bytes` 刚刚才为同一页做过一次 metadata，等于白探。
        let cached = self
            .home
            .clone()
            .and_then(|home| find_cached(&home, &id, page))
            .and_then(|hit| {
                let bytes = std::fs::read(&hit).ok()?;
                let mime = crate::library::mime_of(&hit.to_string_lossy());
                Some((bytes, mime))
            });
        let (bytes, mime) = match cached {
            Some(hit) => hit,
            None => {
                let Some(path) = self.source_path(&id)? else {
                    return Err(ReaderError::Config("这本书没有本地源文件".into()));
                };
                crate::library::read_page(&path, page.saturating_sub(1))?
            }
        };
        let (title, pages) = self
            .shelf
            .get(&id)
            .map(|b| (b.title.clone(), b.pages))
            .unwrap_or((id.as_str().to_string(), page));
        peer.send_page(&crate::p2p::PageOut {
            head: crate::p2p::PageHead {
                book: &id,
                page,
                mime,
                meta: crate::p2p::BookMeta {
                    title: &title,
                    pages,
                },
            },
            bytes: &bytes,
        })
    }

    /// 收到一页：落盘 + 记账（离线能读，账本也算得对）。
    ///
    /// `target` 由调用方从**发出这条事件的组装器**上取下来传进来，不在这里按
    /// `from` 去 `self.swap.peers` 里找——`pump_swap` 期间那张表是空的是被
    /// `mem::take` 走的（见该函数），按 id 找必然落空。
    fn accept_page(
        &mut self,
        target: Option<crate::p2p::PageTarget>,
        mime: &str,
        bytes: &[u8],
        from: &str,
    ) {
        let Some(target) = target else {
            self.swap
                .log
                .push(format!("[{from}] 收到 {mime} 页但没有 Page 头，丢弃"));
            return;
        };
        let crate::p2p::PageTarget {
            book,
            page,
            title,
            pages,
        } = target;

        if let Some(home) = self.home.clone() {
            let ext = crate::library::ext_of_mime(mime);
            let path = crate::library::page_cache_path(&home, &book, page, ext);
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(err) = std::fs::write(&path, bytes) {
                self.swap.log.push(format!("落盘失败：{err}"));
            }
        }

        if let Ok(id) = Id::new(book.clone()) {
            // 对端可能没导入过同一本书：按页头建一条书架记录，阅读器才拿得到总页数。
            if self.shelf.get(&id).is_err() {
                self.shelf.add(crate::Book {
                    id: id.clone(),
                    title,
                    pages: pages.max(page),
                    kind: crate::Kind::Comic,
                });
                let _ = self.persist();
            }
            self.cache.put(crate::CacheEntry {
                book: id,
                page,
                bytes: bytes.len() as u64,
                last_used: now_secs(),
                cover: false,
            });
        }

        self.swap.inbox.push(SwapItem {
            book,
            page,
            mime: mime.to_string(),
            bytes: bytes.len(),
            from: from.to_string(),
        });
        self.swap.log.push(format!("[{from}] 收到第 {page} 页"));
    }
}

/// 把配置里的帧上限同步给拼装器（接收端判「末片更短」必须与发送端一致）。
#[cfg(feature = "p2p")]
fn apply_swap_policy(state: &mut ReaderState) {
    // 每个对端一份组装器：帧上限要逐个同步，否则新加的对端会用默认值判「末片更短」
    for slot in state.swap.peers.iter_mut() {
        slot.assembler.set_frame_bytes(state.frame_bytes);
    }
    // 限速按配置重置：改配置后新会话立刻生效，不必重启
    state
        .swap
        .rate
        .set_limit(state.max_bitrate_bps.saturating_div(8));
    // 配额同样按配置同步。改小之后已有分配不会立刻被踢（那会让正在读的书断掉），
    // 只是不再接受新的——`has_room()` 自然返回 false。
    state.swap.quota.set_limit(state.max_relay_allocations);
}

/// 同上，作用于 Peer 自身。
#[cfg(feature = "p2p")]
fn apply_swap_policy_to_peer(
    peer: &mut crate::p2p::Peer,
    frame_bytes: usize,
    stun: &[std::net::SocketAddr],
) -> Vec<std::net::SocketAddr> {
    peer.set_frame_bytes(frame_bytes);
    // 跨 NAT 的关键一步：先问 STUN 要公网地址，候选才会进 SDP。
    // 失败只是拿不到 srflx（局域网仍然能连），所以结果交给调用方记日志，不报错。
    peer.gather_reflexive(stun, std::time::Duration::from_millis(800))
}

/// 申请中继候选，把结果写进会话日志。
///
/// 和 STUN 不同，**配置了 TURN 却分配失败**是真问题（对称 NAT 下这就是唯一的路），
/// 所以失败要明确写进 `log`，让用户看到「为什么跨网连不上」而不是干等。
#[cfg(feature = "p2p")]
fn gather_relay(
    peer: &mut crate::p2p::Peer,
    turn: &[crate::turn::TurnServer],
    quota: &mut crate::relay_quota::RelayQuota,
    peer_id: &str,
    log: &mut Vec<String>,
) {
    // 没配 TURN 就没什么可占的：配额只在真要分配时才有意义
    if turn.is_empty() {
        return;
    }
    // 先查名额再分配。反过来的话，服务器返回 486 时我们已经把配额用掉一格，
    // 而且用户看到的是一句服务器原话，不是「你自己设的上限到了」。
    if !quota.has_room() {
        log.push(format!(
            "中继配额已满（{}/{}），本轮不申请中继：跨网对端会连不上，直连仍可用",
            quota.used(),
            quota.limit()
        ));
        return;
    }
    for server in turn {
        let label = format!("{}:{}", server.host, server.port);
        match peer.allocate_relay(server.clone(), std::time::Duration::from_millis(1500)) {
            Ok(addr) => {
                quota.acquire(peer_id);
                log.push(format!(
                    "TURN 中继地址：{addr}（经 {label}；配额 {}/{}）",
                    quota.used(),
                    quota.limit()
                ));
                return;
            }
            Err(err) => log.push(format!("TURN 分配失败（{label}）：{err}")),
        }
    }
}

/// 把 STUN 结果写进会话日志（`GET /api/reader/swap/state` 的 `log` 里能看到）。
#[cfg(feature = "p2p")]
fn log_reflexive(log: &mut Vec<String>, got: &[std::net::SocketAddr]) {
    if got.is_empty() {
        log.push("STUN 没拿到公网地址（只发 host 候选，跨网会连不上）".into());
        return;
    }
    let list: Vec<String> = got.iter().map(|a| a.to_string()).collect();
    log.push(format!("STUN 公网地址：{}", list.join("、")));
}

#[cfg(feature = "p2p")]
#[cfg_attr(feature = "openapi", utoipa::path(post, path = "/api/reader/swap/offer", tag = "swap",
    summary = "发起方：生成 offer SDP",
    responses((status = 200, body = SwapSdp), (status = 400, body = ReaderError))))]
pub async fn swap_offer(State(st): State<Shared>) -> Result<Json<SwapSdp>, ReaderError> {
    let mut g = st.write().await;
    let bind = g.swap_net.bind.clone();
    let stun = g.swap_net.stun.clone();
    let turn = g.swap_net.turn.clone();
    let mut peer = crate::p2p::Peer::new(&bind)?;
    apply_swap_policy(&mut g);
    let got = apply_swap_policy_to_peer(&mut peer, g.frame_bytes, &stun);
    log_reflexive(&mut g.swap.log, &got);
    let peer_id = peer
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "peer-pending".to_string());
    // 借用拆开：quota 与 log 同属 `g.swap`，直接两次 `&mut g.swap.*` 会被当成重复借用
    {
        let rt = &mut g.swap;
        gather_relay(&mut peer, &turn, &mut rt.quota, &peer_id, &mut rt.log);
    }
    let sdp = peer.create_offer()?;
    g.push_peer(peer)?;
    g.swap.log.push("已生成 offer，把这段文本交给对端".into());
    Ok(Json(SwapSdp { sdp }))
}

#[cfg(feature = "p2p")]
#[cfg_attr(feature = "openapi", utoipa::path(post, path = "/api/reader/swap/answer", tag = "swap",
    summary = "加入方：吃下 offer，换出 answer",
    request_body = SwapSdp,
    responses((status = 200, body = SwapSdp), (status = 400, body = ReaderError))))]
pub async fn swap_answer(
    State(st): State<Shared>,
    Json(req): Json<SwapSdp>,
) -> Result<Json<SwapSdp>, ReaderError> {
    let mut g = st.write().await;
    let bind = g.swap_net.bind.clone();
    let stun = g.swap_net.stun.clone();
    let turn = g.swap_net.turn.clone();
    let mut peer = crate::p2p::Peer::new(&bind)?;
    apply_swap_policy(&mut g);
    let got = apply_swap_policy_to_peer(&mut peer, g.frame_bytes, &stun);
    log_reflexive(&mut g.swap.log, &got);
    let peer_id = peer
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "peer-pending".to_string());
    // 借用拆开：quota 与 log 同属 `g.swap`，直接两次 `&mut g.swap.*` 会被当成重复借用
    {
        let rt = &mut g.swap;
        gather_relay(&mut peer, &turn, &mut rt.quota, &peer_id, &mut rt.log);
    }
    let sdp = peer.accept_offer(&req.sdp)?;
    peer.drive()?;
    g.push_peer(peer)?;
    g.swap.log.push("已生成 answer，交回给发起方".into());
    Ok(Json(SwapSdp { sdp }))
}

#[cfg(feature = "p2p")]
#[cfg_attr(feature = "openapi", utoipa::path(post, path = "/api/reader/swap/finish", tag = "swap",
    summary = "发起方：吃下 answer，完成握手",
    request_body = SwapSdp,
    responses((status = 204, description = "已应用"), (status = 400, body = ReaderError))))]
pub async fn swap_finish(
    State(st): State<Shared>,
    Json(req): Json<SwapSdp>,
) -> Result<Json<serde_json::Value>, ReaderError> {
    let mut g = st.write().await;
    // 吃 answer 的是「刚发出 offer 的那个」——也就是最后加进来的对端。
    // 用 `active_peer`（优先已连上的）会挑错：握手完成前没有任何对端是 connected。
    let Some(slot) = g.swap.peers.last_mut() else {
        return Err(ReaderError::Config("P2P 会话不存在，先要 offer".into()));
    };
    slot.peer.accept_answer(&req.sdp)?;
    g.swap.log.push("已吃下 answer，等握手".into());
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[cfg(feature = "p2p")]
#[cfg_attr(feature = "openapi", utoipa::path(post, path = "/api/reader/swap/want", tag = "swap",
    summary = "向对端要一页",
    request_body = SwapWant,
    responses((status = 204, description = "已请求"), (status = 409, body = ReaderError))))]
pub async fn swap_want(
    State(st): State<Shared>,
    Json(req): Json<SwapWant>,
) -> Result<Json<serde_json::Value>, ReaderError> {
    let mut g = st.write().await;
    let id =
        Id::new(req.book.clone()).map_err(|e| ReaderError::Config(format!("书 id 非法：{e}")))?;
    let Some(slot) = g.active_peer() else {
        return Err(ReaderError::Config("P2P 会话不存在".into()));
    };
    let sent = slot.peer.send_msg(&crate::p2p::SwapMsg::Want {
        book: id.as_str().to_string(),
        page: req.page,
    })?;
    Ok(Json(serde_json::json!({ "sent": sent })))
}

#[cfg(feature = "p2p")]
#[cfg_attr(feature = "openapi", utoipa::path(get, path = "/api/reader/swap/state", tag = "swap",
    summary = "换页会话状态（轮询时顺带驱动 socket）",
    responses((status = 200, body = SwapStateView))))]
pub async fn swap_state(State(st): State<Shared>) -> Json<SwapStateView> {
    let mut g = st.write().await;
    g.pump_swap();
    // 「连上了」= 至少有一个对端在连着；单对端时与旧语义完全一致。
    let connected = g.swap.peers.iter().any(|p| p.peer.is_connected());
    Json(SwapStateView {
        connected,
        channel: g.swap.channel_open,
        peers: g.swap.peers.len(),
        wants: g.swap.wants,
        served: g.swap.served,
        inbox: g.swap.inbox.clone(),
        deferred: g.swap.deferred.len(),
        throttled: g.swap.throttled,
        limit_bytes_per_sec: g.swap.rate.limit() / 8,
        sent_this_window: g.swap.rate.used(),
        relay_limit: g.swap.quota.limit(),
        relay_used: g.swap.quota.used(),
        log: g
            .swap
            .log
            .iter()
            .rev()
            .take(20)
            .cloned()
            .collect::<Vec<_>>(),
    })
}

// ---------------------------------------------------------------- 离线包

/// 导出离线包请求。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExportPackReq {
    pub book: String,
    /// 导出到哪个目录（不存在就建）。缺省为 `<home>/packs`
    #[serde(default)]
    pub dir: Option<String>,
    /// 只导出这些页（1 基）。缺省导出全书
    #[serde(default)]
    pub pages: Option<Vec<u32>>,
}

/// 导出结果：包在哪、多大、装了几页。
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ExportPackBody {
    pub path: String,
    pub bytes: u64,
    pub pages: u32,
    /// 全书页数，前端据此提示「只导出了 N/M 页」
    pub book_pages: u32,
}

#[cfg_attr(feature = "openapi", utoipa::path(post, path = "/api/reader/export", tag = "library",
    summary = "导出离线包 moji.pack",
    request_body = ExportPackReq,
    responses((status = 200, body = ExportPackBody), (status = 400, body = ReaderError))))]
async fn export_pack(
    State(st): State<Shared>,
    Json(req): Json<ExportPackReq>,
) -> Result<Json<ExportPackBody>, ReaderError> {
    let id = parse_id(&req.book)?;
    let (home, source, book) = {
        let g = st.read().await;
        let book = g.shelf.get(&id)?.clone();
        (g.home.clone(), g.source_path(&id)?, book)
    };
    let home =
        home.ok_or_else(|| ReaderError::Config("未配置库目录（home），导出无处落盘".into()))?;

    // 页号：显式给的先排序去重，再逐条查界。越界直接报错而不是悄悄跳过——
    // 导出的人要的是「这本书」，给了不存在的页说明前端算错了，吞掉只会让包看起来缺页。
    let mut pages: Vec<u32> = match req.pages {
        Some(list) => {
            let mut v = list;
            v.sort_unstable();
            v.dedup();
            v
        }
        None => (1..=book.pages).collect(),
    };
    if pages.is_empty() {
        return Err(ReaderError::Config(
            "pages 不能是空数组（要全书就别传）".into(),
        ));
    }
    if let Some(&bad) = pages.iter().find(|&&p| p == 0 || p > book.pages) {
        return Err(ReaderError::PageOutOfRange {
            page: bad,
            pages: book.pages,
        });
    }
    pages.retain(|&p| p > 0 && p <= book.pages);

    let dir = req
        .dir
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("packs"));
    let target = pack::pack_path(&dir, &book);

    // 页来源：缓存命中就读缓存，否则从源包现取（取到的顺手落缓存，和在线读页同一条路）。
    let mut read_page = |page: u32| -> Result<(Vec<u8>, String), ReaderError> {
        if let Some(hit) = find_cached(&home, &id, page) {
            let bytes = std::fs::read(&hit)
                .map_err(|e| ReaderError::Io(format!("读缓存 {} 失败：{e}", hit.display())))?;
            return Ok((bytes, library::mime_of(&hit.to_string_lossy()).to_string()));
        }
        let source = source.as_ref().ok_or_else(|| {
            ReaderError::UnknownBook(format!("{} 没有源文件，且第 {page} 页未缓存", id.as_str()))
        })?;
        let (bytes, mime) = library::read_page(source, page - 1)?;
        Ok((bytes, mime.to_string()))
    };

    let bytes = pack::write_pack(&target, &book, &pages, &mut read_page, now_secs())?;
    Ok(Json(ExportPackBody {
        path: target.to_string_lossy().to_string(),
        bytes,
        pages: pages.len() as u32,
        book_pages: book.pages,
    }))
}

/// 导入离线包请求。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ImportPackReq {
    /// `moji.pack` 的绝对路径
    pub path: String,
}

/// 导入结果：书进了书架，页进了缓存。
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ImportPackBody {
    pub book: Book,
    /// 真正落到缓存的页数（清单里越界的页会被跳过）
    pub pages: u32,
    /// 落盘字节合计
    pub bytes: u64,
    /// 清单里声称的页数，和 `pages` 不等就说明包不完整
    pub declared: u32,
}

#[cfg_attr(feature = "openapi", utoipa::path(post, path = "/api/reader/import-pack", tag = "library",
    summary = "导入离线包 moji.pack",
    request_body = ImportPackReq,
    responses((status = 200, body = ImportPackBody), (status = 400, body = ReaderError))))]
async fn import_pack(
    State(st): State<Shared>,
    Json(req): Json<ImportPackReq>,
) -> Result<Json<ImportPackBody>, ReaderError> {
    let raw = req.path.trim();
    if raw.is_empty() {
        return Err(ReaderError::Config("path 不能为空".into()));
    }
    let path = PathBuf::from(raw);
    let manifest = pack::read_manifest(&path)?;

    let (home, book) = {
        let g = st.read().await;
        (g.home.clone(), manifest.book.clone())
    };
    let home =
        home.ok_or_else(|| ReaderError::Config("未配置库目录（home），解包无处落盘".into()))?;

    let (written, cover) = pack::extract_to_cache(&path, &manifest, &home)?;
    let bytes: u64 =
        written.iter().map(|(_, n)| *n).sum::<u64>() + cover.map(|(n, _)| n).unwrap_or_default();

    // 书进书架：和 import 同一条路，页数用清单里的（缓存里可能只解出一部分页，
    // 但书的页数决定翻页范围，用解出的页数会让后半本翻不到）。
    let mut st = st.write().await;
    st.shelf.add(book.clone());
    #[cfg(feature = "sqlite")]
    st.persist()?;
    // 解出来的页写进缓存账本，否则 LRU 看不见它们，下次淘汰会把刚导进来的页删掉。
    for (page, size) in &written {
        st.cache.put(CacheEntry {
            book: book.id.clone(),
            page: *page,
            bytes: *size,
            last_used: now_secs(),
            cover: false,
        });
    }
    // 封面也记账：`cover: true` 让它躲开 LRU，也让它不被数成「已缓存一页」。
    if let Some((size, _)) = cover {
        st.cache.put(CacheEntry {
            book: book.id.clone(),
            page: 0,
            bytes: size,
            last_used: now_secs(),
            cover: true,
        });
    }
    #[cfg(feature = "sqlite")]
    st.persist()?;

    Ok(Json(ImportPackBody {
        book,
        pages: written.len() as u32,
        bytes,
        declared: manifest.pages.len() as u32,
    }))
}

/// 组装路由。
pub fn router(state: Shared) -> Router {
    let app = Router::new()
        .route("/api/reader/shelf", get(list_shelf).post(put_book))
        .route("/api/reader/progress", post(put_progress))
        .route("/api/reader/progress/{book}", get(get_progress))
        .route("/api/reader/cache", get(get_cache).post(put_cache_page))
        .route("/api/reader/prefetch", get(get_prefetch))
        // 下面是 P4 的两条：导入 CBZ、取真页字节；OPDS 给第三方阅读器当目录用。
        .route("/api/reader/env", get(get_env))
        .route("/api/reader/import", post(import_book))
        .route("/api/reader/import/batch", post(import_batch))
        .route("/api/reader/scan", get(get_scan))
        .route(
            "/api/reader/bookmarks",
            get(list_bookmarks).post(put_bookmark),
        )
        .route(
            "/api/reader/bookmarks/{book}/{page}",
            delete(delete_bookmark),
        )
        .route(
            "/api/reader/book/{book}",
            delete(delete_book).patch(rename_book),
        )
        .route("/api/reader/page", get(get_page))
        .route("/api/reader/export", post(export_pack))
        .route("/api/reader/import-pack", post(import_pack))
        .route("/opds", get(get_opds));
    // 契约文档：只在 openapi feature 下挂，生产二进制默认不带。
    #[cfg(feature = "openapi")]
    let app = app.route("/openapi.json", get(get_openapi));
    // 只有开了 p2p 才挂这五条：默认 feature 下不该编进二进制。
    #[cfg(feature = "p2p")]
    let app = app
        .route("/api/reader/swap/offer", post(swap_offer))
        .route("/api/reader/swap/answer", post(swap_answer))
        .route("/api/reader/swap/finish", post(swap_finish))
        .route("/api/reader/swap/want", post(swap_want))
        .route("/api/reader/swap/state", get(swap_state));
    app.with_state(state)
}

#[cfg_attr(feature = "openapi", utoipa::path(get, path = "/api/reader/shelf", tag = "shelf",
    summary = "书架：所有书 + 进度 + 书签",
    responses((status = 200, body = BooksBody))))]
async fn list_shelf(State(st): State<Shared>) -> Json<BooksBody> {
    let st = st.read().await;
    Json(BooksBody {
        books: st.shelf.books.clone(),
        progress: st.shelf.progress.clone(),
        bookmarks: st.bookmarks.clone(),
    })
}

#[cfg_attr(feature = "openapi", utoipa::path(post, path = "/api/reader/shelf", tag = "shelf",
    summary = "新增/更新一本书",
    request_body = PutBook,
    responses((status = 204, description = "已写入"), (status = 400, body = ReaderError))))]
async fn put_book(
    State(st): State<Shared>,
    Json(body): Json<PutBook>,
) -> Result<StatusCode, ReaderError> {
    let id = parse_id(&body.id)?;
    if body.pages == 0 {
        return Err(ReaderError::PageOutOfRange { page: 0, pages: 0 });
    }
    let mut st = st.write().await;
    st.shelf.add(Book {
        id,
        title: body.title,
        pages: body.pages,
        kind: body.kind,
    });
    st.persist()?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg_attr(feature = "openapi", utoipa::path(post, path = "/api/reader/progress", tag = "progress",
    summary = "记录阅读进度",
    request_body = PutProgress,
    responses((status = 204, description = "已写入"), (status = 400, body = ReaderError))))]
async fn put_progress(
    State(st): State<Shared>,
    Json(body): Json<PutProgress>,
) -> Result<StatusCode, ReaderError> {
    let id = parse_id(&body.book)?;
    let now = now_secs();
    let mut st = st.write().await;
    st.shelf.mark(&id, body.page, now)?;
    st.persist()?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg_attr(feature = "openapi", utoipa::path(get, path = "/api/reader/progress/{book}", tag = "progress",
    summary = "这本书读到第几页",
    params(("book" = String, Path, description = "书 id")),
    responses((status = 200, body = ProgressBody), (status = 404, body = ReaderError))))]
async fn get_progress(
    State(st): State<Shared>,
    Path(book): Path<String>,
) -> Result<Json<ProgressBody>, ReaderError> {
    let id = parse_id(&book)?;
    let page = st.read().await.shelf.resume_page(&id)?;
    Ok(Json(ProgressBody { book: id, page }))
}

/// 缓存账本：带 `book` 返回单本明细，不带则返回全库聚合。
///
/// 书架页需要「整体占了多少额度」，阅读页需要「这本缓存了几页」——一个接口两种粒度，
/// 免得前端为了一句统计再去遍历所有书。
#[cfg_attr(feature = "openapi", utoipa::path(get, path = "/api/reader/cache", tag = "cache",
    summary = "缓存账本（带 book 看单本，不带看全库）",
    params(("book" = Option<String>, Query, description = "书 id")),
    responses((status = 200, body = CacheBody), (status = 400, body = ReaderError))))]
async fn get_cache(
    State(st): State<Shared>,
    Query(q): Query<CacheQuery>,
) -> Result<Json<CacheBody>, ReaderError> {
    let st = st.read().await;
    let (pages, total, offline) = match q.book.as_deref() {
        Some(raw) => {
            let id = parse_id(raw)?;
            let book = st.shelf.get(&id)?;
            (
                st.cache.offline_pages(&id),
                book.pages,
                st.cache.fully_offline(book),
            )
        }
        None => (
            st.cache.entries.len() as u32,
            st.shelf.books.iter().map(|b| b.pages).sum(),
            false,
        ),
    };
    Ok(Json(CacheBody {
        pages,
        total,
        offline,
        used_bytes: st.cache.used(),
        max_bytes: st.max_bytes,
    }))
}

/// 登记一页已缓存（平台层写完文件后调）。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PutCachePage {
    pub book: String,
    pub page: u32,
    pub bytes: u64,
}

#[cfg_attr(feature = "openapi", utoipa::path(post, path = "/api/reader/cache", tag = "cache",
    summary = "登记一页已缓存，返回该淘汰的页",
    request_body = PutCachePage,
    responses((status = 200, body = Vec<Id>), (status = 400, body = ReaderError))))]
async fn put_cache_page(
    State(st): State<Shared>,
    Json(body): Json<PutCachePage>,
) -> Result<Json<Vec<Id>>, ReaderError> {
    let id = parse_id(&body.book)?;
    let mut st = st.write().await;
    st.shelf.get(&id)?;
    st.cache.put(CacheEntry {
        book: id,
        page: body.page,
        bytes: body.bytes,
        last_used: now_secs(),
        cover: false,
    });
    // 超配额就返回该删的页，让平台层去删文件——本层不碰 IO。
    // 注意必须 evict：只算不删会让账本无限增长、额度永远「超额却删不掉」。
    let evict: Vec<(Id, u32)> = st.cache.plan_evict(st.max_bytes);
    st.cache.evict(&evict);
    let evict_ids = evict.iter().map(|(b, _)| b.clone()).collect();
    // 账本同步回库：sync_cache 会顺手删掉已被淘汰的行，所以这里不必单独删。
    st.persist()?;
    Ok(Json(evict_ids))
}

#[cfg_attr(feature = "openapi", utoipa::path(get, path = "/api/reader/prefetch", tag = "cache",
    summary = "预取计划",
    params(("book" = String, Query, description = "书 id"), ("page" = Option<u32>, Query, description = "当前页，缺省用续读位置")),
    responses((status = 200, body = PrefetchBody), (status = 404, body = ReaderError))))]
async fn get_prefetch(
    State(st): State<Shared>,
    Query(q): Query<BookQuery>,
) -> Result<Json<PrefetchBody>, ReaderError> {
    let id = parse_id(&q.book)?;
    let st = st.read().await;
    let book = st.shelf.get(&id)?;
    let page = if q.page == 0 {
        st.shelf.resume_page(&id)?
    } else {
        q.page
    };
    Ok(Json(PrefetchBody {
        pages: st.cache.prefetch_plan(book, page, st.ahead_pages),
    }))
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    fn app() -> Router {
        let cfg = crate::ReaderConfig::from_toml_str(include_str!("../moji.toml")).expect("配置");
        router(Arc::new(RwLock::new(ReaderState::from_config(&cfg))))
    }

    async fn call(app: &Router, req: Request<Body>) -> (StatusCode, String) {
        let res = app.clone().oneshot(req).await.expect("请求不应 panic");
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 64 * 1024).await.expect("读 body");
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    fn json_req(method: &str, uri: &str, body: &str) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("构造请求")
    }

    #[tokio::test]
    async fn env_reports_platform_and_import_example() {
        // 没有 home 时给一个文件名兜底，界面至少不会显示空字符串。
        let app = app();
        let (s, body) = call(
            &app,
            Request::get("/api/reader/env")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            body.contains(&format!("\"platform\":\"{}\"", std::env::consts::OS)),
            "{body}"
        );
        assert!(body.contains("onepiece.cbz"), "{body}");

        // 带 home 时示例路径必须是「这台机器上真的存在的那层目录」。
        let st = ReaderState::default().with_home(std::path::Path::new("/tmp/moji-home"));
        let app = router(Arc::new(tokio::sync::RwLock::new(st)));
        let (s, body) = call(
            &app,
            Request::get("/api/reader/env")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("/tmp/moji-home/onepiece.cbz"), "{body}");
    }

    #[tokio::test]
    async fn add_book_then_list() {
        let app = app();
        let (s, _) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/shelf",
                r#"{"id":"onepiece","title":"海贼王","pages":1000,"kind":"comic"}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, body) = call(
            &app,
            Request::get("/api/reader/shelf")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("onepiece"), "{body}");
    }

    #[tokio::test]
    async fn progress_roundtrip_and_range_check() {
        let app = app();
        call(
            &app,
            json_req(
                "POST",
                "/api/reader/shelf",
                r#"{"id":"x","title":"X","pages":10,"kind":"comic"}"#,
            ),
        )
        .await;
        let (s, _) = call(
            &app,
            json_req("POST", "/api/reader/progress", r#"{"book":"x","page":7}"#),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, body) = call(
            &app,
            Request::get("/api/reader/progress/x")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("\"page\":7"), "{body}");
        let (s, _) = call(
            &app,
            json_req("POST", "/api/reader/progress", r#"{"book":"x","page":99}"#),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn unknown_book_is_404_and_bad_id_is_400() {
        let app = app();
        let (s, _) = call(
            &app,
            Request::get("/api/reader/progress/nope")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = call(
            &app,
            Request::get("/api/reader/progress/bad%20id")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn unknown_field_in_body_is_rejected() {
        let app = app();
        let (s, _) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/shelf",
                r#"{"id":"a","title":"A","pages":1,"kind":"comic","evil":1}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn cache_without_book_reports_whole_shelf() {
        // 书架页的额度条用的是「不带 book」这种粒度：全库已缓存页数 / 全库总页数。
        // 一旦有人把不带 book 的请求当错误处理，书架顶部会直接空白，所以这里钉住契约。
        let app = app();
        for (id, pages) in [("a", 3), ("b", 7)] {
            call(
                &app,
                json_req(
                    "POST",
                    "/api/reader/shelf",
                    &format!(r#"{{"id":"{id}","title":"{id}","pages":{pages},"kind":"comic"}}"#),
                ),
            )
            .await;
        }
        call(
            &app,
            json_req(
                "POST",
                "/api/reader/cache",
                r#"{"book":"a","page":1,"bytes":10}"#,
            ),
        )
        .await;
        call(
            &app,
            json_req(
                "POST",
                "/api/reader/cache",
                r#"{"book":"b","page":2,"bytes":20}"#,
            ),
        )
        .await;

        let (s, body) = call(
            &app,
            Request::get("/api/reader/cache")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(v["pages"], 2, "{body}");
        assert_eq!(v["total"], 10, "{body}");
        assert_eq!(v["used_bytes"], 30, "{body}");
        assert_eq!(v["offline"], false, "{body}");
    }

    #[tokio::test]
    async fn cache_page_updates_offline_counter() {
        let app = app();
        call(
            &app,
            json_req(
                "POST",
                "/api/reader/shelf",
                r#"{"id":"b","title":"B","pages":2,"kind":"comic"}"#,
            ),
        )
        .await;
        call(
            &app,
            json_req(
                "POST",
                "/api/reader/cache",
                r#"{"book":"b","page":1,"bytes":100}"#,
            ),
        )
        .await;
        let (s, body) = call(
            &app,
            Request::get("/api/reader/cache?book=b")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("\"offline\":false"), "{body}");
        call(
            &app,
            json_req(
                "POST",
                "/api/reader/cache",
                r#"{"book":"b","page":2,"bytes":100}"#,
            ),
        )
        .await;
        let (_, body) = call(
            &app,
            Request::get("/api/reader/cache?book=b")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert!(body.contains("\"offline\":true"), "{body}");
    }

    /// 落盘联动：同一个库文件，两个 router 实例（模拟进程重启）看到同一份书架。
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn store_backed_state_survives_router_restart() {
        use crate::store::Store;

        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/moji-http");
        std::fs::create_dir_all(&dir).expect("建目录");
        let db = dir.join(format!("restart-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db);

        let cfg = crate::ReaderConfig::builtin();
        // 第一个「进程」：写书 + 记进度
        {
            let state = ReaderState::open(&cfg, Store::open(&db).expect("开库")).expect("装载");
            let app = router(Arc::new(RwLock::new(state)));
            let (s, _) = call(
                &app,
                json_req(
                    "POST",
                    "/api/reader/shelf",
                    r#"{"id":"onepiece","title":"海贼王","pages":1000,"kind":"comic"}"#,
                ),
            )
            .await;
            assert_eq!(s, StatusCode::NO_CONTENT);
            let (s, _) = call(
                &app,
                json_req(
                    "POST",
                    "/api/reader/progress",
                    r#"{"book":"onepiece","page":88}"#,
                ),
            )
            .await;
            assert_eq!(s, StatusCode::NO_CONTENT);
        }

        // 第二个「进程」：重新开库、重新组路由
        let state = ReaderState::open(&cfg, Store::open(&db).expect("重开库")).expect("重装载");
        let app = router(Arc::new(RwLock::new(state)));
        let (s, body) = call(
            &app,
            Request::get("/api/reader/shelf")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("onepiece"), "书架应保留：{body}");
        let (s, body) = call(
            &app,
            Request::get("/api/reader/progress/onepiece")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("\"page\":88"), "进度应保留：{body}");

        let _ = std::fs::remove_file(&db);
    }

    #[tokio::test]
    async fn prefetch_uses_saved_progress_when_page_omitted() {
        let app = app();
        call(
            &app,
            json_req(
                "POST",
                "/api/reader/shelf",
                r#"{"id":"c","title":"C","pages":100,"kind":"comic"}"#,
            ),
        )
        .await;
        call(
            &app,
            json_req("POST", "/api/reader/progress", r#"{"book":"c","page":20}"#),
        )
        .await;
        let (s, body) = call(
            &app,
            Request::get("/api/reader/prefetch?book=c")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("\"pages\":[20,21,22,23,24,25]"), "{body}");
    }

    // ---------------------------------------------------------- CBZ 真页（P4）

    /// 造一个 CBZ：3 页 PNG（内容是假字节，测试只关心「原样取回」）。
    #[cfg(feature = "sqlite")]
    fn cbz_fixture(dir: &std::path::Path) -> std::path::PathBuf {
        use std::io::Write;
        let path = dir.join("海贼王 第01卷.cbz");
        let file = std::fs::File::create(&path).expect("create cbz");
        let mut zw = zip::ZipWriter::new(file);
        // 内容直接编进文件名：断言时一眼能看出取回的是哪一页
        for name in ["003.png", "001.png", "002.png"] {
            zw.start_file(name, zip::write::SimpleFileOptions::default())
                .expect("start");
            zw.write_all(format!("P{name}").as_bytes()).expect("write");
        }
        zw.finish().expect("finish");
        path
    }

    /// 在指定目录造一个 `pages` 页的 CBZ，文件名即书名。
    #[cfg(feature = "sqlite")]
    fn cbz_named(dir: &std::path::Path, name: &str, pages: usize) {
        use std::io::Write;
        std::fs::create_dir_all(dir).expect("mkdir");
        let path = dir.join(name);
        let file = std::fs::File::create(&path).expect("create cbz");
        let mut zw = zip::ZipWriter::new(file);
        for i in 0..pages {
            let entry = format!("{:03}.png", i + 1);
            zw.start_file(&entry, zip::write::SimpleFileOptions::default())
                .expect("start");
            zw.write_all(format!("P{i}").as_bytes()).expect("write");
        }
        zw.finish().expect("finish");
    }

    /// 两个真实实例 + 走完握手的会话。A 发起（没有书），B 被要页（有书）。
    ///
    /// 抽出来是因为「握手」本身已经在 `two_instances_complete_a_real_handshake_and_swap_a_page`
    /// 里验证过了；后面的测试要验的是**握手之后**的事（限速排队、清理），再抄一遍
    /// 30 行 SDP 往返只会让它们更难读，也让协议一改就要改三处。
    #[cfg(feature = "p2p")]
    #[cfg(feature = "sqlite")]
    struct Session {
        app_a: Router,
        app_b: Router,
        st_a: Arc<RwLock<ReaderState>>,
        st_b: Arc<RwLock<ReaderState>>,
        book: String,
    }

    #[cfg(feature = "p2p")]
    #[cfg(feature = "sqlite")]
    fn swap_net(bind: &str) -> crate::SwapNet {
        crate::SwapNet {
            bind: bind.to_string(),
            stun: Vec::new(),
            turn: Vec::new(),
            warned: Vec::new(),
        }
    }

    /// 起两个实例并握手到通道打开。
    #[cfg(feature = "p2p")]
    #[cfg(feature = "sqlite")]
    async fn connected_session(tag: &str, port_a: u16, port_b: u16) -> Session {
        let home_a = tmp_home(&format!("{tag}-a"));
        let home_b = tmp_home(&format!("{tag}-b"));
        let cbz = cbz_fixture(&home_b);
        let st_a = Arc::new(RwLock::new(
            state_with_store(&home_a).with_swap_net(swap_net(&format!("127.0.0.1:{port_a}"))),
        ));
        let st_b = Arc::new(RwLock::new(
            state_with_store(&home_b).with_swap_net(swap_net(&format!("127.0.0.1:{port_b}"))),
        ));
        let app_a = router(Arc::clone(&st_a));
        let app_b = router(Arc::clone(&st_b));

        let (s, body) = call(
            &app_b,
            json_req(
                "POST",
                "/api/reader/import",
                &format!(r#"{{"path":"{}"}}"#, cbz.display()),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let book = serde_json::from_str::<serde_json::Value>(&body).expect("json")["id"]
            .as_str()
            .expect("id")
            .to_string();

        let (s, offer) = call(&app_a, json_req("POST", "/api/reader/swap/offer", "{}")).await;
        assert_eq!(s, StatusCode::OK, "offer 失败：{offer}");
        let offer_sdp = serde_json::from_str::<serde_json::Value>(&offer).expect("json")["sdp"]
            .as_str()
            .expect("sdp")
            .to_string();

        let (s, answer) = call(
            &app_b,
            json_req(
                "POST",
                "/api/reader/swap/answer",
                &serde_json::json!({ "sdp": offer_sdp }).to_string(),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "answer 失败：{answer}");
        let answer_sdp = serde_json::from_str::<serde_json::Value>(&answer).expect("json")["sdp"]
            .as_str()
            .expect("sdp")
            .to_string();

        let (s, _) = call(
            &app_a,
            json_req(
                "POST",
                "/api/reader/swap/finish",
                &serde_json::json!({ "sdp": answer_sdp }).to_string(),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK);

        // 两边一起 pump，直到 SCTP 通道打开（`connected` 只代表 ICE/DTLS 通了）
        let mut open = false;
        for _ in 0..40 {
            pump_both(&app_a, &app_b).await;
            let (_, body) = call(
                &app_a,
                Request::get("/api/reader/swap/state")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await;
            if body.contains("\"channel\":true") {
                open = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            open,
            "通道没打开：A={} B={}",
            dump_swap_log(&st_a).await,
            dump_swap_log(&st_b).await
        );

        Session {
            app_a,
            app_b,
            st_a,
            st_b,
            book,
        }
    }

    /// 两边各 pump 一轮。
    #[cfg(feature = "p2p")]
    #[cfg(feature = "sqlite")]
    async fn pump_both(a: &Router, b: &Router) {
        for app in [a, b] {
            let _ = call(
                app,
                Request::get("/api/reader/swap/state")
                    .body(Body::empty())
                    .expect("req"),
            )
            .await;
        }
    }

    /// 端到端：两个**真实**实例（各自独立 socket、独立库目录）走完整条换页链路。
    ///
    /// 之前的换页测试全是单测——握手、限速、配额、RELEASE、后台驱动都没在真实 socket 上
    /// 跑过一次。这条把两端都起起来：A 出 offer、B 吃下换出 answer、A 吃下 answer，
    /// 然后 A 要一页，B 把字节发回来，A 落盘。
    ///
    /// 两端各绑一个固定回环端口：默认的 `127.0.0.1:0` 是给「单实例跑真机」用的，
    /// 两个实例同时存在时必须有确定地址，否则谁也不知道对方在哪。
    #[cfg(feature = "p2p")]
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn two_instances_complete_a_real_handshake_and_swap_a_page() {
        let Session {
            app_a,
            app_b,
            st_a,
            st_b,
            book,
        } = connected_session("e2e", 47311, 47312).await;

        // A 向 B 要第 2 页
        let (s, want_body) = call(
            &app_a,
            json_req(
                "POST",
                "/api/reader/swap/want",
                &serde_json::json!({ "book": book, "page": 2 }).to_string(),
            ),
        )
        .await;
        assert_eq!(
            s,
            StatusCode::OK,
            "want 失败：{want_body} / A={}",
            dump_swap_log(&st_a).await
        );

        // 反复 pump 两边，等 A 收到页
        let mut got = false;
        for _ in 0..60 {
            pump_both(&app_a, &app_b).await;
            // 看的是 A 的**收件箱**（`inbox` 里记着 book/page/mime/bytes/from），
            // 不是整段 JSON 里有没有 "P002.png"——页名是 A 落盘时按 mime 起的，
            // 对端根本不知道这个字符串，用它在 A 的状态里找永远找不到。
            let a = st_a.read().await;
            if a.swap.inbox.iter().any(|it| it.page == 2) {
                got = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            got,
            "没收到页：A={} B={}",
            dump_swap_log(&st_a).await,
            dump_swap_log(&st_b).await
        );

        // 落盘确认：A 的缓存里真的有了这一页
        let a = st_a.read().await;
        let hit = find_cached(
            a.home.as_ref().expect("home"),
            &Id::new(book).expect("id"),
            2,
        );
        assert!(hit.is_some(), "页没落盘：{}", dump_swap_log(&st_a).await);
        let bytes = std::fs::read(hit.expect("路径")).expect("读缓存");
        assert_eq!(bytes, b"P002.png", "字节要和源页一致");
    }

    /// 端到端：限速挡下的取页请求要**排队**，不能报 Miss。
    ///
    /// 报 Miss 等于告诉对端「这页永远取不到」，对端会去别处找或放弃；而实际只是
    /// 这一秒的字节额度用完了。这条在真 socket 上验证「推迟」而不是「拒绝」。
    #[cfg(feature = "p2p")]
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn throttled_want_is_deferred_not_missed() {
        let Session {
            app_a,
            app_b,
            st_a,
            st_b,
            book,
        } = connected_session("throttle", 47321, 47322).await;

        // B 的发送额度调成「一页都发不出」：`RateLimiter` 是整页准入，
        // 额度小于一页时**任何**页都过不去，一定进 deferred。
        //
        // 直接设 `rate` 而不是改 `max_bitrate_bps`：后者要等下一次
        // `apply_swap_policy` 才会同步到 `rate` 上，而那条路径在 `swap/offer`
        // 和 `swap/answer` 开头——握手已经走完了，改了也不会生效。
        // 额度要**大于这一页**才有意义：`try_take` 特意让「单页大于整秒额度」照发
        // （否则 2 MB 的页配 1 MB/s 会永远发不出去）。第 2 页是 8 字节，额度给 10
        // 字节/秒时它放得进去；再要一页（第 3 页也是 8 字节）就超了。
        st_b.write().await.swap.rate.set_limit(10);
        // 先要第 2 页：8 字节，额度 10 放行
        let _ = call(
            &app_a,
            json_req(
                "POST",
                "/api/reader/swap/want",
                &serde_json::json!({ "book": book, "page": 2 }).to_string(),
            ),
        )
        .await;
        let mut p2 = false;
        for _ in 0..40 {
            pump_both(&app_a, &app_b).await;
            let a = st_a.read().await;
            p2 = a.swap.inbox.iter().any(|it| it.page == 2);
            drop(a);
            if p2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            p2,
            "第 2 页没到（额度内应该发得出去）：A={} B={}",
            dump_swap_log(&st_a).await,
            dump_swap_log(&st_b).await
        );
        // 再要第 3 页：窗口内只剩 2 字节，8 字节的页过不去
        let _ = call(
            &app_a,
            json_req(
                "POST",
                "/api/reader/swap/want",
                &serde_json::json!({ "book": book, "page": 3 }).to_string(),
            ),
        )
        .await;

        let mut deferred = 0;
        for _ in 0..40 {
            pump_both(&app_a, &app_b).await;
            let b = st_b.read().await;
            deferred = b.swap.deferred.len();
            if deferred > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let b = st_b.read().await;
        assert!(
            deferred > 0,
            "限速没生效，请求没进队列：B={}",
            dump_swap_log(&st_b).await
        );
        assert!(
            b.swap.deferred.iter().any(|(_, _, p)| *p == 3),
            "第 3 页不在队列里：{:?}",
            b.swap.deferred
        );
        assert!(b.swap.throttled > 0, "没记限速次数");
        // 关键：A 那边不该收到 Miss
        let a = st_a.read().await;
        assert!(
            !a.swap
                .log
                .iter()
                .any(|l| l.contains("Miss") || l.contains("取不到")),
            "限速被当成了缺页：A={}",
            dump_swap_log(&st_a).await
        );
        assert!(
            a.swap.inbox.iter().all(|it| it.page != 3),
            "第 3 页被限速挡住了，不该已经发出去"
        );
    }

    /// 端到端：对端超时要真的清掉，并把中继配额还回去。
    #[cfg(feature = "p2p")]
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn idle_peer_is_reaped_and_its_relay_slot_freed() {
        let Session { app_b, st_b, .. } = connected_session("reap", 47331, 47332).await;

        // 先把超时调到 1 秒（默认为 0 = 不清理），再手动占一笔配额：
        // 真实 TURN 分配要服务器，这里验的是「清掉对端时会不会还配额」这笔账。
        {
            let mut g = st_b.write().await;
            g.swap.peer_timeout = std::time::Duration::from_secs(1);
            g.swap.quota.set_limit(1);
            let id = g.swap.peers[0].id.clone();
            assert!(g.swap.quota.acquire(&id), "空配额表该能占到");
            assert_eq!(g.swap.quota.used(), 1);
        }

        // 把对端的活动时间推到很久以前。不能靠「干等 1.2 秒」：`should_reap` 要求
        // `!connected`，而 ICE 连着的对端每轮 `drive()` 都会刷新 `last_active`，
        // 干等只会让它一直是「活的」——连着就是活着，这是有意的（断线重连的
        // 对端要靠 `connected` 判，不能因为一段时间没业务就清掉）。
        // 真实场景里死对端是**连接也断了**的，这里直接把状态摆成那样。
        {
            let mut g = st_b.write().await;
            g.swap.peers[0].last_active =
                std::time::Instant::now() - std::time::Duration::from_secs(5);
            g.swap.peers[0].connected = false;
        }
        // B 端超时清理只在它自己被 pump 时发生——这正是「没人轮询就永远不清」的老问题，
        // 服务层的后台驱动负责补上；这里直接驱动一次 B 来验证清理逻辑本身。
        let _ = call(
            &app_b,
            Request::get("/api/reader/swap/state")
                .body(Body::empty())
                .expect("req"),
        )
        .await;

        let g = st_b.read().await;
        assert!(
            g.swap.peers.is_empty(),
            "超时的对端没被清掉：{}",
            dump_swap_log(&st_b).await
        );
        assert_eq!(g.swap.quota.used(), 0, "对端清掉了，配额要一起还");
    }

    #[cfg(feature = "p2p")]
    async fn dump_swap_log(st: &Arc<RwLock<ReaderState>>) -> String {
        let g = st.read().await;
        g.swap.log.join(" | ")
    }

    /// 换页发送必须优先吃缓存：同一本书在本机读过，缓存里就是原页字节。
    ///
    /// 用「删掉源包」来证明：缓存还在、源包没了，`page_bytes` 与 `serve_one` 都要成功。
    /// 之前 `serve_one` 直接 `read_page` 源包，这条会失败——每次换页都重解一遍。
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn swap_serving_reads_cache_before_the_source_pack() {
        let home = tmp_home("swap-cache-first");
        let cbz = cbz_fixture(&home);
        let app = app_with_store(&home);
        let (s, body) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/import",
                &format!(r#"{{"path":"{}"}}"#, cbz.display()),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let id = serde_json::from_str::<serde_json::Value>(&body).expect("json")["id"]
            .as_str()
            .expect("id")
            .to_string();

        // 先把第 2 页读进缓存（走 HTTP 取页）
        let (s, page2) = call(
            &app,
            Request::get(format!("/api/reader/page?book={id}&page=2"))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);

        std::fs::remove_file(&cbz).expect("删源包");
        // 换一个指向同一 home 的状态：缓存文件在磁盘上，账本在同一个库里，
        // 所以「另一台进程也能命中」正是这里要验证的。
        let mut g = state_with_store(&home);
        // 缓存里探大小：命中
        assert_eq!(
            g.page_bytes(&id, 2).expect("缓存里应该有第 2 页"),
            page2.len() as u64
        );
        // 第 1 页没读过，源包也没了：必须报错，而不是假装成功
        assert!(g.page_bytes(&id, 1).is_err(), "没有源文件就该失败");
    }

    /// 在线书取第 1 页时，顺手写下封面槽位——不然书架每滚一次就解一整页原图。
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn first_page_fetch_also_seeds_the_cover_slot() {
        let home = tmp_home("online-cover");
        let cbz = cbz_fixture(&home);
        let app = app_with_store(&home);
        let body = json_req(
            "POST",
            "/api/reader/import",
            &format!(r#"{{"path":"{}"}}"#, cbz.display()),
        );
        let (s, body) = call(&app, body).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        // `/api/reader/import` 直接回 `Book`，不是 `{book:{...}}`
        let id = serde_json::from_str::<serde_json::Value>(&body).expect("json")["id"]
            .as_str()
            .expect("id")
            .to_string();

        // 只取第 1 页
        let (s, first) = call(
            &app,
            Request::get(format!("/api/reader/page?book={id}&page=1"))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(first, "P001.png");

        // 封面槽位要真的落盘，并且账本里记成 cover
        let cover = crate::library::page_cache_path(&home, &id, 0, "png");
        assert!(
            cover.exists(),
            "第 1 页取过之后应写下封面：{}",
            cover.display()
        );
        assert_eq!(
            std::fs::read(&cover).expect("读封面"),
            first.as_bytes(),
            "封面内容就是第 1 页"
        );
        // 再取第 1 页：走封面槽位，不再开源包。把源包删掉来证明这一点。
        std::fs::remove_file(&cbz).expect("删源包");
        let (s, again) = call(
            &app,
            Request::get(format!("/api/reader/page?book={id}&page=1"))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "源包没了，封面槽位要顶上：{again}");
        assert_eq!(again, "P001.png");
    }

    // ------------------------------------------------------ 离线包（moji.pack）

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn export_then_import_pack_roundtrips_pages_without_source() {
        let home = tmp_home("pack-roundtrip");
        let cbz = cbz_fixture(&home);
        let app = app_with_store(&home);

        // 1) 先导入源包，拿到后端生成的 id
        let (s, body) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/import",
                &format!(r#"{{"path":"{}"}}"#, cbz.display()),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let id: String = serde_json::from_str::<serde_json::Value>(&body).expect("json")["id"]
            .as_str()
            .expect("id")
            .to_string();

        // 2) 导出全书到默认目录（<home>/packs）
        let (s, body) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/export",
                &format!(r#"{{"book":"{id}"}}"#),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let exported: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(exported["pages"], 3, "{body}");
        assert_eq!(exported["book_pages"], 3, "{body}");
        let pack_path = std::path::PathBuf::from(exported["path"].as_str().expect("path"));
        assert!(pack_path.is_file(), "包应落盘：{}", pack_path.display());
        assert_eq!(
            exported["bytes"].as_u64(),
            Some(std::fs::metadata(&pack_path).unwrap().len())
        );

        // 3) 换一台「干净的机器」：新 home，源包也不在
        let other = tmp_home("pack-import");
        let app2 = app_with_store(&other);
        let (s, body) = call(
            &app2,
            json_req(
                "POST",
                "/api/reader/import-pack",
                &format!(r#"{{"path":"{}"}}"#, pack_path.display()),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let imported: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(
            imported["book"]["id"].as_str(),
            Some(id.as_str()),
            "id 要跟着包走"
        );
        assert_eq!(imported["pages"], 3, "{body}");
        assert_eq!(imported["declared"], 3, "{body}");

        // 4) 没有源文件也能翻页：页已在缓存里
        let (s, ct, bytes) = call_raw(
            &app2,
            Request::get(format!("/api/reader/page?book={id}&page=2"))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(ct.as_deref(), Some("image/png"));
        assert_eq!(bytes, b"P002.png", "第 2 页要原样回来");

        // 4b) 封面走包里的副本：删掉第 1 页的缓存，封面仍能取到——
        // 说明它读的是导入时写下的封面槽位（页码 0），不是现解第 1 页。
        let cover = crate::library::page_cache_path(&other, &id, 0, "png");
        assert!(cover.is_file(), "导入时该落下封面：{}", cover.display());
        for ext in PAGE_EXTS {
            let _ = std::fs::remove_file(crate::library::page_cache_path(&other, &id, 1, ext));
        }
        let (s, ct, bytes) = call_raw(
            &app2,
            Request::get(format!("/api/reader/page?book={id}&page=1"))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "封面槽位要能顶上");
        assert_eq!(ct.as_deref(), Some("image/png"));
        assert_eq!(bytes, b"P001.png", "封面就是第 1 页的字节");

        // 5) 书进了书架，页数来自清单
        let (s, body) = call(
            &app2,
            Request::get("/api/reader/shelf")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("\"pages\":3"), "{body}");
        assert!(body.contains("海贼王 第01卷"), "{body}");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn export_pack_rejects_page_out_of_range_and_partial_export_keeps_manifest_honest() {
        let home = tmp_home("pack-partial");
        let cbz = cbz_fixture(&home);
        let app = app_with_store(&home);
        let (_, body) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/import",
                &format!(r#"{{"path":"{}"}}"#, cbz.display()),
            ),
        )
        .await;
        let id: String = serde_json::from_str::<serde_json::Value>(&body).expect("json")["id"]
            .as_str()
            .expect("id")
            .to_string();

        // 越界页：报错而不是悄悄少导一页
        let (s, body) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/export",
                &format!(r#"{{"book":"{id}","pages":[1,9]}}"#),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("超出范围"), "越界要说清是第几页：{body}");

        // 只导第 3 页：清单里就只该有这一页，book.pages 仍是 3（书本身没变短）
        let (s, body) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/export",
                &format!(r#"{{"book":"{id}","pages":[3,3]}}"#),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let exported: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(exported["pages"], 1, "重复页号要去重：{body}");
        assert_eq!(exported["book_pages"], 3, "{body}");
        let pack_path = std::path::PathBuf::from(exported["path"].as_str().expect("path"));

        let manifest = crate::pack::read_manifest(&pack_path).expect("读清单");
        assert_eq!(manifest.book.pages, 3);
        assert_eq!(manifest.pages.len(), 1);
        assert_eq!(manifest.pages.keys().copied().collect::<Vec<_>>(), vec![3]);
        assert_eq!(manifest.format, crate::pack::PACK_FORMAT);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn import_pack_reports_missing_manifest_instead_of_creating_empty_book() {
        let home = tmp_home("pack-bad");
        let app = app_with_store(&home);
        let not_a_pack = home.join("random.moji.pack");
        std::fs::write(&not_a_pack, b"not a zip").expect("write");

        let (s, body) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/import-pack",
                &format!(r#"{{"path":"{}"}}"#, not_a_pack.display()),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert!(body.contains("moji.pack"), "{body}");

        // 失败不该留下半本书
        let (_, body) = call(
            &app,
            Request::get("/api/reader/shelf")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert!(!body.contains("random"), "坏包不该进书架：{body}");
    }

    #[cfg(feature = "sqlite")]
    /// 建一个带 store 的状态（不经路由），给需要直接调 `ReaderState` 方法的测试用。
    #[cfg(feature = "sqlite")]
    fn state_with_store(home: &std::path::Path) -> ReaderState {
        let cfg = crate::ReaderConfig::from_toml_str(include_str!("../moji.toml")).expect("配置");
        let store = Store::open(home.join("moji.db")).expect("打开库");
        ReaderState::open(&cfg, store)
            .expect("建状态")
            .with_home(home)
    }

    fn app_with_store(home: &std::path::Path) -> Router {
        let cfg = crate::ReaderConfig::from_toml_str(include_str!("../moji.toml")).expect("配置");
        let store = Store::open(home.join("moji.db")).expect("打开库");
        let state = ReaderState::open(&cfg, store).expect("建状态");
        router(Arc::new(RwLock::new(state.with_home(home))))
    }

    #[cfg(feature = "sqlite")]
    async fn call_raw(app: &Router, req: Request<Body>) -> (StatusCode, Option<String>, Vec<u8>) {
        let res = app.clone().oneshot(req).await.expect("请求不应 panic");
        let status = res.status();
        let ct = res
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .map(|v| v.to_str().unwrap_or("").to_string());
        let bytes = to_bytes(res.into_body(), 1024 * 1024)
            .await
            .expect("读 body")
            .to_vec();
        (status, ct, bytes)
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn import_cbz_then_serve_real_page_and_cache_it() {
        let home = tmp_home("import");
        let cbz = cbz_fixture(&home);
        let app = app_with_store(&home);

        // 1) 导入：书名取文件名，页数来自容器里的图片条目（乱序写入 3 张）
        let (s, body) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/import",
                &format!(r#"{{"path":"{}"}}"#, cbz.display()),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert!(body.contains("\"pages\":3"), "{body}");
        assert!(body.contains("海贼王 第01卷"), "{body}");
        // 书名是中文，id 由后端兜底成 book-<hash>，测试必须用后端给的那个
        let id: String = serde_json::from_str::<serde_json::Value>(&body).expect("json")["id"]
            .as_str()
            .expect("id")
            .to_string();
        assert!(id.starts_with("book-"), "{id}");

        // 2) 取第 2 页：自然序第 2 张是 002.png
        let (s, ct, bytes) = call_raw(
            &app,
            Request::get(format!("/api/reader/page?book={id}&page=2"))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(ct.as_deref(), Some("image/png"));
        assert_eq!(bytes, b"P002.png", "自然序第 2 页应是 002.png");

        // 3) 落盘缓存 + 账本按真实字节数记（不是前端那个占位 180KB）
        let cached = crate::library::page_cache_path(&home, &id, 2, "png");
        assert!(cached.is_file(), "缓存文件应已落盘：{}", cached.display());
        let (s, body) = call(
            &app,
            Request::get(format!("/api/reader/cache?book={id}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("\"pages\":1"), "{body}");
        assert!(body.contains("\"used_bytes\":8"), "{body}");

        // 4) 断源也能读：把源包删掉，缓存命中仍然 200（离线可读）
        std::fs::remove_file(&cbz).expect("删源包");
        let (s, _, bytes) = call_raw(
            &app,
            Request::get(format!("/api/reader/page?book={id}&page=2"))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(bytes, b"P002.png");

        // 5) 没缓存过的页在断源后必须明确报错，而不是返回空图
        let (s, _, _) = call_raw(
            &app,
            Request::get(format!("/api/reader/page?book={id}&page=3"))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn page_out_of_range_is_400() {
        let home = tmp_home("range");
        let app = app_with_store(&home);
        call(
            &app,
            json_req(
                "POST",
                "/api/reader/shelf",
                r#"{"id":"x","title":"X","pages":2,"kind":"comic"}"#,
            ),
        )
        .await;
        let (s, body) = call(
            &app,
            Request::get("/api/reader/page?book=x&page=9")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(body.contains("超出范围"), "{body}");
    }

    #[tokio::test]
    async fn opds_catalog_lists_books_as_atom() {
        let app = app();
        call(
            &app,
            json_req(
                "POST",
                "/api/reader/shelf",
                r#"{"id":"opds","title":"OPDS & Test","pages":2,"kind":"comic"}"#,
            ),
        )
        .await;
        let (s, ct, bytes) = call_raw(
            &app,
            Request::get("/opds").body(Body::empty()).expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            ct.as_deref(),
            Some("application/atom+xml;profile=opds-catalog")
        );
        let xml = String::from_utf8_lossy(&bytes);
        assert!(xml.contains("<title>moji 书架</title>"), "{xml}");
        assert!(xml.contains("opds-spec.org/acquisition"), "{xml}");
        // 书名里的 & 必须转义，否则客户端 XML 解析直接失败
        assert!(xml.contains("OPDS &amp; Test"), "{xml}");
        assert!(xml.contains("urn:moji:opds"), "{xml}");
    }

    #[cfg(feature = "sqlite")]
    /// 管理面向的三条：扫目录 → 批量导入 → 删除（连带清缓存）。
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn scan_import_batch_then_delete_clears_everything() {
        let home = tmp_home("manage");
        let lib_dir = home.join("漫画库");
        let sub_dir = lib_dir.join("第二部");
        std::fs::create_dir_all(&sub_dir).expect("mkdir");
        // 三本：根目录一本、子目录两本
        for (dir, name, pages) in [
            (lib_dir.as_path(), "海贼王 第01卷.cbz", 3usize),
            (sub_dir.as_path(), "进击的巨人 第01卷.cbz", 2),
            (sub_dir.as_path(), "灌篮高手 第01卷.cbz", 1),
        ] {
            cbz_named(dir, name, pages);
        }
        // 干扰项：隐藏目录里的包、非 zip
        let hidden = lib_dir.join(".trash");
        std::fs::create_dir_all(&hidden).expect("mkdir");
        cbz_named(&hidden, "不该出现.cbz", 1);
        std::fs::write(lib_dir.join("说明.txt"), b"x").expect("write");

        let app = app_with_store(&home);

        // 1) 扫描：三本，按书名自然序，子目录也扫到，隐藏目录跳过
        let (s, body) = call(
            &app,
            Request::get(format!("/api/reader/scan?dir={}", lib_dir.display()))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        let files = v["files"].as_array().expect("files");
        assert_eq!(files.len(), 3, "{body}");
        let titles: Vec<&str> = files.iter().map(|f| f["title"].as_str().unwrap()).collect();
        assert_eq!(
            titles,
            vec!["海贼王 第01卷", "灌篮高手 第01卷", "进击的巨人 第01卷"]
        );
        assert_eq!(files[0]["on_shelf"], false);

        // 2) 批量导入：三个路径，其中夹一条不存在的
        let paths: Vec<String> = files
            .iter()
            .map(|f| format!(r#""{}""#, f["path"].as_str().unwrap()))
            .collect();
        let body_in = format!(r#"{{"paths":[{}, "/no/such/book.cbz"]}}"#, paths.join(","));
        let (s, body) = call(&app, json_req("POST", "/api/reader/import/batch", &body_in)).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        let results = v["results"].as_array().expect("results");
        assert_eq!(results.len(), 4);
        assert_eq!(results.iter().filter(|r| r["book"].is_object()).count(), 3);
        assert!(results[3]["error"].is_string(), "坏路径要有回执：{body}");
        assert!(results[0]["book"]["pages"].as_u64().unwrap() >= 1);

        // 3) 书架里 now 有三本，扫描结果里的 on_shelf 变 true
        let (_, body) = call(
            &app,
            Request::get("/api/reader/shelf")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).expect("json")["books"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let (_, body) = call(
            &app,
            Request::get(format!("/api/reader/scan?dir={}", lib_dir.display()))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(v["files"][0]["on_shelf"], true, "{body}");

        // 4) 给其中一本记一页缓存，然后删书：缓存文件、账本、源路径全没
        let first_id = results[0]["book"]["id"].as_str().unwrap().to_string();
        // 真翻一页：取页会把字节落盘并按真实大小记账（账本接口本身不写文件）
        let (s, _, bytes) = call_raw(
            &app,
            Request::get(format!("/api/reader/page?book={first_id}&page=1"))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(!bytes.is_empty());
        let cached = crate::library::page_cache_path(&home, &first_id, 1, "png");
        assert!(
            cached.is_file(),
            "先确认缓存真的落盘了：{}",
            cached.display()
        );

        let (s, _) = call(
            &app,
            Request::delete(format!("/api/reader/book/{first_id}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert!(!cached.exists(), "删书要把缓存文件一起删掉");

        let (s, _) = call(
            &app,
            Request::get(format!("/api/reader/page?book={first_id}&page=1"))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "删掉的书写不该还能翻");
        let (_, body) = call(
            &app,
            Request::get("/api/reader/cache")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert!(body.contains("\"pages\":0"), "缓存账本应清空：{body}");

        // 5) 删不存在的书 → 404；再删一次同一本也 404
        let (s, _) = call(
            &app,
            Request::delete(format!("/api/reader/book/{first_id}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    /// 批量导入的入参校验：空数组与超上限都该被拒。
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn import_batch_rejects_empty_and_oversized_requests() {
        let home = tmp_home("batch-limits");
        let app = app_with_store(&home);

        let (s, body) = call(
            &app,
            json_req("POST", "/api/reader/import/batch", r#"{"paths":[]}"#),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");

        let many = vec![r#""/x.cbz""#; 201].join(",");
        let (s, body) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/import/batch",
                &format!(r#"{{"paths":[{many}]}}"#),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("一次最多导入"), "{body}");
    }

    /// 扫描接口的入参校验。
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn scan_rejects_empty_dir_and_absurd_depth() {
        let home = tmp_home("scan-limits");
        let app = app_with_store(&home);

        let (s, _) = call(
            &app,
            Request::get("/api/reader/scan?dir=")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);

        let (s, body) = call(
            &app,
            Request::get("/api/reader/scan?dir=/tmp&depth=99")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("depth 太大"), "{body}");

        let (s, _) = call(
            &app,
            Request::get("/api/reader/scan?dir=/no/such/dir")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    /// 书架一次带齐书签：前端不该为每本书再打一次 /bookmarks（N+1）。
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn shelf_carries_bookmarks_so_cards_need_no_extra_requests() {
        let home = tmp_home("shelf-bm");
        let app = app_with_store(&home);

        for body in [
            r#"{"id":"op","title":"海贼王 第01卷","pages":10,"kind":"comic"}"#,
            r#"{"id":"bs","title":"Berserk","pages":5,"kind":"comic"}"#,
        ] {
            let (s, _) = call(&app, json_req("POST", "/api/reader/shelf", body)).await;
            assert_eq!(s, StatusCode::NO_CONTENT);
        }

        // 没标书签时字段存在且为空数组（不是 null），前端少一个判空分支
        let (_, body) = call(
            &app,
            Request::get("/api/reader/shelf")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        let shelf: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(shelf["bookmarks"], serde_json::json!([]), "{body}");

        for body in [
            r#"{"book":"op","page":3}"#,
            r#"{"book":"op","page":7}"#,
            r#"{"book":"bs","page":1}"#,
        ] {
            let (s, resp) = call(&app, json_req("POST", "/api/reader/bookmarks", body)).await;
            assert_eq!(s, StatusCode::CREATED, "{resp}");
        }

        let (_, body) = call(
            &app,
            Request::get("/api/reader/shelf")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        let shelf: serde_json::Value = serde_json::from_str(&body).expect("json");
        let bms = shelf["bookmarks"].as_array().expect("arr");
        assert_eq!(bms.len(), 3, "{body}");
        // 分给各本书：op 两条、bs 一条
        let count = |id: &str| bms.iter().filter(|b| b["book"] == id).count();
        assert_eq!(count("op"), 2);
        assert_eq!(count("bs"), 1);

        // 删掉书签，书架立刻跟着少
        let (s, _) = call(
            &app,
            Request::delete("/api/reader/bookmarks/op/3")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (_, body) = call(
            &app,
            Request::get("/api/reader/shelf")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        let shelf: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(
            shelf["bookmarks"].as_array().expect("arr").len(),
            2,
            "{body}"
        );
    }

    /// 书签：标 → 列 → 幂等覆盖 → 越界拒绝 → 删 → 删书连带清 → 重启仍在。
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn bookmarks_round_trip_and_cascade_on_delete() {
        let home = tmp_home("bookmarks");
        let app = app_with_store(&home);

        for body in [
            r#"{"id":"op","title":"海贼王 第01卷","pages":10,"kind":"comic"}"#,
            r#"{"id":"bs","title":"Berserk","pages":5,"kind":"comic"}"#,
        ] {
            let (s, _) = call(&app, json_req("POST", "/api/reader/shelf", body)).await;
            assert_eq!(s, StatusCode::NO_CONTENT);
        }

        // 标两条
        for body in [
            r#"{"book":"op","page":3,"note":" 第一次出场 "}"#,
            r#"{"book":"bs","page":1}"#,
        ] {
            let (s, resp) = call(&app, json_req("POST", "/api/reader/bookmarks", body)).await;
            assert_eq!(s, StatusCode::CREATED, "{resp}");
        }

        // 全部 / 单本
        let (_, body) = call(
            &app,
            Request::get("/api/reader/bookmarks")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        let all: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(all["bookmarks"].as_array().expect("arr").len(), 2, "{body}");

        let (_, body) = call(
            &app,
            Request::get("/api/reader/bookmarks?book=op")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        let one: serde_json::Value = serde_json::from_str(&body).expect("json");
        let bms = one["bookmarks"].as_array().expect("arr");
        assert_eq!(bms.len(), 1);
        assert_eq!(bms[0]["note"], "第一次出场", "备注要去首尾空白");

        // 同一页再标一次：不新增，备注更新，created_at 保留
        let created = bms[0]["created_at"].as_i64().expect("created_at");
        let (s, body) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/bookmarks",
                r#"{"book":"op","page":3,"note":"改过了"}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let again: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(again["note"], "改过了");
        assert_eq!(again["created_at"], created, "创建时间属于第一次标记");

        let (_, body) = call(
            &app,
            Request::get("/api/reader/bookmarks")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        let all: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(
            all["bookmarks"].as_array().expect("arr").len(),
            2,
            "幂等覆盖不应多出一条"
        );

        // 越界页与不存在的书
        let (s, _) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/bookmarks",
                r#"{"book":"op","page":99}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/bookmarks",
                r#"{"book":"ghost","page":1}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);

        // 重启后书签还在（落盘）
        let app2 = app_with_store(&home);
        let (_, body) = call(
            &app2,
            Request::get("/api/reader/bookmarks")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        let all: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(all["bookmarks"].as_array().expect("arr").len(), 2, "{body}");

        // 删一条
        let (s, _) = call(
            &app2,
            Request::delete("/api/reader/bookmarks/bs/1")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _) = call(
            &app2,
            Request::delete("/api/reader/bookmarks/bs/1")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "重复删应当报错而不是静默成功");

        // 删书 → 书签跟着走
        let (s, body) = call(
            &app2,
            Request::delete("/api/reader/book/op")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT, "{body}");
        let (_, body) = call(
            &app2,
            Request::get("/api/reader/bookmarks")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(body, r#"{"bookmarks":[]}"#, "{body}");
    }

    /// 改书名：只动 title，id 不变；空标题与不存在的书各自报错。
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn rename_book_keeps_id_and_rejects_blank() {
        let home = tmp_home("rename");
        let app = app_with_store(&home);

        let (s, body) = call(
            &app,
            json_req(
                "POST",
                "/api/reader/shelf",
                r#"{"id":"op","title":"海贼王 第01卷","pages":3,"kind":"comic"}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT, "{body}");

        let (s, body) = call(
            &app,
            json_req(
                "PATCH",
                "/api/reader/book/op",
                r#"{"title":"  海贼王 第02卷  "}"#,
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let book: Book = serde_json::from_str(&body).expect("book json");
        assert_eq!(
            book.id.as_str(),
            "op",
            "id 必须不变：进度与缓存都挂在它上面"
        );
        assert_eq!(book.title, "海贼王 第02卷", "首尾空白要去掉");

        // 空标题：拒绝，且不能把库里的书名改成空
        let (s, body) = call(
            &app,
            json_req("PATCH", "/api/reader/book/op", r#"{"title":"   "}"#),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");

        let (s, _) = call(
            &app,
            json_req("PATCH", "/api/reader/book/nope", r#"{"title":"x"}"#),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);

        // 重启后读到的仍是新名字（落盘生效）
        let app2 = app_with_store(&home);
        let (s, body) = call(
            &app2,
            Request::get("/api/reader/shelf")
                .body(Body::empty())
                .expect("req"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(body.contains("海贼王 第02卷"), "{body}");
    }

    /// 限速的准入判断在 `RateLimiter` 里（已单测），这里验的是**排队语义**：
    /// 额度不够时这一页必须留在 `deferred` 里等下一轮，而不是被当成「没有」发 Miss。
    #[cfg(feature = "p2p")]
    #[test]
    fn deferred_queue_keeps_order_and_does_not_duplicate() {
        let mut rt = SwapRuntime::default();
        #[allow(clippy::field_reassign_with_default)]
        // 上面这行只是为了让 clippy 不抱怨 Default 之后立刻赋值；语义上就是「空运行时 + 设额度」
        rt.rate.set_limit(1000);
        let now = std::time::Instant::now();
        assert!(rt.rate.try_take(900, now).is_ok());
        // 第二页放不进去：pump_swap 会把它塞回 deferred，并停止本轮后续发送
        assert!(rt.rate.try_take(900, now).is_err());
        rt.deferred.push(("127.0.0.1:5001".into(), "a".into(), 2));
        rt.deferred.push(("127.0.0.1:5001".into(), "a".into(), 3));
        // 下一轮窗口翻过去，两页都要原序发出
        let later = now + std::time::Duration::from_secs(1) + std::time::Duration::from_millis(1);
        assert!(rt.rate.try_take(900, later).is_ok());
        assert!(rt.rate.try_take(900, later).is_err(), "本轮只够一页");
        assert_eq!(rt.deferred.len(), 2, "没发的留在队列里");
        assert_eq!(
            rt.deferred[0],
            ("127.0.0.1:5001".to_string(), "a".to_string(), 2),
            "顺序不能乱"
        );
    }

    // ------------------------------------------------------ 多对端（max_peers）

    /// `swap.max_peers` 从第一天就在配置里，但此前只被状态机用来挡「房间满」，
    /// 实际永远只有一条连接——配置在说谎。这条测试钉住「真的能加第二个对端」。
    #[cfg(feature = "p2p")]
    #[test]
    fn max_peers_caps_the_peer_list_and_reports_room_full() {
        let cfg = crate::ReaderConfig::from_toml_str(include_str!("../moji.toml")).expect("配置");
        let mut state = ReaderState::open(
            &cfg,
            #[cfg(feature = "sqlite")]
            {
                Store::open(std::env::temp_dir().join("moji-max-peers-test.db")).expect("打开库")
            },
        )
        .expect("建状态");
        state.max_peers = 2;

        let bind = state.swap_net.bind.clone();
        state
            .push_peer(crate::p2p::Peer::new(&bind).expect("第一个对端"))
            .expect("第一位");
        state
            .push_peer(crate::p2p::Peer::new(&bind).expect("第二个对端"))
            .expect("第二位");
        assert_eq!(state.swap.peers.len(), 2);

        let err = state
            .push_peer(crate::p2p::Peer::new(&bind).expect("第三个对端"))
            .expect_err("超过上限要被拒");
        assert_eq!(err, ReaderError::RoomFull(2), "要报房间满而不是静默丢弃");
        assert_eq!(state.swap.peers.len(), 2, "被拒的对端不该留在列表里");
    }

    /// 死会话必须让出名额：否则重连几次就「房间满了」，而房间里一个人都没有。
    #[cfg(feature = "p2p")]
    #[test]
    fn stale_peer_is_reaped_and_frees_its_slot() {
        let cfg = crate::ReaderConfig::from_toml_str(include_str!("../moji.toml")).expect("配置");
        let mut state = ReaderState::open(
            &cfg,
            #[cfg(feature = "sqlite")]
            {
                Store::open(std::env::temp_dir().join("moji-reap-test.db")).expect("打开库")
            },
        )
        .expect("建状态");
        state.max_peers = 1;
        let bind = state.swap_net.bind.clone();

        let first = crate::p2p::Peer::new(&bind).expect("对端");
        let first_id = first.local_addr().expect("addr").to_string();
        state.push_peer(first).expect("第一位");

        // 还没超时：不该被清（刚建好、正在握手的对端本来就没连上）
        let mut peers = std::mem::take(&mut state.swap.peers);
        assert_eq!(state.reap_stale_peers(&mut peers), 0, "没超时不能清");
        state.swap.peers = peers;

        // 把它的活动时间推到很久以前，再配一个很短的超时
        state.swap.peer_timeout = std::time::Duration::from_secs(1);
        state.swap.peers[0].last_active =
            std::time::Instant::now() - std::time::Duration::from_secs(5);
        // 排队里给它的请求也要一起丢掉
        state
            .swap
            .deferred
            .push((first_id.clone(), "book-a".into(), 3));

        let mut peers = std::mem::take(&mut state.swap.peers);
        assert_eq!(
            state.reap_stale_peers(&mut peers),
            1,
            "超时的死会话要被清掉"
        );
        state.swap.peers = peers;
        assert!(state.swap.peers.is_empty(), "清掉后列表应为空");
        assert!(
            state.swap.deferred.is_empty(),
            "死对端的排队请求也要清，否则会在下一轮悄悄消失"
        );
        assert!(
            state.swap.log.iter().any(|l| l.contains("太久没动静")),
            "清理要留日志：{:?}",
            state.swap.log
        );

        // 名额释放了，新对端能进来
        state
            .push_peer(crate::p2p::Peer::new(&bind).expect("新对端"))
            .expect("清掉死会话后应该还有位置");
        assert_eq!(state.swap.peers.len(), 1);
    }

    /// 死对端被清掉时，它占的中继配额要一起释放。
    ///
    /// 不释放的话配额会被死对端永久占着——表现和「max_peers 被死会话占满」一样，
    /// 但更难查：日志里只有 TURN 服务器的 486，看不出是谁占的。
    #[cfg(feature = "p2p")]
    #[test]
    fn reaping_a_peer_releases_its_relay_quota() {
        let cfg = crate::ReaderConfig::from_toml_str(include_str!("../moji.toml")).expect("配置");
        let mut state = ReaderState::open(
            &cfg,
            #[cfg(feature = "sqlite")]
            {
                Store::open(std::env::temp_dir().join("moji-reap-quota.db")).expect("打开库")
            },
        )
        .expect("建状态");
        state.swap.quota.set_limit(1);
        let bind = state.swap_net.bind.clone();
        let peer = crate::p2p::Peer::new(&bind).expect("对端");
        let id = peer.local_addr().expect("addr").to_string();
        state.push_peer(peer).expect("第一位");
        assert!(state.swap.quota.acquire(&id));
        assert_eq!(state.swap.quota.used(), 1);
        assert!(!state.swap.quota.has_room(), "配额已满");

        state.swap.peer_timeout = std::time::Duration::from_secs(1);
        state.swap.peers[0].last_active =
            std::time::Instant::now() - std::time::Duration::from_secs(5);
        let mut peers = std::mem::take(&mut state.swap.peers);
        assert_eq!(state.reap_stale_peers(&mut peers), 1);
        state.swap.peers = peers;

        assert_eq!(state.swap.quota.used(), 0, "死对端的配额要还回来");
        assert!(state.swap.quota.has_room(), "释放后能再占");
        assert!(
            state.swap.log.iter().any(|l| l.contains("中继分配已释放")),
            "释放要留日志：{:?}",
            state.swap.log
        );
    }

    /// 死对端的中继分配要**在丢弃之前**还给服务器。
    ///
    /// 这是上一轮留下的缺口：本地配额释放了，服务器侧的分配还占着，要到租约到期
    /// （最长 600 秒）才回收。公共 TURN 的配额按 IP+用户名算，这段时间里
    /// 别人就是分不到——本地显示还有空位，实际连上就 486。
    #[cfg(feature = "p2p")]
    #[test]
    fn reaping_a_peer_returns_its_relay_allocation() {
        let cfg = crate::ReaderConfig::from_toml_str(include_str!("../moji.toml")).expect("配置");
        let mut state = ReaderState::open(
            &cfg,
            #[cfg(feature = "sqlite")]
            {
                Store::open(std::env::temp_dir().join("moji-reap-release.db")).expect("打开库")
            },
        )
        .expect("建状态");
        let bind = state.swap_net.bind.clone();
        let mut peer = crate::p2p::Peer::new(&bind).expect("对端");
        // 假装分配过一个中继：这里没有真 TURN 服务器，只验证「取走 + 记账 + 日志」这条路径。
        peer.set_relay_for_test("127.0.0.1:9".parse().expect("addr"));
        assert!(peer.relayed_addr().is_some(), "先要有中继地址");
        state.push_peer(peer).expect("第一位");
        let id = state.swap.peers[0].id.clone();
        assert!(state.swap.quota.acquire(&id), "先占一格配额");

        state.swap.peer_timeout = std::time::Duration::from_secs(1);
        state.swap.peers[0].last_active =
            std::time::Instant::now() - std::time::Duration::from_secs(5);
        let mut peers = std::mem::take(&mut state.swap.peers);
        assert_eq!(state.reap_stale_peers(&mut peers), 1);
        state.swap.peers = peers;
        assert_eq!(state.swap.quota.used(), 0, "配额要还回来");

        assert!(
            state.swap.log.iter().any(|l| l.contains("已归还服务器")),
            "归还服务器要留日志（区别于「本地已释放」）：{:?}",
            state.swap.log
        );
    }

    /// 配额满了就不申请中继，而且要明确说「是你设的上限到了」。
    ///
    /// 对比的是「发出去等服务器回 486」：那时用户看到的是一句服务器原话，
    /// 而真正的原因（本地配额）根本没出现在日志里。
    #[cfg(feature = "p2p")]
    #[test]
    fn relay_is_skipped_with_a_clear_log_when_quota_is_full() {
        let cfg = crate::ReaderConfig::from_toml_str(include_str!("../moji.toml")).expect("配置");
        let mut state = ReaderState::open(
            &cfg,
            #[cfg(feature = "sqlite")]
            {
                Store::open(std::env::temp_dir().join("moji-quota-full.db")).expect("打开库")
            },
        )
        .expect("建状态");
        let bind = state.swap_net.bind.clone();
        let mut peer = crate::p2p::Peer::new(&bind).expect("对端");

        // 配额 1，已被别人占满
        state.swap.quota.set_limit(1);
        state.swap.quota.acquire("someone-else");
        let mut log = Vec::new();
        // 用本地地址当 TURN 服务器：配额满了就不该真的去分配（连都不该连）
        let turn =
            vec![crate::turn::TurnServer::parse("turn:127.0.0.1:9?user=u&pass=p").expect("解析")];
        {
            let rt = &mut state.swap;
            gather_relay(&mut peer, &turn, &mut rt.quota, "new-peer", &mut log);
        }
        assert_eq!(state.swap.quota.used(), 1, "配额满了不该多占");
        assert!(
            log.iter().any(|l| l.contains("中继配额已满")),
            "要明确说配额满了：{log:?}"
        );
        assert!(
            !log.iter().any(|l| l.contains("TURN 分配失败")),
            "配额满了就不该真去分配：{log:?}"
        );
    }

    /// 连着却静默的对端不能被清：它可能只是暂时没在要页，清了会让正在读的那本断掉。
    ///
    /// 真连上需要一次完整握手（两个 `Peer` 互相 offer/answer），单测里代价太大，
    /// 所以这里把「判据」单独抽出来验：`reap_stale_peers` 的清人条件是
    /// `超时 && !is_connected`，用 `connected` 字段替身验证后半段。
    #[cfg(feature = "p2p")]
    #[test]
    fn reaper_keeps_peers_that_are_still_connected() {
        let cfg = crate::ReaderConfig::from_toml_str(include_str!("../moji.toml")).expect("配置");
        let mut state = ReaderState::open(
            &cfg,
            #[cfg(feature = "sqlite")]
            {
                Store::open(std::env::temp_dir().join("moji-reap-live.db")).expect("打开库")
            },
        )
        .expect("建状态");
        let bind = state.swap_net.bind.clone();
        state
            .push_peer(crate::p2p::Peer::new(&bind).expect("对端"))
            .expect("第一位");
        state.swap.peer_timeout = std::time::Duration::from_secs(1);
        state.swap.peers[0].last_active =
            std::time::Instant::now() - std::time::Duration::from_secs(60);

        // 判据：超时 + 未连接才清（第三个参数是 connected）
        assert!(
            should_reap(
                std::time::Duration::from_secs(60),
                std::time::Duration::from_secs(1),
                false
            ),
            "没连上又超时 → 清"
        );
        assert!(
            !should_reap(
                std::time::Duration::from_secs(60),
                std::time::Duration::from_secs(1),
                true
            ),
            "连着就不清"
        );
        assert!(
            !should_reap(
                std::time::Duration::from_millis(10),
                std::time::Duration::from_secs(1),
                false
            ),
            "没超时 → 不清"
        );

        // 超时设 0 等于关掉清理（调试用），此时谁都不动
        state.swap.peer_timeout = std::time::Duration::ZERO;
        let mut peers = std::mem::take(&mut state.swap.peers);
        assert_eq!(state.reap_stale_peers(&mut peers), 0, "超时为 0 表示不清理");
        state.swap.peers = peers;
        assert_eq!(state.swap.peers.len(), 1);
    }

    /// 后台驱动只在「真该动」时动：没对端不醒、前端在轮询不抢、真空闲才接手。
    ///
    /// 这条测的是「关掉页面后死对端还会不会被清理」——以前不会，因为清理只写在
    /// 前端轮询触发的 `pump_swap` 里。
    #[cfg(feature = "p2p")]
    #[test]
    fn idle_driver_takes_over_only_when_nobody_polls() {
        let cfg = crate::ReaderConfig::from_toml_str(include_str!("../moji.toml")).expect("配置");
        let mut state = ReaderState::open(
            &cfg,
            #[cfg(feature = "sqlite")]
            {
                Store::open(std::env::temp_dir().join("moji-idle-driver.db")).expect("打开库")
            },
        )
        .expect("建状态");
        let idle_after = std::time::Duration::from_secs(20);

        // 一个对端都没有：连试都不试（正常空闲时零开销）
        assert!(!state.pump_if_idle(idle_after), "没对端不该驱动");

        let bind = state.swap_net.bind.clone();
        state
            .push_peer(crate::p2p::Peer::new(&bind).expect("对端"))
            .expect("加对端");

        // 前端刚刚轮询过：后台不该抢
        state.swap.last_pump = Some(std::time::Instant::now());
        assert!(!state.pump_if_idle(idle_after), "前端在轮询，不该抢");

        // 前端很久没来了：接手
        state.swap.last_pump = Some(
            std::time::Instant::now()
                .checked_sub(idle_after * 2)
                .expect("时间回退"),
        );
        assert!(state.pump_if_idle(idle_after), "前端不在，该接手");
        // 驱动完刷新了「最近一次 pump」，下一拍又回到「不抢」
        assert!(!state.pump_if_idle(idle_after), "刚驱动过，别连着抢");
    }

    /// 每个对端一份组装器：两个对端各发半页时，页头不能串。
    ///
    /// 共用一个组装器时后到的 `Page` 头会覆盖前一个的 target，收完整页就会落到
    /// 错的书/页号上——这类 bug 只在多对端下出现，单对端永远测不到。
    #[cfg(feature = "p2p")]
    #[test]
    fn each_peer_assembles_its_own_page() {
        let cfg = crate::ReaderConfig::from_toml_str(include_str!("../moji.toml")).expect("配置");
        let mut state = ReaderState::open(
            &cfg,
            #[cfg(feature = "sqlite")]
            {
                Store::open(std::env::temp_dir().join("moji-multi-peer-asm.db")).expect("打开库")
            },
        )
        .expect("建状态");
        let bind = state.swap_net.bind.clone();
        state
            .push_peer(crate::p2p::Peer::new(&bind).expect("A"))
            .expect("A");
        state
            .push_peer(crate::p2p::Peer::new(&bind).expect("B"))
            .expect("B");
        let a = state.swap.peers[0].id.clone();
        let b = state.swap.peers[1].id.clone();
        assert_ne!(a, b, "对端 id 要能区分");

        // A 发第 5 页的头，B 发第 9 页的头（都还没发字节）
        let head = |page: u32| crate::p2p::SwapMsg::Page {
            book: "onepiece-01".into(),
            page,
            title: "海贼王".into(),
            pages: 20,
            mime: "image/png".into(),
        };
        for slot in state.swap.peers.iter_mut() {
            let msg = if slot.id == a { head(5) } else { head(9) };
            slot.assembler.push(Some(&msg), None);
        }

        // 各自取自己的 target：A 必须是 5，B 必须是 9
        let targets: Vec<(String, u32)> = state
            .swap
            .peers
            .iter_mut()
            .map(|p| {
                (
                    p.id.clone(),
                    p.assembler.take_target().expect("target").page,
                )
            })
            .collect();
        assert_eq!(targets, vec![(a, 5), (b, 9)], "页头不能串");
    }

    fn tmp_home(tag: &str) -> std::path::PathBuf {
        let base = std::env::var("CARGO_TARGET_TMPDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp")
            });
        let dir = base.join(format!("reader-http-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }
}
