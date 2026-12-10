//! # kuake-protocol —— 统一的 `kuake://` 深链协议
//!
//! 三个平台（Windows / Linux / Android）和 web 端共用**同一份解析**，
//! 避免各端各写一遍正则、各有一套「这个链接算不算合法」的判断。
//!
//! 支持的形式：
//!
//! | 输入 | 含义 |
//! | --- | --- |
//! | `kuake://book/<id>?c=3&p=5` | 打开某本书的第 3 章第 5 页 |
//! | `kuake://share/<id>?pwd=a1b2` | 打开一个夸克分享（可带提取码） |
//! | `kuake://swap/<room>?tp=<token>&role=host` | 加入一次 P2P 交换房间 |
//! | `https://pan.quark.cn/s/<id>?pwd=a1b2` | 直接粘贴的夸克分享链接 |
//!
//! 解析是**白名单式**的：只认这些 host、这些查询键，多一个未知参数就报错，
//! 不做「解析不了就当普通 URL 放过去」——那样后面一定有人拿它做注入。

use serde::{Deserialize, Serialize};
use std::fmt;
use url::Url;

/// C ABI 导出（`--features ffi`），桌面与 Android 共用。
#[cfg(feature = "ffi")]
pub mod ffi;

// ---------------------------------------------------------------- 错误

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProtocolError {
    #[error("不是 kuake 协议链接：{0}")]
    NotKuaKe(String),
    #[error("不认识的目标类型：{0}（只支持 book / share / swap）")]
    UnknownTarget(String),
    #[error("缺少资源 id")]
    MissingId,
    #[error("id 非法：必须以字母数字开头，只含 [A-Za-z0-9_-]，长度 1..=64")]
    BadId,
    #[error("提取码非法：必须是 4 位字母或数字")]
    BadPasscode,
    #[error("交换令牌非法：长度需在 16..=128，且只含 [A-Za-z0-9_-]")]
    BadToken,
    #[error("参数 {0} 重复出现")]
    DuplicateParam(String),
    #[error("不支持的参数：{0}")]
    UnknownParam(String),
    #[error("参数 {0} 的值非法")]
    BadParam(&'static str),
    #[error("缺少必需参数：{0}")]
    MissingParam(&'static str),
    #[error("页码或章节超出范围（上限 100000）")]
    OutOfRange,
}

// ---------------------------------------------------------------- 强类型片段

/// 资源 id（书籍 / 分享 / 房间号共用一套字符集）。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Id(String);

impl Id {
    pub fn new(raw: impl Into<String>) -> Result<Self, ProtocolError> {
        let raw = raw.into();
        let ok = !raw.is_empty()
            && raw.len() <= 64
            && raw.starts_with(|c: char| c.is_ascii_alphanumeric())
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !ok {
            return Err(ProtocolError::BadId);
        }
        Ok(Self(raw))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 夸克提取码：4 位字母数字。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Passcode(String);

impl Passcode {
    pub fn new(raw: impl Into<String>) -> Result<Self, ProtocolError> {
        let raw = raw.into();
        let ok = raw.len() == 4 && raw.bytes().all(|b| b.is_ascii_alphanumeric());
        if !ok {
            return Err(ProtocolError::BadPasscode);
        }
        Ok(Self(raw))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// P2P 交换令牌（房间口令的派生凭据，长度下限挡住空令牌）。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Token(String);

impl Token {
    pub fn new(raw: impl Into<String>) -> Result<Self, ProtocolError> {
        let raw = raw.into();
        let ok = (16..=128).contains(&raw.len())
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !ok {
            return Err(ProtocolError::BadToken);
        }
        Ok(Self(raw))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    /// 令牌不进日志。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Token(***{} 位)", self.0.len())
    }
}

/// 房间里的角色：发起方持有完整书架，加入方按需拉取。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Host,
    Peer,
}

impl Role {
    fn parse(raw: &str) -> Result<Self, ProtocolError> {
        match raw {
            "host" => Ok(Role::Host),
            "peer" => Ok(Role::Peer),
            _ => Err(ProtocolError::BadParam("role")),
        }
    }
}

// ---------------------------------------------------------------- 目标

/// 打开书籍（章节页码）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookRef {
    pub book: Id,
    pub chapter: u32,
    pub page: u32,
}

/// 打开分享（可带提取码）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareRef {
    pub share: Id,
    pub passcode: Option<Passcode>,
}

/// 加入 P2P 交换房间。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapRef {
    pub room: Id,
    pub token: Token,
    pub role: Role,
}

/// 解析结果。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    Book(BookRef),
    Share(ShareRef),
    Swap(SwapRef),
}

impl Target {
    /// 该目标是否需要登录夸克（换资源要用对方账号）。
    pub fn needs_drive_login(&self) -> bool {
        matches!(self, Target::Share(_))
    }

    /// 是否可被当作「可分享/可交换」的物品。
    pub fn is_transferable(&self) -> bool {
        !matches!(self, Target::Swap(_))
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Target::Book(_) => "book",
            Target::Share(_) => "share",
            Target::Swap(_) => "swap",
        }
    }
}

// ---------------------------------------------------------------- 解析

const MAX_PAGE: u32 = 100_000;

/// 解析任意一条用户输入（深链或夸克分享链接）。
pub fn parse(input: &str) -> Result<Target, ProtocolError> {
    let raw = input.trim();
    let url = Url::parse(raw).map_err(|_| ProtocolError::NotKuaKe(raw.to_string()))?;

    match url.scheme() {
        "kuake" => parse_kuahe(&url),
        "https" | "http" if is_quark_host(url.host_str()) => parse_quark_share(&url),
        _ => Err(ProtocolError::NotKuaKe(raw.to_string())),
    }
}

fn is_quark_host(host: Option<&str>) -> bool {
    matches!(
        host,
        Some("pan.quark.cn") | Some("drive-pc.quark.cn") | Some("drive.quark.cn")
    )
}

fn parse_kuahe(url: &Url) -> Result<Target, ProtocolError> {
    let host = url.host_str().unwrap_or_default();
    let segs: Vec<&str> = url.path_segments().map(|s| s.collect()).unwrap_or_default();
    let id = Id::new(segs.first().copied().unwrap_or_default())?;
    let mut q = Query::new(url)?;

    match host {
        "book" => {
            let target = Target::Book(BookRef {
                book: id,
                chapter: q.take_u32("c", 1)?,
                page: q.take_u32("p", 1)?,
            });
            q.finish()?;
            Ok(target)
        }
        "share" => {
            let target = Target::Share(ShareRef {
                share: id,
                passcode: q.take_passcode("pwd")?,
            });
            q.finish()?;
            Ok(target)
        }
        "swap" => {
            let token = q.take_required("tp")?;
            let role = q.take_required("role")?;
            let target = Target::Swap(SwapRef {
                room: id,
                token: Token::new(token)?,
                role: Role::parse(&role)?,
            });
            q.finish()?;
            Ok(target)
        }
        other => Err(ProtocolError::UnknownTarget(other.to_string())),
    }
}

fn parse_quark_share(url: &Url) -> Result<Target, ProtocolError> {
    let segs: Vec<&str> = url.path_segments().map(|s| s.collect()).unwrap_or_default();
    // 夸克分享固定形态：/s/<id>
    let (kind, id_part) = match segs.as_slice() {
        ["s", id] => ("s", *id),
        ["s"] => return Err(ProtocolError::MissingId),
        _ => return Err(ProtocolError::UnknownTarget(url.path().to_string())),
    };
    let _ = kind;
    let mut q = Query::new(url)?;
    let target = Target::Share(ShareRef {
        share: Id::new(id_part)?,
        passcode: q.take_passcode("pwd")?,
    });
    q.finish()?;
    Ok(target)
}

/// 白名单查询参数器：取过的键打勾，最后 `finish()` 发现多余键就报错。
struct Query {
    pairs: Vec<(String, String)>,
    used: Vec<String>,
}

impl Query {
    fn new(url: &Url) -> Result<Self, ProtocolError> {
        let mut pairs = Vec::new();
        for (k, v) in url.query_pairs() {
            if pairs.iter().any(|(ek, _): &(String, String)| ek == &k) {
                return Err(ProtocolError::DuplicateParam(k.to_string()));
            }
            pairs.push((k.to_string(), v.to_string()));
        }
        Ok(Self {
            pairs,
            used: Vec::new(),
        })
    }

    fn take(&mut self, key: &str) -> Option<String> {
        self.used.push(key.to_string());
        self.pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }

    fn take_required(&mut self, key: &'static str) -> Result<String, ProtocolError> {
        self.take(key).ok_or(ProtocolError::MissingParam(key))
    }

    fn take_u32(&mut self, key: &'static str, default: u32) -> Result<u32, ProtocolError> {
        match self.take(key) {
            None => Ok(default),
            Some(v) => {
                let n: u32 = v.parse().map_err(|_| ProtocolError::BadParam(key))?;
                if n == 0 || n > MAX_PAGE {
                    return Err(ProtocolError::OutOfRange);
                }
                Ok(n)
            }
        }
    }

    fn take_passcode(&mut self, key: &'static str) -> Result<Option<Passcode>, ProtocolError> {
        match self.take(key) {
            None => Ok(None),
            Some(v) => Passcode::new(v).map(Some),
        }
    }

    fn finish(self) -> Result<(), ProtocolError> {
        match self.pairs.iter().find(|(k, _)| !self.used.contains(k)) {
            Some((k, _)) => Err(ProtocolError::UnknownParam(k.clone())),
            None => Ok(()),
        }
    }
}

/// 语义化入口：与 [`parse`] 等价（白名单校验在 `Query::finish` 内完成）。
pub fn parse_strict(input: &str) -> Result<Target, ProtocolError> {
    parse(input)
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Target::Book(b) => write!(f, "kuake://book/{}?c={}&p={}", b.book, b.chapter, b.page),
            Target::Share(s) => match &s.passcode {
                Some(p) => write!(f, "kuake://share/{}?pwd={}", s.share, p.as_str()),
                None => write!(f, "kuake://share/{}", s.share),
            },
            Target::Swap(s) => write!(
                f,
                "kuake://swap/{}?tp={}&role={}",
                s.room,
                s.token.as_str(),
                match s.role {
                    Role::Host => "host",
                    Role::Peer => "peer",
                }
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_book_with_position() {
        let t = parse_strict("kuake://book/one-piece-1044?c=3&p=17").expect("合法书籍深链");
        assert_eq!(
            t,
            Target::Book(BookRef {
                book: Id::new("one-piece-1044").expect("id"),
                chapter: 3,
                page: 17
            })
        );
        assert!(!t.needs_drive_login());
    }

    #[test]
    fn book_defaults_to_first_page() {
        let t = parse("kuake://book/abc").expect("缺省参数合法");
        assert_eq!(
            t,
            Target::Book(BookRef {
                book: Id::new("abc").expect("id"),
                chapter: 1,
                page: 1
            })
        );
    }

    #[test]
    fn parses_quark_share_url_with_passcode() {
        let t = parse_strict("https://pan.quark.cn/s/f1e2d3c4b5a6?pwd=a1b2").expect("合法分享链接");
        match t {
            Target::Share(s) => {
                assert_eq!(s.share.as_str(), "f1e2d3c4b5a6");
                assert_eq!(s.passcode.as_ref().map(|p| p.as_str()), Some("a1b2"));
            }
            other => panic!("应为分享，实际 {other:?}"),
        }
    }

    #[test]
    fn parses_swap_room_with_role() {
        let token = "abcdefghijklmnopqrstuvwxyz012345";
        let t = parse_strict(&format!("kuake://swap/room-42?tp={token}&role=host"))
            .expect("合法交换深链");
        match t {
            Target::Swap(s) => {
                assert_eq!(s.role, Role::Host);
                assert_eq!(s.token.as_str(), token);
            }
            other => panic!("应为交换，实际 {other:?}"),
        }
    }

    #[test]
    fn rejects_unknown_target_and_params() {
        assert!(matches!(
            parse("kuake://settings/x"),
            Err(ProtocolError::UnknownTarget(_))
        ));
        assert!(matches!(
            parse_strict("kuake://book/abc?c=1&redirect=https://evil"),
            Err(ProtocolError::UnknownParam(_))
        ));
        assert!(matches!(
            parse("kuake://book/a%2Fb"),
            Err(ProtocolError::BadId)
        ));
        assert!(matches!(
            parse("kuake://share/x?pwd=zz"),
            Err(ProtocolError::BadPasscode)
        ));
        assert!(matches!(
            parse("kuake://book/x?c=0"),
            Err(ProtocolError::OutOfRange)
        ));
        assert!(matches!(
            parse("kuake://book/x?c=999999"),
            Err(ProtocolError::OutOfRange)
        ));
        assert!(matches!(
            parse("https://example.com/s/abc"),
            Err(ProtocolError::NotKuaKe(_))
        ));
    }

    #[test]
    fn duplicate_params_are_rejected() {
        assert!(matches!(
            parse("kuake://book/abc?c=1&c=2"),
            Err(ProtocolError::DuplicateParam(_))
        ));
    }

    #[test]
    fn roundtrip_is_canonical() {
        let inputs = [
            "kuake://book/abc?c=2&p=9",
            "kuake://share/f1e2d3?pwd=a1b2",
            "kuake://swap/room-9?tp=abcdefghijklmnop&role=peer",
        ];
        for input in inputs {
            let t = parse_strict(input).expect("合法输入");
            assert_eq!(t.to_string(), input, "canonical 形式必须稳定");
            assert_eq!(parse_strict(&t.to_string()).expect("canonical 可再解析"), t);
        }
    }

    #[test]
    fn token_is_redacted_in_debug() {
        let t = parse("kuake://swap/room?tp=abcdefghijklmnop&role=peer").expect("合法");
        let dbg = format!("{t:?}");
        assert!(
            !dbg.contains("abcdefghijklmnop"),
            "令牌不能出现在 Debug 输出：{dbg}"
        );
    }
}
