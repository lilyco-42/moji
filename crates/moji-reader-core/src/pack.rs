//! 离线包（`moji.pack`）：把一本书的元数据 + 已缓存页打成一个文件。
//!
//! 为什么是 zip 而不是目录树：「导出给朋友」应该是一个能发过去的东西。目录树要打包、
//! 要传、要解，中间任何一步都可能把页序弄丢。
//!
//! 包里放三样东西：
//!
//! ```text
//! manifest.json     书名、页数、页序（entry → page）、生成时间、格式版本
//! pages/00001.jpg   页字节，扩展名按原 MIME
//! ```
//!
//! **不加密**。加密只会让人以为里面有秘密，而它其实就是公开的漫画页；真要私密，
//! 传输层（HTTPS / TURN 上的 DTLS）已经在做。加一层自制加密只会让「朋友打不开」变成常态。
//!
//! 页序写进 manifest 而不是靠文件名：`natural_key` 只解决同目录排序，一旦导出再解压，
//! 文件系统顺序、大小写、重名都可能变化，显式记 `page → entry` 才稳。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::library;
use crate::{Book, ReaderError};

/// 包内清单文件名。
pub const MANIFEST: &str = "manifest.json";
/// 格式版本：加字段不升（读端忽略未知字段），改语义才升。
pub const PACK_FORMAT: u32 = 1;
/// 页字节放这个前缀下，解包时只认这里，避免压缩包里的垃圾路径。
const PAGES_DIR: &str = "pages";

/// 包内清单。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Manifest {
    /// 格式版本，读端据此拒绝未来版本
    pub format: u32,
    pub book: Book,
    /// 页号（1 基）→ 包内路径。缺页的号不会出现在这里。
    pub pages: BTreeMap<u32, String>,
    /// 封面（第 1 页的副本）在包内的路径。
    ///
    /// 为什么要单独存一份：书架卡片只显示一张缩略图，但它拉的是 `GET /api/reader/page?page=1`
    /// ——整页原图。一本 20 页的卷，光是翻书架就把第 1 页解了 N 次。包里带一份，导入后
    /// 封面请求直接命中缓存，连源包都不用打开。
    ///
    /// 老包里没有这个字段（`#[serde(default)]`），读端退回「用第 1 页」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    /// 生成时间（unix 秒）
    pub created_at: i64,
    /// 生成者版本，出问题时好定位
    #[serde(default)]
    pub generator: String,
}

/// 导出时读页的回调：给定 1 基页号，返回该页字节与 MIME。
///
/// 用回调而不是直接读缓存目录：页可能来自源包（未缓存）或 P2P 收到的文件，
/// 导出逻辑不该知道这些细节。
pub type PageSource<'a> = &'a mut dyn FnMut(u32) -> Result<(Vec<u8>, String), ReaderError>;

/// 把一本书写成 `moji.pack`。
///
/// `pages` 是要导出的页号（1 基，已排序、去重、且在 `1..=book.pages` 内）。
/// 返回写出的字节数。
pub fn write_pack(
    target: &Path,
    book: &Book,
    pages: &[u32],
    source: PageSource<'_>,
    created_at: i64,
) -> Result<u64, ReaderError> {
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| ReaderError::Io(format!("建目录 {} 失败：{e}", dir.display())))?;
    }
    let file = File::create(target)
        .map_err(|e| ReaderError::Io(format!("建 {} 失败：{e}", target.display())))?;
    let mut zip = zip::ZipWriter::new(BufWriter::new(file));

    // 先占位写清单：页的包内路径由页号决定，所以可以边写页边补清单，
    // 最后用同一个文件名覆盖——zip 允许重名条目，读端按最后一个取。
    // 但重名条目会让部分解压工具困惑，所以这里两趟：先收页，再一次性写。
    let mut collected: Vec<(u32, String, Vec<u8>)> = Vec::with_capacity(pages.len());
    let mut manifest = Manifest {
        format: PACK_FORMAT,
        book: book.clone(),
        pages: BTreeMap::new(),
        cover: None,
        created_at,
        generator: format!("moji {}", env!("CARGO_PKG_VERSION")),
    };

    for &page in pages {
        let (bytes, mime) = source(page)?;
        let entry = format!("{PAGES_DIR}/{page:05}.{}", library::ext_for_mime(&mime));
        manifest.pages.insert(page, entry.clone());
        collected.push((page, entry, bytes));
    }

    // 封面复用第 1 页的字节，不额外读一次源：第 1 页通常在导出范围里
    // （`export_pack` 默认导全部已缓存页，缺页才少）。不在范围里就不写封面，
    // 读端退回「现取第 1 页」——宁可没有封面，也不要为了一张缩略图去开源包。
    if let Some((_, entry, _)) = collected.iter().find(|(page, _, _)| *page == 1) {
        manifest.cover = Some(entry.clone());
    }

    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        // 图片本身已压缩，再 deflate 只是多花 CPU；但 manifest 与零散小页仍有收益，
        // 且统一用 deflate 能让「包里有什么」不随图片格式变化。
        .large_file(false);

    let json = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| ReaderError::Storage(format!("清单序列化失败：{e}")))?;
    zip.start_file(MANIFEST, opts)
        .map_err(|e| ReaderError::Io(format!("写清单失败：{e}")))?;
    zip.write_all(&json)
        .map_err(|e| ReaderError::Io(format!("写清单失败：{e}")))?;

    for (_page, entry, bytes) in &collected {
        zip.start_file(entry.as_str(), opts)
            .map_err(|e| ReaderError::Io(format!("写 {entry} 失败：{e}")))?;
        zip.write_all(bytes)
            .map_err(|e| ReaderError::Io(format!("写 {entry} 失败：{e}")))?;
    }

    let writer = zip
        .finish()
        .map_err(|e| ReaderError::Io(format!("收尾失败：{e}")))?;
    writer
        .into_inner()
        .map_err(|e| ReaderError::Io(format!("刷盘失败：{e}")))?
        .sync_all()
        .map_err(|e| ReaderError::Io(format!("刷盘失败：{e}")))?;
    std::fs::metadata(target)
        .map(|m| m.len())
        .map_err(|e| ReaderError::Io(format!("读 {} 大小失败：{e}", target.display())))
}

/// 读一个 `moji.pack` 的清单（不解压页字节）。
pub fn read_manifest(path: &Path) -> Result<Manifest, ReaderError> {
    let file =
        File::open(path).map_err(|e| ReaderError::Io(format!("打不开 {}：{e}", path.display())))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|e| ReaderError::Io(format!("不是有效的 moji.pack：{e}")))?;
    let mut entry = zip
        .by_name(MANIFEST)
        .map_err(|_| ReaderError::Config(format!("{} 里没有 {MANIFEST}", path.display())))?;
    let mut buf = Vec::new();
    entry
        .read_to_end(&mut buf)
        .map_err(|e| ReaderError::Io(format!("读清单失败：{e}")))?;
    let manifest: Manifest = serde_json::from_slice(&buf)
        .map_err(|e| ReaderError::Config(format!("清单不是合法 JSON：{e}")))?;
    if manifest.format > PACK_FORMAT {
        return Err(ReaderError::Config(format!(
            "包格式版本 {} 比本机支持的 {PACK_FORMAT} 新，先升级 moji",
            manifest.format
        )));
    }
    Ok(manifest)
}

/// 从包里取出某一页的字节与 MIME。页不在包里就报错（不是空字节）。
pub fn read_page(path: &Path, entry_name: &str) -> Result<(Vec<u8>, &'static str), ReaderError> {
    let file =
        File::open(path).map_err(|e| ReaderError::Io(format!("打不开 {}：{e}", path.display())))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|e| ReaderError::Io(format!("不是有效的 moji.pack：{e}")))?;
    let mut entry = zip
        .by_name(entry_name)
        .map_err(|_| ReaderError::Io(format!("包里没有 {entry_name}")))?;
    let mut buf = Vec::with_capacity(entry.size() as usize);
    entry
        .read_to_end(&mut buf)
        .map_err(|e| ReaderError::Io(format!("解压 {entry_name} 失败：{e}")))?;
    Ok((buf, library::mime_of(entry_name)))
}

/// 把包里的页解到 `<home>/pages/<book>/<page>.<ext>`，返回解出的页数。
///
/// 解出来的文件走的是**和在线缓存同一套路径规则**（`library::page_cache_path`），
/// 所以导入离线包之后，`GET /api/reader/page` 不用任何特殊分支就能命中——
/// 「离线可读」在实现上就是「缓存里有这些页」。
/// 解包结果：解出的页 `(页号, 字节数)`，以及封面槽位 `(字节数, 扩展名)`（没有就是 `None`）。
pub type Extracted = (Vec<(u32, u64)>, Option<(u64, &'static str)>);

pub fn extract_to_cache(
    pack: &Path,
    manifest: &Manifest,
    home: &Path,
) -> Result<Extracted, ReaderError> {
    let file =
        File::open(pack).map_err(|e| ReaderError::Io(format!("打不开 {}：{e}", pack.display())))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|e| ReaderError::Io(format!("不是有效的 moji.pack：{e}")))?;

    let mut written: Vec<(u32, u64)> = Vec::new();
    let mut cover: Option<(u64, &str)> = None;
    // 封面先落：`page == 0` 是封面槽位（`library::page_cache_path` 接受 0 页码，
    // 目录名是 `0.jpg` 之类，不会和 1 基的真实页冲突）。写失败不算导入失败——
    // 封面没有也能用，只是书架会去解第 1 页。
    if let Some(entry) = &manifest.cover {
        if let Ok(mut src) = zip.by_name(entry) {
            let mut buf = Vec::new();
            if src.read_to_end(&mut buf).is_ok() {
                let ext = library::ext_for_mime(library::mime_of(entry));
                let target = library::page_cache_path(home, manifest.book.id.as_str(), 0, ext);
                if let Some(dir) = target.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                if std::fs::write(&target, &buf).is_ok() {
                    // 写进账本：不记的话这个文件在 LRU 眼里不存在，淘汰时也不会删，
                    // 于是磁盘上留下一份没人管、也不计入 `max_bytes` 的字节。
                    // 记成 `cover: true` 之后，`plan_evict` 会跳过它（一本书一张，
                    // 清了书架就要重解第 1 页），`offline_pages` 也不会把它数成一页。
                    cover = Some((buf.len() as u64, ext));
                }
            }
        }
    }
    for (&page, entry) in &manifest.pages {
        if page == 0 || page > manifest.book.pages {
            // 清单撒谎：页号越界就跳过，不要写到缓存里让后面的读取错位
            continue;
        }
        let mut src = zip
            .by_name(entry)
            .map_err(|_| ReaderError::Io(format!("包里缺 {entry}（清单第 {page} 页）")))?;
        let mut buf = Vec::with_capacity(src.size() as usize);
        src.read_to_end(&mut buf)
            .map_err(|e| ReaderError::Io(format!("解压 {entry} 失败：{e}")))?;
        let ext = library::ext_for_mime(library::mime_of(entry));
        let target = library::page_cache_path(home, manifest.book.id.as_str(), page, ext);
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| ReaderError::Io(format!("建缓存目录失败：{e}")))?;
        }
        std::fs::write(&target, &buf)
            .map_err(|e| ReaderError::Io(format!("写缓存 {} 失败：{e}", target.display())))?;
        written.push((page, buf.len() as u64));
    }
    Ok((written, cover))
}

/// 导出目标路径：`<dir>/<书名>.moji.pack`，文件名里的路径分隔符与冒号换成下划线。
pub fn pack_path(dir: &Path, book: &Book) -> PathBuf {
    let safe: String = book
        .title
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '\0' => '_',
            c => c,
        })
        .collect();
    let safe = safe.trim();
    let name = if safe.is_empty() {
        book.id.as_str().to_string()
    } else {
        safe.to_string()
    };
    dir.join(format!("{name}.moji.pack"))
}
