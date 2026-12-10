//! moji 漫画阅读器的本机服务。
//!
//! 只做阅读器本身该做的事：把 `moji-reader-core` 的 HTTP 契约挂起来、喂前端静态文件、
//! 用「回环 Host + 令牌」把写操作锁在本机同源。夸克网盘、会员、授权那些属于
//! kuake-studio，不在这个仓库里。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::Uri;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use moji_reader_core::http::{router as reader_router, ReaderState};
use serde_json::json;
use tokio::sync::RwLock;

/// 前端从 `/api/boot` 拿到令牌后塞进这个头。
const TOKEN_HEADER: &str = "X-Kuake-Token";

struct AppState {
    token: String,
    dist: PathBuf,
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let mut port: u16 = 8787;
    let mut dist: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" | "-p" => {
                if let Some(v) = args.next() {
                    port = v.parse().unwrap_or_else(|_| {
                        eprintln!("[moji] --port 不是合法端口：{v}");
                        std::process::exit(2)
                    });
                }
            }
            "--dist" => dist = args.next().map(PathBuf::from),
            "--version" | "-V" => {
                println!("moji-server {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" | "-h" => {
                println!(
                    "moji-server {} —— 本机漫画阅读器服务\n\n  --port <N>    监听端口（默认 8787，只绑回环）\n  --dist <DIR>  前端静态目录（默认找 exe 旁边的 dist/）",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(());
            }
            other => {
                eprintln!("[moji] 不认识的参数：{other}（--help 看用法）");
                std::process::exit(2);
            }
        }
    }

    let home = moji_home();
    let dist = dist.or_else(default_dist).unwrap_or_else(|| PathBuf::from("dist"));
    let state = Arc::new(AppState {
        token: random_token(),
        dist: dist.clone(),
    });

    let reader_state = open_reader_state(&home);
    for raw in &reader_state.swap_net.warned {
        eprintln!("[moji] swap.stun_servers 里的地址用不了，已忽略：{raw}");
    }
    let reader_app = reader_router(Arc::new(RwLock::new(reader_state))).layer(
        axum::middleware::from_fn_with_state(Arc::clone(&state), guard),
    );

    let app = Router::new()
        .route("/api/boot", get(api_boot))
        .fallback(static_handler)
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state),
            guard,
        ))
        .with_state(Arc::clone(&state))
        .merge(reader_app);

    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!(
        "[moji] 已启动 http://127.0.0.1:{port}  dist={}  home={}",
        dist.display(),
        home.display()
    );
    axum::serve(listener, app).await
}

/// 书架库目录：`MOJI_HOME` 优先（多实例测试各用各的），否则 `~/.config/moji`。
fn moji_home() -> PathBuf {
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

/// exe 旁边的 `dist/`，再退到源码树里的 `frontend/dist`（开发时直接跑二进制用）。
fn default_dist() -> Option<PathBuf> {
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

fn random_token() -> String {
    let mut buf = [0u8; 16];
    if let Ok(bytes) = std::fs::read("/dev/urandom") {
        let n = bytes.len().min(buf.len());
        buf[..n].copy_from_slice(&bytes[..n]);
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

/// 回环安全闸：Host 必须是回环（防 DNS rebinding），写操作还要带本次启动的令牌（防同机乱调）。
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
        assert_eq!(content_type("assets/app.js"), "text/javascript; charset=utf-8");
        assert_eq!(content_type("logo.webp"), "image/webp");
        assert_eq!(content_type("x.unknown"), "application/octet-stream");
    }
}
