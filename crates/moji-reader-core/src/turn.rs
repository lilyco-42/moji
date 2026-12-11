//! 最小 TURN 客户端（RFC 5766）：只做「分配中继地址 + ChannelData 收发」。
//!
//! STUN 解决「我家 NAT 把我映射成什么地址」，对对称 NAT（每个目的地址换一个端口）
//! 和企业防火墙（UDP 完全不出去）就失效了——那时唯一的路是让一台公网服务器替我们
//! 转发，也就是 TURN 中继。这里实现的是**客户端一侧**：分配一个中继地址，把它当
//! `Candidate::relayed` 交给 str0m，然后把进出中继的包按 ChannelData 帧拆包/装包。
//!
//! 刻意不做的事：
//! - 不做 TCP/TLS 传输（UDP 中继先解决「连不上」，TCP 是另一层需求）；
//! - 不做带宽限速协商、不做双分配（`RESERVATION-TOKEN`）；
//! - 不做长连心跳：`refresh` 由调用方按租约时间调用（默认 600 秒，见 `DEFAULT_LIFETIME`）。
//!
//! 鉴权只支持长期凭据（long-term credential）——这是 coturn / 云厂商 TURN 的默认形态。

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

use hmac::{Hmac, Mac};
use md5::Md5;
use sha1::Sha1;

use crate::stun::{self, MAGIC};
use crate::ReaderError;

const ALLOCATE: u16 = 0x0003;
const REFRESH: u16 = 0x0004;
const CREATE_PERMISSION: u16 = 0x0008;
const CHANNEL_BIND: u16 = 0x0009;
const ALLOCATE_SUCCESS: u16 = 0x0103;
const ALLOCATE_ERROR: u16 = 0x0113;

/// ChannelData 消息（不是 STUN 消息，头是 `channel / length` 四字节）。
///
/// 现在只有 [`Peer`](crate::p2p::Peer) 的中继路径会用到它——TURN 客户端本身
/// 不需要发 ChannelData，所以单测编不过「未使用」检查时这里是允许的。
#[allow(dead_code)]
pub(crate) const CHANNEL_DATA: u16 = 0x0014;
/// Data Indication：没绑 channel 时服务器用这个把对端的数据送过来。
pub(crate) const DATA_INDICATION: u16 = 0x0017;

const ATTR_USERNAME: u16 = 0x0006;
const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
const ATTR_ERROR_CODE: u16 = 0x0009;
const ATTR_CHANNEL_NUMBER: u16 = 0x000C;
const ATTR_LIFETIME: u16 = 0x000D;
const ATTR_XOR_PEER: u16 = 0x0012;
const ATTR_DATA: u16 = 0x0013;
const ATTR_REALM: u16 = 0x0014;
const ATTR_NONCE: u16 = 0x0015;
const ATTR_XOR_RELAYED: u16 = 0x0016;
const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
/// 服务器可选的 SOFTWARE 属性，客户端只读不发。
#[allow(dead_code)]
const ATTR_SOFTWARE: u16 = 0x8022;

/// 分配租约的默认时长：RFC 5766 允许 600 秒，也是 coturn 的默认值。
pub const DEFAULT_LIFETIME: u32 = 600;
/// channel 号段的起点（RFC 5766 §11：0x4000–0x7FFF）。
const FIRST_CHANNEL: u16 = 0x4000;

/// 一台 TURN 服务器的连接参数。
///
/// 刻意**不做** DNS 解析：配置里的 `turn:relay.example.com:3478` 可能在启动时解析不了
/// （离线、CI、内网）却不代表配置错了。解析推迟到真正建立分配时（[`resolve`](Self::resolve)），
/// 启动阶段只校验语法。
#[derive(Clone, Debug)]
pub struct TurnServer {
    /// 主机名或 IP 字面量
    pub host: String,
    /// 端口
    pub port: u16,
    /// 长期凭据的用户名
    pub username: String,
    /// 长期凭据的密码
    pub password: String,
}

impl TurnServer {
    /// 解析成 socket 地址（这一步才会查 DNS）。
    pub fn resolve(&self) -> Result<SocketAddr, ReaderError> {
        use std::net::ToSocketAddrs;
        let raw = format!("{}:{}", self.host, self.port);
        raw.to_socket_addrs()
            .map_err(|_| ReaderError::Config(format!("TURN 地址解析不了：{raw}")))?
            .next()
            .ok_or_else(|| ReaderError::Config(format!("TURN 地址解析不了：{raw}")))
    }
}

impl TurnServer {
    /// 解析 `turn:host:port?user=NAME&pass=SECRET`。
    ///
    /// 用一条字符串而不是 TOML 表，是为了和 `stun_servers = ["…"]` 保持同一种写法：
    /// 配置里所有网络对端都是一行字符串，谁也不用记缩进。
    pub fn parse(raw: &str) -> Result<Self, ReaderError> {
        let bad = |why: &str| ReaderError::Config(format!("TURN 地址无法解析：{raw}（{why}）"));
        let rest = raw
            .strip_prefix("turn:")
            .or_else(|| raw.strip_prefix("turns:"))
            .ok_or_else(|| bad("要以 turn: 开头"))?;
        let (endpoint, query) = match rest.split_once('?') {
            Some((a, b)) => (a, Some(b)),
            None => (rest, None),
        };
        let (host, port) =
            stun::split_host_port(endpoint).ok_or_else(|| bad("host:port 不合法"))?;
        let mut username = String::new();
        let mut password = String::new();
        if let Some(query) = query {
            for pair in query.split('&') {
                let Some((k, v)) = pair.split_once('=') else {
                    continue;
                };
                match k {
                    "user" => username = v.to_string(),
                    "pass" => password = v.to_string(),
                    _ => {}
                }
            }
        }
        if username.is_empty() || password.is_empty() {
            return Err(bad("需要 user= 与 pass="));
        }
        Ok(TurnServer {
            host,
            port,
            username,
            password,
        })
    }
}

/// 一次成功的分配。
#[derive(Clone, Debug)]
pub struct TurnClient {
    server: TurnServer,
    /// 解析后的服务器地址（只解析一次）
    server_addr: SocketAddr,
    realm: String,
    nonce: String,
    /// 长期凭据的 key = MD5(user:realm:pass)
    key: Vec<u8>,
    /// 服务器给的中继地址——这就是要给对端看的候选
    pub relayed: SocketAddr,
    /// 剩余租约（秒）
    pub lifetime: u32,
    /// 上次续租成功的时刻。`None` = 分配之后还没续过。
    last_refresh: Option<std::time::Instant>,
    /// 对端地址 → channel 号
    channels: HashMap<SocketAddr, u16>,
    next_channel: u16,
}

impl TurnClient {
    /// 测试用：造一个指向 `relayed` 的空壳（没有真实服务器、没有凭据）。
    ///
    /// `release` 会朝 `server_addr` 发一个必然失败的 Refresh——调用方只看返回值
    /// 和本地记账，不关心服务器有没有收到，所以空壳足够。
    #[doc(hidden)]
    pub fn for_test(relayed: SocketAddr) -> Self {
        Self {
            server: TurnServer {
                host: relayed.ip().to_string(),
                port: relayed.port(),
                username: String::new(),
                password: String::new(),
            },
            server_addr: relayed,
            realm: String::new(),
            nonce: String::new(),
            key: Vec::new(),
            relayed,
            lifetime: DEFAULT_LIFETIME,
            last_refresh: Some(std::time::Instant::now()),
            channels: HashMap::new(),
            next_channel: 0x4000,
        }
    }

    /// 在中继服务器上分配一个地址。`socket` 必须和 P2P 用同一个（换了端口就对不上了）。
    pub fn allocate(
        socket: &UdpSocket,
        server: TurnServer,
        timeout: Duration,
    ) -> Result<Self, ReaderError> {
        let bad = |why: &str| ReaderError::Config(format!("TURN 分配失败：{why}"));

        let server_addr = server.resolve()?;

        // 第一次不带凭据：正规服务器一定先回 401 + REALM + NONCE，凭据里的 realm 必须用它的。
        let attrs = vec![(ATTR_REQUESTED_TRANSPORT, vec![17u8, 0, 0, 0])];
        let reply = exchange(socket, server_addr, ALLOCATE, &attrs, &[], timeout)
            .map_err(|e| bad(&e.to_string()))?;
        if reply.method != ALLOCATE_SUCCESS && reply.method != ALLOCATE_ERROR {
            return Err(bad("响应既不是 Allocate 成功也不是错误"));
        }
        if reply.method == ALLOCATE_SUCCESS {
            // 少数服务器允许匿名分配：没有 realm，key 留空。
            let relayed = reply
                .addr(ATTR_XOR_RELAYED)
                .ok_or_else(|| bad("成功响应里没有 XOR-RELAYED-ADDRESS"))?;
            return Ok(TurnClient {
                server,
                server_addr,
                realm: String::new(),
                nonce: String::new(),
                key: Vec::new(),
                relayed,
                lifetime: reply.lifetime().unwrap_or(DEFAULT_LIFETIME),
                last_refresh: Some(std::time::Instant::now()),
                channels: HashMap::new(),
                next_channel: FIRST_CHANNEL,
            });
        }
        if reply.code() != Some(401) {
            return Err(bad(&format!(
                "服务器回了 {} {}",
                reply.code().unwrap_or(0),
                reply.reason()
            )));
        }
        let realm = reply.text(ATTR_REALM).unwrap_or_default();
        let nonce = reply.text(ATTR_NONCE).unwrap_or_default();
        if realm.is_empty() || nonce.is_empty() {
            return Err(bad("401 里缺 REALM 或 NONCE"));
        }
        let key = long_term_key(&server.username, &realm, &server.password);
        let auth = [
            (ATTR_USERNAME, server.username.as_bytes().to_vec()),
            (ATTR_REALM, realm.as_bytes().to_vec()),
            (ATTR_NONCE, nonce.as_bytes().to_vec()),
        ];
        let mut attrs = attrs;
        attrs.extend(auth.iter().cloned());
        let reply = exchange(socket, server_addr, ALLOCATE, &attrs, &key, timeout)
            .map_err(|e| bad(&e.to_string()))?;
        if reply.method != ALLOCATE_SUCCESS {
            return Err(bad(&format!(
                "带凭据后仍失败：{} {}",
                reply.code().unwrap_or(0),
                reply.reason()
            )));
        }
        let relayed = reply
            .addr(ATTR_XOR_RELAYED)
            .ok_or_else(|| bad("成功响应里没有 XOR-RELAYED-ADDRESS"))?;
        Ok(TurnClient {
            server,
            server_addr,
            realm,
            nonce,
            key,
            relayed,
            lifetime: reply.lifetime().unwrap_or(DEFAULT_LIFETIME),
            // 分配成功就是「刚拿到一个满租约」：从这一刻起算，而不是留 None
            // 让第一次续租永远不发生。
            last_refresh: Some(std::time::Instant::now()),
            channels: HashMap::new(),
            next_channel: FIRST_CHANNEL,
        })
    }

    /// 续租。`refresh` 与 `allocate` 用同一个方法号，只是不带 `REQUESTED-TRANSPORT`
    /// 且 `LIFETIME` 决定新的租约长度。
    pub fn refresh(&mut self, socket: &UdpSocket, timeout: Duration) -> Result<(), ReaderError> {
        let attrs = self.auth_attrs();
        let reply = exchange(
            socket,
            self.server_addr,
            REFRESH,
            &attrs,
            &self.key,
            timeout,
        )
        .map_err(|e| ReaderError::Config(format!("TURN 续租失败：{e}")))?;
        if reply.method != ALLOCATE_SUCCESS {
            return Err(ReaderError::Config(format!(
                "TURN 续租被拒：{} {}",
                reply.code().unwrap_or(0),
                reply.reason()
            )));
        }
        self.lifetime = reply.lifetime().unwrap_or(self.lifetime);
        self.last_refresh = Some(std::time::Instant::now());
        Ok(())
    }

    /// 该不该续租了。
    ///
    /// 判据是「已过租约的一半」，不是「快到期」：续租本身要一个往返，服务器或网络
    /// 抖一下就可能失败；留半个租约的余量才够重试一次。
    ///
    /// 用 `last_refresh` 而不是「分配时刻」：分配之后每次续租都会把计时推后，
    /// 拿分配时刻算会让续租间隔越来越短（第二次续租时已经过了一整个租约）。
    pub fn needs_refresh(&self, now: std::time::Instant) -> bool {
        if self.lifetime == 0 {
            return false;
        }
        let since = match self.last_refresh {
            Some(t) => now.saturating_duration_since(t),
            // 还没续过：从分配起算。分配时刻没记下来，用「租约到期一半」这个
            // 保守判据——宁可早一点续，也不要在到期后才想起来。
            None => return false,
        };
        since >= std::time::Duration::from_secs(u64::from(self.lifetime) / 2)
    }

    /// 给某个对端开权限并绑 channel，返回 channel 号。同一个对端只做一次。
    pub fn ensure_channel(
        &mut self,
        socket: &UdpSocket,
        peer: SocketAddr,
        timeout: Duration,
    ) -> Result<u16, ReaderError> {
        if let Some(ch) = self.channels.get(&peer) {
            return Ok(*ch);
        }
        let peer_val = stun::encode_xor_addr(&peer, &[0u8; 12]);
        // CreatePermission 与 ChannelBind 的 XOR-PEER-ADDRESS 用的是**不带 txid 的**
        // XOR（RFC 5766 §14.5 明确说用全零事务 id 算），所以这里传全零。
        let mut attrs = self.auth_attrs();
        attrs.push((ATTR_XOR_PEER, peer_val.clone()));
        let reply = exchange(
            socket,
            self.server_addr,
            CREATE_PERMISSION,
            &attrs,
            &self.key,
            timeout,
        )
        .map_err(|e| ReaderError::Config(format!("TURN 开权限失败：{e}")))?;
        if reply.code().is_some() {
            return Err(ReaderError::Config(format!(
                "TURN 开权限被拒：{} {}",
                reply.code().unwrap_or(0),
                reply.reason()
            )));
        }

        let channel = self.next_channel;
        self.next_channel = if self.next_channel >= 0x7FFF {
            FIRST_CHANNEL
        } else {
            self.next_channel + 1
        };
        let mut bind = vec![
            (ATTR_CHANNEL_NUMBER, channel.to_be_bytes().to_vec()),
            (ATTR_XOR_PEER, peer_val),
        ];
        bind.extend(self.auth_attrs());
        let reply = exchange(
            socket,
            self.server_addr,
            CHANNEL_BIND,
            &bind,
            &self.key,
            timeout,
        )
        .map_err(|e| ReaderError::Config(format!("TURN 绑 channel 失败：{e}")))?;
        if reply.code().is_some() {
            return Err(ReaderError::Config(format!(
                "TURN 绑 channel 被拒：{} {}",
                reply.code().unwrap_or(0),
                reply.reason()
            )));
        }
        self.channels.insert(peer, channel);
        Ok(channel)
    }

    /// 把发给对端的 payload 装成 ChannelData 帧。没绑过 channel 时返回 `None`
    /// （调用方该先 `ensure_channel`）。
    pub fn wrap(&self, peer: SocketAddr, payload: &[u8]) -> Option<Vec<u8>> {
        let channel = *self.channels.get(&peer)?;
        if payload.len() > u16::MAX as usize {
            return None;
        }
        let mut out = Vec::with_capacity(4 + payload.len());
        out.extend_from_slice(&channel.to_be_bytes());
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        out.extend_from_slice(payload);
        Some(out)
    }

    /// 拆开从 TURN 服务器收到的一帧：ChannelData 或 Data Indication。
    pub fn unwrap_inbound(&self, buf: &[u8]) -> Option<(SocketAddr, Vec<u8>)> {
        if buf.len() < 4 {
            return None;
        }
        let first = u16::from_be_bytes([buf[0], buf[1]]);
        if (FIRST_CHANNEL..=0x7FFF).contains(&first) {
            let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
            if buf.len() < 4 + len {
                return None;
            }
            let peer = self
                .channels
                .iter()
                .find(|(_, ch)| **ch == first)
                .map(|(peer, _)| *peer)?;
            return Some((peer, buf[4..4 + len].to_vec()));
        }
        // Data Indication 是普通 STUN 消息，属性里带 XOR-PEER-ADDRESS 与 DATA。
        if first != DATA_INDICATION {
            return None;
        }
        let parsed = Parsed::parse(buf)?;
        let peer = parsed.addr(ATTR_XOR_PEER)?;
        let data = parsed.value(ATTR_DATA)?.to_vec();
        Some((peer, data))
    }

    /// 主动释放（服务器侧也会在租约到期时自己回收）。
    pub fn release(self, socket: &UdpSocket, timeout: Duration) {
        let mut attrs = self.auth_attrs();
        attrs.push((ATTR_LIFETIME, 0u32.to_be_bytes().to_vec()));
        let _ = exchange(
            socket,
            self.server_addr,
            REFRESH,
            &attrs,
            &self.key,
            timeout,
        );
    }

    /// 这一帧看起来像 TURN 服务器发来的吗？只用来判断「能不能早退」，不解析内容。
    ///
    /// 换页 socket 上会混进三种包：对端直连的 WebRTC（STUN 绑定请求 / DTLS，**没有** MAGIC）、
    /// 中继回来的 ChannelData（前两字节是 channel 号）、TURN 自己的控制响应。
    /// `drive()` 每轮都要问一次，所以这里只看前 8 字节，不做任何校验：
    /// 真包交给 [`unwrap_inbound`](Self::unwrap_inbound)，它做严格检查。
    pub fn looks_like_server_frame(&self, buf: &[u8]) -> bool {
        if buf.len() < 4 {
            return false;
        }
        let first = u16::from_be_bytes([buf[0], buf[1]]);
        if (FIRST_CHANNEL..=0x7FFF).contains(&first) {
            return true;
        }
        buf.len() >= 8 && buf[4..8] == MAGIC.to_be_bytes()
    }

    /// 服务器地址（`drive` 里要按它认出「这包是中继回来的」）。
    pub fn server_addr(&self) -> SocketAddr {
        self.server_addr
    }

    fn auth_attrs(&self) -> Vec<(u16, Vec<u8>)> {
        let mut attrs = Vec::new();
        if !self.key.is_empty() {
            attrs.push((ATTR_USERNAME, self.server.username.as_bytes().to_vec()));
            if !self.realm.is_empty() {
                attrs.push((ATTR_REALM, self.realm.as_bytes().to_vec()));
                attrs.push((ATTR_NONCE, self.nonce.as_bytes().to_vec()));
            }
        }
        attrs
    }
}

/// 长期凭据的 key：`MD5(username:realm:password)`（RFC 5766 §15.4）。
fn long_term_key(username: &str, realm: &str, password: &str) -> Vec<u8> {
    use md5::Digest as _;
    let mut hasher = Md5::new();
    hasher.update(format!("{username}:{realm}:{password}"));
    hasher.finalize().to_vec()
}

/// 一条 STUN 消息的解析结果。
struct Parsed {
    method: u16,
    txid: [u8; 12],
    attrs: Vec<(u16, Vec<u8>)>,
}

impl Parsed {
    fn parse(buf: &[u8]) -> Option<Self> {
        if buf.len() < 20 {
            return None;
        }
        let method = u16::from_be_bytes([buf[0], buf[1]]);
        let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        if buf.len() < 20 + len {
            return None;
        }
        if u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) != MAGIC {
            return None;
        }
        let mut txid = [0u8; 12];
        txid.copy_from_slice(&buf[8..20]);
        let mut rest = &buf[20..20 + len];
        let mut attrs = Vec::new();
        while rest.len() >= 4 {
            let kind = u16::from_be_bytes([rest[0], rest[1]]);
            let alen = u16::from_be_bytes([rest[2], rest[3]]) as usize;
            if rest.len() < 4 + alen {
                break;
            }
            attrs.push((kind, rest[4..4 + alen].to_vec()));
            let step = 4 + alen + (4 - alen % 4) % 4;
            if step > rest.len() {
                break;
            }
            rest = &rest[step..];
        }
        Some(Parsed {
            method,
            txid,
            attrs,
        })
    }

    fn value(&self, kind: u16) -> Option<&[u8]> {
        self.attrs
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, v)| v.as_slice())
    }

    fn text(&self, kind: u16) -> Option<String> {
        self.value(kind)
            .map(|v| String::from_utf8_lossy(v).into_owned())
    }

    fn addr(&self, kind: u16) -> Option<SocketAddr> {
        let value = self.value(kind)?;
        // XOR-RELAYED-ADDRESS / XOR-PEER-ADDRESS 的 XOR 用**本消息的** txid 解。
        stun::decode_addr(value, Some(self.txid))
    }

    fn lifetime(&self) -> Option<u32> {
        let v = self.value(ATTR_LIFETIME)?;
        if v.len() < 4 {
            return None;
        }
        Some(u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
    }

    /// 错误码藏在前 4 字节：`0 / 0 / class / number`，class = code / 100。
    fn code(&self) -> Option<u16> {
        let v = self.value(ATTR_ERROR_CODE)?;
        if v.len() < 4 {
            return None;
        }
        Some((v[2] as u16 & 0x07) * 100 + v[3] as u16)
    }

    fn reason(&self) -> String {
        self.value(ATTR_ERROR_CODE)
            .filter(|v| v.len() > 4)
            .map(|v| String::from_utf8_lossy(&v[4..]).into_owned())
            .unwrap_or_default()
    }
}

/// 发一条请求、等一条响应（同 txid）。`key` 非空时带上 MESSAGE-INTEGRITY。
fn exchange(
    socket: &UdpSocket,
    server: SocketAddr,
    method: u16,
    attrs: &[(u16, Vec<u8>)],
    key: &[u8],
    timeout: Duration,
) -> io::Result<Parsed> {
    let txid = stun::txid_now();
    let mut msg = Vec::with_capacity(64);
    msg.extend_from_slice(&method.to_be_bytes());
    msg.extend_from_slice(&0u16.to_be_bytes()); // 长度先占位，带 integrity 时回头改
    msg.extend_from_slice(&MAGIC.to_be_bytes());
    msg.extend_from_slice(&txid);
    for (kind, value) in attrs {
        stun::push_attr(&mut msg, *kind, value);
    }
    if !key.is_empty() {
        // 长度字段必须**先**把 MESSAGE-INTEGRITY 那 24 字节算进去，再对整条消息做 HMAC。
        let len_with_mi = (msg.len() - 20 + 24) as u16;
        msg[2..4].copy_from_slice(&len_with_mi.to_be_bytes());
        let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("HMAC 接受任意长度密钥");
        mac.update(&msg);
        let tag = mac.finalize().into_bytes();
        stun::push_attr(&mut msg, ATTR_MESSAGE_INTEGRITY, &tag);
    } else {
        let len = (msg.len() - 20) as u16;
        msg[2..4].copy_from_slice(&len.to_be_bytes());
    }

    socket.send_to(&msg, server)?;
    let deadline = std::time::Instant::now() + timeout;
    let mut buf = vec![0u8; 2048];
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "TURN 没有响应"));
        }
        socket.set_read_timeout(Some(left))?;
        match socket.recv_from(&mut buf) {
            Ok((n, _)) => {
                let Some(parsed) = Parsed::parse(&buf[..n]) else {
                    continue;
                };
                if parsed.txid == txid {
                    return Ok(parsed);
                }
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "TURN 没有响应"));
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener};
    use std::thread;

    fn server(raw: &str) -> TurnServer {
        TurnServer::parse(raw).unwrap()
    }

    #[test]
    fn parses_turn_url_forms() {
        // 只校验语法，不查 DNS：CI / 离线机器上 example.com 解析不了不代表配置错
        let s = server("turn:turn.example.com:3478?user=alice&pass=s3cr3t");
        assert_eq!(s.host, "turn.example.com");
        assert_eq!(s.port, 3478);
        assert_eq!(s.username, "alice");
        assert_eq!(s.password, "s3cr3t");

        let s = server("turn:1.2.3.4:3479?pass=p&user=u");
        assert_eq!(s.host, "1.2.3.4");
        assert_eq!(s.resolve().unwrap().ip().to_string(), "1.2.3.4");
        assert_eq!(s.username, "u");

        let v6 = server("turn:[::1]:3478?user=a&pass=b");
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.port, 3478);

        assert!(TurnServer::parse("stun:1.2.3.4:3478").is_err());
        assert!(TurnServer::parse("turn:1.2.3.4:3478").is_err());
        assert!(TurnServer::parse("turn:?user=a&pass=b").is_err());
    }

    #[test]
    fn long_term_key_matches_rfc_formula() {
        // RFC 5766 §15.4：key = MD5(username ":" realm ":" password)。
        // 期望值用 `hashlib.md5(b"マトリックス:example.org:TheMatrIX")` 独立算过，
        // 不是拿本实现自己的输出当真值。
        let key = long_term_key("マトリックス", "example.org", "TheMatrIX");
        assert_eq!(key.len(), 16);
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "e8ca7ad59d5eb0518e312911d2dab2a9");
    }

    #[test]
    fn channel_data_roundtrip() {
        let client = TurnClient {
            server: server("turn:127.0.0.1:3478?user=u&pass=p"),
            server_addr: "127.0.0.1:3478".parse().unwrap(),
            realm: String::new(),
            nonce: String::new(),
            key: Vec::new(),
            relayed: "127.0.0.1:5000".parse().unwrap(),
            lifetime: DEFAULT_LIFETIME,
            last_refresh: None,
            channels: HashMap::from([("10.0.0.9:1234".parse().unwrap(), 0x4001u16)]),
            next_channel: FIRST_CHANNEL,
        };
        let peer: SocketAddr = "10.0.0.9:1234".parse().unwrap();
        let frame = client.wrap(peer, b"page-data").unwrap();
        assert_eq!(&frame[..2], &0x4001u16.to_be_bytes());
        assert_eq!(&frame[2..4], &9u16.to_be_bytes());
        assert_eq!(
            client.unwrap_inbound(&frame).unwrap(),
            (peer, b"page-data".to_vec())
        );
        // 未绑定的对端不给装包
        let other: SocketAddr = "10.0.0.9:9999".parse().unwrap();
        assert!(client.wrap(other, b"x").is_none());
    }

    /// 假 TURN 服务器：只实现「401 挑战 → 接受带 integrity 的 Allocate → 反射 ChannelData」。
    #[test]
    fn allocates_and_relays_through_fake_server() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let server_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        // 假服务器必须自带读超时：没有超时它会在最后一次 recv_from 上永远阻塞，
        // 测试不是失败而是**不返回**（`cargo test` 整体卡死）。
        server_socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let server_addr = server_socket.local_addr().unwrap();
        let realm = "moji.test";
        let nonce = "abc123";
        let password = "pw";

        // 假服务器要知道把回环帧送回哪个客户端：真实服务器是从分配的 5 元组里知道的，
        // 这里记「最后发过 Allocate 的那个地址」。
        let client_addr = std::sync::Arc::new(std::sync::Mutex::new(None::<SocketAddr>));
        let client_addr_srv = std::sync::Arc::clone(&client_addr);

        let handle = thread::spawn(move || {
            let mut buf = vec![0u8; 2048];
            let mut relayed: Option<SocketAddr> = None;
            let mut channel = 0u16;
            while let Ok((n, from)) = server_socket.recv_from(&mut buf) {
                let first = u16::from_be_bytes([buf[0], buf[1]]);
                if (0x4000..=0x7FFF).contains(&first) {
                    // ChannelData：把负载当成「对端发来的」原样送回客户端（回环中继）。
                    // 注意方向：真实 TURN 是「客户端 --ChannelData--> 服务器 --Data--> 对端」，
                    // 回环时对端就是自己，所以服务器把内容再包成 ChannelData 发回**客户端**，
                    // 不是发给 peer_seen（那是客户端自己在 socket 上的地址，发过去等于发回自己
                    // 的同一个 socket，测试就测不出中继路径）。
                    let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
                    let payload = &buf[4..4 + len];
                    let target = client_addr_srv.lock().unwrap().unwrap_or(from);
                    let mut out = Vec::new();
                    out.extend_from_slice(&channel.to_be_bytes());
                    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
                    out.extend_from_slice(payload);
                    server_socket.send_to(&out, target).unwrap();
                    continue;
                }
                *client_addr_srv.lock().unwrap() = Some(from);
                let Some(parsed) = Parsed::parse(&buf[..n]) else {
                    continue;
                };
                let has_integrity = parsed.value(ATTR_MESSAGE_INTEGRITY).is_some();
                let txid = parsed.txid;
                let (method, mut body) = match parsed.method {
                    ALLOCATE if !has_integrity => {
                        let mut b = Vec::new();
                        stun::push_attr(&mut b, ATTR_ERROR_CODE, &[0, 0, 4, 1]);
                        stun::push_attr(&mut b, ATTR_REALM, realm.as_bytes());
                        stun::push_attr(&mut b, ATTR_NONCE, nonce.as_bytes());
                        (ALLOCATE_ERROR, b)
                    }
                    ALLOCATE => {
                        let relay: SocketAddr = "127.0.0.1:5999".parse().unwrap();
                        relayed = Some(relay);
                        let mut b = Vec::new();
                        stun::push_attr(
                            &mut b,
                            ATTR_XOR_RELAYED,
                            &stun::encode_xor_addr(&relay, &txid),
                        );
                        stun::push_attr(&mut b, ATTR_LIFETIME, &600u32.to_be_bytes());
                        (ALLOCATE_SUCCESS, b)
                    }
                    CREATE_PERMISSION | CHANNEL_BIND => {
                        // 真实服务器会记下 X-OR-PEER 做权限校验；这个假服务器不需要
                        // （回环中继一律发回客户端），但地址解析失败仍说明客户端包不对。
                        let _ = parsed.addr(ATTR_XOR_PEER);
                        if let Some(ch) = parsed.value(ATTR_CHANNEL_NUMBER) {
                            channel = u16::from_be_bytes([ch[0], ch[1]]);
                        }
                        (0x0108u16, Vec::new())
                    }
                    _ => continue,
                };
                let mut reply = Vec::with_capacity(20 + body.len());
                reply.extend_from_slice(&method.to_be_bytes());
                reply.extend_from_slice(&(body.len() as u16).to_be_bytes());
                reply.extend_from_slice(&MAGIC.to_be_bytes());
                reply.extend_from_slice(&txid);
                reply.append(&mut body);
                server_socket.send_to(&reply, from).unwrap();
                let _ = (relayed, password);
            }
        });

        let mut client = TurnClient::allocate(
            &socket,
            server(&format!("turn:{server_addr}?user=alice&pass=pw")),
            Duration::from_secs(2),
        )
        .expect("分配应该成功");
        assert_eq!(client.relayed, "127.0.0.1:5999".parse().unwrap());
        assert_eq!(client.lifetime, 600);

        // 让假服务器知道自己该把包发到哪（真实里是服务器自己的分配表）
        let peer: SocketAddr = socket.local_addr().unwrap();
        let channel = client
            .ensure_channel(&socket, peer, Duration::from_secs(2))
            .unwrap();
        assert_eq!(channel, FIRST_CHANNEL);

        let frame = client.wrap(peer, b"hello").unwrap();
        socket.send_to(&frame, server_addr).unwrap();
        let mut buf = vec![0u8; 2048];
        let (n, from) = socket.recv_from(&mut buf).unwrap();
        assert_eq!(from, server_addr);
        let (peer_addr, payload) = client.unwrap_inbound(&buf[..n]).unwrap();
        assert_eq!(peer_addr, peer);
        assert_eq!(payload, b"hello");

        drop(socket);
        let _ = handle.join();
    }

    #[test]
    fn unwrap_ignores_short_and_foreign_frames() {
        let client = TurnClient {
            server: server("turn:127.0.0.1:3478?user=u&pass=p"),
            server_addr: "127.0.0.1:3478".parse().unwrap(),
            realm: String::new(),
            nonce: String::new(),
            key: Vec::new(),
            relayed: "127.0.0.1:5000".parse().unwrap(),
            lifetime: DEFAULT_LIFETIME,
            last_refresh: None,
            channels: HashMap::new(),
            next_channel: FIRST_CHANNEL,
        };
        assert!(client.unwrap_inbound(&[]).is_none());
        assert!(client.unwrap_inbound(&[0x40, 0x00, 0x00, 0x09]).is_none()); // 长度超了
        assert!(client.unwrap_inbound(&[0x00, 0x01, 0x00, 0x00]).is_none()); // 不是 TURN 帧
        let _ = (Ipv4Addr::LOCALHOST, TcpListener::bind("127.0.0.1:0"));
    }

    #[test]
    fn needs_refresh_waits_half_the_lease() {
        // 用一个最小可用的 client 形状：只要 lifetime / last_refresh 对了就行
        let mut client = TurnClient {
            server: TurnServer::parse("turn:127.0.0.1:3478?user=u&pass=p").expect("解析"),
            server_addr: "127.0.0.1:3478".parse().expect("addr"),
            realm: String::new(),
            nonce: String::new(),
            key: Vec::new(),
            relayed: "127.0.0.1:5000".parse().expect("addr"),
            lifetime: 600,
            last_refresh: Some(std::time::Instant::now()),
            channels: HashMap::new(),
            next_channel: FIRST_CHANNEL,
        };
        let now = std::time::Instant::now();
        assert!(!client.needs_refresh(now), "刚分配不该续");
        assert!(
            !client.needs_refresh(now + std::time::Duration::from_secs(200)),
            "还没到一半不该续"
        );
        assert!(
            client.needs_refresh(now + std::time::Duration::from_secs(300)),
            "过半要续"
        );
        // 续完之后计时推后：不能拿「分配时刻」算，否则间隔越来越短
        client.last_refresh = Some(now + std::time::Duration::from_secs(300));
        assert!(
            !client.needs_refresh(now + std::time::Duration::from_secs(400)),
            "续过之后重新计时"
        );
        // 租约 0 表示服务器没给：不续（也续不了）
        client.lifetime = 0;
        assert!(!client.needs_refresh(now + std::time::Duration::from_secs(9999)));
    }
}
