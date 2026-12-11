//! SQLite 落盘：书架 / 进度 / 离线缓存账本。
//!
//! 为什么用 SQLite 而不是 JSON 文件：
//! 1. 进度是**高频写**（每翻一页一次），JSON 每次全量重写既慢又容易写坏；
//! 2. 缓存账本需要按 `last_used` 取最旧的一批来淘汰，SQL 一句 `ORDER BY` 比手写排序可靠；
//! 3. 断电时 WAL 能保证「要么旧值、要么新值」，不会出现半截 JSON。
//!
//! 这里只做**存储**，不做业务判断：进度是否越界、该淘汰哪一页，仍然由
//! [`crate::Shelf`] / [`crate::Cache`] 决定，本层照单执行。
//!
//! 同步 API。SQLite 单条写入是亚毫秒级，调用方（axum handler）直接调用即可；
//! 不要把它塞进 `spawn_blocking`——那反而多一次线程切换。

use std::path::{Path, PathBuf};

use kuake_protocol::Id;
use rusqlite::{params, Connection, OptionalExtension};

use crate::{Book, Cache, CacheEntry, Kind, Progress, ReaderError, Shelf};

/// 当前 schema 版本。改动表结构时 +1，并在 [`Store::migrate`] 里补迁移分支。
/// 2：加 `book_sources`（CBZ 源文件路径）。老库直接补表，不减不删，向前兼容。
pub const SCHEMA_VERSION: i64 = 4;

/// 一个已打开的书架数据库。
pub struct Store {
    conn: Connection,
}

impl Store {
    /// 打开（必要时创建）数据库文件。父目录不存在会报错，由调用方准备目录。
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ReaderError> {
        let conn = Connection::open(path).map_err(storage)?;
        Self::from_conn(conn)
    }

    /// 内存库：测试与「临时会话」用，进程结束即消失。
    pub fn open_in_memory() -> Result<Self, ReaderError> {
        let conn = Connection::open_in_memory().map_err(storage)?;
        Self::from_conn(conn)
    }

    fn from_conn(conn: Connection) -> Result<Self, ReaderError> {
        // WAL：读写并发不互相阻塞；busy_timeout：并发写时等一会儿而不是立刻报错。
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 3000;",
        )
        .map_err(storage)?;
        let mut store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    /// 建表 / 升级。用 `PRAGMA user_version` 记录版本，幂等。
    fn migrate(&mut self) -> Result<(), ReaderError> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(storage)?;
        if version >= SCHEMA_VERSION {
            return Ok(());
        }
        // v3 → v4：`cache_entries` 要接受 `page = 0`（封面槽位）并多一列 `cover`。
        // SQLite 改不了已有表的 CHECK 约束，只能重建；`CREATE TABLE IF NOT EXISTS`
        // 对老库是空操作，所以这一步不能省。
        if (1..4).contains(&version) {
            self.upgrade_cache_entries_to_v4()?;
        }
        self.conn
            .execute_batch(
                "BEGIN;
                 CREATE TABLE IF NOT EXISTS books (
                     id     TEXT PRIMARY KEY NOT NULL,
                     title  TEXT NOT NULL,
                     pages  INTEGER NOT NULL CHECK (pages > 0),
                     kind   TEXT NOT NULL CHECK (kind IN ('comic','music'))
                 );
                 CREATE TABLE IF NOT EXISTS progress (
                     book       TEXT PRIMARY KEY NOT NULL
                                REFERENCES books(id) ON DELETE CASCADE,
                     page       INTEGER NOT NULL CHECK (page > 0),
                     updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS cache_entries (
                     book      TEXT NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                     -- page = 0 是封面槽位（离线包导入时写下的第 1 页副本）。
                     -- v4 之前这里是 `CHECK (page > 0)`，封面根本存不进去。
                     page      INTEGER NOT NULL CHECK (page >= 0),
                     bytes     INTEGER NOT NULL CHECK (bytes >= 0),
                     last_used INTEGER NOT NULL,
                     cover     INTEGER NOT NULL DEFAULT 0,
                     PRIMARY KEY (book, page)
                 );
                 CREATE INDEX IF NOT EXISTS idx_cache_lru ON cache_entries(last_used);
                 CREATE TABLE IF NOT EXISTS bookmarks (
                     book       TEXT NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                     page       INTEGER NOT NULL CHECK (page > 0),
                     note       TEXT NOT NULL DEFAULT '',
                     created_at INTEGER NOT NULL,
                     PRIMARY KEY (book, page)
                 );
                 CREATE INDEX IF NOT EXISTS idx_bookmarks_book ON bookmarks(book);
                 CREATE TABLE IF NOT EXISTS book_sources (
                     book TEXT PRIMARY KEY NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                     path TEXT NOT NULL
                 );
                 COMMIT;",
            )
            .map_err(storage)?;
        self.conn
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(storage)?;
        Ok(())
    }

    /// v3 → v4：把 `cache_entries` 重建成接受 `page >= 0` 且带 `cover` 列的形状。
    ///
    /// 先建新表、抄数据、再换名，全程在一个事务里：中途失败就整体回滚，
    /// 老库还在，下次启动再试一次，不会留下半张表。
    fn upgrade_cache_entries_to_v4(&mut self) -> Result<(), ReaderError> {
        self.conn
            .execute_batch(
                "BEGIN;
                 CREATE TABLE cache_entries_v4 (
                     book      TEXT NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                     page      INTEGER NOT NULL CHECK (page >= 0),
                     bytes     INTEGER NOT NULL CHECK (bytes >= 0),
                     last_used INTEGER NOT NULL,
                     cover     INTEGER NOT NULL DEFAULT 0,
                     PRIMARY KEY (book, page)
                 );
                 INSERT INTO cache_entries_v4 (book, page, bytes, last_used, cover)
                     SELECT book, page, bytes, last_used, 0 FROM cache_entries;
                 DROP TABLE cache_entries;
                 ALTER TABLE cache_entries_v4 RENAME TO cache_entries;
                 CREATE INDEX IF NOT EXISTS idx_cache_lru ON cache_entries(last_used);
                 COMMIT;",
            )
            .map_err(storage)?;
        Ok(())
    }

    /// 记下这本书的源文件路径（CBZ）。同一本重复导入就覆盖。
    ///
    /// 只存路径不存字节：源包通常几十上百 MB，复制一份没有意义；
    /// 用户移动/删除源文件后取页会报错，这也是可接受的——比默默读旧副本诚实。
    pub fn set_source(&mut self, book: &Id, path: &Path) -> Result<(), ReaderError> {
        self.conn
            .execute(
                "INSERT INTO book_sources (book, path) VALUES (?1, ?2)
                 ON CONFLICT(book) DO UPDATE SET path = excluded.path",
                rusqlite::params![book.as_str(), path.to_string_lossy()],
            )
            .map_err(storage)?;
        Ok(())
    }

    /// 这本书有没有源文件。
    pub fn source_of(&self, book: &Id) -> Result<Option<PathBuf>, ReaderError> {
        let row: Option<String> = self
            .conn
            .query_row(
                "SELECT path FROM book_sources WHERE book = ?1",
                [book.as_str()],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)?;
        Ok(row.map(PathBuf::from))
    }

    // ------------------------------------------------------------ 读取

    /// 读回整个书架（书 + 进度）。
    pub fn load_shelf(&self) -> Result<Shelf, ReaderError> {
        let mut shelf = Shelf::default();
        let mut stmt = self
            .conn
            .prepare("SELECT id, title, pages, kind FROM books ORDER BY title")
            .map_err(storage)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, u32>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(storage)?;
        for row in rows {
            let (id, title, pages, kind) = row.map_err(storage)?;
            shelf.books.push(Book {
                id: Id::new(id).map_err(storage)?,
                title,
                pages,
                kind: parse_kind(&kind)?,
            });
        }

        let mut stmt = self
            .conn
            .prepare("SELECT book, page, updated_at FROM progress")
            .map_err(storage)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(storage)?;
        for row in rows {
            let (book, page, updated_at) = row.map_err(storage)?;
            shelf.progress.push(Progress {
                book: Id::new(book).map_err(storage)?,
                page,
                updated_at,
            });
        }
        Ok(shelf)
    }

    /// 读回缓存账本，按 `last_used` 升序（最旧的在前，正好是淘汰顺序）。
    pub fn load_cache(&self) -> Result<Cache, ReaderError> {
        let mut cache = Cache::default();
        let mut stmt = self
            .conn
            .prepare(
                "SELECT book, page, bytes, last_used, cover
                 FROM cache_entries ORDER BY last_used ASC, book, page",
            )
            .map_err(storage)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)? != 0,
                ))
            })
            .map_err(storage)?;
        for row in rows {
            let (book, page, bytes, last_used, cover) = row.map_err(storage)?;
            cache.entries.push(CacheEntry {
                book: Id::new(book).map_err(storage)?,
                page,
                bytes,
                last_used,
                cover,
            });
        }
        Ok(cache)
    }

    /// 单本书的进度；没有记录返回 `None`。
    pub fn progress_of(&self, book: &Id) -> Result<Option<Progress>, ReaderError> {
        self.conn
            .query_row(
                "SELECT book, page, updated_at FROM progress WHERE book = ?1",
                params![book.as_str()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, u32>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(storage)?
            .map(|(b, page, updated_at)| {
                Ok(Progress {
                    book: Id::new(b).map_err(storage)?,
                    page,
                    updated_at,
                })
            })
            .transpose()
    }

    // ------------------------------------------------------------ 写入

    /// 新增或更新一本书。
    pub fn upsert_book(&self, book: &Book) -> Result<(), ReaderError> {
        self.conn
            .execute(
                "INSERT INTO books (id, title, pages, kind) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(id) DO UPDATE SET title = ?2, pages = ?3, kind = ?4",
                params![
                    book.id.as_str(),
                    book.title,
                    book.pages,
                    kind_str(book.kind)
                ],
            )
            .map_err(storage)?;
        Ok(())
    }

    /// 记一条进度（同书覆盖）。
    pub fn save_progress(&self, p: &Progress) -> Result<(), ReaderError> {
        self.conn
            .execute(
                "INSERT INTO progress (book, page, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(book) DO UPDATE SET page = ?2, updated_at = ?3",
                params![p.book.as_str(), p.page, p.updated_at],
            )
            .map_err(storage)?;
        Ok(())
    }

    /// 登记一页已缓存（同书同页覆盖字节数与最近使用时间）。
    pub fn upsert_cache_entry(&self, e: &CacheEntry) -> Result<(), ReaderError> {
        self.conn
            .execute(
                "INSERT INTO cache_entries (book, page, bytes, last_used, cover)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(book, page)
                 DO UPDATE SET bytes = ?3, last_used = ?4, cover = ?5",
                params![
                    e.book.as_str(),
                    e.page,
                    e.bytes as i64,
                    e.last_used,
                    i64::from(e.cover)
                ],
            )
            .map_err(storage)?;
        Ok(())
    }

    /// 只更新「最近使用」，不碰字节数。
    pub fn touch_cache(&self, book: &Id, page: u32, now: i64) -> Result<(), ReaderError> {
        self.conn
            .execute(
                "UPDATE cache_entries SET last_used = ?3 WHERE book = ?1 AND page = ?2",
                params![book.as_str(), page, now],
            )
            .map_err(storage)?;
        Ok(())
    }

    /// 删掉若干页（淘汰时由调用方把 [`crate::Cache::plan_evict`] 的结果交进来）。
    pub fn delete_cache_pages(&mut self, pages: &[(Id, u32)]) -> Result<usize, ReaderError> {
        let tx = self.conn.transaction().map_err(storage)?;
        let mut n = 0;
        {
            let mut stmt = tx
                .prepare("DELETE FROM cache_entries WHERE book = ?1 AND page = ?2")
                .map_err(storage)?;
            for (book, page) in pages {
                n += stmt
                    .execute(params![book.as_str(), page])
                    .map_err(storage)?;
            }
        }
        tx.commit().map_err(storage)?;
        Ok(n)
    }

    /// 删一本书（进度与缓存账本按外键级联删除）。
    /// 落一条书签。同一页重复标就是覆盖（幂等，`created_at` 保留最早那次）。
    pub fn put_bookmark(&self, bm: &crate::Bookmark) -> Result<(), ReaderError> {
        self.conn
            .execute(
                "INSERT INTO bookmarks (book, page, note, created_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(book, page) DO UPDATE SET note = excluded.note",
                rusqlite::params![bm.book.as_str(), bm.page, bm.note, bm.created_at],
            )
            .map_err(storage)?;
        Ok(())
    }

    /// 删一条书签；本来就没有返回 false。
    pub fn remove_bookmark(&self, book: &Id, page: u32) -> Result<bool, ReaderError> {
        let n = self
            .conn
            .execute(
                "DELETE FROM bookmarks WHERE book = ?1 AND page = ?2",
                rusqlite::params![book.as_str(), page],
            )
            .map_err(storage)?;
        Ok(n > 0)
    }

    /// 读回全部书签（按书、页排序）。
    pub fn load_bookmarks(&self) -> Result<Vec<crate::Bookmark>, ReaderError> {
        let mut st = self
            .conn
            .prepare("SELECT book, page, note, created_at FROM bookmarks ORDER BY book, page")
            .map_err(storage)?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .map_err(storage)?;
        let mut out = Vec::new();
        for row in rows {
            let (book, page, note, created_at) = row.map_err(storage)?;
            out.push(crate::Bookmark {
                book: Id::new(book).map_err(storage)?,
                page,
                note,
                created_at,
            });
        }
        Ok(out)
    }

    /// 把内存态的书签整表同步进库：只按内存里的集合增删，不做逐条比对。
    pub fn sync_bookmarks(&mut self, bookmarks: &[crate::Bookmark]) -> Result<(), ReaderError> {
        let tx = self.conn.transaction().map_err(storage)?;
        {
            let mut up = tx
                .prepare(
                    "INSERT INTO bookmarks (book, page, note, created_at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(book, page) DO UPDATE SET note = ?3, created_at = ?4",
                )
                .map_err(storage)?;
            for bm in bookmarks {
                up.execute(rusqlite::params![
                    bm.book.as_str(),
                    bm.page,
                    bm.note,
                    bm.created_at
                ])
                .map_err(storage)?;
            }
            let mut del = tx
                .prepare(
                    "DELETE FROM bookmarks WHERE (book, page) NOT IN (
                         SELECT json_extract(value, '$.book'), json_extract(value, '$.page')
                         FROM json_each(?1))",
                )
                .map_err(storage)?;
            let payload: Vec<String> = bookmarks
                .iter()
                .map(|bm| format!(r#"{{"book":"{}","page":{}}}"#, bm.book.as_str(), bm.page))
                .collect();
            del.execute(rusqlite::params![format!("[{}]", payload.join(","))])
                .map_err(storage)?;
        }
        tx.commit().map_err(storage)?;
        Ok(())
    }

    /// 只改书名（id/pages/kind 都不动）。
    pub fn rename_book(&self, book: &Id, title: &str) -> Result<bool, ReaderError> {
        let n = self
            .conn
            .execute(
                "UPDATE books SET title = ?2 WHERE id = ?1",
                params![book.as_str(), title],
            )
            .map_err(storage)?;
        Ok(n > 0)
    }

    pub fn remove_book(&self, book: &Id) -> Result<bool, ReaderError> {
        let n = self
            .conn
            .execute("DELETE FROM books WHERE id = ?1", params![book.as_str()])
            .map_err(storage)?;
        Ok(n > 0)
    }

    // ------------------------------------------------------------ 整表同步

    /// 把内存里的书架整体刷进库：upsert 现有行，删除库里多余的行。
    ///
    /// 判废/判存由内存模型负责，本方法只保证「库里的书架 == 传入的书架」，
    /// 所以要删的行是 `库里 - 传入`，不是反过来。
    pub fn sync_shelf(&mut self, shelf: &Shelf) -> Result<(), ReaderError> {
        let tx = self.conn.transaction().map_err(storage)?;
        {
            let mut up = tx
                .prepare(
                    "INSERT INTO books (id, title, pages, kind) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(id) DO UPDATE SET title = ?2, pages = ?3, kind = ?4",
                )
                .map_err(storage)?;
            for b in &shelf.books {
                up.execute(params![b.id.as_str(), b.title, b.pages, kind_str(b.kind)])
                    .map_err(storage)?;
            }
            let mut pr = tx
                .prepare(
                    "INSERT INTO progress (book, page, updated_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(book) DO UPDATE SET page = ?2, updated_at = ?3",
                )
                .map_err(storage)?;
            for p in &shelf.progress {
                pr.execute(params![p.book.as_str(), p.page, p.updated_at])
                    .map_err(storage)?;
            }
            let mut del = tx
                .prepare("DELETE FROM books WHERE id NOT IN (SELECT value FROM json_each(?1))")
                .map_err(storage)?;
            let ids = serde_json::to_string(
                &shelf
                    .books
                    .iter()
                    .map(|b| b.id.as_str())
                    .collect::<Vec<_>>(),
            )
            .map_err(storage)?;
            del.execute(params![ids]).map_err(storage)?;
            // 进度不必单独清：books 删除时 progress / cache_entries 按外键级联。
        }
        tx.commit().map_err(storage)?;
        Ok(())
    }

    /// 把内存里的缓存账本整体刷进库（upsert 现有页 + 删除已淘汰的页）。
    pub fn sync_cache(&mut self, cache: &Cache) -> Result<(), ReaderError> {
        let tx = self.conn.transaction().map_err(storage)?;
        {
            let mut up = tx
                .prepare(
                    "INSERT INTO cache_entries (book, page, bytes, last_used)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(book, page) DO UPDATE SET bytes = ?3, last_used = ?4",
                )
                .map_err(storage)?;
            for e in &cache.entries {
                up.execute(params![
                    e.book.as_str(),
                    e.page,
                    e.bytes as i64,
                    e.last_used
                ])
                .map_err(storage)?;
            }
            // 只有「同一本书里、不在传入列表中的页」才删；别的书的页不动。
            let mut del = tx
                .prepare(
                    "DELETE FROM cache_entries
                     WHERE book = ?1 AND page NOT IN (SELECT value FROM json_each(?2))",
                )
                .map_err(storage)?;
            for book in cache.entries.iter().map(|e| &e.book) {
                let pages: Vec<u32> = cache
                    .entries
                    .iter()
                    .filter(|e| &e.book == book)
                    .map(|e| e.page)
                    .collect();
                let json = serde_json::to_string(&pages).map_err(storage)?;
                del.execute(params![book.as_str(), json]).map_err(storage)?;
            }
        }
        tx.commit().map_err(storage)?;
        Ok(())
    }
}

fn storage<E: std::fmt::Display>(e: E) -> ReaderError {
    ReaderError::Storage(e.to_string())
}

fn kind_str(kind: Kind) -> &'static str {
    match kind {
        Kind::Comic => "comic",
        Kind::Music => "music",
    }
}

fn parse_kind(raw: &str) -> Result<Kind, ReaderError> {
    match raw {
        "comic" => Ok(Kind::Comic),
        "music" => Ok(Kind::Music),
        other => Err(ReaderError::Storage(format!("未知的 kind：{other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> Id {
        Id::new(s).expect("合法 id")
    }

    #[test]
    fn v3_database_upgrades_to_accept_cover_slots() {
        // 老库：`cache_entries` 带 `CHECK (page > 0)`，没有 `cover` 列。
        // 直接建出那个形状，再把 user_version 设成 3，模拟升级前的真实文件。
        let path = db_path("v3-upgrade");
        {
            let conn = rusqlite::Connection::open(&path).expect("建库");
            conn.execute_batch(
                "PRAGMA user_version = 3;
                 CREATE TABLE books (
                     id TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL,
                     pages INTEGER NOT NULL CHECK (pages > 0),
                     kind TEXT NOT NULL CHECK (kind IN ('comic','music'))
                 );
                 CREATE TABLE cache_entries (
                     book TEXT NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                     page INTEGER NOT NULL CHECK (page > 0),
                     bytes INTEGER NOT NULL CHECK (bytes >= 0),
                     last_used INTEGER NOT NULL,
                     PRIMARY KEY (book, page)
                 );
                 INSERT INTO books VALUES ('x', 'X', 3, 'comic');
                 INSERT INTO cache_entries VALUES ('x', 1, 100, 5);",
            )
            .expect("老 schema");
        }

        let s = Store::open(&path).expect("升级");
        // 老数据还在
        let cache = s.load_cache().expect("读缓存");
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.entries[0].page, 1);
        assert!(!cache.entries[0].cover, "老记录都是真实页");

        // 新能力：能存页码 0 的封面槽位
        s.upsert_cache_entry(&CacheEntry {
            book: id("x"),
            page: 0,
            bytes: 40,
            last_used: 9,
            cover: true,
        })
        .expect("存封面");
        let cache = s.load_cache().expect("读缓存");
        let cover = cache.cover_entry(&id("x")).expect("封面要在账本里");
        assert_eq!(cover.bytes, 40);
        assert!(cover.cover);
        assert_eq!(cache.offline_pages(&id("x")), 1, "封面不算一页");
    }

    fn book(name: &str, pages: u32) -> Book {
        Book {
            id: id(name),
            title: name.to_uppercase(),
            pages,
            kind: Kind::Comic,
        }
    }

    /// 每个测试用独立文件，落 `target/tmp`（不是 `/tmp`：本机 /tmp 是内存盘）。
    fn db_path(tag: &str) -> std::path::PathBuf {
        // cargo 只在跑测试时注入这个变量；取不到就退回包内 target/tmp（不用 /tmp：内存盘）。
        let base = std::env::var("CARGO_TARGET_TMPDIR").unwrap_or_else(|_| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/tmp")
                .display()
                .to_string()
        });
        let dir = std::path::Path::new(&base).join("moji-store");
        std::fs::create_dir_all(&dir).expect("建目录");
        let p = dir.join(format!("{tag}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(p.with_extension("db-wal"));
        let _ = std::fs::remove_file(p.with_extension("db-shm"));
        p
    }

    #[test]
    fn schema_migration_is_idempotent() {
        let path = db_path("migrate");
        {
            let s = Store::open(&path).expect("首次打开");
            assert_eq!(
                s.conn
                    .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                    .expect("读版本"),
                SCHEMA_VERSION
            );
        }
        // 第二次打开不该重复建表报错
        let s = Store::open(&path).expect("再次打开");
        let n: i64 = s
            .conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table'",
                [],
                |r| r.get(0),
            )
            .expect("数表");
        assert_eq!(
            n, 5,
            "books / progress / cache_entries / bookmarks / book_sources"
        );
    }

    #[test]
    fn source_path_round_trips_and_survives_reopen() {
        // 源文件路径必须跟着书一起活下来：重启后书架卡片才知道能不能读真页。
        let path = db_path("source");
        {
            let mut s = Store::open(&path).expect("打开");
            let mut shelf = Shelf::default();
            shelf.add(book("onepiece", 3));
            s.sync_shelf(&shelf).expect("写书");
            s.set_source(&shelf.books[0].id, Path::new("/books/onepiece.cbz"))
                .expect("写源");
            assert_eq!(
                s.source_of(&shelf.books[0].id).expect("读源"),
                Some(PathBuf::from("/books/onepiece.cbz"))
            );
        }
        let s = Store::open(&path).expect("重开");
        let id = Id::new("onepiece").expect("id");
        assert_eq!(
            s.source_of(&id).expect("读源"),
            Some(PathBuf::from("/books/onepiece.cbz"))
        );
        // 覆盖写：换包后就该读新路径
        let mut s = s;
        s.set_source(&id, Path::new("/books/onepiece-v2.cbz"))
            .expect("覆盖");
        assert_eq!(
            s.source_of(&id).expect("读源"),
            Some(PathBuf::from("/books/onepiece-v2.cbz"))
        );
    }

    #[test]
    fn shelf_and_progress_survive_reopen() {
        let path = db_path("reopen");
        {
            let mut s = Store::open(&path).expect("打开");
            let mut shelf = Shelf::default();
            shelf.add(book("onepiece", 1050));
            shelf.add(book("berserk", 380));
            shelf
                .mark(&id("onepiece"), 42, 1_700_000_000)
                .expect("合法页码");
            s.sync_shelf(&shelf).expect("落盘");
        }
        // 模拟进程重启：同一个文件重新打开
        let s = Store::open(&path).expect("重开");
        let shelf = s.load_shelf().expect("读回书架");
        assert_eq!(shelf.books.len(), 2);
        assert_eq!(shelf.resume_page(&id("onepiece")).expect("有进度"), 42);
        assert_eq!(
            shelf.resume_page(&id("berserk")).expect("无进度从 1 开始"),
            1
        );
        assert_eq!(
            s.progress_of(&id("onepiece"))
                .expect("查进度")
                .expect("存在")
                .updated_at,
            1_700_000_000
        );
    }

    #[test]
    fn progress_upsert_keeps_latest_page() {
        let mut s = Store::open_in_memory().expect("内存库");
        s.sync_shelf(&{
            let mut sh = Shelf::default();
            sh.add(book("a", 100));
            sh
        })
        .expect("落盘");
        s.save_progress(&Progress {
            book: id("a"),
            page: 3,
            updated_at: 1,
        })
        .expect("第一次");
        s.save_progress(&Progress {
            book: id("a"),
            page: 77,
            updated_at: 2,
        })
        .expect("第二次覆盖");
        let got = s.progress_of(&id("a")).expect("查").expect("存在");
        assert_eq!((got.page, got.updated_at), (77, 2));
    }

    #[test]
    fn cache_ledger_roundtrips_in_lru_order() {
        let path = db_path("cache");
        {
            let s = Store::open(&path).expect("打开");
            s.upsert_book(&book("x", 10)).expect("书");
            s.upsert_cache_entry(&CacheEntry {
                book: id("x"),
                page: 2,
                bytes: 300,
                last_used: 20,
                cover: false,
            })
            .expect("页2");
            s.upsert_cache_entry(&CacheEntry {
                book: id("x"),
                page: 1,
                bytes: 100,
                last_used: 10,
                cover: false,
            })
            .expect("页1");
        }
        let s = Store::open(&path).expect("重开");
        let cache = s.load_cache().expect("读缓存");
        assert_eq!(
            cache.entries.iter().map(|e| e.page).collect::<Vec<_>>(),
            vec![1, 2],
            "按 last_used 升序，最旧的排前面"
        );
        assert_eq!(cache.used(), 400);
    }

    #[test]
    fn deleting_book_cascades_progress_and_cache() {
        let s = Store::open_in_memory().expect("内存库");
        s.upsert_book(&book("gone", 5)).expect("书");
        s.save_progress(&Progress {
            book: id("gone"),
            page: 2,
            updated_at: 1,
        })
        .expect("进度");
        s.upsert_cache_entry(&CacheEntry {
            book: id("gone"),
            page: 2,
            bytes: 64,
            last_used: 1,
            cover: false,
        })
        .expect("缓存");
        assert!(s.remove_book(&id("gone")).expect("删书"));
        let shelf = s.load_shelf().expect("书架");
        assert!(shelf.books.is_empty());
        assert!(shelf.progress.is_empty(), "外键级联要带走进度");
        assert!(s.load_cache().expect("缓存").entries.is_empty());
    }

    #[test]
    fn progress_for_missing_book_is_rejected_by_foreign_key() {
        let s = Store::open_in_memory().expect("内存库");
        let err = s
            .save_progress(&Progress {
                book: id("ghost"),
                page: 1,
                updated_at: 1,
            })
            .expect_err("没有这本书就不该写进度");
        assert!(matches!(err, ReaderError::Storage(_)), "{err}");
    }

    #[test]
    fn sync_shelf_removes_rows_absent_from_memory() {
        let mut s = Store::open_in_memory().expect("内存库");
        let mut shelf = Shelf::default();
        shelf.add(book("keep", 3));
        shelf.add(book("drop", 3));
        s.sync_shelf(&shelf).expect("先落两本");

        let mut shelf2 = Shelf::default();
        shelf2.add(book("keep", 3));
        s.sync_shelf(&shelf2).expect("再落一本");
        let back = s.load_shelf().expect("读回");
        assert_eq!(back.books.len(), 1);
        assert_eq!(back.books[0].id, id("keep"));
    }

    #[test]
    fn evicting_pages_actually_frees_quota() {
        let mut s = Store::open_in_memory().expect("内存库");
        s.upsert_book(&book("big", 100)).expect("书");
        for page in 1..=4u32 {
            s.upsert_cache_entry(&CacheEntry {
                book: id("big"),
                page,
                bytes: 100,
                last_used: i64::from(page),
                cover: false,
            })
            .expect("登记");
        }
        let cache = s.load_cache().expect("读");
        let evict = cache.plan_evict(200); // 只留 2 页
        assert_eq!(evict.len(), 2);
        let n = s.delete_cache_pages(&evict).expect("删");
        assert_eq!(n, 2);
        let after = s.load_cache().expect("再读");
        assert_eq!(after.used(), 200);
        assert_eq!(
            after.entries.iter().map(|e| e.page).collect::<Vec<_>>(),
            vec![3, 4]
        );
    }
}
