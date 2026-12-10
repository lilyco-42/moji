//! Android JNI 入口：在 App 进程内起 moji 的本机服务。
//!
//! 与桌面 `moji-server` 完全同一条装配路径（`moji_server::serve`），只是不打开外部
//! 浏览器 —— WebView 由 Java 层指向 http://127.0.0.1:8787。
//!
//! Java 层在 `System.loadLibrary()` 之前用 `android.system.Os.setenv` 设置：
//!   HOME       应用私有 filesDir（书架库落在 $HOME/.config/moji）
//!   TMPDIR     应用 cacheDir / 外部私有下载目录（std::env::temp_dir）
//!   MOJI_DIST  从 assets 解出的 dist/ 绝对路径
//!   MOJI_PORT  固定 8787，与 `BASE` 常量一致
//!   MOJI_HOME  书架库目录（不设则按 XDG 规则推）
//!
//! 因此 JNI 函数不解析任何 jstring，前两个参数只是签名占位。

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

static STARTED: OnceLock<()> = OnceLock::new();

/// Java_dev_lilyco_kuakestudio_MainActivity_nativeStart()
/// static native void nativeStart(); —— 幂等，可重复调用。
#[no_mangle]
pub extern "C" fn Java_dev_lilyco_kuakestudio_MainActivity_nativeStart(
    _env: *mut c_void,
    _thiz: *mut c_void,
) {
    STARTED.get_or_init(|| {
        std::thread::Builder::new()
            .name("moji-server".into())
            .spawn(run_server)
            .expect("启动 moji 服务线程失败");
    });
}

fn env_path(name: &str) -> Option<PathBuf> {
    let value = std::env::var(name).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| PathBuf::from(value))
}

fn run_server() {
    let port: u16 = std::env::var("MOJI_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8787);
    let dist = env_path("MOJI_DIST")
        .or_else(moji_server::default_dist)
        .unwrap_or_else(|| PathBuf::from("dist"));
    let home = env_path("MOJI_HOME").unwrap_or_else(moji_server::moji_home);

    eprintln!(
        "[moji/android] port={port} dist={} home={}",
        dist.display(),
        home.display()
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("无法创建 tokio runtime");

    if let Err(err) = runtime.block_on(moji_server::serve(moji_server::Options {
        port,
        dist,
        home,
        token: None,
    })) {
        eprintln!("[moji/android] 监听 127.0.0.1:{port} 失败: {err}");
    }
}
