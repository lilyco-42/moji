//! moji 本机服务的装配层。
//!
//! 桌面（`moji-server` bin）与 Android（JNI 壳）共用同一条启动路径：区别只是谁提供
//! 端口、静态目录与书架目录。这里不含任何宿主特定代码，也不碰 kuake-studio。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use moji_reader_core::http::{router as reader_router, ReaderState};
use serde_json::json;
use tokio::sync::RwLock;

/// 前端从 `/api/boot` 拿到令牌后塞进这个头。
const TOKEN_HEADER: &str = "X-Kuake-Token";

struct AppState {
    home: PathBuf,
    token: String,
    dist: PathBuf,
}

/// 启动参数。桌面 bin 从命令行来，Android 从 JNI 环境变量来。
pub struct Options {
    pub port: u16,
    pub dist: PathBuf,
    pub home: PathBuf,
    /// `None` 表示启动时随机生成（桌面默认）；Android 传自己的，便于日志核对。
    pub token: Option<String>,
}

/// 起服务，阻塞到进程结束。只绑回环——这是本机服务，不该出现在局域网上。
pub async fn serve(opts: Options) -> std::io::Result<()> {
    serve_ready(opts, |_| {}).await
}

/// Report the actual bound loopback port before the desktop WebView navigates.
pub async fn serve_ready(opts: Options, ready: impl FnOnce(u16)) -> std::io::Result<()> {
    let token = opts.token.unwrap_or_else(random_token);
    let dist = opts.dist;
    let home = opts.home;
    let state = Arc::new(AppState {
        home: home.clone(),
        token,
        dist: dist.clone(),
    });

    let reader_state = open_reader_state(&home);
    for raw in &reader_state.swap_net.warned {
        // warned 里混着 STUN 和 TURN 的坏条目，原文照印最省事——用户改的是配置，不是日志。
        eprintln!("[moji] swap 服务器地址用不了，已忽略：{raw}");
    }
    let reader = Arc::new(RwLock::new(reader_state));
    spawn_idle_driver(Arc::clone(&reader));
    let reader_app = reader_router(reader).layer(axum::middleware::from_fn_with_state(
        Arc::clone(&state),
        guard,
    ));

    let app = Router::new()
        .route("/api/boot", get(api_boot))
        .route("/api/reader/edition/{id}", post(install_edition))
        .route(
            "/api/reader/overlays/{id}",
            get(overlays).post(save_overlays),
        )
        .fallback(static_handler)
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state),
            guard,
        ))
        .with_state(Arc::clone(&state))
        .merge(reader_app);

    let addr: SocketAddr = ([127, 0, 0, 1], opts.port).into();
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let port = listener.local_addr()?.port();
    ready(port);
    println!(
        "[moji] 已启动 http://127.0.0.1:{}  dist={}  home={}",
        port,
        dist.display(),
        home.display()
    );
    axum::serve(listener, app).await
}

/// 空闲时接手驱动换页会话。
///
/// 换页的对端清理、中继续租、取页应答都写在 `pump_swap` 里，而它只由前端轮询
/// `/api/swap/state` 触发。用户关掉页面后前端不再轮询，死对端就永远不会被清理，
/// `max_peers` 被占满——用户第二天回来看到「房间满了」，房间里却没人。
///
/// 所以起一个低频心跳：**只有在前端明显没在轮询时**才动（判据在 `pump_if_idle`）。
/// 频率取 5 秒：超时本身以分钟计，5 秒的粒度足够，也不至于空转。
fn spawn_idle_driver(reader: Arc<RwLock<ReaderState>>) {
    const TICK: std::time::Duration = std::time::Duration::from_secs(5);
    /// 前端超过这么久没轮询，就当它不在了。
    const IDLE_AFTER: std::time::Duration = std::time::Duration::from_secs(20);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            // 先读锁试探：没有对端时连写锁都不去拿，正常空闲时零开销。
            if reader.read().await.swap.is_empty() {
                continue;
            }
            // 持写锁的时间 = 一次 `pump_swap`。它和前端轮询走同一条路，而前端轮询
            // 也是持写锁的——所以这里的开销不会比「用户自己在用」更大。
            //
            // 试过把 `pump_swap` 拆成「锁内取队列、锁外读页」：`peers` 里的 `Peer` 全是
            // 可变借用，拆到锁外就要 `Arc<Mutex<Peer>>`，而 `pump_swap` 每轮都要逐个
            // `drive()` 全部对端，逐对端加锁反而把一次长持锁换成 N 次短持锁加 N 次锁竞争，
            // 净收益为负。真正该减的是锁内的同步 I/O——那部分已经在 `serve_one` 里
            // 改成先读缓存（见该函数注释），不再每页解一次源包。
            reader.write().await.pump_if_idle(IDLE_AFTER);
        }
    });
}

/// 书架库目录：`MOJI_HOME` 优先（多实例测试各用各的），否则 `~/.config/moji`。
pub fn moji_home() -> PathBuf {
    if let Ok(p) = std::env::var("MOJI_HOME") {
        let p = p.trim();
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    config_home().join("moji")
}

fn config_home() -> PathBuf {
    if let Ok(p) = std::env::var("XDG_CONFIG_HOME") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".config")
}

/// 打不开库就退回内存模式：书架不落盘比起不来强。
fn open_reader_state(home: &Path) -> ReaderState {
    let cfg = moji_reader_core::ReaderConfig::builtin();
    if std::fs::create_dir_all(home).is_err() {
        eprintln!("[moji] 建不了目录 {}，本次会话不落盘", home.display());
        return ReaderState::from_config(&cfg);
    }
    let db = home.join("moji.db");
    match moji_reader_core::store::Store::open(&db) {
        Ok(store) => match ReaderState::open(&cfg, store) {
            Ok(st) => st.with_home(home),
            Err(err) => {
                eprintln!("[moji] 读取书架失败，本次会话不落盘：{err}");
                ReaderState::from_config(&cfg).with_home(home)
            }
        },
        Err(err) => {
            eprintln!(
                "[moji] 打不开书架库 {}，本次会话不落盘：{err}",
                db.display()
            );
            ReaderState::from_config(&cfg).with_home(home)
        }
    }
}

/// 前端目录：显式环境变量 → exe 旁的 `dist/` → 源码树的 `frontend/dist`。
pub fn default_dist() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("MOJI_DIST") {
        if !p.trim().is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let near = exe.parent()?.join("dist");
        if near.join("index.html").is_file() {
            return Some(near);
        }
    }
    let cwd = std::env::current_dir().ok()?;
    let front = cwd.join("frontend/dist");
    front.join("index.html").is_file().then_some(front)
}

/// 本次启动的令牌：16 字节随机数，十六进制。
///
/// 注意别写 `std::fs::read("/dev/urandom")`——那是个**不会 EOF 的字符设备**，
/// `fs::read` 会一路读到 OOM，进程卡在 R 状态忙循环、端口永远绑不上。
/// 必须 `read_exact` 读定长。
pub fn random_token() -> String {
    use std::io::Read;
    let mut buf = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_err() {
            // 极端情况：退回时间 + pid 混一点熵，够防同机 CSRF 就行
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let pid = std::process::id() as u128;
            let mixed = nanos ^ (pid << 64);
            buf.copy_from_slice(&mixed.to_le_bytes());
        }
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

async fn api_boot(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(json!({
        "token": state.token,
        "name": "moji",
        "version": env!("CARGO_PKG_VERSION"),
        "kuake": "",
    }))
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    let host = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

fn origin_host(origin: &str) -> Option<&str> {
    let rest = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))?;
    let host = rest.split(['/', ':', '?', '#']).next().unwrap_or("");
    (!host.is_empty()).then_some(host)
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

/// 回环安全闸：Host 必须是回环（防 DNS rebinding），写操作要带本次启动的令牌（防同机乱调）。
async fn guard(State(state): State<Arc<AppState>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let host = header_str(headers, "host").unwrap_or_default();
    if !is_loopback_host(host) {
        return (StatusCode::FORBIDDEN, "Forbidden: non-loopback Host").into_response();
    }
    let path = request.uri().path().to_string();
    // 阅读器的写操作都会改本机书架库，统一要求令牌；只读 GET 不拦。
    if request.method() == Method::POST && path.starts_with("/api/reader/") {
        if let Some(origin) = header_str(headers, "origin") {
            if !origin_host(origin).map(is_loopback_host).unwrap_or(false) {
                return (StatusCode::FORBIDDEN, "Forbidden: cross-origin").into_response();
            }
        }
        let token = header_str(headers, TOKEN_HEADER).unwrap_or_default();
        if !constant_time_eq(token, &state.token) {
            return (StatusCode::UNAUTHORIZED, "Unauthorized: bad token").into_response();
        }
    }
    next.run(request).await
}

fn valid_key(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

async fn install_edition(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    if !valid_key(&id) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let name = format!("{id}.cbz");
    let source = state.dist.join("editions").join(&name);
    if !source.is_file() {
        return Err(StatusCode::NOT_FOUND);
    }
    let dir = state.home.join("editions");
    let dest = dir.join(format!("Moji-Sample-{name}"));
    let path = tokio::task::spawn_blocking(move || -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(dir)?;
        if !dest.is_file() {
            let partial = dest.with_extension("part");
            std::fs::copy(source, &partial)?;
            std::fs::rename(partial, &dest)?;
        }
        Ok(dest)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(json!({"path":path})))
}

async fn overlays(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    if !valid_key(&id) {
        return Err(StatusCode::BAD_REQUEST);
    }
    match std::fs::read(state.home.join("overlays").join(format!("{id}.json"))) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Json)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Json(json!({}))),
        _ => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

async fn save_overlays(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(value): Json<serde_json::Value>,
) -> Result<StatusCode, StatusCode> {
    if !valid_key(&id) || !value.is_object() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let dir = state.home.join("overlays");
    std::fs::create_dir_all(&dir).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let tmp = dir.join(format!("{id}.part"));
    std::fs::write(&tmp, value.to_string())
        .and_then(|_| std::fs::rename(tmp, dir.join(format!("{id}.json"))))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(StatusCode::NO_CONTENT)
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

const FALLBACK_HTML: &str = "<!doctype html><meta charset=\"utf-8\"><title>moji</title>\
<body style=\"font-family:system-ui;padding:2rem\"><h1>前端还没构建</h1>\
<p>在 <code>frontend/</code> 里跑 <code>bun install &amp;&amp; bun run build</code>，\
或用 <code>--dist</code> 指到打好的目录。</p>";

async fn static_handler(State(state): State<Arc<AppState>>, uri: Uri) -> Response {
    // 未知的 /api/* 不能回 SPA 的 index.html：前端会把一段 HTML 当 JSON 解析，
    // 报出来的错离真正原因十万八千里。给个明确的 404。
    if uri.path().starts_with("/api/") {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"error":"no such endpoint"}"#,
        )
            .into_response();
    }
    let raw = uri.path().trim_start_matches('/');
    let rel = if raw.is_empty() { "index.html" } else { raw };
    if rel.contains("..") {
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }
    let candidate = state.dist.join(rel);
    let (bytes, served) = if candidate.is_file() {
        match std::fs::read(&candidate) {
            Ok(b) => (b, rel.to_string()),
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "read failed").into_response(),
        }
    } else {
        match std::fs::read(state.dist.join("index.html")) {
            Ok(b) => (b, "index.html".to_string()),
            Err(_) => {
                return (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    FALLBACK_HTML,
                )
                    .into_response()
            }
        }
    };
    let mut resp = (StatusCode::OK, bytes).into_response();
    let headers = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(content_type(&served)) {
        headers.insert(header::CONTENT_TYPE, v);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, must-revalidate"),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_hosts_only() {
        assert!(is_loopback_host("127.0.0.1:8787"));
        assert!(is_loopback_host("localhost:5180"));
        assert!(is_loopback_host("[::1]:8787"));
        assert!(!is_loopback_host("evil.example.com"));
        assert!(!is_loopback_host("192.168.1.10:8787"));
    }

    #[test]
    fn origin_must_be_loopback() {
        assert_eq!(origin_host("http://127.0.0.1:8787"), Some("127.0.0.1"));
        assert_eq!(origin_host("https://localhost"), Some("localhost"));
        assert_eq!(origin_host("null"), None);
    }

    #[test]
    fn token_compare_is_length_strict() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abcd"));
        assert!(!constant_time_eq("abc", "abd"));
    }

    #[test]
    fn content_types_cover_frontend_assets() {
        assert_eq!(content_type("index.html"), "text/html; charset=utf-8");
        assert_eq!(
            content_type("assets/app.js"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type("logo.webp"), "image/webp");
        assert_eq!(content_type("x.unknown"), "application/octet-stream");
    }

    #[test]
    fn random_token_is_hex_and_long_enough() {
        let t = random_token();
        assert_eq!(t.len(), 32);
        assert!(t.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(t, random_token());
    }
}
