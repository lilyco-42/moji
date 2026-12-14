/**
 * 阅读器 API 客户端：`/api/reader/*`。
 *
 * 这一层只做「把 HTTP 变成类型」的事，不缓存任何状态——书架与进度的真相在 SQLite，
 * 前端多留一份副本只会制造两处不一致。写操作同样沿用 `X-Kuake-Token`（见 lib/api.ts），
 * 后端进程重启换令牌后由 `withReaderToken` 自动补一次握手。
 */
import { boot, getToken } from "@/lib/api";
import type { components } from "./reader-api.types";

/**
 * 全部字段类型来自 `reader-api.types.ts`——那是 `specs/openapi.json` 的产物，
 * 而 `specs/openapi.json` 由 Rust 侧的类型派生（`cargo run -p moji-reader-core
 * --features openapi --example dump_openapi`）。改后端不用改这里，跑一次
 * `bun run api:types` 就同步了。
 */
type Schemas = components["schemas"];

export type Kind = Schemas["Kind"];
export type Book = Schemas["Book"];
export type Progress = Schemas["Progress"];
export type ShelfBody = Schemas["BooksBody"];
export type CacheBody = Schemas["CacheBody"];
export type ProgressBody = Schemas["ProgressBody"];
export type EnvBody = Schemas["EnvBody"];
export type SwapStateView = Schemas["SwapStateView"];
export type SwapSdpIn = Schemas["SwapSdp"];
export type Bookmark = Schemas["Bookmark"];
export type ScanEntry = Schemas["ScanEntry"];
export type ScanBody = Schemas["ScanBody"];
export type ImportOutcome = Schemas["ImportOutcome"];
export type ExportPackBody = Schemas["ExportPackBody"];
export type ImportPackBody = Schemas["ImportPackBody"];

export async function readerFetch(path: string, init?: RequestInit): Promise<Response> {
  const send = () =>
    fetch(path, {
      ...init,
      cache: "no-store",
      headers: {
        "Content-Type": "application/json",
        "X-Kuake-Token": getToken(),
        ...(init?.headers ?? {}),
      },
    });
  let res = await send();
  if (res.status === 401) {
    await boot();
    res = await send();
  }
  return res;
}

async function jsonOrThrow<T>(res: Response): Promise<T> {
  if (!res.ok) {
    const text = await res.text();
    throw new Error(text.trim() || `HTTP ${res.status}`);
  }
  return (await res.json()) as T;
}

/** 书架 + 全部进度（一次拿全，前端按 id 关联） */
/** 运行环境：平台 + 库目录 + 导入路径示例（界面别再用写死的桌面路径） */
export async function fetchEnv(): Promise<EnvBody> {
  return jsonOrThrow<EnvBody>(await readerFetch("/api/reader/env"));
}

export async function fetchShelf(): Promise<ShelfBody> {
  return jsonOrThrow<ShelfBody>(await readerFetch("/api/reader/shelf"));
}

/** 登记一本书（幂等：同 id 覆盖标题/页数） */
export async function addBook(book: Book): Promise<void> {
  const res = await readerFetch("/api/reader/shelf", {
    method: "POST",
    body: JSON.stringify(book),
  });
  if (!res.ok) await jsonOrThrow(res);
}

/** 落一次进度 */
export async function saveProgress(book: string, page: number): Promise<void> {
  const res = await readerFetch("/api/reader/progress", {
    method: "POST",
    body: JSON.stringify({ book, page }),
  });
  if (!res.ok) await jsonOrThrow(res);
}

/** 单本进度（书架外直达阅读时用） */
export async function fetchProgress(book: string): Promise<{ book: string; page: number }> {
  return jsonOrThrow(await readerFetch(`/api/reader/progress/${encodeURIComponent(book)}`));
}

/**
 * 缓存账本。带 `book` 看单本（缓存了几页 / 是否整本可离线），
 * 不带则是全库聚合（书架页顶部的额度条）。
 */
export async function fetchCache(book?: string): Promise<CacheBody> {
  const q = book ? `?book=${encodeURIComponent(book)}` : "";
  return jsonOrThrow<CacheBody>(await readerFetch(`/api/reader/cache${q}`));
}

/** 预取计划：从进度页起的下 N 页（不含已缓存页） */
export async function fetchPrefetch(book: string, page = 0): Promise<number[]> {
  const q = page > 0 ? `&page=${page}` : "";
  const body = await jsonOrThrow<{ pages: number[] }>(
    await readerFetch(`/api/reader/prefetch?book=${encodeURIComponent(book)}${q}`),
  );
  return body.pages;
}

/** 导入本机 CBZ：后端扫页数、记住源路径，返回登记后的书。 */
export async function importCbz(path: string): Promise<Book> {
  return jsonOrThrow<Book>(
    await readerFetch("/api/reader/import", {
      method: "POST",
      body: JSON.stringify({ path }),
    }),
  );
}

/** 扫目录：列出现在就能导入的 CBZ（已数过页数，不会点进去才发现是坏包）。 */
export async function scanDir(dir: string, depth?: number): Promise<ScanBody> {
  const q = new URLSearchParams({ dir });
  if (depth != null) q.set("depth", String(depth));
  return jsonOrThrow<ScanBody>(await readerFetch(`/api/reader/scan?${q.toString()}`));
}

/**
 * 批量导入：逐条回执。
 *
 * 一本坏包不该让其余的白导，所以这里不抛异常——把 `results` 原样交给调用方，
 * 由它按 path 对回列表并统计成功/失败。
 */
export async function importBatch(paths: string[]): Promise<ImportOutcome[]> {
  const body = await jsonOrThrow<{ results: ImportOutcome[] }>(
    await readerFetch("/api/reader/import/batch", {
      method: "POST",
      body: JSON.stringify({ paths }),
    }),
  );
  return body.results;
}

/**
 * 导出离线包（`moji.pack`）：一个文件就是整本书。
 *
 * `pages` 不给就是全书；给了就只导这些页（后端会排序去重，越界直接报错而不是悄悄少导）。
 */
export async function exportPack(
  book: string,
  opts: { dir?: string; pages?: number[] } = {},
): Promise<ExportPackBody> {
  const payload: { book: string; dir?: string; pages?: number[] } = { book };
  if (opts.dir) payload.dir = opts.dir;
  if (opts.pages) payload.pages = opts.pages;
  return jsonOrThrow<ExportPackBody>(
    await readerFetch("/api/reader/export", {
      method: "POST",
      body: JSON.stringify(payload),
    }),
  );
}

/**
 * 导入离线包：书进书架，页直接进缓存——导完就能离线翻，不需要源 CBZ。
 *
 * `pages` 与 `declared` 不等说明包不完整（清单里有些页在包里找不到）。
 */
export async function importPack(path: string): Promise<ImportPackBody> {
  return jsonOrThrow<ImportPackBody>(
    await readerFetch("/api/reader/import-pack", {
      method: "POST",
      body: JSON.stringify({ path }),
    }),
  );
}

/** 某本书的书签（按页升序，后端已排好）。 */
export async function fetchBookmarks(book: string): Promise<Bookmark[]> {
  const body = await jsonOrThrow<{ bookmarks: Bookmark[] }>(
    await readerFetch(`/api/reader/bookmarks?book=${encodeURIComponent(book)}`),
  );
  return body.bookmarks;
}

/** 标一页（同一页重复标就是改备注，不会多出一条）。 */
export async function addBookmark(book: string, page: number, note = ""): Promise<Bookmark> {
  return jsonOrThrow<Bookmark>(
    await readerFetch("/api/reader/bookmarks", {
      method: "POST",
      body: JSON.stringify({ book, page, note }),
    }),
  );
}

/** 去掉一页的书签。 */
export async function removeBookmark(book: string, page: number): Promise<void> {
  const res = await readerFetch(
    `/api/reader/bookmarks/${encodeURIComponent(book)}/${page}`,
    { method: "DELETE" },
  );
  if (!res.ok) {
    const text = await res.text();
    throw new Error(text.trim() || `HTTP ${res.status}`);
  }
}

/**
 * 改书名（id 不动）。
 *
 * 系列分组按书名推导，所以改名会把这本书挪到别的系列——这正是「卷号写错了想修」时需要的。
 */
export async function renameBook(book: string, title: string): Promise<Book> {
  return jsonOrThrow<Book>(
    await readerFetch(`/api/reader/book/${encodeURIComponent(book)}`, {
      method: "PATCH",
      body: JSON.stringify({ title }),
    }),
  );
}

/** 从书架删一本书（后端会连进度与缓存一起清，源文件不动）。 */
export async function removeBook(book: string): Promise<void> {
  const res = await readerFetch(`/api/reader/book/${encodeURIComponent(book)}`, {
    method: "DELETE",
  });
  // 204 没有 body，不能走 jsonOrThrow
  if (!res.ok) {
    const text = await res.text();
    throw new Error(text.trim() || `HTTP ${res.status}`);
  }
}

/**
 * 真页图像的 URL。
 *
 * 用 `<img src>` 而不是 fetch+blob：浏览器自带 jpeg/png/webp 解码与渐进渲染，
 * 走 blob 只是把同一份工作搬到 JS 里再做一遍。GET 不需要令牌（只读）。
 */
export function pageUrl(book: string, page: number): string {
  return `/api/reader/page?book=${encodeURIComponent(book)}&page=${page}`;
}

/**
 * 登记一页已落盘。返回「应该删掉的页」，由平台层去删文件。
 *
 * 当前还没有真实页图像（P4 CBZ 才接），调用方传的是占位字节数——
 * 账本本身是真的，额度与淘汰也按真实逻辑跑。
 */
export async function putCachePage(book: string, page: number, bytes: number): Promise<string[]> {
  return jsonOrThrow<string[]>(
    await readerFetch("/api/reader/cache", {
      method: "POST",
      body: JSON.stringify({ book, page, bytes }),
    }),
  );
}

/** P2P 会话状态（后端每次被轮询都会驱动一次 socket）。字段同样来自契约。 */
export type SwapState = SwapStateView;

/** 生成邀请（offer 文本），交给对端。 */
export async function swapOffer(): Promise<string> {
  const r = await jsonOrThrow<SwapSdpIn>(
    await readerFetch("/api/reader/swap/offer", { method: "POST" }),
  );
  return r.sdp;
}

/** 接受邀请：吃对端的 offer，回一段 answer 文本。 */
export async function swapAnswer(offer: string): Promise<string> {
  const r = await jsonOrThrow<SwapSdpIn>(
    await readerFetch("/api/reader/swap/answer", {
      method: "POST",
      body: JSON.stringify({ sdp: offer }),
    }),
  );
  return r.sdp;
}

/** 发起方吃完 answer，握手完成。 */
export async function swapFinish(answer: string): Promise<void> {
  await jsonOrThrow(
    await readerFetch("/api/reader/swap/finish", {
      method: "POST",
      body: JSON.stringify({ sdp: answer }),
    }),
  );
}

/** 向对端要一页。 */
export async function swapWant(book: string, page: number): Promise<boolean> {
  const r = await jsonOrThrow<{ sent: boolean }>(
    await readerFetch("/api/reader/swap/want", {
      method: "POST",
      body: JSON.stringify({ book, page }),
    }),
  );
  return r.sent;
}

export async function fetchSwapState(): Promise<SwapState> {
  return jsonOrThrow<SwapState>(await readerFetch("/api/reader/swap/state"));
}
