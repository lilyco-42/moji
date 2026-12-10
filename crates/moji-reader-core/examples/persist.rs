//! 跨进程落盘演示（`--features sqlite`）。
//!
//! 用法（两次独立进程，验证「重启不丢」）：
//!
//! ```bash
//! cargo run -p moji-reader-core --features sqlite --example persist -- /path/moji.db add onepiece 1050
//! cargo run -p moji-reader-core --features sqlite --example persist -- /path/moji.db mark onepiece 42
//! cargo run -p moji-reader-core --features sqlite --example persist -- /path/moji.db show
//! # ↑ 第三次是全新进程，仍应看到 onepiece / 第 42 页
//! ```
//!
//! 这个 example 不是为了好看，是为了让「重启后还在」这句话可以被**命令行验证**，
//! 而不是只在单元测试的同一进程里自证。

use std::process::ExitCode;

use kuake_protocol::Id;
use moji_reader_core::store::Store;
use moji_reader_core::{Book, Kind, ReaderError};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("错误：{err}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), ReaderError> {
    let [db, cmd, rest @ ..] = args else {
        eprintln!("用法：persist <db 路径> <add|mark|show> [参数…]");
        return Err(ReaderError::Config("参数不足".into()));
    };
    let mut store = Store::open(db)?;

    match cmd.as_str() {
        "add" => {
            let [id, pages] = rest else {
                return Err(ReaderError::Config("add 需要 <id> <页数>".into()));
            };
            let book = Book {
                id: Id::new(id.clone()).map_err(|e| ReaderError::Storage(e.to_string()))?,
                title: id.clone(),
                pages: pages
                    .parse()
                    .map_err(|_| ReaderError::Config("页数不是数字".into()))?,
                kind: Kind::Comic,
            };
            let mut shelf = store.load_shelf()?;
            shelf.add(book.clone());
            store.sync_shelf(&shelf)?;
            println!(
                "已加入书架：{}（{} 页），当前共 {} 本",
                book.title,
                book.pages,
                shelf.books.len()
            );
        }
        "mark" => {
            let [id, page] = rest else {
                return Err(ReaderError::Config("mark 需要 <id> <页码>".into()));
            };
            let id = Id::new(id.clone()).map_err(|e| ReaderError::Storage(e.to_string()))?;
            let page: u32 = page
                .parse()
                .map_err(|_| ReaderError::Config("页码不是数字".into()))?;
            // 先过 Shelf 的越界校验，再落盘——顺序不能反，否则库里会留下非法页码。
            let mut shelf = store.load_shelf()?;
            shelf.mark(&id, page, now_secs())?;
            store.sync_shelf(&shelf)?;
            println!("进度已记录：{id} → 第 {page} 页");
        }
        "show" => {
            let shelf = store.load_shelf()?;
            let cache = store.load_cache()?;
            println!(
                "书架 {} 本，缓存 {} 页共 {} 字节",
                shelf.books.len(),
                cache.entries.len(),
                cache.used()
            );
            for (book, progress) in shelf.recent(10) {
                println!("  {} — {}（共 {} 页）", book.id, book.title, book.pages);
                println!(
                    "    读到第 {} 页，更新于 {}",
                    progress.page, progress.updated_at
                );
            }
            for book in shelf
                .books
                .iter()
                .filter(|b| shelf.progress.iter().all(|p| p.book != b.id))
            {
                println!(
                    "  {} — {}（未开始，共 {} 页）",
                    book.id, book.title, book.pages
                );
            }
        }
        other => return Err(ReaderError::Config(format!("未知命令：{other}"))),
    }
    Ok(())
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
