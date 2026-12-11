//! 浏览器端到端：真的用无头 chromium 打开前端，走一遍用户会走的路。
//!
//! 为什么要有这一层：`moji-reader-core` 里已经有一百多条测试，但它们全都直接调
//! `Router`，绕过了**前端**。而前四轮修掉的三个 bug（封面没记账、`serve_one` 不查
//! 缓存、收到的页配不上 `Page` 头）里，前两个只有从界面看才有意义——用户看到的是
//! 「书架上的封面」和「翻页快不快」，不是 HTTP 状态码。
//!
//! 做法是 CDP（Chrome DevTools Protocol），不引 playwright：整条链路只需要
//! 「打开页面 / 求值一段 JS / 读 console」，而这正好是 `Runtime.evaluate` 一个命令
//! 能覆盖的。多引一个 Node 工具链（浏览器二进制、驱动版本对齐）的维护成本，远大于
//! 这里少写的几十行 websocket 客户端。
//!
//! 没有 chromium 时**整条测试跳过**而不是失败：CI 的 rust 作业没装浏览器，
//! 本地开发机装了。跳过的信息会打出来，免得有人以为它跑过了。

#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

/// 1×1 的合法 PNG，颜色随 `seed` 变。
///
/// 夹具必须能真解码：书架那张封面是 `<img>`，解码失败就走 `onError` 换成占位
/// 图标——测试就会在「封面在不在」这件事上得到假阴性，而这正是要验的东西。
fn png_pixel(seed: u8) -> Vec<u8> {
    // 手写 PNG：IHDR + IDAT(zlib stored) + IEND，CRC 现算。
    fn crc32(data: &[u8]) -> u32 {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        let mut c = 0xFFFF_FFFFu32;
        for b in data {
            c = table[((c ^ *b as u32) & 0xFF) as usize] ^ (c >> 8);
        }
        c ^ 0xFFFF_FFFF
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        let mut full = kind.to_vec();
        full.extend_from_slice(body);
        out.extend_from_slice(&full);
        out.extend_from_slice(&crc32(&full).to_be_bytes());
    }

    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&1u32.to_be_bytes()); // 宽 1
    ihdr.extend_from_slice(&1u32.to_be_bytes()); // 高 1
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8 位、真彩
    chunk(&mut png, b"IHDR", &ihdr);

    // 扫描行：1 字节滤波类型 + 3 字节 RGB
    let raw = [0u8, seed, seed.wrapping_mul(3), 255 - seed];
    let mut z = vec![0x78, 0x01]; // zlib 头，无压缩
    z.push(0x01); // 最后一个块，stored
    z.extend_from_slice(&(raw.len() as u16).to_le_bytes());
    z.extend_from_slice(&(!(raw.len() as u16)).to_le_bytes());
    z.extend_from_slice(&raw);
    z.extend_from_slice(&{
        let mut a = 1u32;
        let mut b = 0u32;
        for byte in &raw {
            a = (a + *byte as u32) % 65521;
            b = (b + a) % 65521;
        }
        ((b << 16) | a).to_be_bytes()
    });
    chunk(&mut png, b"IDAT", &z);
    chunk(&mut png, b"IEND", &[]);
    png
}

/// 造一个 CBZ：文件名即书名，页名 `001.png`…`00N.png`，内容就是页名本身。
///
/// 内容是**文字而不是真 PNG**：前端 `<img>` 解码会失败（`onError` → 破图占位），
/// 但这一层验的是「字节有没有送到、页有没有翻过去」，不是「像素对不对」。
/// 用真 PNG 只会让夹具多出几百 KB 的 base64，换不来任何额外信息。
fn make_cbz(dir: &Path, name: &str, pages: usize) -> PathBuf {
    std::fs::create_dir_all(dir).expect("mkdir");
    let path = dir.join(name);
    let file = std::fs::File::create(&path).expect("create cbz");
    let mut zw = zip::ZipWriter::new(file);
    for i in 0..pages {
        let entry = format!("{:03}.png", i + 1);
        zw.start_file(&entry, zip::write::SimpleFileOptions::default())
            .expect("start");
        zw.write_all(&png_pixel(i as u8)).expect("write");
    }
    zw.finish().expect("finish");
    path
}

fn tmp_dir(tag: &str) -> PathBuf {
    let base = std::env::var("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp"));
    let dir = base.join(format!("browser-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

/// 找一个可用的 chromium。找不到就返回 None（测试跳过）。
fn find_chromium() -> Option<PathBuf> {
    let candidates = [
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
        "/usr/bin/chromium",
    ];
    for c in candidates {
        if let Ok(out) = Command::new(c).arg("--version").output() {
            if out.status.success() {
                return Some(PathBuf::from(c));
            }
        }
    }
    None
}

/// 前端构建产物。没有就跳过——`bun run build` 是前端作业的事，不该在 rust 作业里跑。
fn find_dist() -> Option<PathBuf> {
    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../frontend/dist");
    dist.join("index.html").is_file().then_some(dist)
}

/// 起服务，等 `/api/boot` 通。
struct Server {
    child: Child,
    port: u16,
    /// 写操作要的令牌，来自 `GET /api/boot`
    token: String,
}

impl Server {
    fn start(home: &Path, dist: &Path) -> Server {
        // 端口从系统要一个空闲的：写死端口在并发跑测试时会撞。
        let port = {
            let l = TcpListener::bind(("127.0.0.1", 0)).expect("找空闲端口");
            l.local_addr().expect("addr").port()
        };
        let mut child = Command::new(env!("CARGO_BIN_EXE_moji-server"))
            .arg("--port")
            .arg(port.to_string())
            .arg("--dist")
            .arg(dist)
            .env("MOJI_HOME", home)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("起服务");

        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok(body) = http_get(port, "/api/boot") {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
                    if let Some(token) = v["token"].as_str() {
                        return Server {
                            child,
                            port,
                            token: token.to_string(),
                        };
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // 走到这里说明服务没起来：先把子进程收掉再报错，否则 panic 会把一个
        // 半死的进程留给下一次运行（占着 home 目录、占着端口）。
        let _ = child.kill();
        let _ = child.wait();
        panic!("服务没起来（端口 {port}）");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 从 chromium 的 stderr 里抠出调试端口。
fn parse_devtools_port(log: &str) -> Option<u16> {
    let line = log
        .lines()
        .find(|l| l.contains("DevTools listening on ws://"))?;
    let rest = line.split("ws://").nth(1)?;
    let authority = rest.split('/').next()?;
    authority.rsplit(':').next()?.trim().parse().ok()
}

/// 读到 HTTP 响应头结束（`\r\n\r\n`）就返回，不等 EOF。
///
/// CDP 的 HTTP 端点（`/json/*`）用的是 keep-alive，`read_to_end` 会一直挂到
/// 读超时——测试里表现为「浏览器明明起来了，却 20 秒后什么都没有」。真前端走
/// 的是 fetch，天然按 Content-Length 分帧，所以这里也得按长度读。
fn read_http_response(s: &mut TcpStream) -> std::io::Result<(String, Vec<u8>)> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let mut head_end = None;
    let mut want = 0usize;
    loop {
        let n = s.read(&mut buf)?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if head_end.is_none() {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                head_end = Some(pos + 4);
                let head = String::from_utf8_lossy(&raw[..pos]).to_ascii_lowercase();
                for line in head.lines() {
                    if let Some(v) = line.strip_prefix("content-length:") {
                        want = v.trim().parse().unwrap_or(0);
                    }
                }
            }
        }
        if let Some(h) = head_end {
            if raw.len() >= h + want {
                break;
            }
        }
        if raw.len() > 4 * 1024 * 1024 {
            break;
        }
    }
    // 必须按**字节**切 body：走 `String::from_utf8_lossy` 会把非 UTF-8 的图片
    // 字节换成 U+FFFD（239,191,189），取页测试就会拿到一堆被改坏的 PNG。
    match raw.windows(4).position(|w| w == b"\r\n\r\n") {
        Some(pos) => {
            let head = String::from_utf8_lossy(&raw[..pos]).to_string();
            let status = head.lines().next().unwrap_or("").to_string();
            Ok((status, raw[pos + 4..].to_vec()))
        }
        None => Ok((String::from_utf8_lossy(&raw).to_string(), raw.clone())),
    }
}

/// 最小 HTTP/1.1 GET：够读 `/api/boot` 和 `/api/reader/page`。
fn http_get(port: u16, path: &str) -> std::io::Result<String> {
    http_get_bytes(port, path).map(|b| String::from_utf8_lossy(&b).to_string())
}

/// 和 `http_get` 一样，但把 body 原样给回来——取页要的是字节，不是字符串。
fn http_get_bytes(port: u16, path: &str) -> std::io::Result<Vec<u8>> {
    let mut s = TcpStream::connect(("127.0.0.1", port))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )?;
    read_http_response(&mut s).map(|(_, body)| body)
}

/// 最小 HTTP/1.1 PUT（无体）。`/json/new` 新版要求 PUT。
fn http_put(port: u16, path: &str) -> std::io::Result<String> {
    let mut s = TcpStream::connect(("127.0.0.1", port))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(
        s,
        "PUT {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )?;
    let (status, body) = read_http_response(&mut s)?;
    if !status.contains(" 200") {
        return Err(std::io::Error::other(format!("PUT {path} 失败：{status}")));
    }
    Ok(String::from_utf8_lossy(&body).to_string())
}

/// 最小 HTTP/1.1 POST（带 JSON 体 + 令牌头）。
///
/// 写操作要 `X-Kuake-Token`（`crates/moji-server/src/lib.rs` 的 `guard`）：这是
/// 「本机别的网页不能随便改你的书架」那道门。测试也得像真前端那样先 `boot()`
/// 拿令牌，不能绕过——绕过就等于没验到前端启动那一步。
fn http_post(port: u16, path: &str, token: &str, body: &str) -> std::io::Result<String> {
    let mut s = TcpStream::connect(("127.0.0.1", port))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(
        s,
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
         X-Kuake-Token: {token}\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    read_http_response(&mut s).map(|(_, body)| String::from_utf8_lossy(&body).to_string())
}

// ---------------------------------------------------------------------------
// CDP：够用就好的 websocket 客户端
// ---------------------------------------------------------------------------

struct Browser {
    child: Child,
    port: u16,
}

impl Browser {
    fn launch(profile: &Path) -> Option<Browser> {
        let bin = find_chromium()?;
        std::fs::create_dir_all(profile).ok();
        // 端口写死 0 让 chromium 自己挑，再从日志里读回它挑中的那个。
        // 先 bind 一个端口再传给 chromium 有个坑：监听器一 drop 端口就还回内核，
        // chromium 启动那几百毫秒里可能被别的进程抢走，然后它就换了个端口（实测
        // 传 46619、它开在 46621），测试对着空端口等到超时。
        let port = 0u16;
        // stderr 落到文件而不是 null：chromium 起不来时（沙箱、缺库、profile 锁）
        // 唯一线索就在那几行里，丢掉等于把问题变成「20 秒后什么都没有」。
        let log_path = profile.with_extension("chrome.log");
        let log = std::fs::File::create(&log_path).expect("建日志");
        let child = Command::new(bin)
            .args([
                "--headless=new",
                "--no-sandbox",
                "--disable-gpu",
                "--disable-dev-shm-usage",
                &format!("--remote-debugging-port={port}"),
                &format!("--user-data-dir={}", profile.display()),
                "about:blank",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .spawn()
            .expect("起 chromium");

        // 从日志里读 `DevTools listening on ws://127.0.0.1:PORT/...`
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut port = 0u16;
        while Instant::now() < deadline {
            if let Ok(log) = std::fs::read_to_string(&log_path) {
                if let Some(p) = parse_devtools_port(&log) {
                    port = p;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if port != 0 {
            // 端口刚被 listen 住时连接可能还没就绪，重试几次
            for _ in 0..100 {
                if let Ok(b) = http_get(port, "/json/version") {
                    if b.contains("Browser") {
                        return Some(Browser { child, port });
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        // 起不来时把 stderr 留给调用方看，否则只有一个 `chromium` 字样无从查起。
        let mut me = Browser { child, port };
        eprintln!(
            "[browser] chromium 没在 20 秒内开调试端口（profile={}，日志 {}）\n{}",
            profile.display(),
            log_path.display(),
            std::fs::read_to_string(&log_path).unwrap_or_default()
        );
        me.shutdown();
        None
    }

    /// 新建一个标签页，返回它的 websocket 地址。
    ///
    /// `/json/new` 在**新版** chromium 里要求 PUT（GET 返回 405 且没有 body），
    /// 旧版只认 GET。两种都试，谁先通算谁。
    fn new_tab(&self, url: &str) -> String {
        let body = http_put(self.port, &format!("/json/new?{url}"))
            .or_else(|_| http_get(self.port, &format!("/json/new?{url}")))
            .expect("新标签页");
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        v["webSocketDebuggerUrl"]
            .as_str()
            .expect("ws url")
            .to_string()
    }

    fn shutdown(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 一条 CDP 连接。只做「发命令、等这个 id 的回包」。
struct Session {
    sock: TcpStream,
    next_id: u64,
}

impl Session {
    fn connect(ws_url: &str) -> Session {
        // ws://127.0.0.1:PORT/devtools/page/XXXX
        let rest = ws_url.strip_prefix("ws://").expect("ws url");
        let (authority, path) = rest.split_once('/').expect("path");
        let mut sock = TcpStream::connect(authority).expect("连 CDP");
        sock.set_read_timeout(Some(Duration::from_secs(30)))
            .expect("timeout");

        // 握手：Sec-WebSocket-Key 可以随便给（服务端只回显），只要格式对。
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        write!(
            sock,
            "GET /{path} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        )
        .expect("握手");

        // 读到空行为止
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while sock.read(&mut byte).expect("读握手") == 1 {
            buf.push(byte[0]);
            if buf.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        let head = String::from_utf8_lossy(&buf);
        assert!(
            head.starts_with("HTTP/1.1 101"),
            "websocket 握手失败：{head}"
        );

        Session { sock, next_id: 0 }
    }

    /// 发一条命令，返回 `result` 字段。CDP 的响应是乱序的（事件也会插进来），
    /// 所以按 `id` 过滤——只等自己那一条。
    fn call(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        self.next_id += 1;
        let id = self.next_id;
        let msg = serde_json::json!({ "id": id, "method": method, "params": params });
        self.send_text(&msg.to_string());

        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            let text = self.recv_text().expect("收 CDP 消息");
            let v: serde_json::Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if v["id"].as_u64() == Some(id) {
                if let Some(err) = v.get("error") {
                    panic!("CDP {method} 报错：{err}");
                }
                return v["result"].clone();
            }
        }
        panic!("等 {method} 回包超时");
    }

    /// 求值一段 JS，返回它的值。`awaitPromise` 让 `async` 表达式也能直接用。
    fn eval(&mut self, expr: &str) -> serde_json::Value {
        let r = self.call(
            "Runtime.evaluate",
            serde_json::json!({
                "expression": expr,
                "returnByValue": true,
                "awaitPromise": true,
            }),
        );
        if let Some(details) = r.get("exceptionDetails") {
            panic!("页面 JS 抛异常：{details}\n表达式：{expr}");
        }
        r["result"]["value"].clone()
    }

    /// 和 `eval` 一样，但页面抛异常时返回 `None` 而不是 panic。
    fn try_eval(&mut self, expr: &str) -> Option<serde_json::Value> {
        let r = self.call(
            "Runtime.evaluate",
            serde_json::json!({
                "expression": expr,
                "returnByValue": true,
                "awaitPromise": true,
            }),
        );
        if r.get("exceptionDetails").is_some() {
            return None;
        }
        Some(r["result"]["value"].clone())
    }

    /// 反复求值直到为真，超时返回最后一次的值。
    ///
    /// 求值本身抛异常（典型：导航还没落地，`document.body` 是 null）时当作
    /// 「还没好」继续等，而不是直接失败——新建的标签页和 reload 之后都会经过
    /// 这个瞬间，而那不是 bug。
    fn wait_for(&mut self, expr: &str, what: &str) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut last = serde_json::Value::Null;
        while Instant::now() < deadline {
            match self.try_eval(expr) {
                Some(v) => last = v,
                None => {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
            }
            if last.as_bool() == Some(true) || last.is_string() {
                return last;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("等「{what}」超时，最后的值：{last}\n表达式：{expr}");
    }

    fn send_text(&mut self, text: &str) {
        self.send_frame(0x1, text.as_bytes());
    }

    /// 客户端帧必须掩码（RFC 6455 §5.3），不掩码 chromium 直接断开。
    fn send_frame(&mut self, opcode: u8, payload: &[u8]) {
        let mut frame = vec![0x80 | opcode];
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | len as u8);
        } else if len < 65536 {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.sock.write_all(&frame).expect("写帧");
    }

    fn recv_text(&mut self) -> std::io::Result<String> {
        loop {
            let mut head = [0u8; 2];
            self.sock.read_exact(&mut head)?;
            let opcode = head[0] & 0x0f;
            let masked = head[1] & 0x80 != 0;
            let mut len = (head[1] & 0x7f) as u64;
            if len == 126 {
                let mut b = [0u8; 2];
                self.sock.read_exact(&mut b)?;
                len = u16::from_be_bytes(b) as u64;
            } else if len == 127 {
                let mut b = [0u8; 8];
                self.sock.read_exact(&mut b)?;
                len = u64::from_be_bytes(b);
            }
            let mut mask = [0u8; 4];
            if masked {
                self.sock.read_exact(&mut mask)?;
            }
            let mut payload = vec![0u8; len as usize];
            self.sock.read_exact(&mut payload)?;
            if masked {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
            }
            match opcode {
                0x1 => return Ok(String::from_utf8_lossy(&payload).to_string()),
                // 0x8 关闭 / 0x9 ping：ping 要回 pong，关闭就结束
                0x8 => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "关闭",
                    ))
                }
                0x9 => self.send_frame(0xA, &payload),
                _ => continue,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

/// 跳过时打印原因，避免「以为它跑过了」。
macro_rules! skip_if_missing {
    ($dist:ident, $tag:expr) => {
        let Some($dist) = find_dist() else {
            eprintln!("跳过 {}：没有 frontend/dist（先 bun run build）", $tag);
            return;
        };
        if find_chromium().is_none() {
            eprintln!("跳过 {}：找不到 chromium", $tag);
            return;
        }
    };
}

/// 用户真实会走的一条路：导入 → 书架出现封面 → 打开 → 翻页。
#[test]
fn user_imports_a_book_opens_it_and_turns_pages() {
    skip_if_missing!(dist, "browser_e2e");

    let root = tmp_dir("e2e");
    let home = root.join("home");
    let profile = root.join("profile");
    let cbz = make_cbz(&root.join("books"), "海贼王 第01卷.cbz", 3);

    let server = Server::start(&home, &dist);
    let browser = Browser::launch(&profile).expect("chromium");
    let ws = browser.new_tab(&format!("http://127.0.0.1:{}/", server.port));
    let mut page = Session::connect(&ws);

    page.call("Runtime.enable", serde_json::json!({}));
    page.call("Page.enable", serde_json::json!({}));

    // 1) 前端启动：`boot()` 拿到令牌后才会渲染 `MojiView`
    page.wait_for(
        "!!document.querySelector('input[placeholder]')",
        "前端渲染完成",
    );

    // 2) 导入。走接口而不是点界面：导入框的占位文案会随语言变，靠它定位太脆；
    //    而「导入成功后书架真的刷新了」才是这一步要验的东西。
    let body = http_post(
        server.port,
        "/api/reader/import",
        &server.token,
        &serde_json::json!({ "path": cbz.display().to_string() }).to_string(),
    )
    .expect("import");
    assert!(body.contains("\"id\""), "导入失败：{body}");
    let id = serde_json::from_str::<serde_json::Value>(&body).expect("json")["id"]
        .as_str()
        .expect("id")
        .to_string();

    // 3) 刷新后书架上出现这本书
    page.call("Page.reload", serde_json::json!({}));
    page.wait_for(
        "document.body.innerText.includes('海贼王 第01卷')",
        "书架上出现这本书",
    );

    // 4) 封面：书架那张 `<img>` 真的把字节要下来了（不是 onError 回落的图标）
    let cover = page.wait_for(
        "(() => { const i = document.querySelector('img[src*=\"/api/reader/page\"]'); \
          if (!i || !i.complete || i.naturalWidth === 0) return false; \
          return i.getAttribute('src'); })()",
        "封面 img 已加载",
    );
    let src = cover.as_str().expect("src");
    assert!(
        src.contains(&id) && src.contains("page=1"),
        "封面取的不是第 1 页：{src}"
    );
    // 再确认这个 URL 真能拿到字节（`<img>` 解码失败也算加载失败，所以单独查一次）
    let bytes = http_get_bytes(server.port, &format!("/api/reader/page?book={id}&page=1"))
        .expect("取第 1 页");
    assert_eq!(bytes, png_pixel(0), "第 1 页字节不对");

    // 5) 打开书：点书卡上的阅读按钮
    page.eval(
        "(() => { const b = [...document.querySelectorAll('button')] \
          .find(b => b.getAttribute('aria-label') && b.querySelector('img')); \
          if (!b) throw new Error('找不到打开按钮'); b.click(); return true; })()",
    );
    page.wait_for(
        "document.body.innerText.includes('/ 3')",
        "阅读器显示出总页数",
    );

    // 6) 翻页：分页模式下点右半边
    //
    // 页码是从 `<img>` 的 src 读的，不是从正文文本匹配 `/ 3`——书架上那张卡也写着
    // 「共 3 页」，正文匹配会先撞上它，于是 `start` 恒为那个 3，后面的「翻到下一页」
    // 断言就永远不成立。src 上的 `page=` 只有一个来源。
    let before = page.eval(
        "(() => { const i = [...document.querySelectorAll('img')] \
          .find(i => (i.getAttribute('src') || '').includes('/api/reader/page')); \
          if (!i) return -1; \
          const m = i.getAttribute('src').match(/page=(\\d+)/); \
          return m ? Number(m[1]) : -1; })()",
    );
    let start = before.as_i64().unwrap_or(-1);
    assert_eq!(start, 1, "阅读器打开时不在第 1 页：{before}");

    // 点右半边翻页。React 的 onClick 挂在内层那个 `flex w-full` 的 div 上，
    // 而 `getBoundingClientRect` 得取它自己的宽度——取外层容器的宽度会让
    // `x / width` 落进中间那条「不翻页」带。
    page.eval(
        "(() => { const img = [...document.querySelectorAll('img')] \
          .find(i => (i.getAttribute('src') || '').includes('/api/reader/page')); \
          if (!img) throw new Error('阅读器里没有页面 img'); \
          const box = img.parentElement; \
          const r = box.getBoundingClientRect(); \
          box.dispatchEvent(new MouseEvent('click', { bubbles: true, \
            clientX: r.left + r.width * 0.95, clientY: r.top + r.height / 2 })); \
          return true; })()",
    );
    page.wait_for(
        &format!(
            "(() => {{ const i = [...document.querySelectorAll('img')] \
          .find(i => (i.getAttribute('src') || '').includes('/api/reader/page')); \
          if (!i) return false; \
          const m = i.getAttribute('src').match(/page=(\\d+)/); \
          return !!m && Number(m[1]) > {start}; }})()"
        ),
        "翻到下一页",
    );

    // 7) 断源：删掉 CBZ，第 2 页仍然读得到
    //
    // 第 2 页是浏览器在翻页时自己 `<img src>` 拉的，跟这个进程发的请求无关——
    // 这一步验的正是「取页会落缓存」，所以必须等那个请求真的落地，不能假设
    // 「点了就取过了」。等不到说明前端根本没预取，那就让测试红，而不是放宽。
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if http_get_bytes(server.port, &format!("/api/reader/page?book={id}&page=2"))
            .map(|b| b == png_pixel(1))
            .unwrap_or(false)
        {
            break;
        }
        assert!(Instant::now() < deadline, "第 2 页始终没进缓存");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::fs::remove_file(&cbz).expect("删源包");
    let body = http_get_bytes(server.port, &format!("/api/reader/page?book={id}&page=2"))
        .expect("断源后取第 2 页");
    assert_eq!(body, png_pixel(1), "断源后第 2 页字节不对");
}

/// 缓存优先那条修复的界面可见形式：第 1 页取过之后删掉源包，封面还在。
#[test]
fn cover_survives_source_deletion_in_the_browser() {
    skip_if_missing!(dist, "cover_e2e");

    let root = tmp_dir("cover");
    let home = root.join("home");
    let profile = root.join("profile");
    let cbz = make_cbz(&root.join("books"), "封面测试.cbz", 2);

    let server = Server::start(&home, &dist);
    let body = http_post(
        server.port,
        "/api/reader/import",
        &server.token,
        &serde_json::json!({ "path": cbz.display().to_string() }).to_string(),
    )
    .expect("import");
    let id = serde_json::from_str::<serde_json::Value>(&body).expect("json")["id"]
        .as_str()
        .expect("id")
        .to_string();

    // 让第 1 页走一次取页（封面槽位就是在这条路上写的）
    assert_eq!(
        http_get_bytes(server.port, &format!("/api/reader/page?book={id}&page=1"))
            .expect("取第 1 页"),
        png_pixel(0)
    );
    std::fs::remove_file(&cbz).expect("删源包");

    let browser = Browser::launch(&profile).expect("chromium");
    let ws = browser.new_tab(&format!("http://127.0.0.1:{}/", server.port));
    let mut page = Session::connect(&ws);
    page.call("Runtime.enable", serde_json::json!({}));
    page.wait_for(
        "document.body.innerText.includes('封面测试')",
        "书架渲染出书名",
    );
    // 封面 img 的 src 还在，且这个 URL 现在只能从缓存取到
    let src = page.eval(
        "(() => { const i = document.querySelector('img[src*=\"/api/reader/page\"]'); \
          return i ? i.getAttribute('src') : null; })()",
    );
    assert!(
        src.is_string(),
        "书架没有封面 img（img 被 onError 换成了占位图标，或卡片没渲染）\n页面文本：{}",
        page.eval("document.body.innerText.slice(0, 300)")
    );
    let bytes = http_get_bytes(server.port, &format!("/api/reader/page?book={id}&page=1"))
        .expect("断源后取封面");
    assert_eq!(bytes, png_pixel(0), "断源后封面取不到");
}
