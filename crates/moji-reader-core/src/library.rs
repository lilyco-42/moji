//! CBZ 书架源：把 zip 容器里的图片序列当成页。
//!
//! 只做三件事——列页、取页字节、按文件名自然序排。**不做解码**：这里是阅读器的
//! 数据层，解码交给前端 `<img>`（浏览器自带 jpeg/png/webp），后端只负责把字节
//! 原样递过去。这样三端（Electron / Android WebView / 命令行）共用一份逻辑。
//!
//! 目录结构不重要：`Comic/ch01/001.jpg` 与 `001.jpg` 一视同仁，按**文件名**排，
//! 因为多数打包工具把顺序写在文件名里，而不是 zip 的条目顺序里（条目顺序常被打乱）。

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use crate::ReaderError;

/// 一页在容器里的位置。`index` 是自然序排序后的序号（0 基），HTTP 层用 1 基页码。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PageRef {
    pub name: String,
    pub index: u32,
    pub size: u64,
}

/// 认得的图片扩展名。CBZ 里混进 `.nfo` / `.txt` 很常见，别把它们算成页。
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "avif", "bmp"];

/// 扩展名 → MIME。命中不了就 `application/octet-stream`，让浏览器自己猜。
pub fn mime_of(name: &str) -> &'static str {
    match ext_of(name).as_deref() {
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("avif") => "image/avif",
        Some("bmp") => "image/bmp",
        _ => "application/octet-stream",
    }
}

fn ext_of(name: &str) -> Option<String> {
    Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
}

fn is_image(name: &str) -> bool {
    ext_of(name)
        .map(|e| IMAGE_EXTS.contains(&e.as_str()))
        .unwrap_or(false)
}

/// 文件名自然序：`2.jpg` 要排在 `10.jpg` 前面。
///
/// 逐字符比较，遇到连续数字就整体按数值比；数字串长度不同也能正确排序
/// （`007` 与 `7` 视为相等，此时退回按原文比，保证顺序稳定）。
/// 由 MIME 反查缓存文件扩展名（P2P 收到的页要落成同名文件）。
pub fn ext_of_mime(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/avif" => "avif",
        "image/bmp" => "bmp",
        _ => "png",
    }
}

pub fn natural_key(name: &str) -> (Vec<(u8, u64, String)>, String) {
    let lower = name.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut parts: Vec<(u8, u64, String)> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let digits = &lower[start..i];
            // 超长数字串按 u64 饱和，避免溢出后排序乱掉
            let value = digits.parse::<u64>().unwrap_or(u64::MAX);
            parts.push((0, value, digits.to_string()));
        } else {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_digit() {
                i += 1;
            }
            parts.push((1, 0, lower[start..i].to_string()));
        }
    }
    (parts, name.to_string())
}

/// 打开一个 zip，列出所有图片页（自然序）。
pub fn scan(path: &Path) -> Result<Vec<PageRef>, ReaderError> {
    let file =
        File::open(path).map_err(|e| ReaderError::Io(format!("打不开 {}：{e}", path.display())))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|e| ReaderError::Io(format!("不是有效的 zip：{e}")))?;

    let mut names = Vec::new();
    for i in 0..zip.len() {
        let entry = zip
            .by_index_raw(i)
            .map_err(|e| ReaderError::Io(format!("读条目失败：{e}")))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        if is_image(&name) {
            names.push((name, entry.size()));
        }
    }

    let mut refs: Vec<PageRef> = names
        .into_iter()
        .map(|(name, size)| PageRef {
            name,
            index: 0,
            size,
        })
        .collect();
    refs.sort_by_key(|p| natural_key(&p.name));
    for (i, p) in refs.iter_mut().enumerate() {
        p.index = i as u32;
    }

    if refs.is_empty() {
        return Err(ReaderError::Config(format!(
            "{} 里没有图片页（只认 jpg/jpeg/png/webp/gif/avif/bmp）",
            path.display()
        )));
    }
    Ok(refs)
}

/// 取第 `index`（0 基、自然序）页的字节与 MIME。
pub fn read_page(path: &Path, index: u32) -> Result<(Vec<u8>, &'static str), ReaderError> {
    let pages = scan(path)?;
    let page = pages
        .iter()
        .find(|p| p.index == index)
        .ok_or_else(|| ReaderError::Range(format!("页 {index} 不存在（共 {} 页）", pages.len())))?;

    let file =
        File::open(path).map_err(|e| ReaderError::Io(format!("打不开 {}：{e}", path.display())))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|e| ReaderError::Io(format!("不是有效的 zip：{e}")))?;
    let mut entry = zip
        .by_name(&page.name)
        .map_err(|e| ReaderError::Io(format!("读 {} 失败：{e}", page.name)))?;
    let mut buf = Vec::with_capacity(entry.size() as usize);
    entry
        .read_to_end(&mut buf)
        .map_err(|e| ReaderError::Io(format!("解压 {} 失败：{e}", page.name)))?;
    Ok((buf, mime_of(&page.name)))
}

/// 由文件名推书的 id 与标题。
///
/// **id 必须 ASCII**：`kuake_protocol::Id` 只收 `[A-Za-z0-9_-]`，而书名几乎总是中文。
/// 所以 id 走「ASCII 化 + 兜底哈希」——`海贼王 第01卷` 得到 `book-<8hex>`，
/// 标题保持原文给界面显示。哈希只取决于文件名，同一本书重复导入 id 不变。
pub fn book_id_from_path(path: &Path) -> (String, String) {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "untitled".to_string());
    // 只要文件名里出现非 ASCII（中文书名基本都是），就整体走哈希兜底。
    // 否则 `海贼王 第01卷` 与 `进击的巨人 第01卷` 都会被 ASCII 化成 `01`，两本书撞成一个 id。
    let slug: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let id = if stem.is_ascii() && !slug.is_empty() {
        slug
    } else {
        format!("book-{:08x}", fnv1a(stem.as_bytes()) as u32)
    };
    (id, stem)
}

/// 扫描目录时找到的一个可导入文件。
///
/// `pages` 是**真打开过一次**数出来的页数：只读目录项的话，用户点「导入」才发现
/// 不是 zip / 没有图片，体验很差。代价是每个条目多一次 zip 目录读取（不解压图片）。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct FoundFile {
    /// 绝对路径
    pub path: String,
    /// 文件名去掉扩展名（导入后就是书名）
    pub title: String,
    /// 容器字节数
    pub bytes: u64,
    /// 页数（已经过自然序整理）
    pub pages: u32,
    /// 预估 id —— 与 `book_id_from_path` 一致，前端可以据此判断「已在书架」
    pub book: String,
}

/// 默认扫描深度（含起始目录）。
pub const SCAN_DEFAULT_DEPTH: u32 = 4;
/// 默认最多返回多少个文件：一次扫几万个条目会卡住界面，也让用户失去意义。
pub const SCAN_DEFAULT_LIMIT: usize = 500;

fn is_archive(path: &Path) -> bool {
    matches!(
        ext_of(&path.to_string_lossy()).as_deref(),
        Some("cbz") | Some("zip")
    )
}

/// 递归扫一个目录，列出**现在就能导入**的漫画包（按书名自然序）。
///
/// 跳过：隐藏目录（`.` 开头）、macOS 的 `__MACOSX`、以及打不开/没有图片的 zip。
/// 只认 `.cbz`/`.zip` —— `.cbr` 需要 RAR 解码，现在没有，列出来只会让用户点一次失望。
pub fn scan_dir(dir: &Path, depth: u32, limit: usize) -> Result<Vec<FoundFile>, ReaderError> {
    if !dir.is_dir() {
        return Err(ReaderError::Config(format!("不是目录：{}", dir.display())));
    }
    let limit = limit.max(1);
    let mut out: Vec<FoundFile> = Vec::new();
    let mut queue: std::collections::VecDeque<(PathBuf, u32)> = std::collections::VecDeque::new();
    queue.push_back((dir.to_path_buf(), 0));

    while let Some((cur, level)) = queue.pop_front() {
        if out.len() >= limit {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&cur) else {
            continue;
        };
        let mut children: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "__MACOSX" {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                if level < depth {
                    children.push(path);
                }
                continue;
            }
            if !meta.is_file() || !is_archive(&path) {
                continue;
            }
            // 打不开的数不出页数：直接跳过，别把半成品塞进列表
            let Ok(pages) = scan(&path) else {
                continue;
            };
            let (book, title) = book_id_from_path(&path);
            out.push(FoundFile {
                path: path.to_string_lossy().to_string(),
                title,
                bytes: meta.len(),
                pages: pages.len() as u32,
                book,
            });
            if out.len() >= limit {
                break;
            }
        }
        // 目录顺序由文件系统决定，排一下才能让「扫两次结果一样」
        children.sort();
        for child in children {
            queue.push_back((child, level + 1));
        }
    }

    out.sort_by_key(|f| natural_key(&f.title));
    Ok(out)
}

/// FNV-1a 64：够稳、够短，不引第三方哈希库。
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    hash
}

/// 页缓存的落盘路径：`<home>/pages/<book>/<page>.<ext>`。
///
/// 用页码而不是原始文件名：同一本书换包（重打包后条目名变了）也能继续命中缓存。
pub fn page_cache_path(home: &Path, book: &str, page: u32, ext: &str) -> PathBuf {
    home.join("pages")
        .join(sanitize(book))
        .join(format!("{page:06}.{ext}"))
}

fn sanitize(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use kuake_protocol::Id;

    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn tmp_dir(tag: &str) -> PathBuf {
        let base = std::env::var("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp"));
        let dir = base.join(format!("cbz-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    /// 造一个 CBZ：故意乱序写入，验证排序看的是文件名而不是条目顺序。
    fn make_cbz(dir: &Path, entries: &[(&str, &[u8])]) -> PathBuf {
        make_cbz_named(dir, "test.cbz", entries)
    }

    fn make_cbz_named(dir: &Path, name: &str, entries: &[(&str, &[u8])]) -> PathBuf {
        std::fs::create_dir_all(dir).expect("mkdir");
        let path = dir.join(name);
        let file = File::create(&path).expect("create");
        let mut zw = zip::ZipWriter::new(file);
        for (name, data) in entries {
            zw.start_file(*name, SimpleFileOptions::default())
                .expect("start_file");
            zw.write_all(data).expect("write");
        }
        zw.finish().expect("finish");
        path
    }

    #[test]
    fn natural_order_puts_page_2_before_page_10() {
        let a = natural_key("10.jpg");
        let b = natural_key("2.jpg");
        assert!(b < a, "2 应排在 10 前");
    }

    #[test]
    fn scan_sorts_pages_naturally_and_skips_non_images() {
        let dir = tmp_dir("scan");
        let cbz = make_cbz(
            &dir,
            &[
                ("10.jpg", b"ten"),
                ("2.jpg", b"two"),
                ("readme.txt", b"ignore me"),
                ("1.png", b"one"),
            ],
        );
        let pages = scan(&cbz).expect("scan");
        let names: Vec<&str> = pages.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["1.png", "2.jpg", "10.jpg"]);
        assert_eq!(pages[0].index, 0);
        assert_eq!(pages[2].index, 2);
    }

    #[test]
    fn read_page_returns_bytes_and_mime() {
        let dir = tmp_dir("read");
        let cbz = make_cbz(&dir, &[("001.jpg", b"JPEGDATA"), ("002.png", b"PNGDATA")]);
        let (bytes, mime) = read_page(&cbz, 1).expect("page 1");
        assert_eq!(bytes, b"PNGDATA");
        assert_eq!(mime, "image/png");
        assert!(read_page(&cbz, 9).is_err());
    }

    #[test]
    fn empty_cbz_is_rejected_with_a_useful_message() {
        let dir = tmp_dir("empty");
        let cbz = make_cbz(&dir, &[("notes.txt", b"nothing to read")]);
        let err = scan(&cbz).expect_err("应为错误").to_string();
        assert!(err.contains("没有图片页"), "{err}");
    }

    #[test]
    fn book_id_is_ascii_while_title_stays_original() {
        // Id 只收 ASCII，中文书名必须兜底成 book-<hash>，标题保持原文
        let (id, title) = book_id_from_path(Path::new("/x/海贼王 第01卷.cbz"));
        assert_eq!(title, "海贼王 第01卷");
        assert!(id.starts_with("book-"), "{id}");
        assert_eq!(id.len(), 13, "book- + 8 位十六进制：{id}");
        // 稳定：同一文件名两次调用结果一致（重复导入不会造出新书）
        assert_eq!(book_id_from_path(Path::new("/y/海贼王 第01卷.cbz")).0, id);
        // 不同中文书名不能撞 id：只差卷号的两本也必须分开
        let (other, _) = book_id_from_path(Path::new("/x/进击的巨人 第01卷.cbz"));
        assert_ne!(other, id, "中文书名必须整体哈希，不能只留数字部分");
        // 英文文件名直接当 id
        let (en, en_title) = book_id_from_path(Path::new("/x/One Piece Vol 1.cbz"));
        assert_eq!(en, "one-piece-vol-1");
        assert_eq!(en_title, "One Piece Vol 1");
        assert!(Id::new(&id).is_ok(), "兜底 id 必须能过 Id 校验");
    }

    #[test]
    fn scan_dir_finds_archives_recursively_and_skips_junk() {
        let root = tmp_dir("scan-dir");
        let sub = root.join("sub");
        let deep = sub.join("deep");
        let hidden = root.join(".git");
        make_cbz_named(&root, "01 海贼王.cbz", &[("1.jpg", b"a")]);
        make_cbz_named(
            &sub,
            "02 进击的巨人.cbz",
            &[("1.jpg", b"b"), ("2.jpg", b"c")],
        );
        make_cbz_named(&deep, "03 灌篮高手.zip", &[("1.png", b"d")]);
        // 这些都不该出现在结果里
        make_cbz_named(&hidden, "99 隐藏.cbz", &[("1.jpg", b"e")]);
        std::fs::write(root.join("readme.txt"), b"not a comic").expect("write");
        std::fs::write(sub.join("broken.cbz"), b"PK not really").expect("write");

        let found = scan_dir(&root, 4, 100).expect("scan_dir");
        let titles: Vec<&str> = found.iter().map(|f| f.title.as_str()).collect();
        assert_eq!(titles, vec!["01 海贼王", "02 进击的巨人", "03 灌篮高手"]);
        assert_eq!(found[1].pages, 2);
        assert!(found[1].bytes > 0);
        assert!(found[0].book.starts_with("book-"), "中文书名走哈希 id");
        // 结果可复现：扫两次拿到一样的顺序
        let again = scan_dir(&root, 4, 100).expect("scan_dir twice");
        assert_eq!(found, again);
    }

    #[test]
    fn scan_dir_respects_depth_and_limit() {
        let root = tmp_dir("scan-depth");
        make_cbz_named(&root, "top.cbz", &[("1.jpg", b"a")]);
        make_cbz_named(&root.join("l1"), "mid.cbz", &[("1.jpg", b"b")]);
        make_cbz_named(&root.join("l1/l2"), "deep.cbz", &[("1.jpg", b"c")]);

        // depth = 0：只看起始目录
        let shallow = scan_dir(&root, 0, 100).expect("depth 0");
        assert_eq!(shallow.len(), 1);
        assert_eq!(shallow[0].title, "top");

        // depth = 1：起始目录 + 一层子目录
        let one = scan_dir(&root, 1, 100).expect("depth 1");
        assert_eq!(one.len(), 2);

        // limit 生效
        let limited = scan_dir(&root, 8, 1).expect("limit");
        assert_eq!(limited.len(), 1);
    }

    #[test]
    fn scan_dir_rejects_non_directory() {
        let root = tmp_dir("scan-notdir");
        let file = make_cbz(&root, &[("1.jpg", b"a")]);
        let err = scan_dir(&file, 4, 10).expect_err("文件不是目录");
        assert!(err.to_string().contains("不是目录"), "{err}");
    }

    #[test]
    fn cache_path_is_book_scoped_and_zero_padded() {
        let p = page_cache_path(Path::new("/home/u/moji"), "onepiece", 42, "jpg");
        assert_eq!(p, Path::new("/home/u/moji/pages/onepiece/000042.jpg"));
    }
}
