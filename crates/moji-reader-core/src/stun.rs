//! 最小 STUN 客户端（RFC 5389 Binding Request）。
//!
//! 只做一件事：问 STUN 服务器「我出去的那个公网地址是什么」，拿回来当 srflx 候选。
//! 家宽/移动网下两端都在 NAT 后，只有 host candidate 是永远连不上的——缺的就是这一步。
//!
//! TURN 的中继分配在 [`crate::turn`]：它复用这里的属性编解码与 XOR 地址格式，
//! 额外加上长期凭据的 MESSAGE-INTEGRITY。两边都在同一条「拿到地址 → 加候选」的路上。

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use crate::ReaderError;

pub(crate) const MAGIC: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const ATTR_XOR_MAPPED: u16 = 0x0020;
const ATTR_MAPPED: u16 = 0x0001;
const ATTR_SOFTWARE: u16 = 0x8022;

/// 一次抓到的公网地址。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapped {
    /// 服务器看到的、我们这个 socket 的公网地址
    pub addr: SocketAddr,
}

/// 拼一个 Binding Request。
///
/// `txid` 由调用方给：测试里可以写死，线上用随机数（见 [`txid_from_entropy`]）。
pub fn build_request(txid: [u8; 12], software: Option<&str>) -> Vec<u8> {
    let mut attrs = Vec::new();
    if let Some(sw) = software {
        let bytes = sw.as_bytes();
        // 4 字节对齐的 padding，STUN 属性长度字段不含 padding。
        let pad = (4 - bytes.len() % 4) % 4;
        attrs.extend_from_slice(&ATTR_SOFTWARE.to_be_bytes());
        attrs.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        attrs.extend_from_slice(bytes);
        attrs.extend(std::iter::repeat_n(0u8, pad));
    }
    let mut out = Vec::with_capacity(20 + attrs.len());
    out.extend_from_slice(&BINDING_REQUEST.to_be_bytes());
    out.extend_from_slice(&(attrs.len() as u16).to_be_bytes());
    out.extend_from_slice(&MAGIC.to_be_bytes());
    out.extend_from_slice(&txid);
    out.extend_from_slice(&attrs);
    out
}

/// 解析 Binding Success Response，返回服务器看到的地址。
///
/// 只认 `XOR-MAPPED-ADDRESS`，退一步认旧的 `MAPPED-ADDRESS`（无 XOR，少量老服务器）。
/// 其他属性（`SOFTWARE` / `MESSAGE-INTEGRITY`）跳过——我们只发不带鉴权的请求。
pub fn parse_response(buf: &[u8], txid: [u8; 12]) -> Result<Mapped, ReaderError> {
    let bad = |why: &str| ReaderError::Config(format!("STUN 响应无效：{why}"));
    if buf.len() < 20 {
        return Err(bad("短于 20 字节头"));
    }
    let ty = u16::from_be_bytes([buf[0], buf[1]]);
    if ty != BINDING_SUCCESS {
        return Err(bad(&format!("不是 Binding Success（type=0x{ty:04x}）")));
    }
    let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if buf.len() < 20 + len {
        return Err(bad("属性区被截断"));
    }
    if u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) != MAGIC {
        return Err(bad("magic cookie 不对"));
    }
    // 事务 id 必须和我们发的一致，否则是上一轮的迟到包。
    if buf[8..20] != txid {
        return Err(bad("事务 id 不匹配"));
    }

    let mut rest = &buf[20..20 + len];
    let mut mapped_plain = None;
    while rest.len() >= 4 {
        let attr_ty = u16::from_be_bytes([rest[0], rest[1]]);
        let attr_len = u16::from_be_bytes([rest[2], rest[3]]) as usize;
        if rest.len() < 4 + attr_len {
            return Err(bad("属性长度越界"));
        }
        let value = &rest[4..4 + attr_len];
        match attr_ty {
            ATTR_XOR_MAPPED => {
                if let Some(addr) = decode_addr(value, Some(txid)) {
                    return Ok(Mapped { addr });
                }
            }
            ATTR_MAPPED => mapped_plain = decode_addr(value, None),
            _ => {}
        }
        let pad = (4 - attr_len % 4) % 4;
        let step = 4 + attr_len + pad;
        if rest.len() < step {
            break;
        }
        rest = &rest[step..];
    }
    match mapped_plain {
        Some(addr) => Ok(Mapped { addr }),
        None => Err(bad("没有 MAPPED-ADDRESS 属性")),
    }
}

/// 地址属性的值为 `0 / family / port / addr`；`Some(txid)` 表示要按 XOR 解开。
pub(crate) fn decode_addr(value: &[u8], txid: Option<[u8; 12]>) -> Option<SocketAddr> {
    if value.len() < 4 {
        return None;
    }
    let family = value[1];
    let mut port = u16::from_be_bytes([value[2], value[3]]);
    let mut body = value[4..].to_vec();
    if txid.is_some() {
        port ^= (MAGIC >> 16) as u16;
    }
    match family {
        0x01 if body.len() == 4 => {
            if txid.is_some() {
                for (i, b) in body.iter_mut().enumerate() {
                    *b ^= MAGIC.to_be_bytes()[i];
                }
            }
            let ip = Ipv4Addr::new(body[0], body[1], body[2], body[3]);
            Some(SocketAddr::new(IpAddr::V4(ip), port))
        }
        0x02 if body.len() == 16 => {
            if let Some(txid) = txid {
                let mask: Vec<u8> = MAGIC
                    .to_be_bytes()
                    .iter()
                    .chain(txid.iter())
                    .copied()
                    .collect();
                for (i, b) in body.iter_mut().enumerate() {
                    *b ^= mask[i];
                }
            }
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&body);
            let ip = Ipv6Addr::from(octets);
            Some(SocketAddr::new(IpAddr::V6(ip), port))
        }
        _ => None,
    }
}

/// 按 4 字节对齐写一个属性（长度字段不含 padding）。
pub(crate) fn push_attr(out: &mut Vec<u8>, kind: u16, value: &[u8]) {
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value);
    out.extend(std::iter::repeat_n(0u8, (4 - value.len() % 4) % 4));
}

/// 把地址编成 XOR-*-ADDRESS 属性的值（`0 / family / xor-port / xor-addr`）。
pub(crate) fn encode_xor_addr(addr: &SocketAddr, txid: &[u8; 12]) -> Vec<u8> {
    let mut out = Vec::with_capacity(20);
    out.push(0);
    match addr.ip() {
        IpAddr::V4(ip) => {
            out.push(0x01);
            out.extend_from_slice(&(addr.port() ^ (MAGIC >> 16) as u16).to_be_bytes());
            let mask = MAGIC.to_be_bytes();
            for (i, b) in ip.octets().iter().enumerate() {
                out.push(b ^ mask[i]);
            }
        }
        IpAddr::V6(ip) => {
            out.push(0x02);
            out.extend_from_slice(&(addr.port() ^ (MAGIC >> 16) as u16).to_be_bytes());
            let mask: Vec<u8> = MAGIC
                .to_be_bytes()
                .iter()
                .chain(txid.iter())
                .copied()
                .collect();
            for (i, b) in ip.octets().iter().enumerate() {
                out.push(b ^ mask[i]);
            }
        }
    }
    out
}

/// 用系统时钟的纳秒做事务 id（不是密码学随机，够防迟到包就行）。
pub fn txid_now() -> [u8; 12] {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut txid = [0u8; 12];
    txid[..8].copy_from_slice(&(nanos as u64).to_be_bytes());
    txid[8..].copy_from_slice(&(std::process::id() as u32).to_be_bytes());
    txid
}

/// 从**已有 socket** 发一次 Binding Request，返回公网地址。
///
/// 必须复用 P2P 的那个 socket：换了 socket 拿到的公网端口是另一个，候选就废了。
pub fn query_from(socket: &UdpSocket, server: SocketAddr, timeout: Duration) -> io::Result<Mapped> {
    let txid = txid_now();
    let req = build_request(txid, Some("moji-reader"));
    socket.send_to(&req, server)?;

    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 1500];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "STUN 超时"));
        }
        socket.set_read_timeout(Some(left))?;
        let (n, from) = socket.recv_from(&mut buf)?;
        if from != server {
            // 不是 STUN 服务器来的包：可能是对端在连通性检查，丢掉继续等。
            continue;
        }
        match parse_response(&buf[..n], txid) {
            Ok(m) => {
                socket.set_read_timeout(None)?;
                return Ok(m);
            }
            // 同一个服务器的迟到/坏包：继续等下一个。
            Err(_) => continue,
        }
    }
}

/// 解析配置里的 `host:port`（也接受纯 IP 的 `ip:port`，IPv6 要带方括号）。
/// 只拆 `host:port`（或 `[v6]:port`），**不查 DNS**。
///
/// TURN 配置要在启动阶段校验语法，但那时可能没有网络；把解析留到真正连接，
/// 免得「配置写对了但离线」被误报成配置错误。
pub(crate) fn split_host_port(raw: &str) -> Option<(String, u16)> {
    let raw = raw.trim();
    let (host, port) = if let Some(rest) = raw.strip_prefix('[') {
        let (inside, tail) = rest.split_once(']')?;
        let port = tail.strip_prefix(':')?;
        (inside.to_string(), port)
    } else {
        let (host, port) = raw.rsplit_once(':')?;
        (host.to_string(), port)
    };
    if host.is_empty() {
        return None;
    }
    let port: u16 = port.parse().ok()?;
    Some((host, port))
}

pub fn parse_server(raw: &str) -> Result<SocketAddr, ReaderError> {
    use std::net::ToSocketAddrs;
    let bad = || ReaderError::Config(format!("STUN 服务器地址非法：{raw}"));
    let addrs: Vec<SocketAddr> = raw.to_socket_addrs().map_err(|_| bad())?.collect();
    addrs.into_iter().next().ok_or_else(bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TXID: [u8; 12] = [7u8; 12];

    /// 自己拼一个响应包，和真实服务器同构（XOR-MAPPED-ADDRESS）。
    fn response(mapped: SocketAddr, txid: [u8; 12]) -> Vec<u8> {
        let mut value = Vec::new();
        value.push(0x00); // reserved
        let port_xor = mapped.port() ^ (MAGIC >> 16) as u16;
        match mapped.ip() {
            IpAddr::V4(v4) => {
                value.push(0x01);
                value.extend_from_slice(&port_xor.to_be_bytes());
                for (i, b) in v4.octets().iter().enumerate() {
                    value.push(b ^ MAGIC.to_be_bytes()[i]);
                }
            }
            IpAddr::V6(v6) => {
                value.push(0x02);
                value.extend_from_slice(&port_xor.to_be_bytes());
                let mask: Vec<u8> = MAGIC
                    .to_be_bytes()
                    .iter()
                    .chain(txid.iter())
                    .copied()
                    .collect();
                for (i, b) in v6.octets().iter().enumerate() {
                    value.push(b ^ mask[i]);
                }
            }
        }
        // 属性：type(2) + len(2) + value + 4 字节对齐 padding
        let val_len = value.len();
        let pad = (4 - val_len % 4) % 4;
        let mut attr = Vec::new();
        attr.extend_from_slice(&ATTR_XOR_MAPPED.to_be_bytes());
        attr.extend_from_slice(&(val_len as u16).to_be_bytes());
        attr.extend_from_slice(&value);
        attr.extend(std::iter::repeat_n(0u8, pad));

        let mut out = Vec::new();
        out.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
        out.extend_from_slice(&(attr.len() as u16).to_be_bytes());
        out.extend_from_slice(&MAGIC.to_be_bytes());
        out.extend_from_slice(&txid);
        out.extend_from_slice(&attr);
        out
    }

    #[test]
    fn parses_ipv4_xor_mapped_address() {
        let mapped: SocketAddr = "203.0.113.9:51820".parse().unwrap();
        let m = parse_response(&response(mapped, TXID), TXID).expect("应当解出地址");
        assert_eq!(m.addr, mapped);
    }

    #[test]
    fn parses_ipv6_xor_mapped_address() {
        let mapped: SocketAddr = "[2001:db8::1]:4040".parse().unwrap();
        let m = parse_response(&response(mapped, TXID), TXID).expect("应当解出地址");
        assert_eq!(m.addr, mapped);
    }

    #[test]
    fn rejects_wrong_txid_and_short_buffers() {
        let mapped: SocketAddr = "203.0.113.9:1".parse().unwrap();
        let mut other = TXID;
        other[0] = 8;
        assert!(parse_response(&response(mapped, TXID), other).is_err());
        assert!(parse_response(&[0u8; 8], TXID).is_err());
    }

    #[test]
    fn request_has_magic_cookie_and_txid() {
        let req = build_request(TXID, Some("moji-reader"));
        assert_eq!(u16::from_be_bytes([req[0], req[1]]), BINDING_REQUEST);
        assert_eq!(u32::from_be_bytes([req[4], req[5], req[6], req[7]]), MAGIC);
        assert_eq!(&req[8..20], &TXID);
        // 属性区长度字段要和实际一致（含 SOFTWARE 的 padding）
        let len = u16::from_be_bytes([req[2], req[3]]) as usize;
        assert_eq!(req.len(), 20 + len);
    }

    #[test]
    fn queries_a_loopback_stun_server() {
        // 假服务器：收到请求就回一个说「你是 198.51.100.7:6000」的响应。
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let server_addr = server.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 1500];
            let (n, from) = server.recv_from(&mut buf).unwrap();
            let mut txid = [0u8; 12];
            txid.copy_from_slice(&buf[8..20]);
            assert_eq!(n, 20 + u16::from_be_bytes([buf[2], buf[3]]) as usize);
            let mapped: SocketAddr = "198.51.100.7:6000".parse().unwrap();
            server.send_to(&response(mapped, txid), from).unwrap();
        });

        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        let got = query_from(&client, server_addr, Duration::from_secs(3)).unwrap();
        assert_eq!(got.addr, "198.51.100.7:6000".parse::<SocketAddr>().unwrap());
        handle.join().unwrap();
    }

    #[test]
    fn parses_server_forms() {
        assert!(parse_server("127.0.0.1:3478").is_ok());
        assert!(parse_server("[::1]:3478").is_ok());
        assert!(parse_server("not a host").is_err());
    }
}
