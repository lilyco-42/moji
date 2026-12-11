//! OpenAPI 3.1 契约。
//!
//! 由类型派生，不是手写文档：改了 handler 的入参/出参，`GET /openapi.json` 立刻跟着变，
//! 前端可以拿它生成强类型客户端，而不是照着 wiki 猜字段。
//!
//! 只有 `openapi` feature 才编进来——移动端的静态库不需要这份文档。

use utoipa::OpenApi;

/// 阅读器全部路由的契约。
///
/// 路径列表与 `http::router()` 一一对应；漏挂的路由在 `tests::paths_cover_router` 里会被点出来。
#[derive(OpenApi)]
#[openapi(
    info(
        title = "moji reader API",
        version = env!("CARGO_PKG_VERSION"),
        description = "本机 HTTP 接口：书架 / 进度 / 离线缓存账本 / CBZ 取页 / 离线包 / OPDS / P2P 换页。\
                       Electron 壳与 Android WebView 壳共用同一份契约。"
    ),
    tags(
        (name = "shelf", description = "书架与书元数据"),
        (name = "progress", description = "阅读进度"),
        (name = "cache", description = "离线缓存账本（LRU 记账，不碰文件）"),
        (name = "library", description = "CBZ/CBR 源文件、离线包与 OPDS 目录"),
        (name = "swap", description = "P2P 换页（WebRTC DataChannel，手动信令）")
    ),
    paths(
        crate::http::list_shelf,
        crate::http::put_book,
        crate::http::put_progress,
        crate::http::get_progress,
        crate::http::get_cache,
        crate::http::put_cache_page,
        crate::http::get_prefetch,
        crate::http::import_book,
        crate::http::import_batch,
        crate::http::get_scan,
        crate::http::delete_book,
        crate::http::rename_book,
        crate::http::list_bookmarks,
        crate::http::put_bookmark,
        crate::http::delete_bookmark,
        crate::http::get_page,
        crate::http::export_pack,
        crate::http::import_pack,
        crate::http::get_env,
        crate::http::get_opds,
        crate::http::swap_offer,
        crate::http::swap_answer,
        crate::http::swap_finish,
        crate::http::swap_want,
        crate::http::swap_state,
    ),
    components(schemas(
        crate::Book,
        crate::Kind,
        crate::Progress,
        crate::ReaderError,
        crate::http::BooksBody,
        crate::http::CacheBody,
        crate::http::PrefetchBody,
        crate::http::ProgressBody,
        crate::http::EnvBody,
        crate::http::PutBook,
        crate::http::PutProgress,
        crate::http::PutCachePage,
        crate::http::ImportBatchReq,
        crate::http::ImportOutcome,
        crate::http::ImportBatchBody,
        crate::http::ScanQuery,
        crate::http::ScanEntry,
        crate::http::ScanBody,
        crate::http::RenameBody,
        crate::Bookmark,
        crate::http::BookmarksBody,
        crate::http::PutBookmark,
        crate::http::BookQuery,
        crate::http::CacheQuery,
        crate::http::ImportReq,
        crate::http::ExportPackReq,
        crate::http::ExportPackBody,
        crate::http::ImportPackReq,
        crate::http::ImportPackBody,
        crate::http::PageQuery,
        crate::http::SwapSdp,
        crate::http::SwapWant,
        crate::http::SwapStateView,
        crate::http::SwapItem,
    ))
)]
pub struct ApiDoc;

/// 序列化后的契约 JSON（`GET /openapi.json` 直接吐它）。
pub fn json() -> String {
    ApiDoc::openapi().to_pretty_json().unwrap_or_else(|e| {
        // 序列化失败只可能是 schema 里有非法引用；退化成一条最小 JSON，前端能看出问题。
        format!("{{\"openapi\":\"3.1.0\",\"info\":{{\"title\":\"moji reader API\"}},\"error\":\"{e}\"}}")
    })
}

impl ApiDoc {
    /// 文档里声明的路径集合（测试用来和真实路由对账）。
    pub fn declared_paths() -> Vec<String> {
        let doc = ApiDoc::openapi();
        let mut paths: Vec<String> = doc.paths.paths.keys().cloned().collect();
        paths.sort();
        paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doc_is_openapi_3_1_and_covers_every_route() {
        let doc = ApiDoc::openapi();
        let json = doc.to_json().expect("契约必须能序列化");
        assert!(json.starts_with('{'), "契约必须是 JSON 对象");

        let text =
            serde_json::to_string(&serde_json::from_str::<serde_json::Value>(&json).unwrap())
                .unwrap();
        assert!(text.contains("3.1.0"), "必须是 OpenAPI 3.1：{text}");

        // 路由表里挂的每一条都得在契约里出现，否则前端生成的客户端会漏接口。
        for path in [
            "/api/reader/shelf",
            "/api/reader/progress",
            "/api/reader/progress/{book}",
            "/api/reader/cache",
            "/api/reader/prefetch",
            "/api/reader/env",
            "/api/reader/import",
            "/api/reader/import/batch",
            "/api/reader/scan",
            "/api/reader/book/{book}",
            "/api/reader/bookmarks",
            "/api/reader/bookmarks/{book}/{page}",
            "/api/reader/page",
            "/api/reader/export",
            "/api/reader/import-pack",
            "/opds",
            "/api/reader/swap/offer",
            "/api/reader/swap/answer",
            "/api/reader/swap/finish",
            "/api/reader/swap/want",
            "/api/reader/swap/state",
        ] {
            assert!(
                ApiDoc::declared_paths().iter().any(|p| p == path),
                "契约缺路由 {path}：{:?}",
                ApiDoc::declared_paths()
            );
        }
    }

    /// 仓库里的 `specs/openapi.json` 必须和代码里派生出来的完全一致。
    ///
    /// 前端类型是从快照生成的；快照过期 = 前端拿到过期字段。这条测试让「忘了重新导出」
    /// 在 CI 里直接红掉，而不是等到联调才发现。
    #[test]
    fn committed_spec_is_up_to_date() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/openapi.json");
        let Ok(on_disk) = std::fs::read_to_string(&path) else {
            panic!("缺 {}：跑 `cargo run -p moji-reader-core --features openapi --example dump_openapi > specs/openapi.json`", path.display());
        };
        let fresh: serde_json::Value = serde_json::from_str(&json()).expect("当前契约是合法 JSON");
        let old: serde_json::Value = serde_json::from_str(&on_disk).expect("快照是合法 JSON");
        assert_eq!(old, fresh, "specs/openapi.json 过期了，重新导出一次");
    }

    #[test]
    fn schemas_are_registered() {
        let doc = ApiDoc::openapi();
        let names: Vec<String> = doc
            .components
            .as_ref()
            .map(|c| c.schemas.keys().cloned().collect())
            .unwrap_or_default();
        for want in [
            "Book",
            "BooksBody",
            "CacheBody",
            "ProgressBody",
            "SwapStateView",
        ] {
            assert!(
                names.iter().any(|n| n.ends_with(want)),
                "缺 schema {want}：{names:?}"
            );
        }
    }
}
