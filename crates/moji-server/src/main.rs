//! moji 本机服务的命令行入口。
//!
//! 装配逻辑全在 `moji_server` lib 里，这里只解析参数——Android 的 JNI 壳走的是同一个
//! `moji_server::serve`，所以两边行为不会漂。

use std::path::PathBuf;

fn main() -> std::io::Result<()> {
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
                    "moji-server {} —— 本机漫画阅读器服务\n\n  \
                     --port <N>    监听端口（默认 8787，只绑回环）\n  \
                     --dist <DIR>  前端静态目录（默认找 exe 旁边的 dist/）\n\n\
                     书架库：{}",
                    env!("CARGO_PKG_VERSION"),
                    moji_server::moji_home().display()
                );
                return Ok(());
            }
            other => {
                eprintln!("[moji] 不认识的参数：{other}（--help 看用法）");
                std::process::exit(2);
            }
        }
    }

    let dist = match dist.or_else(moji_server::default_dist) {
        Some(d) => d,
        None => {
            eprintln!(
                "[moji] 找不到前端目录：在 frontend/ 里跑一次构建，或用 --dist 指定。\
                 现在只提供 /api/boot —— 打开页面会看到「前端还没构建」。"
            );
            PathBuf::from("dist")
        }
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(moji_server::serve(moji_server::Options {
        port,
        dist,
        home: moji_server::moji_home(),
        token: None,
    }))
}
