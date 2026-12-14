#![cfg_attr(
    all(target_os = "windows", feature = "webview"),
    windows_subsystem = "windows"
)]
//! Lilyco desktop host with optional native OS WebView (`--features webview`).
//! Android continues to use the same `moji-reader-core` + `moji-server` through JNI.
use lilyco::prelude::*;
use moji_reader_core::{library, store::Store, Book, Kind};
use std::path::{Path, PathBuf};

/// 墨页 · 本地跨平台漫画阅读器
#[derive(App)]
#[app(run = "read")]
struct Reader {
    /// 导入本机漫画包（CBZ 或图片目录），留空打开书架
    book: Option<PathBuf>,
    /// 仅监听本机回环地址
    #[arg(default = 8787)]
    port: u16,
    /// 仅启动本地 HTTP 服务，不弹出原生 WebView 窗口
    #[arg(default = false)]
    headless: bool,
}

fn failure(e: impl std::fmt::Display) -> AppError {
    AppError::Runtime(e.to_string())
}

fn resolve_dist() -> Option<PathBuf> {
    if let Some(found) = moji_server::default_dist() {
        return Some(found);
    }
    let exe = std::env::current_exe().ok()?;
    let sibling = exe.parent()?.join("dist");
    if sibling.join("index.html").is_file() {
        return Some(sibling);
    }
    None
}

fn import(path: &Path, home: &Path) -> Result<u32, AppError> {
    let path = path.canonicalize().map_err(failure)?;
    let pages = library::scan(&path).map_err(failure)?.len() as u32;
    if pages == 0 {
        return Err(failure("没有可读页面"));
    }
    let (key, title) = library::book_id_from_path(&path);
    let id = kuake_protocol::Id::new(&key).map_err(failure)?;
    std::fs::create_dir_all(home).map_err(failure)?;
    let mut db = Store::open(home.join("moji.db")).map_err(failure)?;
    db.upsert_book(&Book {
        id: id.clone(),
        title,
        pages,
        kind: Kind::Comic,
    })
    .map_err(failure)?;
    db.set_source(&id, &path).map_err(failure)?;
    Ok(pages)
}

#[cfg(feature = "webview")]
static WINDOW: std::sync::OnceLock<(u16, PathBuf, PathBuf)> = std::sync::OnceLock::new();

#[cfg(feature = "webview")]
fn run_webview_window(port: u16, dist: PathBuf, home: PathBuf) -> Result<(), AppError> {
    use tao::{
        dpi::LogicalSize,
        event::{Event, WindowEvent},
        event_loop::{ControlFlow, EventLoop},
        window::WindowBuilder,
    };
    use wry::WebViewBuilder;

    let (tx, rx) = std::sync::mpsc::channel();
    let runtime = tokio::runtime::Runtime::new().map_err(failure)?;
    runtime.spawn(async move {
        let opts = moji_server::Options {
            port,
            dist,
            home,
            token: None,
        };
        if let Err(err) = moji_server::serve_ready(opts, |port| {
            let _ = tx.send(Ok(port));
        })
        .await
        {
            let _ = tx.send(Err(err));
        }
    });
    let port = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .map_err(failure)?
        .map_err(failure)?;
    let entry = format!("http://127.0.0.1:{port}/");
    let allowed_prefix = entry.clone();

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("墨页 · 本地漫画阅读器")
        .with_inner_size(LogicalSize::new(1200.0, 820.0))
        .build(&event_loop)
        .map_err(failure)?;

    let builder = WebViewBuilder::new()
        .with_url(&entry)
        .with_navigation_handler(move |url| {
            if url == "https://moji.lilyco42.top/"
                || url.starts_with("https://moji.lilyco42.top/#/")
                || url == "https://github.com/lilyco-42/moji/releases/latest"
                || url
                    .strip_prefix("https://pan.quark.cn/s/")
                    .is_some_and(|key| {
                        !key.is_empty()
                            && key
                                .bytes()
                                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
                    })
            {
                #[cfg(target_os = "linux")]
                let mut opener = std::process::Command::new("xdg-open");
                #[cfg(target_os = "macos")]
                let mut opener = std::process::Command::new("open");
                #[cfg(target_os = "windows")]
                let mut opener = {
                    let mut cmd = std::process::Command::new("rundll32.exe");
                    cmd.arg("url.dll,FileProtocolHandler");
                    cmd
                };
                std::thread::spawn(move || {
                    let _ = opener.arg(url).status();
                });
                return false;
            }
            url.starts_with(&allowed_prefix)
        })
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny);

    #[cfg(target_os = "linux")]
    let _webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window
            .default_vbox()
            .ok_or_else(|| failure("缺少 GTK 容器"))?;
        builder.build_gtk(vbox).map_err(failure)?
    };
    #[cfg(not(target_os = "linux"))]
    let _webview = builder.build(&window).map_err(failure)?;

    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *flow = ControlFlow::Exit;
        }
    });
}

fn read(app: &Reader, ctx: &Context) -> Result<serde_json::Value, AppError> {
    let dist = resolve_dist().ok_or_else(|| {
        failure("请先构建 frontend/dist、将 dist/ 放在程序同目录，或设置 MOJI_DIST")
    })?;
    let home = moji_server::moji_home();
    if let Some(path) = &app.book {
        let pages = import(path, &home)?;
        ctx.tick(1, Some(1), format!("已导入 {pages} 页"));
    }

    #[cfg(feature = "webview")]
    if !app.headless {
        // Lilyco dispatches commands on a worker. Tao requires the OS main thread.
        let explicit = std::env::args_os()
            .any(|s| s == "--port" || s.to_string_lossy().starts_with("--port="));
        WINDOW
            .set((if explicit { app.port } else { 0 }, dist, home))
            .map_err(|_| failure("窗口已初始化"))?;
        return Ok(serde_json::json!({"ok": true}));
    }

    let _ = app.headless;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(failure)?
        .block_on(moji_server::serve(moji_server::Options {
            port: app.port,
            dist,
            home,
            token: None,
        }))
        .map_err(failure)?;
    Ok(serde_json::json!({"ok": true}))
}

fn main() {
    lilyco::run_with::<Reader>(lilyco::Backend::Cli);
    #[cfg(feature = "webview")]
    if let Some((port, dist, home)) = WINDOW.get() {
        if let Err(error) = run_webview_window(*port, dist.clone(), home.clone()) {
            eprintln!("启动墨页失败: {error}");
            std::process::exit(1);
        }
    }
}
