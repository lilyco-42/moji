//! # moji-reader-core —— 漫画阅读器的「可测部分」
//!
//! 阅读器里真正容易出错的不是画布，而是这四件事：
//! 书架状态、进度恢复、离线缓存淘汰、P2P 交换会话的生命周期。
//! 它们全部是纯逻辑，放在这里就能被单测覆盖，三端（Windows / Linux / Android）共用。
//!
//! 不做 IO、不碰文件、不建连接——`SwapSession` 只算「现在能不能连」。
//!
//! 唯一的例外是 `sqlite` feature 下的 [`store`]：那里是刻意把「存哪儿」封装起来的落盘层，
//! 业务判断仍旧留在本模块（Shelf 决定能不能记这一页，Cache 决定该淘汰谁）。

use kuake_protocol::{Id, Role};

#[cfg(feature = "sqlite")]
pub mod store;

#[cfg(feature = "library")]
pub mod library;
#[cfg(feature = "p2p")]
pub mod p2p;
/// 离线包 `moji.pack`：把一本书的元数据与页字节打成一个文件。
#[cfg(feature = "library")]
pub mod pack;
/// 换页发送预算（别把上行占死）。
#[cfg(feature = "p2p")]
pub mod rate_limit;
/// 中继配额（TURN 服务器上能同时占几个分配）。
#[cfg(feature = "p2p")]
pub mod relay_quota;
/// STUN 公网地址探测（NAT 后的 srflx 候选）。
#[cfg(feature = "p2p")]
pub mod stun;
#[cfg(feature = "p2p")]
pub mod turn;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------- 错误

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum ReaderError {
    #[error("书架里没有这本书：{0}")]
    UnknownBook(String),
    #[error("页码 {page} 超出范围（共 {pages} 页）")]
    PageOutOfRange { page: u32, pages: u32 },
    #[error("配置非法：{0}")]
    Config(String),
    #[error("交换状态非法：当前 {from:?} 不接受事件 {event:?}")]
    BadTransition { from: SwapState, event: SwapEvent },
    #[error("房间已满（上限 {0} 个对端）")]
    RoomFull(u8),
    #[error("存储错误：{0}")]
    Storage(String),
    #[error("读写失败：{0}")]
    Io(String),
    #[error("取值非法：{0}")]
    Range(String),
}

// ---------------------------------------------------------------- 书架

/// 一本书的元数据。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Book {
    pub id: Id,
    pub title: String,
    pub pages: u32,
    pub kind: Kind,
}

/// 内容类型（决定阅读器的渲染器）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum Kind {
    Comic,
    Music,
}

/// 一条书签：某一页上的标记（可选带一句话）。
///
/// 不做「区间书签」：漫画按页看，标一整段没有意义；要标内容就用 note。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Bookmark {
    pub book: Id,
    pub page: u32,
    /// 备注，没有就是空串
    #[serde(default)]
    pub note: String,
    pub created_at: i64,
}

/// 阅读进度。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Progress {
    pub book: Id,
    pub page: u32,
    pub updated_at: i64,
}

/// 书架：书 + 进度。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shelf {
    pub books: Vec<Book>,
    pub progress: Vec<Progress>,
}

impl Shelf {
    pub fn add(&mut self, book: Book) {
        if let Some(slot) = self.books.iter_mut().find(|b| b.id == book.id) {
            *slot = book;
        } else {
            self.books.push(book);
        }
    }

    /// 从书架移除一本书（连同它的进度）。不存在就报错，不静默成功。
    pub fn remove(&mut self, id: &Id) -> Result<Book, ReaderError> {
        let at = self
            .books
            .iter()
            .position(|b| &b.id == id)
            .ok_or_else(|| ReaderError::UnknownBook(id.to_string()))?;
        self.progress.retain(|p| &p.book != id);
        Ok(self.books.remove(at))
    }

    /// 改书名。
    ///
    /// id 不动：id 已经写进了缓存账本与进度，改名另起一个 id 会把阅读进度丢掉。
    /// 系列分组是按书名推导的，所以改名同时会把这本书挪到别的系列——这是预期行为。
    pub fn rename(&mut self, id: &Id, title: &str) -> Result<Book, ReaderError> {
        let title = title.trim();
        if title.is_empty() {
            return Err(ReaderError::Config("书名不能为空".into()));
        }
        let book = self
            .books
            .iter_mut()
            .find(|b| &b.id == id)
            .ok_or_else(|| ReaderError::UnknownBook(id.to_string()))?;
        book.title = title.to_string();
        Ok(book.clone())
    }

    pub fn get(&self, id: &Id) -> Result<&Book, ReaderError> {
        self.books
            .iter()
            .find(|b| &b.id == id)
            .ok_or_else(|| ReaderError::UnknownBook(id.to_string()))
    }

    /// 记住进度（页码越界直接拒绝，不静默夹取）。
    pub fn mark(&mut self, id: &Id, page: u32, now: i64) -> Result<(), ReaderError> {
        let pages = self.get(id)?.pages;
        if page == 0 || page > pages {
            return Err(ReaderError::PageOutOfRange { page, pages });
        }
        match self.progress.iter_mut().find(|p| &p.book == id) {
            Some(slot) => {
                slot.page = page;
                slot.updated_at = now;
            }
            None => self.progress.push(Progress {
                book: id.clone(),
                page,
                updated_at: now,
            }),
        }
        Ok(())
    }

    /// 打开书时该从第几页开始（没有进度就从第 1 页）。
    pub fn resume_page(&self, id: &Id) -> Result<u32, ReaderError> {
        self.get(id)?;
        Ok(self
            .progress
            .iter()
            .find(|p| &p.book == id)
            .map(|p| p.page)
            .unwrap_or(1))
    }

    /// 最近在读的 n 本（首页「继续阅读」）。
    pub fn recent(&self, n: usize) -> Vec<(&Book, &Progress)> {
        let mut rows: Vec<(&Book, &Progress)> = self
            .progress
            .iter()
            .filter_map(|p| self.books.iter().find(|b| b.id == p.book).map(|b| (b, p)))
            .collect();
        rows.sort_by_key(|(_, p)| std::cmp::Reverse(p.updated_at));
        rows.truncate(n);
        rows
    }
}

// ---------------------------------------------------------------- 离线缓存

/// 缓存策略（来自 `moji.toml`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachePolicy {
    pub max_bytes: u64,
    pub ahead_pages: u32,
    pub page_bytes: u64,
}

/// 配置根。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReaderConfig {
    pub cache: CachePolicy,
    pub swap: SwapPolicy,
}

/// P2P 交换策略。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapPolicy {
    pub max_peers: u8,
    pub session_timeout_secs: u64,
    /// 单帧字节上限：发送端切帧与接收端「末片更短」判据都用它。
    #[serde(default = "default_max_frame_bytes")]
    pub max_frame_bytes: usize,
    /// STUN 服务器（`host:port`）。两端都在 NAT 后时，靠它拿到自己的公网地址当 srflx 候选；
    /// 留空则只发 host 候选（同一局域网/本机仍可连）。
    #[serde(default)]
    pub stun_servers: Vec<String>,
    /// 换页 socket 绑哪个地址。默认只绑回环（安全默认）；跨机换页要改成 `0.0.0.0:0`。
    #[serde(default = "default_swap_bind")]
    pub bind: String,
    /// TURN 中继服务器（`turn:host:port?user=NAME&pass=SECRET`）。
    ///
    /// STUN 只能让两个「好 NAT」直连；对称 NAT / 企业防火墙下唯一的出路是中继。
    /// 留空则不申请中继候选（只有 host/srflx，跨网会连不上）。
    #[serde(default)]
    pub turn_servers: Vec<String>,
    /// 换页发送上限（比特/秒），0 表示不限速。
    ///
    /// WebRTC 的拥塞控制管「网能不能承受」，不管「用户愿不愿意」：挂着换页的机器可能
    /// 同时在开会，把上行跑满的后果是别人的语音卡成机器人。默认 0——多数场景是同一
    /// 局域网两台自己的设备，限速只会让人等；跨网换页再按需打开。
    #[serde(default)]
    pub max_bitrate_bps: u64,
    /// 最多同时占几个 TURN 分配（0 = 不限）。
    ///
    /// TURN 服务器的配额是**按 IP + 用户名**算的（典型 4~16），每个对端一份
    /// `TurnClient` 就占一个分配。超了之后服务器返回 486 Allocation Quota Reached，
    /// 表现是「第 N 个对端连不上」而前 N-1 个都正常——用户看不出规律。所以本地先记账，
    /// 超了就在 `swap/offer` 明确报「配额满了」。用公共 TURN 服务时按实际配额填。
    #[serde(default)]
    pub max_relay_allocations: u8,
}

/// 默认只监听本机：换页 socket 一旦绑到外网网卡，同局域网的任何人都能往这个端口发包，
/// 所以「开跨机」必须显式改配置，而不是默认敞开。
pub fn default_swap_bind() -> String {
    "127.0.0.1:0".to_string()
}

/// P2P 的网络参数：启动时把配置解析一次，建会话时直接用，避免每条路由都做一遍 DNS。
#[derive(Clone, Debug, Default)]
pub struct SwapNet {
    /// socket 绑定地址（`swap.bind`，默认回环）
    pub bind: String,
    /// 解析好的 STUN 服务器（`swap.stun_servers`），解析失败的条目被丢掉并记在 `warned` 里
    pub stun: Vec<std::net::SocketAddr>,
    /// 解析好的 TURN 服务器（`swap.turn_servers`），只做语法解析，DNS 推迟到分配时。
    /// 只有开了 `p2p` 才有这个字段：不编中继的构建里留个空 Vec 会让调用方以为能分配。
    #[cfg(feature = "p2p")]
    pub turn: Vec<crate::turn::TurnServer>,
    /// 解析失败/被忽略的服务器原文，启动日志里提示用
    pub warned: Vec<String>,
}

impl SwapNet {
    /// 从配置解析。非法地址不致命（记进 `warned`）：配置错一行不该让阅读器起不来。
    pub fn from_policy(policy: &SwapPolicy) -> Self {
        #[cfg_attr(not(feature = "p2p"), allow(unused_mut))]
        let mut stun = Vec::new();
        let mut warned = Vec::new();
        for raw in &policy.stun_servers {
            #[cfg(feature = "p2p")]
            match crate::stun::parse_server(raw) {
                Ok(addr) => stun.push(addr),
                Err(_) => warned.push(raw.clone()),
            }
            #[cfg(not(feature = "p2p"))]
            warned.push(raw.clone());
        }
        #[cfg(feature = "p2p")]
        let mut turn = Vec::new();
        for raw in &policy.turn_servers {
            #[cfg(feature = "p2p")]
            match crate::turn::TurnServer::parse(raw) {
                Ok(server) => turn.push(server),
                Err(_) => warned.push(raw.clone()),
            }
            #[cfg(not(feature = "p2p"))]
            warned.push(raw.clone());
        }
        if policy.bind.trim().is_empty() {
            warned.push("swap.bind 为空，退回回环".into());
        }
        Self {
            bind: if policy.bind.trim().is_empty() {
                default_swap_bind()
            } else {
                policy.bind.clone()
            },
            stun,
            #[cfg(feature = "p2p")]
            turn,
            warned,
        }
    }
}

/// 老配置文件没写这项时的兜底（32 KiB）。
pub fn default_max_frame_bytes() -> usize {
    32 * 1024
}

impl ReaderConfig {
    pub fn from_toml_str(raw: &str) -> Result<Self, ReaderError> {
        let cfg: ReaderConfig =
            toml::from_str(raw).map_err(|e| ReaderError::Config(e.to_string()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<(), ReaderError> {
        if self.cache.max_bytes == 0 {
            return Err(ReaderError::Config("cache.max_bytes 必须 > 0".into()));
        }
        if self.swap.bind.trim().is_empty() {
            return Err(ReaderError::Config("swap.bind 不能为空".into()));
        }
        for raw in &self.swap.stun_servers {
            if raw.trim().is_empty() {
                return Err(ReaderError::Config("swap.stun_servers 里有空字符串".into()));
            }
            #[cfg(feature = "p2p")]
            if crate::stun::parse_server(raw).is_err() {
                return Err(ReaderError::Config(format!(
                    "swap.stun_servers 里的地址非法：{raw}（应形如 stun.example.com:3478）"
                )));
            }
        }
        for raw in &self.swap.turn_servers {
            if raw.trim().is_empty() {
                return Err(ReaderError::Config("swap.turn_servers 里有空字符串".into()));
            }
            // 只校验语法（不查 DNS）：配置里写一个离线也能解析的域名是允许的。
            #[cfg(feature = "p2p")]
            crate::turn::TurnServer::parse(raw)?;
            // 没开 p2p 时 turn_servers 仍是合法配置（配置不该因 feature 变非法），
            // 只做形状检查；真正使用它的代码不在这个构建里。
            #[cfg(not(feature = "p2p"))]
            if !raw.contains(':') {
                return Err(ReaderError::Config(format!(
                    "swap.turn_servers 里的地址非法：{raw}（应形如 turn.example.com:3478）"
                )));
            }
        }
        // 上限 1 Gbps：再高就不是「限速」而是笔误（写成字节数之类）。
        if self.swap.max_bitrate_bps > 1_000_000_000 {
            return Err(ReaderError::Config(format!(
                "swap.max_bitrate_bps 最多 1000000000（1 Gbps），当前 {}",
                self.swap.max_bitrate_bps
            )));
        }
        // 上限 64：和 `max_peers` 同量级。TURN 服务器给的配额再大也不该超过这个数，
        // 超过 64 更可能是把「字节数」写进了「分配个数」。
        if self.swap.max_relay_allocations > 64 {
            return Err(ReaderError::Config(format!(
                "swap.max_relay_allocations 最多 64，当前 {}",
                self.swap.max_relay_allocations
            )));
        }
        if !(1024..=256 * 1024).contains(&self.swap.max_frame_bytes) {
            return Err(ReaderError::Config(format!(
                "swap.max_frame_bytes 必须在 1024..=262144 之间，当前 {}",
                self.swap.max_frame_bytes
            )));
        }
        if self.cache.page_bytes == 0 {
            return Err(ReaderError::Config("cache.page_bytes 必须 > 0".into()));
        }
        if self.swap.max_peers == 0 || self.swap.max_peers > 64 {
            return Err(ReaderError::Config("swap.max_peers 必须在 1..=64".into()));
        }
        Ok(())
    }

    /// 内置默认配置（`moji.toml` 编译进二进制，找不到用户配置时用它）。
    pub fn builtin() -> Self {
        Self::from_toml_str(include_str!("../moji.toml")).expect("内置 moji.toml 必须可解析")
    }

    pub fn load(path: impl AsRef<std::path::Path>) -> Result<Self, ReaderError> {
        let raw = std::fs::read_to_string(path).map_err(|e| ReaderError::Config(e.to_string()))?;
        Self::from_toml_str(&raw)
    }
}

/// 一条已缓存页。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CacheEntry {
    pub book: Id,
    pub page: u32,
    pub bytes: u64,
    pub last_used: i64,
    /// 这是封面槽位（页码 0）而不是真实页。
    ///
    /// 单独标出来，因为账本里有三处语义不能混：
    /// - **离线可读**按「已缓存页数 ≥ 总页数」算，封面不算一页，混进去会让 19 页的书
    ///   在只缓存了 18 页时显示「离线可读」；
    /// - **预取**只该补真实页，页码 0 会永远出现在计划里；
    /// - **淘汰**不该把它当普通页清掉——一本书就一张，清了下次书架又要现解第 1 页。
    #[serde(default)]
    pub cover: bool,
}

/// 离线缓存索引（真正的字节由调用方存文件，这里只管账）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cache {
    pub entries: Vec<CacheEntry>,
}

impl Cache {
    pub fn used(&self) -> u64 {
        self.entries.iter().map(|e| e.bytes).sum()
    }

    /// 这本书的封面槽位。`None` = 没有单独缓存封面。
    pub fn cover_entry(&self, book: &Id) -> Option<&CacheEntry> {
        self.entries.iter().find(|e| &e.book == book && e.cover)
    }

    pub fn has(&self, book: &Id, page: u32) -> bool {
        self.entries
            .iter()
            .any(|e| &e.book == book && e.page == page)
    }

    /// 读过的页要更新「最近使用」，否则 LRU 会把它当垃圾清掉。
    pub fn touch(&mut self, book: &Id, page: u32, now: i64) {
        if let Some(e) = self
            .entries
            .iter_mut()
            .find(|e| &e.book == book && e.page == page)
        {
            e.last_used = now;
        }
    }

    pub fn put(&mut self, entry: CacheEntry) {
        match self
            .entries
            .iter_mut()
            .find(|e| e.book == entry.book && e.page == entry.page)
        {
            Some(slot) => *slot = entry,
            None => self.entries.push(entry),
        }
    }

    /// 这本书有几页已离线（用于「离线可读」角标）。
    pub fn offline_pages(&self, book: &Id) -> u32 {
        self.entries
            .iter()
            .filter(|e| e.book == *book && !e.cover)
            .count() as u32
    }

    /// 离线可读判定：全书页数都已缓存。
    pub fn fully_offline(&self, book: &Book) -> bool {
        self.entries
            .iter()
            .filter(|e| e.book == book.id && !e.cover)
            .count() as u32
            >= book.pages
    }

    /// 预取计划：从当前页往后 `ahead` 页里还没缓存的那些。
    pub fn prefetch_plan(&self, book: &Book, page: u32, ahead: u32) -> Vec<u32> {
        let last = (page + ahead).min(book.pages);
        // 第 1 页有封面槽位也算「有」：封面就是第 1 页的字节，再预取一遍纯属重复下载。
        let first = if page <= 1 && self.cover_entry(&book.id).is_some() {
            2
        } else {
            page
        };
        (first..=last).filter(|p| !self.has(&book.id, *p)).collect()
    }

    /// 淘汰到 `max_bytes` 以内，返回被删的页（调用方据此删文件）。
    /// 执行淘汰：把 `plan_evict` 选中的页从账本里删掉。
    ///
    /// 只算不删是常见坑——账本会越记越多、额度永远「超额但仍未清」，而淘汰列表被反复算出来。
    /// 所以这里把「选谁」和「删谁」分成两步，执行必须显式调用本方法。
    pub fn evict(&mut self, victims: &[(Id, u32)]) {
        self.entries.retain(|e| {
            !victims
                .iter()
                .any(|(book, page)| &e.book == book && e.page == *page)
        });
    }

    pub fn plan_evict(&self, max_bytes: u64) -> Vec<(Id, u32)> {
        let mut used: u64 = self.used();
        if used <= max_bytes {
            return Vec::new();
        }
        // 封面不参与淘汰：一本书一张，撑不起磁盘，但清掉就要重解第 1 页。
        let mut order: Vec<&CacheEntry> = self.entries.iter().filter(|e| !e.cover).collect();
        order.sort_by_key(|e| e.last_used);
        let mut out = Vec::new();
        for e in order {
            if used <= max_bytes {
                break;
            }
            used = used.saturating_sub(e.bytes);
            out.push((e.book.clone(), e.page));
        }
        out
    }
}

// ---------------------------------------------------------------- P2P 交换会话

/// 交换会话状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum SwapState {
    /// 还没开始协商
    Idle,
    /// 发起方已发出 offer，等 answer
    Offering,
    /// 收到 offer，正在回 answer
    Answering,
    /// ICE / DTLS 握手中
    Connecting,
    /// 数据通道已开，可传分卷
    Connected,
    /// 正常收尾
    Closed,
    /// 失败（超时、对方拒绝、ICE 打不通）
    Failed,
}

/// 驱动状态机的事件。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum SwapEvent {
    /// 本端发起 offer
    Offer,
    /// 收到对方 offer
    Answer,
    /// 双方候选交换完毕
    IceDone,
    /// 数据通道打开
    Open,
    /// 主动关闭
    Close,
    /// 失败
    Fail,
}

/// 一次交换会话。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapSession {
    pub room: Id,
    pub role: Role,
    pub state: SwapState,
    pub peers: u8,
}

impl SwapSession {
    pub fn new(room: Id, role: Role) -> Self {
        Self {
            room,
            role,
            state: SwapState::Idle,
            peers: 0,
        }
    }

    /// 状态推进；非法事件返回错误而不是静默忽略（静默忽略最难查）。
    pub fn advance(
        &mut self,
        event: SwapEvent,
        policy: &SwapPolicy,
    ) -> Result<SwapState, ReaderError> {
        let next = match (self.state, event) {
            (SwapState::Idle, SwapEvent::Offer) if self.role == Role::Host => SwapState::Offering,
            (SwapState::Idle, SwapEvent::Answer) if self.role == Role::Peer => SwapState::Answering,
            (SwapState::Offering, SwapEvent::Answer) => SwapState::Connecting,
            (SwapState::Answering, SwapEvent::IceDone) => SwapState::Connecting,
            (SwapState::Offering, SwapEvent::IceDone) => SwapState::Connecting,
            (SwapState::Connecting, SwapEvent::Open) => SwapState::Connected,
            (SwapState::Connected, SwapEvent::Close) => SwapState::Closed,
            (_, SwapEvent::Close) => SwapState::Closed,
            (_, SwapEvent::Fail) => SwapState::Failed,
            (state, event) => return Err(ReaderError::BadTransition { from: state, event }),
        };
        if next == SwapState::Connected && self.peers >= policy.max_peers {
            return Err(ReaderError::RoomFull(policy.max_peers));
        }
        self.state = next;
        Ok(next)
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self.state, SwapState::Closed | SwapState::Failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> Id {
        Id::new(s).expect("测试 id 合法")
    }

    fn book(name: &str, pages: u32) -> Book {
        Book {
            id: id(name),
            title: name.to_string(),
            pages,
            kind: Kind::Comic,
        }
    }

    fn cfg() -> ReaderConfig {
        ReaderConfig::from_toml_str(include_str!("../moji.toml")).expect("moji.toml 必须可解析")
    }

    #[test]
    fn config_loads_and_validates() {
        let c = cfg();
        assert_eq!(c.cache.ahead_pages, 5);
        assert!(ReaderConfig::from_toml_str("[cache]\nmax_bytes=0\npage_bytes=1\nahead_pages=0\n[swap]\nmax_peers=1\nsession_timeout_secs=1\n").is_err());
    }

    #[test]
    fn shelf_tracks_progress_and_resume() {
        let mut shelf = Shelf::default();
        shelf.add(book("onepiece", 1000));
        let b = id("onepiece");
        assert_eq!(shelf.resume_page(&b).expect("新书从第 1 页"), 1);
        shelf.mark(&b, 42, 100).expect("合法页码");
        assert_eq!(shelf.resume_page(&b).expect("读到上次页"), 42);
        assert!(matches!(
            shelf.mark(&b, 1001, 200),
            Err(ReaderError::PageOutOfRange { .. })
        ));
        assert!(matches!(
            shelf.mark(&b, 0, 200),
            Err(ReaderError::PageOutOfRange { .. })
        ));
        assert!(matches!(
            shelf.resume_page(&id("nope")),
            Err(ReaderError::UnknownBook(_))
        ));
    }

    #[test]
    fn recent_is_ordered_by_time() {
        let mut shelf = Shelf::default();
        shelf.add(book("a", 10));
        shelf.add(book("b", 10));
        shelf.mark(&id("a"), 3, 100).expect("a");
        shelf.mark(&id("b"), 4, 300).expect("b");
        let top = shelf.recent(1);
        assert_eq!(top[0].0.id.as_str(), "b");
    }

    #[test]
    fn eviction_actually_deletes_entries() {
        // 只 plan 不 evict 是个经典死角：额度看着一直在超，淘汰列表每轮都算一遍却什么都没少。
        let mut cache = Cache::default();
        let id = Id::new("b").expect("id");
        for page in 1..=3 {
            cache.put(CacheEntry {
                book: id.clone(),
                page,
                bytes: 100,
                last_used: page as i64,
                cover: false,
            });
        }
        let victims = cache.plan_evict(150);
        assert_eq!(victims.len(), 2, "要压到 150 以内必须删两页");
        cache.evict(&victims);
        assert_eq!(cache.entries.len(), 1);
        assert!(cache.used() <= 150);
        // 留下的是最近用的那页
        assert!(cache.has(&id, 3));
    }

    #[test]
    fn prefetch_skips_cached_pages() {
        let c = Cache::default();
        let b = book("x", 50);
        let plan = c.prefetch_plan(&b, 10, 5);
        assert_eq!(plan, vec![10, 11, 12, 13, 14, 15]);
    }

    #[test]
    fn prefetch_clamps_at_last_page() {
        let c = Cache::default();
        let b = book("x", 12);
        assert_eq!(c.prefetch_plan(&b, 10, 5), vec![10, 11, 12]);
    }

    #[test]
    fn evict_drops_least_recently_used_first() {
        let mut c = Cache::default();
        c.put(CacheEntry {
            book: id("a"),
            page: 1,
            bytes: 10,
            last_used: 5,
            cover: false,
        });
        c.put(CacheEntry {
            book: id("a"),
            page: 2,
            bytes: 10,
            last_used: 1,
            cover: false,
        });
        c.put(CacheEntry {
            book: id("b"),
            page: 1,
            bytes: 10,
            last_used: 3,
            cover: false,
        });
        let evicted = c.plan_evict(15);
        assert_eq!(evicted, vec![(id("a"), 2), (id("b"), 1)]);
    }

    #[test]
    fn touch_protects_page_from_eviction() {
        let mut c = Cache::default();
        c.put(CacheEntry {
            book: id("a"),
            page: 1,
            bytes: 10,
            last_used: 1,
            cover: false,
        });
        c.put(CacheEntry {
            book: id("a"),
            page: 2,
            bytes: 10,
            last_used: 2,
            cover: false,
        });
        c.touch(&id("a"), 1, 99);
        let evicted = c.plan_evict(10);
        assert_eq!(evicted, vec![(id("a"), 2)]);
    }

    #[test]
    fn cover_does_not_count_as_a_page() {
        // 2 页的书，只缓存了第 1 页 + 封面：不能算「离线可读」。
        // 封面就是第 1 页的副本，把它数成一页会让 19 页的书在缓存 18 页时显示可读。
        let mut c = Cache::default();
        let b = book("x", 2);
        c.put(CacheEntry {
            book: b.id.clone(),
            page: 1,
            bytes: 10,
            last_used: 1,
            cover: false,
        });
        c.put(CacheEntry {
            book: b.id.clone(),
            page: 0,
            bytes: 10,
            last_used: 1,
            cover: true,
        });
        assert_eq!(c.offline_pages(&b.id), 1);
        assert!(!c.fully_offline(&b));
        c.put(CacheEntry {
            book: b.id.clone(),
            page: 2,
            bytes: 10,
            last_used: 1,
            cover: false,
        });
        assert!(c.fully_offline(&b));
    }

    #[test]
    fn cover_survives_eviction_and_prefetch_skips_page_one() {
        let mut c = Cache::default();
        let b = book("x", 5);
        // 封面是「最久没用」的那条：如果它参与淘汰，第一个被删的就是它。
        c.put(CacheEntry {
            book: b.id.clone(),
            page: 0,
            bytes: 10,
            last_used: 0,
            cover: true,
        });
        for page in 1..=3u32 {
            c.put(CacheEntry {
                book: b.id.clone(),
                page,
                bytes: 100,
                last_used: i64::from(page),
                cover: false,
            });
        }
        let evicted = c.plan_evict(150); // 只剩 1.5 页的额度
        assert!(
            !evicted.iter().any(|(_, p)| *p == 0),
            "封面不该被淘汰：{evicted:?}"
        );
        assert!(c.cover_entry(&b.id).is_some());

        // 有封面就等于有第 1 页：从第 1 页往后看 2 页（1..=3）已全在缓存里，
        // 所以预取计划是空的——旧实现会把第 1 页列出来（封面明明就是它）。
        let plan = c.prefetch_plan(&b, 1, 2);
        assert!(!plan.contains(&1), "封面已在，别再预取第 1 页：{plan:?}");
        assert!(plan.is_empty(), "1..=3 都缓存了，没什么要补：{plan:?}");

        // 从第 3 页往后看：4、5 还没缓存
        assert_eq!(c.prefetch_plan(&b, 3, 2), vec![4, 5]);
    }

    #[test]
    fn fully_offline_requires_every_page() {
        let mut c = Cache::default();
        let b = book("x", 2);
        c.put(CacheEntry {
            book: b.id.clone(),
            page: 1,
            bytes: 1,
            last_used: 0,
            cover: false,
        });
        assert!(!c.fully_offline(&b));
        c.put(CacheEntry {
            book: b.id.clone(),
            page: 2,
            bytes: 1,
            last_used: 0,
            cover: false,
        });
        assert!(c.fully_offline(&b));
        assert_eq!(c.offline_pages(&b.id), 2);
    }

    #[test]
    fn swap_host_flow_reaches_connected() {
        let policy = cfg().swap;
        let mut s = SwapSession::new(id("room1"), Role::Host);
        assert_eq!(
            s.advance(SwapEvent::Offer, &policy).expect("offer"),
            SwapState::Offering
        );
        assert_eq!(
            s.advance(SwapEvent::Answer, &policy).expect("answer"),
            SwapState::Connecting
        );
        assert_eq!(
            s.advance(SwapEvent::Open, &policy).expect("open"),
            SwapState::Connected
        );
        assert_eq!(
            s.advance(SwapEvent::Close, &policy).expect("close"),
            SwapState::Closed
        );
        assert!(s.is_terminal());
    }

    #[test]
    fn swap_peer_cannot_offer_and_failure_is_terminal() {
        let policy = cfg().swap;
        let mut s = SwapSession::new(id("room1"), Role::Peer);
        assert!(matches!(
            s.advance(SwapEvent::Offer, &policy),
            Err(ReaderError::BadTransition { .. })
        ));
        assert_eq!(
            s.advance(SwapEvent::Answer, &policy).expect("answer"),
            SwapState::Answering
        );
        assert_eq!(
            s.advance(SwapEvent::Fail, &policy).expect("fail"),
            SwapState::Failed
        );
        assert!(matches!(
            s.advance(SwapEvent::Open, &policy),
            Err(ReaderError::BadTransition { .. })
        ));
    }

    #[test]
    fn room_full_blocks_extra_peers() {
        let mut policy = cfg().swap;
        policy.max_peers = 1;
        let mut s = SwapSession::new(id("room1"), Role::Host);
        s.peers = 1;
        s.advance(SwapEvent::Offer, &policy).expect("offer");
        s.advance(SwapEvent::Answer, &policy).expect("answer");
        assert!(matches!(
            s.advance(SwapEvent::Open, &policy),
            Err(ReaderError::RoomFull(1))
        ));
    }
}

// ---------------------------------------------------------------- 本机 HTTP

/// 阅读器的本机 API（`--features http`）。
///
/// 路由层刻意很薄：只做「解析请求 → 调核心类型 → 映射错误码」，
/// 书架、进度、缓存的规则全在上面的纯逻辑里。这样 Android 壳换一套传输（C ABI）
/// 时，规则不需要重写，也不会出现「桌面和手机判断不一致」。
#[cfg(feature = "http")]
pub mod http;
#[cfg(feature = "openapi")]
pub mod openapi;

#[cfg(test)]
mod swap_policy_tests {
    use super::*;

    #[test]
    fn swap_frame_bytes_out_of_range_is_rejected() {
        let raw = "[cache]\nmax_bytes = 1024\nahead_pages = 1\npage_bytes = 1\n\
                   [swap]\nmax_peers = 4\nsession_timeout_secs = 60\nmax_frame_bytes = 99\n";
        let err = ReaderConfig::from_toml_str(raw).expect_err("99 字节太小，必须被拒");
        assert!(format!("{err}").contains("max_frame_bytes"), "{err}");
    }

    #[test]
    fn swap_frame_bytes_defaults_when_missing() {
        let raw = "[cache]\nmax_bytes = 1024\nahead_pages = 1\npage_bytes = 1\n\
                   [swap]\nmax_peers = 4\nsession_timeout_secs = 60\n";
        let cfg = ReaderConfig::from_toml_str(raw).expect("老配置必须还能读");
        assert_eq!(cfg.swap.max_frame_bytes, 32 * 1024);
    }

    /// 校验 STUN 地址格式要 `p2p` feature（解析器在 stun 模块里）。
    #[cfg(feature = "p2p")]
    #[test]
    fn bad_stun_server_is_rejected() {
        let raw = "[cache]\nmax_bytes = 1024\nahead_pages = 1\npage_bytes = 1\n\
                   [swap]\nmax_peers = 4\nsession_timeout_secs = 60\n\
                   stun_servers = [\"not a host\"]\n";
        let err = ReaderConfig::from_toml_str(raw).expect_err("非法 STUN 地址应当被拒");
        assert!(format!("{err}").contains("stun_servers"), "{err}");
    }

    #[test]
    fn empty_swap_bind_is_rejected() {
        let raw = "[cache]\nmax_bytes = 1024\nahead_pages = 1\npage_bytes = 1\n\
                   [swap]\nmax_peers = 4\nsession_timeout_secs = 60\nbind = \"\"\n";
        let err = ReaderConfig::from_toml_str(raw).expect_err("空 bind 应当被拒");
        assert!(format!("{err}").contains("swap.bind"), "{err}");
    }

    #[test]
    fn max_bitrate_rejects_absurd_values_but_allows_zero_and_one_gbps() {
        let mut cfg = ReaderConfig::from_toml_str(include_str!("../moji.toml")).expect("配置");
        // 0 = 不限速，是默认值
        cfg.swap.max_bitrate_bps = 0;
        assert!(cfg.validate().is_ok());
        cfg.swap.max_bitrate_bps = 1_000_000_000;
        assert!(cfg.validate().is_ok(), "1 Gbps 是上限，要收");
        // 超上限：说明写错了（比如把字节数当比特数填了）
        cfg.swap.max_bitrate_bps = 8_000_000_000;
        let err = cfg.validate().expect_err("超上限要拒");
        assert!(format!("{err}").contains("max_bitrate_bps"), "{err}");
    }

    #[test]
    fn swap_net_defaults_to_loopback_and_keeps_bad_servers_visible() {
        let policy = SwapPolicy {
            max_peers: 4,
            session_timeout_secs: 60,
            max_frame_bytes: 32 * 1024,
            stun_servers: vec!["127.0.0.1:3478".into(), "nope".into()],
            bind: default_swap_bind(),
            turn_servers: vec![
                "turn:127.0.0.1:3478?user=u&pass=p".into(),
                "not-a-turn-url".into(),
            ],
            max_bitrate_bps: 0,
            max_relay_allocations: 0,
        };
        let net = SwapNet::from_policy(&policy);
        assert_eq!(net.bind, "127.0.0.1:0");
        #[cfg(feature = "p2p")]
        assert_eq!(net.stun.len(), 1, "合法的那条要留着");
        #[cfg(feature = "p2p")]
        assert_eq!(net.turn.len(), 1, "合法的那条要留着");
        #[cfg(feature = "p2p")]
        assert_eq!(
            net.warned,
            vec!["nope".to_string(), "not-a-turn-url".to_string()],
            "非法的那条要能被日志点出来"
        );
    }
}
