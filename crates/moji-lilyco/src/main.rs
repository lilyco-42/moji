//! Lilyco desktop host. Android continues to use the same core through JNI.
use lilyco::prelude::*;
use moji_reader_core::{library, store::Store, Book, Kind};
use std::path::{Path, PathBuf};

/// 墨页 · 本地漫画阅读器
#[derive(App)]
#[app(run = "read")]
struct Reader {
    /// 导入本机漫画包，留空打开书架
    book: Option<PathBuf>,
    /// 仅监听本机回环地址
    #[arg(default = 8787)]
    port: u16,
}
fn failure(e: impl std::fmt::Display) -> AppError {
    AppError::Runtime(e.to_string())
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
fn read(app: &Reader, ctx: &Context) -> Result<serde_json::Value, AppError> {
    let dist = moji_server::default_dist()
        .ok_or_else(|| failure("请先构建 frontend/dist 或设置 MOJI_DIST"))?;
    let home = moji_server::moji_home();
    if let Some(path) = &app.book {
        let pages = import(path, &home)?;
        ctx.tick(1, Some(1), format!("已导入 {pages} 页"));
    }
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
    Ok(serde_json::json!({"ok":true}))
}
fn main() {
    lilyco::run_with::<Reader>(lilyco::Backend::Cli)
}
