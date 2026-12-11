//! P2P 分享/交换：一条 WebRTC DataChannel，两个进程直接换页。
//!
//! 为什么是 sans-IO：`str0m` 只算协议，不碰 socket。收发包留在我们手里，
//! 好处是同一份代码既能跑在本机 UDP，也能塞进 Android 的 native 层；
//! 代价是要自己写驱动循环（[`Peer::drive`]）。
//!
//! 信令（SDP offer/answer）**不走这里**：两端拿到的是一段可复制的文本，
//! 谁来传（本机 HTTP、`kuake://` 深链、二维码）由外壳决定。这里只负责
//! 「给一段 offer → 收一段 answer → 连上 → 换页」。

use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Once;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::channel::{ChannelData, ChannelId};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

use crate::turn::TurnClient;
use crate::{Id, ReaderError};

/// 摸一个「本机在默认路由上的出口 IP」。
///
/// 只是 `connect` 一个公网地址让内核选接口（UDP 不握手、不发包），然后读本地地址。
/// 拿不到就返回 `None`，调用方退回原地址——失败只会导致 host 候选不可用，不该让整个会话起不来。
fn egress_ip_hint(ipv4: bool) -> Option<std::net::IpAddr> {
    let probe = if ipv4 {
        "8.8.8.8:80"
    } else {
        "[2001:4860:4860::8888]:80"
    };
    let sock = UdpSocket::bind(if ipv4 { "0.0.0.0:0" } else { "[::]:0" }).ok()?;
    sock.connect(probe).ok()?;
    let addr = sock.local_addr().ok()?;
    if addr.ip().is_unspecified() || addr.ip().is_loopback() {
        return None;
    }
    Some(addr.ip())
}

/// 从一段 SDP 里挑出对端的 **relay 候选地址**（`a=candidate:… typ relay`）。
///
/// 为什么只认 relay：直连候选（host/srflx）各自都有本地地址可用，只有 relay 候选
/// 必须经 TURN 服务器转发——所以「要装 ChannelData 的目的地」永远只可能是它。
///
/// 认不出来就返回 `None`：没配 TURN 时 SDP 里本来就没有 relay 候选，这是正常情况。
fn relay_peer_of(sdp_json: &str) -> Option<SocketAddr> {
    // str0m 的 sdp 模块是私有的，拿不到 `MediaAttribute::Candidate` 的类型，
    // 所以直接扫序列化后的 SDP 文本：`"candidate:<foundation> <component> <transport>
    // <priority> <ip> <port> typ relay ..."`。这样反而更稳——不依赖 str0m 的
    // 内部类型布局，升版本也不会编译不过。
    let text = sdp_json.replace("\\r\\n", "\n").replace("\\n", "\n");
    text.split("candidate:").skip(1).find_map(|rest| {
        let head: Vec<&str> = rest.split_whitespace().take(8).collect();
        // 0 foundation, 1 component, 2 transport, 3 priority, 4 ip, 5 port, 6 "typ", 7 kind
        if head.len() < 8 || head[6] != "typ" || head[7] != "relay" {
            return None;
        }
        let ip: std::net::IpAddr = head[4].parse().ok()?;
        let port: u16 = head[5].parse().ok()?;
        Some(SocketAddr::new(ip, port))
    })
}

/// DataChannel 标签。两端必须一致，否则 `ChannelOpen` 认不出是哪个通道。
pub const CHANNEL_LABEL: &str = "moji-pages";

/// 单条消息上限：SCTP 单条消息太大对端会直接断链，超过就分片。
/// 单帧上限的默认值（32 KiB）。实际值来自 `moji.toml` 的 `swap.max_frame_bytes`，
/// 这里只是「配置没给」时的兜底，别在业务代码里直接引用。
pub const DEFAULT_MAX_FRAME: usize = 32 * 1024;

/// TURN 控制类请求（Allocate / CreatePermission / ChannelBind / Refresh）的等待上限。
///
/// 这些都是一问一答的控制包，不是数据面：等太久会把整个 `drive()` 卡住，
/// 而 `drive()` 是轮询驱动的（`GET /api/reader/swap/state` 每次都会调），
/// 卡住就是前端整个卡住。1.5 秒够一个 RTT 到最远的 TURN 节点。
const RELAY_OP_TIMEOUT: Duration = Duration::from_millis(1500);

/// 一次驱动的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum P2pEvent {
    /// ICE + DTLS 都通了
    Connected,
    /// 对端打开了换页通道
    ChannelOpen,
    /// 收到一条文本消息（信令之外的业务消息，比如 `{"op":"want"}`）
    Text(String),
    /// 收到一条二进制消息（页字节）
    Binary(Vec<u8>),
    /// 对端断开
    Disconnected,
}

/// 换页请求 / 应答的消息体。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SwapMsg {
    /// 我要第 `page` 页
    Want { book: String, page: u32 },
    /// 这是你要的那页：先发这条说明类型与书名/页数，紧跟着一条或多条二进制帧。
    ///
    /// 带上 `title` / `pages` 是为了让接收方**不必先导入同一本书**也能把页读起来：
    /// 收到第一页时按这个建一条书架记录，阅读器才有页数可用。
    Page {
        book: String,
        page: u32,
        mime: String,
        title: String,
        pages: u32,
    },
    /// 这页我没有
    Miss {
        book: String,
        page: u32,
        reason: String,
    },
    /// 聊完了
    Bye,
}

/// 一页的头部描述（书、页号、MIME、书名与总页数）。
///
/// 为什么单独成结构：`send_page` 早先是 6 个位置参数，调用点读起来是
/// `send_page(&id, 7, "image/png", "海贼王", 42, &bytes)` —— 参数一多就没人记得住顺序。
pub struct PageHead<'a> {
    pub book: &'a Id,
    pub page: u32,
    pub mime: &'a str,
    pub meta: BookMeta<'a>,
}

/// 书名与总页数（接收端第一次见到某本书时用来补一条书架记录）。
pub struct BookMeta<'a> {
    pub title: &'a str,
    pub pages: u32,
}

/// 一次寄页的完整入参：页头 + 字节。
pub struct PageOut<'a> {
    pub head: PageHead<'a>,
    pub bytes: &'a [u8],
}

/// 一个 P2P 端点：一个 UDP socket + 一个 `Rtc`。
///
/// 字段数超过 4 是刻意的例外：这是**传输句柄**而不是领域模型，把 rtc / socket /
/// 超时时刻 / 通道句柄拆成子结构只会在 `drive()` 里来回穿引用，读起来更差。
/// 领域类型（Book / CacheEntry / PageHead）仍然守 ≤4。
pub struct Peer {
    rtc: Rtc,
    socket: UdpSocket,
    pending: Option<SdpPendingOffer>,
    channel: Option<ChannelId>,
    /// 下次该喂 `Input::Timeout` 的时刻
    next_timeout: Instant,
    connected: bool,
    events: Vec<P2pEvent>,
    /// 单帧字节上限（来自 `moji.toml`，发送切帧与接收判尾都用它）
    max_frame: usize,
    /// 从 STUN 拿到的公网地址（srflx 候选）。str0m 0.26 不暴露本地候选清单，
    /// 这里自己记账，排查跨网问题时能直接看到「有没有拿到公网地址」。
    reflexive: Vec<SocketAddr>,
    /// TURN 分配（relay 候选）。`None` = 没配或分配失败，此时只能靠 host/srflx 直连。
    relay: Option<TurnClient>,
    /// 中继候选的地址，用来在 [`release_relay`](Self::release_relay) 时把它从 str0m 里撤掉。
    ///
    /// 不撤的后果：分配已经没了，候选还在，str0m 会继续拿它打洞——打不通又不会报错，
    /// 只是把本可以直连的会话拖慢。
    relay_candidate: Option<SocketAddr>,
    /// 中继路径要用的对端地址：解析完 SDP 才有，建连前一直是 `None`。
    ///
    /// 中继是**双向**的：自己发给对端要 `wrap` 成 ChannelData 发往 TURN 服务器，
    /// 对端发给自己的包也只会从 TURN 服务器来。所以一旦知道对端在 relay 上的地址，
    /// 整条链路上所有 WebRTC 包都要按这个地址装包。
    relay_peer: Option<SocketAddr>,
}

impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Peer")
            .field("local", &self.local_addr().ok())
            .field("connected", &self.connected)
            .field("channel", &self.channel.is_some())
            .finish()
    }
}

impl Peer {
    /// 绑一个本机 UDP 端口并准备好收包。
    ///
    /// `bind` 传 `127.0.0.1:0` 就够本机两个进程互通；跨机要传局域网地址（如 `0.0.0.0:0`），
    /// 候选地址再按实际出口 IP 给。
    pub fn new(bind: &str) -> Result<Self, ReaderError> {
        install_crypto_once();

        let socket = UdpSocket::bind(bind)
            .map_err(|e| ReaderError::Io(format!("P2P 绑不了 {bind}：{e}")))?;
        socket
            .set_read_timeout(Some(Duration::from_millis(5)))
            .map_err(|e| ReaderError::Io(format!("P2P 设读超时失败：{e}")))?;
        let bound = socket
            .local_addr()
            .map_err(|e| ReaderError::Io(format!("P2P 取不到本地地址：{e}")))?;
        // 绑 0.0.0.0 时不能把 0.0.0.0 当候选（对端无法回连）：换成真实出口 IP，
        // socket 仍绑在 0.0.0.0 上，这样局域网任意网卡进来的包都收。
        let local = if bound.ip().is_unspecified() {
            SocketAddr::new(
                egress_ip_hint(bound.is_ipv4()).unwrap_or(bound.ip()),
                bound.port(),
            )
        } else {
            bound
        };

        let mut rtc = Rtc::builder().build(Instant::now());
        let candidate = Candidate::host(local, "udp")
            .map_err(|e| ReaderError::Config(format!("P2P 构造候选地址失败：{e}")))?;
        // 返回 `Some` 才是「收下了」，`None` 表示这个候选被拒（重复/地址不合法）。
        if rtc.add_local_candidate(candidate).is_none() {
            return Err(ReaderError::Config(format!(
                "P2P 候选地址被拒：{local}（可能重复或地址不合法）"
            )));
        }

        Ok(Peer {
            rtc,
            socket,
            pending: None,
            channel: None,
            next_timeout: Instant::now(),
            connected: false,
            events: Vec::new(),
            max_frame: DEFAULT_MAX_FRAME,
            reflexive: Vec::new(),
            relay: None,
            relay_candidate: None,
            relay_peer: None,
        })
    }

    /// 问 STUN 服务器「我出去是哪个地址」，把结果登记成 srflx 候选。
    ///
    /// 必须在 `create_offer` / `accept_offer` **之前**调用：候选要进 SDP，握手后补没意义。
    /// 用同一个 socket 发请求，所以公网端口和 host 候选的端口一致——两者是同一个洞。
    ///
    /// 失败不致命：拿不到公网地址说明这个网络只能靠 host 候选或中继，
    /// 返回空列表，让调用方继续（本机/局域网仍然能连）。
    pub fn gather_reflexive(
        &mut self,
        servers: &[SocketAddr],
        timeout: Duration,
    ) -> Vec<SocketAddr> {
        let mut got = Vec::new();
        let Ok(local) = self.local_addr() else {
            return got;
        };
        for server in servers {
            if server.is_ipv4() != local.is_ipv4() {
                continue;
            }
            let Ok(mapped) = crate::stun::query_from(&self.socket, *server, timeout) else {
                continue;
            };
            let Ok(candidate) = Candidate::server_reflexive(mapped.addr, local, "udp") else {
                continue;
            };
            if self.rtc.add_local_candidate(candidate).is_some()
                && !self.reflexive.contains(&mapped.addr)
            {
                self.reflexive.push(mapped.addr);
                got.push(mapped.addr);
            }
        }
        got
    }

    /// 问 TURN 服务器要一个中继地址，并把它登记成 relay 候选。
    ///
    /// 和 [`gather_reflexive`](Self::gather_reflexive) 一样必须在 `create_offer` /
    /// `accept_offer` **之前**调用：候选要进 SDP。
    ///
    /// 为什么需要它：STUN 只能让两个「好 NAT」直连。对称 NAT（同一内网到不同目的地换端口）
    /// 和企业防火墙（UDP 出不去）下，直连的候选对怎么打都打不通，只有中继能过。
    pub fn allocate_relay(
        &mut self,
        server: crate::turn::TurnServer,
        timeout: Duration,
    ) -> Result<SocketAddr, ReaderError> {
        let local = self.local_addr()?;
        let client = TurnClient::allocate(&self.socket, server, timeout)?;
        let relayed = client.relayed;
        let candidate = Candidate::relayed(relayed, local, "udp")
            .map_err(|e| ReaderError::Config(format!("P2P 中继候选构造失败：{e}")))?;
        if self.rtc.add_local_candidate(candidate).is_none() {
            return Err(ReaderError::Config(format!("P2P 中继候选被拒：{relayed}")));
        }
        self.relay = Some(client);
        self.relay_candidate = Some(relayed);
        Ok(relayed)
    }

    /// 到点就续租中继，返回是否真的续了。
    ///
    /// TURN 的租约默认 600 秒，到期后服务器把分配连同 channel 一起收走——**没有任何
    /// 通知**，表现就是「换页突然发不出去了」。所以续租不能靠「用的时候再说」，
    /// 得有人定期问一句。这里由 `pump_swap` 每轮调用，判据在 `TurnClient::needs_refresh`。
    ///
    /// 失败不致命：租约还没到期，下一轮会再试；真的到期了也只是中继不可用，
    /// 直连候选还在。
    pub fn refresh_relay_if_due(&mut self) -> Result<bool, ReaderError> {
        let Some(client) = self.relay.as_mut() else {
            return Ok(false);
        };
        if !client.needs_refresh(std::time::Instant::now()) {
            return Ok(false);
        }
        client.refresh(&self.socket, RELAY_OP_TIMEOUT)?;
        Ok(true)
    }

    /// 中继租约还剩多少秒（没分配就是 `None`）。
    pub fn relay_lifetime(&self) -> Option<u32> {
        self.relay.as_ref().map(|c| c.lifetime)
    }

    /// 已分配的中继地址（没分配就是 `None`）。
    pub fn relayed_addr(&self) -> Option<SocketAddr> {
        self.relay.as_ref().map(|c| c.relayed)
    }

    /// 测试用：假装已经分配过一个中继。
    ///
    /// 真分配要一台 TURN 服务器，单测里没有；但「取走 → 归还 → 记账 → 日志」这条
    /// 路径与服务器无关，值得单独钉住——它正是上一轮漏掉的那一环。
    #[doc(hidden)]
    pub fn set_relay_for_test(&mut self, relayed: SocketAddr) {
        self.relay_candidate = Some(relayed);
        self.relay = Some(TurnClient::for_test(relayed));
    }

    /// 主动把中继分配还回去，返回释放掉的地址（本来就没有中继时返回 `None`）。
    ///
    /// 为什么不能只等租约到期：TURN 的分配在服务器侧一直占着配额，最长 600 秒。
    /// 公共 TURN 服务的配额是**按 IP + 用户名**算的（典型 4~16 个），一个被清理的
    /// 对端不还，后面就有别人分不到——本地账本已经释放了，服务器账本还没释放，
    /// 两本账不同步，症状是「本地显示还有空位，但连上就 486」。
    ///
    /// 本地候选撤不掉（见下方注释），所以只保证本地不再把它当中继用。
    pub fn release_relay(&mut self) -> Option<SocketAddr> {
        let client = self.relay.take()?;
        let relayed = client.relayed;
        // 候选撤不掉：str0m 0.26 只提供 `add_local_candidate`，没有移除接口，
        // `ice_restart(keep_local_candidates = false)` 又要一次完整重新协商——为了
        // 撤一个已经失效的地址而打断正在进行的会话，代价比留着它更大。
        // 留着它的实际影响：str0m 仍会朝这个地址发连通性检查，全部无应答，
        // 直连候选照常工作，只是多几个废包。所以这里只清本地记账。
        self.relay_candidate = None;
        client.release(&self.socket, RELAY_OP_TIMEOUT);
        Some(relayed)
    }

    /// 已登记的 srflx 候选（排查「为什么跨网连不上」时看这个）。
    pub fn reflexive_addrs(&self) -> Vec<SocketAddr> {
        self.reflexive.clone()
    }

    pub fn local_addr(&self) -> Result<SocketAddr, ReaderError> {
        self.socket
            .local_addr()
            .map_err(|e| ReaderError::Io(format!("P2P 取不到本地地址：{e}")))
    }

    /// 发起方：建通道、产出 offer（一段 JSON 文本，交给对端）。
    pub fn create_offer(&mut self) -> Result<String, ReaderError> {
        // 必须同一个 SdpApi 实例里「改 + apply」：丢开实例再开一个新的，改动会被当成
        // 未提交的临时状态丢掉，`apply()` 于是返回 None。
        let mut api = self.rtc.sdp_api();
        let cid = api.add_channel(CHANNEL_LABEL.to_string());
        let Some((offer, pending)) = api.apply() else {
            return Err(ReaderError::Config(
                "P2P 生成 offer 失败：没有待协商的变更".into(),
            ));
        };
        self.pending = Some(pending);
        self.channel = Some(cid);
        serde_json::to_string(&offer)
            .map_err(|e| ReaderError::Config(format!("P2P 序列化 offer 失败：{e}")))
    }

    /// 应答方：吃一段 offer，回一段 answer。
    pub fn accept_offer(&mut self, offer_json: &str) -> Result<String, ReaderError> {
        let offer: SdpOffer = serde_json::from_str(offer_json)
            .map_err(|e| ReaderError::Config(format!("P2P 解析 offer 失败：{e}")))?;
        self.relay_peer = relay_peer_of(offer_json);
        let answer = self
            .rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| ReaderError::Config(format!("P2P 接受 offer 失败：{e}")))?;
        serde_json::to_string(&answer)
            .map_err(|e| ReaderError::Config(format!("P2P 序列化 answer 失败：{e}")))
    }

    /// 发起方：吃回 answer，握手进入加密阶段。
    pub fn accept_answer(&mut self, answer_json: &str) -> Result<(), ReaderError> {
        // 先确认自己确实发过 offer：否则给一段乱七八糟的文本也会报「解析失败」，
        // 掩盖了真正的问题（顺序错了）。
        let pending = self
            .pending
            .take()
            .ok_or_else(|| ReaderError::Config("P2P 还没有发过 offer，却先收到了 answer".into()))?;
        let answer: SdpAnswer = serde_json::from_str(answer_json)
            .map_err(|e| ReaderError::Config(format!("P2P 解析 answer 失败：{e}")))?;
        self.relay_peer = relay_peer_of(answer_json);
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| ReaderError::Config(format!("P2P 应用 answer 失败：{e}")))?;
        Ok(())
    }

    /// 推进一步：收发 UDP、处理事件，把攒到的事件交出来。
    ///
    /// 调用方应当在一个循环里反复调用（本机测试里就是 `loop { a.drive(); b.drive(); sleep() }`）。
    pub fn drive(&mut self) -> Result<Vec<P2pEvent>, ReaderError> {
        let now = Instant::now();
        if now >= self.next_timeout {
            self.rtc
                .handle_input(Input::Timeout(now))
                .map_err(|e| ReaderError::Io(format!("P2P 推进时钟失败：{e}")))?;
            self.next_timeout = now + Duration::from_millis(20);
        }

        // 先收包：本机对端可能在上一轮就把包发出来了
        let local = self.local_addr()?;
        let mut buf = vec![0u8; 2048];
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((len, source)) => {
                    let packet = &buf[..len];
                    // 中继回来的包要拆一层 ChannelData：外面那层是 TURN 的，里面才是 WebRTC。
                    // 拆不出来（不是 ChannelData）就原样往下走——直连路径本来就长这样。
                    let (source, packet) = match self.relay.as_ref() {
                        Some(client) if source == client.server_addr() => {
                            match client.unwrap_inbound(packet) {
                                Some((from, inner)) => (from, inner),
                                None => (source, packet.to_vec()),
                            }
                        }
                        _ => (source, packet.to_vec()),
                    };
                    let Ok(contents) = packet.as_slice().try_into() else {
                        continue;
                    };
                    let receive = Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: local,
                        contents,
                    };
                    if let Err(e) = self.rtc.handle_input(Input::Receive(now, receive)) {
                        // 单个坏包不该拆掉整条会话，交给上层看事件。
                        self.events.push(P2pEvent::Text(format!("坏包：{e}")));
                    }
                }
                Err(e) => match e.kind() {
                    ErrorKind::WouldBlock | ErrorKind::TimedOut => break,
                    _ => return Err(ReaderError::Io(format!("P2P 收包失败：{e}"))),
                },
            }
        }

        loop {
            match self.rtc.poll_output() {
                Ok(Output::Transmit(t)) => {
                    // 中继路径：对端在 relay 上，包要装成 ChannelData 发给 TURN 服务器。
                    // 装不上（没绑 channel / 太短）就退回直连地址，让直连路径继续试。
                    let (target, payload) = self.relay_outbound(t.destination, &t.contents)?;
                    self.socket
                        .send_to(&payload, target)
                        .map_err(|e| ReaderError::Io(format!("P2P 发往 {target} 失败：{e}")))?;
                }
                Ok(Output::Timeout(t)) => {
                    self.next_timeout = t;
                    break;
                }
                Ok(Output::Event(event)) => self.on_event(event),
                Err(e) => {
                    self.rtc.disconnect();
                    self.events.push(P2pEvent::Text(format!("会话失败：{e}")));
                    break;
                }
            }
        }

        Ok(std::mem::take(&mut self.events))
    }

    /// 出站包该发到哪、要不要包一层 ChannelData。
    ///
    /// 只有「目的地就是对端在 relay 上的地址」这一种情况走中继：那时外层必须换成
    /// TURN 服务器地址。其他目的地（host/srflx 直连、STUN 探测）原样发。
    fn relay_outbound(
        &mut self,
        destination: SocketAddr,
        contents: &[u8],
    ) -> Result<(SocketAddr, Vec<u8>), ReaderError> {
        let (Some(peer), Some(client)) = (self.relay_peer, self.relay.as_mut()) else {
            return Ok((destination, contents.to_vec()));
        };
        if destination != peer {
            return Ok((destination, contents.to_vec()));
        }
        // 第一次往中继地址发东西时才绑 channel：绑定要一个往返，没流量时不必付。
        client.ensure_channel(&self.socket, peer, RELAY_OP_TIMEOUT)?;
        let wrapped = client
            .wrap(peer, contents)
            .ok_or_else(|| ReaderError::Io(format!("P2P 中继装包失败：{peer} 没有可用 channel")))?;
        Ok((client.server_addr(), wrapped))
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Connected => {
                self.connected = true;
                self.events.push(P2pEvent::Connected);
            }
            Event::ChannelOpen(cid, label) => {
                if label == CHANNEL_LABEL {
                    self.channel = Some(cid);
                    self.events.push(P2pEvent::ChannelOpen);
                }
            }
            Event::ChannelData(ChannelData { binary, data, .. }) => {
                if binary {
                    self.events.push(P2pEvent::Binary(data));
                } else {
                    match String::from_utf8(data) {
                        Ok(text) => self.events.push(P2pEvent::Text(text)),
                        Err(e) => self
                            .events
                            .push(P2pEvent::Text(format!("对端发了非 UTF-8 文本：{e}"))),
                    }
                }
            }
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                self.connected = false;
                self.events.push(P2pEvent::Disconnected);
            }
            _ => {}
        }
    }

    /// 通道已开才能发。发不出去（对端缓冲满了）就返回 false，调用方自己重试。
    pub fn send(&mut self, binary: bool, payload: &[u8]) -> Result<bool, ReaderError> {
        let cid = self
            .channel
            .ok_or_else(|| ReaderError::Config("P2P 通道还没打开，先等到 ChannelOpen".into()))?;
        let mut ch = self
            .rtc
            .channel(cid)
            .ok_or_else(|| ReaderError::Config("P2P 通道已关闭".into()))?;
        ch.write(binary, payload)
            .map_err(|e| ReaderError::Io(format!("P2P 发送失败：{e}")))
    }

    /// 发一条业务消息。
    pub fn send_msg(&mut self, msg: &SwapMsg) -> Result<bool, ReaderError> {
        let text = serde_json::to_vec(msg)
            .map_err(|e| ReaderError::Config(format!("P2P 序列化消息失败：{e}")))?;
        self.send(false, &text)
    }

    /// 发一页图像。超过单帧上限就切成多帧，接收方按顺序拼回（通道是 ordered 的）。
    ///
    /// 第一帧带 `SwapMsg::Page` 头，后续帧是纯二进制续片——这样接收方不需要另外
    /// 协商长度，也能在最后一帧到达时知道拼完了（`binary && 不足 max_frame`）。
    pub fn send_page(&mut self, out: &PageOut<'_>) -> Result<usize, ReaderError> {
        let head = SwapMsg::Page {
            book: out.head.book.as_str().to_string(),
            page: out.head.page,
            mime: out.head.mime.to_string(),
            title: out.head.meta.title.to_string(),
            pages: out.head.meta.pages,
        };
        self.send_msg(&head)?;

        let frame = self.frame_bytes();
        let mut sent = 0;
        for chunk in out.bytes.chunks(frame) {
            if !self.send(true, chunk)? {
                return Err(ReaderError::Io(format!(
                    "P2P 发送被拒（{} 字节未发出）",
                    out.bytes.len() - sent
                )));
            }
            sent += chunk.len();
        }
        Ok(sent)
    }

    /// 当前单帧上限。
    pub fn frame_bytes(&self) -> usize {
        self.max_frame.max(1024)
    }

    /// 用配置里的 `swap.max_frame_bytes` 覆盖默认值；非法值退回默认。
    pub fn set_frame_bytes(&mut self, bytes: usize) {
        const MIN: usize = 1024;
        const MAX: usize = 256 * 1024;
        self.max_frame = if (MIN..=MAX).contains(&bytes) {
            bytes
        } else {
            DEFAULT_MAX_FRAME
        };
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn disconnect(&mut self) {
        self.rtc.disconnect();
        self.connected = false;
    }
}

/// 拼帧：`Page` 头之后可能来好几帧，收齐一页再交给上层。
#[derive(Default)]
/// 一页的落点：书 id、页号、书名、总页数。
///
/// 之前是 `Option<(String, u32, String, u32)>` —— 四元组在调用处只能靠位置记忆，
/// `take_target()` 回来以后没人分得清第二个 `String` 是书名还是 id。
pub struct PageTarget {
    pub book: String,
    pub page: u32,
    pub title: String,
    pub pages: u32,
}

/// 把「页头 + 若干二进制帧」拼成完整一页。
pub struct FrameAssembler {
    mime: Option<String>,
    /// `Page` 头里的书 / 页号 / 书名 / 总页数：落盘与建书架都要用，收完整页后取走。
    target: Option<PageTarget>,
    buf: Vec<u8>,
    /// 单帧上限：与发送端必须一致，否则「末片更短」这个判据不成立。
    max_frame: usize,
}

impl Default for FrameAssembler {
    fn default() -> Self {
        Self {
            mime: None,
            target: None,
            buf: Vec::new(),
            max_frame: DEFAULT_MAX_FRAME,
        }
    }
}

impl FrameAssembler {
    /// 喂一条消息，拼成完整一页时返回 `(mime, bytes)`。
    pub fn push(
        &mut self,
        msg: Option<&SwapMsg>,
        binary: Option<&[u8]>,
    ) -> Option<(String, Vec<u8>)> {
        if let Some(SwapMsg::Page {
            book,
            page,
            mime,
            title,
            pages,
        }) = msg
        {
            self.mime = Some(mime.clone());
            self.target = Some(PageTarget {
                book: book.clone(),
                page: *page,
                title: title.clone(),
                pages: *pages,
            });
            self.buf.clear();
            return None;
        }

        let bytes = binary?;
        self.buf.extend_from_slice(bytes);

        // 不足一帧 = 这是最后一片（发送端按同样的 frame_bytes 切，只有末片会更短）。
        if bytes.len() < self.frame_bytes() {
            let mime = self.mime.take()?;
            let page = std::mem::take(&mut self.buf);
            return Some((mime, page));
        }
        None
    }
}

impl FrameAssembler {
    /// 取走这一页的目标（书 + 页号 + 书名 + 总页数）。一页只该被取一次。
    pub fn take_target(&mut self) -> Option<PageTarget> {
        self.target.take()
    }

    /// 单帧上限；没配过就用默认值（`Default` 走的是空实现，字段是 0）。
    pub fn frame_bytes(&self) -> usize {
        if self.max_frame == 0 {
            DEFAULT_MAX_FRAME
        } else {
            self.max_frame
        }
    }

    /// 与对端 / 发送端对齐单帧上限。
    pub fn set_frame_bytes(&mut self, bytes: usize) {
        self.max_frame = bytes;
    }
}

fn install_crypto_once() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        str0m::crypto::from_feature_flags().install_process_default();
    });
}

#[cfg(test)]
mod tests {
    /// 配置换帧长之后，发送端切帧与接收端判尾必须同时改变，否则拼页会挂住。
    #[test]
    fn stun_gathering_puts_srflx_candidate_in_offer() {
        // 假 STUN 服务器：把调用方「公网地址」报成 198.51.100.7:6000。
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let server_addr = server.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 1500];
            let (_, from) = server.recv_from(&mut buf).unwrap();
            let mut txid = [0u8; 12];
            txid.copy_from_slice(&buf[8..20]);
            let mapped: SocketAddr = "198.51.100.7:6000".parse().unwrap();
            let port_xor = mapped.port() ^ (0x2112_A442u32 >> 16) as u16;
            let mut value = vec![0x00, 0x01];
            value.extend_from_slice(&port_xor.to_be_bytes());
            let magic = 0x2112_A442u32.to_be_bytes();
            for (i, b) in [198u8, 51, 100, 7].iter().enumerate() {
                value.push(b ^ magic[i]);
            }
            let mut out = Vec::new();
            out.extend_from_slice(&0x0101u16.to_be_bytes());
            out.extend_from_slice(&((value.len() + 4) as u16).to_be_bytes());
            out.extend_from_slice(&0x2112_A442u32.to_be_bytes());
            out.extend_from_slice(&txid);
            out.extend_from_slice(&0x0020u16.to_be_bytes());
            out.extend_from_slice(&(value.len() as u16).to_be_bytes());
            out.extend_from_slice(&value);
            server.send_to(&out, from).unwrap();
        });

        let mut peer = Peer::new("127.0.0.1:0").unwrap();
        let got = peer.gather_reflexive(&[server_addr], Duration::from_secs(2));
        assert_eq!(
            got,
            vec!["198.51.100.7:6000".parse::<SocketAddr>().unwrap()]
        );
        assert_eq!(peer.reflexive_addrs().len(), 1);

        // 候选要真的进 SDP，否则对端根本看不到。
        let offer = peer.create_offer().unwrap();
        assert!(offer.contains("typ srflx"), "offer 里没有 srflx：{offer}");
        handle.join().unwrap();
    }

    #[test]
    fn stun_failure_keeps_host_candidates_only() {
        let mut peer = Peer::new("127.0.0.1:0").unwrap();
        // 指向一个没人监听的端口：拿不到公网地址，但不该 panic、也不该阻塞很久。
        let dead: SocketAddr = "127.0.0.1:9".parse().unwrap();
        let got = peer.gather_reflexive(&[dead], Duration::from_millis(120));
        assert!(got.is_empty());
        assert!(peer.reflexive_addrs().is_empty());
        // 仍然能出 offer，只是只有 host 候选。
        let offer = peer.create_offer().unwrap();
        assert!(offer.contains("typ host"));
        assert!(!offer.contains("typ srflx"));
    }

    #[test]
    fn relay_peer_of_finds_relay_candidate_in_sdp_json() {
        let raw = r#"{"sdp":"v=0\r\na=candidate:1 1 udp 2130706431 203.0.113.9 5000 typ host\r\na=candidate:2 1 udp 1694498815 198.51.100.4 6000 typ srflx\r\na=candidate:3 1 udp 33554431 192.0.2.7 7000 typ relay\r\n"}"#;
        assert_eq!(
            relay_peer_of(raw),
            Some("192.0.2.7:7000".parse::<SocketAddr>().unwrap())
        );
        assert_eq!(
            relay_peer_of(r#"{"sdp":"a=candidate:1 1 udp 1 203.0.113.9 5000 typ host"}"#),
            None
        );
    }

    #[test]
    fn allocate_relay_registers_candidate_and_is_optional() {
        // 没有服务器时，直连路径仍要能出 offer（relay 是「多一条路」，不是前提）。
        let mut peer = Peer::new("127.0.0.1:0").unwrap();
        assert!(peer.relayed_addr().is_none());
        let offer = peer.create_offer().unwrap();
        assert!(offer.contains("typ host"));

        // 指向一个没人监听的端口：分配失败返回 Err，会话不受影响。
        let dead = crate::turn::TurnServer::parse("turn:127.0.0.1:9?user=u&pass=p").unwrap();
        let mut peer2 = Peer::new("127.0.0.1:0").unwrap();
        assert!(peer2
            .allocate_relay(dead, Duration::from_millis(120))
            .is_err());
        assert!(peer2.relayed_addr().is_none());
    }

    #[test]
    fn custom_frame_size_splits_and_reassembles() {
        let mut peer = Peer::new("127.0.0.1:0").expect("建 peer");
        peer.set_frame_bytes(2048);
        assert_eq!(peer.frame_bytes(), 2048);

        let mut asm = FrameAssembler::default();
        asm.set_frame_bytes(2048);
        assert_eq!(asm.frame_bytes(), 2048);

        let head = SwapMsg::Page {
            book: "book-aaaaaaaa".into(),
            page: 1,
            mime: "image/png".into(),
            title: "小帧".into(),
            pages: 3,
        };
        asm.push(Some(&head), None);
        // 两帧满帧 + 一帧短尾：前两帧都不能判为「拼完」
        assert!(asm.push(None, Some(&[7u8; 2048])).is_none());
        assert!(asm.push(None, Some(&[7u8; 2048])).is_none());
        let done = asm.push(None, Some(&[7u8; 100])).expect("末帧应拼完");
        assert_eq!(done.1.len(), 2048 * 2 + 100);
        assert_eq!(done.0, "image/png");

        let target = asm.take_target().expect("目标还在");
        assert_eq!(target.book, "book-aaaaaaaa");
        assert_eq!(target.pages, 3);
    }

    use super::*;

    /// 两个进程内的端点互相打 UDP：真 ICE、真 DTLS、真 SCTP，只是都在本机回环。
    fn connect_pair() -> (Peer, Peer) {
        let mut a = Peer::new("127.0.0.1:0").expect("A 起来");
        let mut b = Peer::new("127.0.0.1:0").expect("B 起来");

        let offer = a.create_offer().expect("offer");
        let answer = b.accept_offer(&offer).expect("answer");
        a.accept_answer(&answer).expect("应用 answer");

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut a_open = false;
        let mut b_open = false;
        while Instant::now() < deadline && !(a_open && b_open) {
            for ev in a.drive().expect("A 驱动") {
                if ev == P2pEvent::ChannelOpen {
                    a_open = true;
                }
            }
            for ev in b.drive().expect("B 驱动") {
                if ev == P2pEvent::ChannelOpen {
                    b_open = true;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(a_open && b_open, "双方通道都该打开");
        (a, b)
    }

    #[test]
    fn datachannel_connects_and_carries_a_page() {
        let (mut a, mut b) = connect_pair();

        // 造一页「图像」：内容能一眼对上，长度超过一帧，逼着走分片
        let page: Vec<u8> = (0..(DEFAULT_MAX_FRAME + 4096))
            .map(|i| (i % 251) as u8)
            .collect();
        let book = Id::new("book-6c5b7adc").expect("id");
        let sent = a
            .send_page(&PageOut {
                head: PageHead {
                    book: &book,
                    page: 7,
                    mime: "image/png",
                    meta: BookMeta {
                        title: "海贼王 第01卷",
                        pages: 42,
                    },
                },
                bytes: &page,
            })
            .expect("发送整页");
        assert_eq!(sent, page.len());

        let mut asm = FrameAssembler::default();
        let mut got: Option<(String, Vec<u8>)> = None;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && got.is_none() {
            for ev in b.drive().expect("B 驱动") {
                match ev {
                    P2pEvent::Text(text) => {
                        let msg: SwapMsg = serde_json::from_str(&text).expect("消息是 JSON");
                        if let Some(done) = asm.push(Some(&msg), None) {
                            got = Some(done);
                        }
                    }
                    P2pEvent::Binary(bytes) => {
                        if let Some(done) = asm.push(None, Some(&bytes)) {
                            got = Some(done);
                        }
                    }
                    _ => {}
                }
            }
            a.drive().expect("A 驱动");
            std::thread::sleep(Duration::from_millis(5));
        }

        let (mime, bytes) = got.expect("该收到一整页");
        assert_eq!(mime, "image/png");
        assert_eq!(bytes.len(), page.len(), "分片要拼回原长度");
        assert_eq!(bytes, page, "内容必须逐字节一致");
    }

    #[test]
    fn assembler_stitches_frames_of_one_page() {
        let mut asm = FrameAssembler::default();
        let head = SwapMsg::Page {
            book: "b".into(),
            page: 3,
            mime: "image/webp".into(),
            title: "测试书".into(),
            pages: 9,
        };
        assert_eq!(asm.push(Some(&head), None), None);
        assert_eq!(
            asm.push(None, Some(&[1u8; DEFAULT_MAX_FRAME])),
            None,
            "满帧还不是结尾"
        );
        let done = asm.push(None, Some(&[2u8; 10])).expect("末片收齐");
        assert_eq!(done.0, "image/webp");
        assert_eq!(done.1.len(), DEFAULT_MAX_FRAME + 10);
    }

    #[test]
    fn answer_without_offer_is_a_clear_error() {
        let mut b = Peer::new("127.0.0.1:0").expect("B 起来");
        let err = b
            .accept_answer("{}")
            .expect_err("没发过 offer 就不该吃 answer");
        assert!(err.to_string().contains("还没有发过 offer"), "{err}");
    }
}
