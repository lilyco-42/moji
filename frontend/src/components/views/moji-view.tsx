import editions from "@/lib/editions.json";
import { Home, type Tab } from "./home";
import { PageTools, MarkedPage, type Notes } from "./page-tools";
import { readerFetch } from "@/lib/moji";
import { Inbox } from "./inbox";
import * as React from "react";
import { MojiSwap } from "@/components/views/moji-swap";
import {
  ArrowLeft,
  ArrowRight,
  BookOpen,
  Bookmark as BookmarkIcon,
  BookmarkX,
  CloudDownload,
  Columns2,
  Download,
  Expand,
  FlipHorizontal2,
  FolderSearch,
  Layers,
  Pencil,
  Rows3,
  HardDriveDownload,
  HardDriveUpload,
  Plus,
  RefreshCw,
  Search,
  Trash2,
  WifiOff,
} from "lucide-react";
import { toast } from "sonner";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Separator } from "@/components/ui/separator";
import { Skeleton } from "@/components/ui/skeleton";
import { useI18n } from "@/lib/i18n";
import {
  addBook,
  addBookmark,
  fetchBookmarks,
  fetchCache,
  fetchPrefetch,
  fetchEnv,
  fetchShelf,
  importBatch,
  exportPack,
  importPack,
  importCbz,
  renameBook,
  pageUrl,
  removeBook,
  removeBookmark,
  saveProgress,
  scanDir,
  type Book,
  type Bookmark,
  type CacheBody,
  type EnvBody,
  type ScanEntry,
  type ShelfBody,
} from "@/lib/moji";
import {
  hitZone,
  keyToTurn,
  modeOf,
  nextPage,
  pageAtCenter,
  prevPage,
  spreadOf,
  type Dir,
  type Mode,
} from "@/lib/reader-nav";
import { groupSeries } from "@/lib/series";
import { arrangeBooks, type SortMode } from "@/lib/shelf-sort";
import { cn } from "@/lib/utils";

/** 每本书的显示偏好（双页/方向/适应方式/阅读模式），放 localStorage：换会话不用重设。 */
interface ViewPrefs {
  double: boolean;
  dir: Dir;
  fitWidth: boolean;
  /** 整页翻，还是条漫那样上下滚 */
  mode: Mode;
}

function readView(book: string): ViewPrefs {
  const fallback: ViewPrefs = {
    double: false,
    dir: "ltr",
    fitWidth: false,
    mode: "paged",
  };
  try {
    const raw = window.localStorage.getItem(`moji.view.${book}`);
    if (!raw) return fallback;
    const v = JSON.parse(raw) as Partial<ViewPrefs>;
    return {
      double: Boolean(v.double),
      dir: v.dir === "rtl" ? "rtl" : "ltr",
      fitWidth: Boolean(v.fitWidth),
      mode: modeOf(v.mode),
    };
  } catch {
    // 隐私模式/禁存储：读不到就当默认，别让阅读器打不开
    return fallback;
  }
}

function writeView(book: string, prefs: ViewPrefs): void {
  try {
    window.localStorage.setItem(`moji.view.${book}`, JSON.stringify(prefs));
  } catch {
    // 同上：存不下不影响当前会话
  }
}

/** 预取的页数：6 页是「一屏翻两下」的量，再多对首屏延迟没帮助 */
const PREFETCH_PAGES = 6;

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

export function MojiView() {
  const { t, lang } = useI18n();
  const [shelf, setShelf] = React.useState<ShelfBody | null>(null);
  // 顶部额度条用全局账本，卡片上的「缓存 N / M 页」必须按本取——两者粒度不同，不能共用一份。
  const [cache, setCache] = React.useState<CacheBody | null>(null);
  const [perBook, setPerBook] = React.useState<Record<string, CacheBody>>({});
  const [loading, setLoading] = React.useState(true);
  const [error, setError] = React.useState<string | null>(null);
  const [openId, setOpenId] = React.useState<string | null>(null);
  /** 打开时直接落到的页（点书签跳转）；null = 接着上次读的进度 */
  const [openAtPage, setOpenAtPage] = React.useState<number | null>(null);
  const [tab, setTab] = React.useState<Tab>("home");
  const [query, setQuery] = React.useState("");
  const [sort, setSort] = React.useState<SortMode>("recent");
  const [grouped, setGrouped] = React.useState(() => {
    try {
      return window.localStorage.getItem("moji.groupSeries") === "1";
    } catch {
      return false;
    }
  });
  React.useEffect(() => {
    try {
      window.localStorage.setItem("moji.groupSeries", grouped ? "1" : "0");
    } catch {
      // 存不下不影响本次会话
    }
  }, [grouped]);

  const reload = React.useCallback(async () => {
    setLoading(true);
    try {
      const [s, c] = await Promise.all([fetchShelf(), fetchCache()]);
      setShelf(s);
      setCache(c);
      const books = await Promise.all(
        s.books.map(async (b) => [b.id, await fetchCache(b.id)] as const),
      );
      setPerBook(Object.fromEntries(books));
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  React.useEffect(() => {
    void reload();
  }, [reload]);

  const progressOf = React.useCallback(
    (id: string) => shelf?.progress.find((p) => p.book === id)?.page ?? 0,
    [shelf],
  );

  /** 每本书的书签页码（升序）：书架卡片显示条数，点一下直接跳过去。 */
  const bookmarksOf = React.useMemo(() => {
    const map = new Map<string, number[]>();
    for (const bm of shelf?.bookmarks ?? []) {
      const list = map.get(bm.book);
      if (list) list.push(bm.page);
      else map.set(bm.book, [bm.page]);
    }
    for (const list of map.values()) list.sort((a, b) => a - b);
    return map;
  }, [shelf]);

  /** 打开某本书并直接落到某一页（书签跳转用）。 */
  const openAt = React.useCallback((id: string, page: number) => {
    setOpenAtPage(page);
    setOpenId(id);
  }, []);

  const open = shelf?.books.find((b) => b.id === openId) ?? null;

  /** 过滤 + 排序在 lib 里（能单测）：最近阅读 / 书名 / 页数。 */
  const visible = React.useMemo(
    () =>
      arrangeBooks(shelf?.books ?? [], {
        query,
        sort,
        progress: shelf?.progress,
      }),
    [shelf, query, sort],
  );

  /** 改名：卷号写错时不用删了重导（重导会丢进度） */
  const renameWithPrompt = React.useCallback(
    async (book: Book) => {
      const next = window.prompt(
        t("moji.renamePrompt", { title: book.title }),
        book.title,
      );
      if (next == null) return;
      const title = next.trim();
      if (!title || title === book.title) return;
      try {
        await renameBook(book.id, title);
        toast.success(t("moji.renamed", { title }));
        void reload();
      } catch (err) {
        toast.error(
          t("moji.err", {
            msg: err instanceof Error ? err.message : String(err),
          }),
        );
      }
    },
    [reload, t],
  );

  /** 删书：确认 → 删 → 刷额度（分组与平铺共用一份逻辑） */
  const removeBookWithConfirm = React.useCallback(
    async (book: Book) => {
      if (!window.confirm(t("moji.deleteConfirm", { title: book.title })))
        return;
      try {
        await removeBook(book.id);
        toast.success(t("moji.deleted", { title: book.title }));
        void reload();
      } catch (err) {
        toast.error(
          t("moji.err", {
            msg: err instanceof Error ? err.message : String(err),
          }),
        );
      }
    },
    [reload, t],
  );

  /**
   * 导出离线包：一个文件就是整本书。
   *
   * 有页既没缓存、源文件也不在了的时候，后端会报错——这里把它当失败提示，
   * 而不是「导出成功但缺页」，缺页的包发出去只会让对面以为文件坏了。
   */
  const exportPackFor = React.useCallback(
    async (book: Book) => {
      try {
        const res = await exportPack(book.id);
        toast.success(
          t("moji.exported", {
            pages: res.pages,
            bytes: formatBytes(res.bytes),
          }),
        );
        if (res.pages < res.book_pages) {
          toast.message(
            t("moji.exportPartial", {
              pages: res.pages,
              total: res.book_pages,
            }),
          );
        }
        // 路径要让用户看得见：导出到哪儿、文件名是什么，只能靠这条
        window.alert(res.path);
      } catch (err) {
        toast.error(
          t("moji.err", {
            msg: err instanceof Error ? err.message : String(err),
          }),
        );
      }
    },
    [t],
  );

  /** 导入离线包：书进书架、页进缓存，导完就能离线翻。 */
  const importPackWithPrompt = React.useCallback(async () => {
    const path = window.prompt(t("moji.importPackPrompt"));
    if (!path || !path.trim()) return;
    try {
      const res = await importPack(path.trim());
      toast.success(
        t("moji.importedOffline", { title: res.book.title, pages: res.pages }),
      );
      if (res.pages !== res.declared) {
        toast.message(
          t("moji.importedShort", { pages: res.pages, declared: res.declared }),
        );
      }
      void reload();
    } catch (err) {
      toast.error(
        t("moji.err", {
          msg: err instanceof Error ? err.message : String(err),
        }),
      );
    }
  }, [reload, t]);

  /** 系列分组：组内按卷号，组间按最近在读；搜索/排序先作用于单本再分组。 */
  const groups = React.useMemo(
    () => groupSeries(visible, shelf?.progress ?? []),
    [visible, shelf?.progress],
  );
  const multiCount = groups.filter((g) => g.multi).length;

  async function sample(id: string) {
    try {
      const old = shelf?.books.find((b) => b.id === "moji-sample-" + id);
      if (old) {
        setOpenId(old.id);
        return;
      }
      const res = await readerFetch("/api/reader/edition/" + id, {
        method: "POST",
      });
      if (!res.ok) throw Error(String(res.status));
      const book = await importCbz((await res.json()).path);
      const edition = editions.find((item) => item.id === id);
      if (edition)
        await renameBook(book.id, lang === "en" ? edition.en : edition.zh);
      await reload();
      setOpenId(book.id);
    } catch (err) {
      toast.error(t("moji.err", { msg: String(err) }));
    }
  }
  const refreshCurrent = React.useCallback(() => {
    if (openId)
      void fetchCache(openId)
        .then((info) => setPerBook((old) => ({ ...old, [openId]: info })))
        .catch(() => {});
  }, [openId]);
  if (open) {
    return (
      <main className="reader-frame">
        <Reader
          book={open}
          startPage={openAtPage ?? progressOf(open.id)}
          cache={perBook[open.id] ?? cache}
          onClose={() => {
            setTab("shelf");
            setOpenId(null);
            setOpenAtPage(null);
            void reload();
          }}
          onProgress={refreshCurrent}
          t={t}
        />
      </main>
    );
  }

  const importer = (
    <div className="space-y-4">
      {" "}
      <Inbox reload={reload} hasBooks={false} />
      <details className="space-y-3">
        <summary className="cursor-pointer py-2 text-sm font-medium">
          {t("inbox.manual")}
        </summary>
        <ScanPanel onImported={() => void reload()} t={t} />

        <AddBookForm
          onAdded={() => {
            toast.success(t("moji.added"));
            void reload();
          }}
          t={t}
        />

        {/* 导入离线包：和「加书」并列——一个是造书，一个是把别人造好的书搬进来 */}
        <div className="flex items-center gap-2">
          <Button
            size="sm"
            variant="outline"
            onClick={() => void importPackWithPrompt()}
          >
            <HardDriveUpload className="size-3.5" />
            {t("moji.importPack")}
          </Button>
        </div>
      </details>
    </div>
  );
  return (
    <Home
      tab={tab}
      select={setTab}
      books={arrangeBooks(shelf?.books ?? [], {
        query: "",
        sort: "recent",
        progress: shelf?.progress,
      })}
      open={(book) => setOpenId(book.id)}
      sample={sample}
      progress={progressOf}
      importer={importer}
    >
      {tab === "shelf" && (
        <div className="space-y-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <h2 className="text-base font-medium">{t("moji.title")}</h2>
              <p className="text-xs text-muted-foreground">
                {t("moji.subtitle")}
              </p>
            </div>
            <div className="flex items-center gap-2">
              {cache ? (
                <Badge
                  variant={cache.offline ? "default" : "secondary"}
                  className="gap-1"
                >
                  <HardDriveDownload className="size-3" />
                  {t("moji.cacheUsage", {
                    used: formatBytes(cache.used_bytes),
                    max: formatBytes(cache.max_bytes),
                  })}
                </Badge>
              ) : null}
              <Button
                variant="outline"
                size="sm"
                onClick={() => void reload()}
                disabled={loading}
              >
                <RefreshCw
                  className={cn("size-4", loading && "animate-spin")}
                />
                {t("moji.refresh")}
              </Button>
            </div>
          </div>

          {error ? (
            <Card className="border-destructive/40">
              <CardContent className="py-4 text-xs text-destructive">
                {error}
              </CardContent>
            </Card>
          ) : null}

          <div className="flex flex-wrap items-center gap-2">
            <div className="relative min-w-48 flex-1">
              <Search className="pointer-events-none absolute left-2.5 top-1/2 size-3.5 -translate-y-1/2 text-muted-foreground" />
              <Input
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder={t("moji.search")}
                className="pl-8"
                aria-label={t("moji.search")}
              />
            </div>
            <Button
              variant={grouped ? "secondary" : "outline"}
              onClick={() => setGrouped((v) => !v)}
              aria-pressed={grouped}
              title={t("moji.groupSeries")}
              className="h-9"
            >
              <Layers className="size-4" />
              {t("moji.groupSeries")}
              {multiCount > 0 ? (
                <span className="text-[10px] text-muted-foreground">
                  {multiCount}
                </span>
              ) : null}
            </Button>
            <Select value={sort} onValueChange={(v) => setSort(v as SortMode)}>
              <SelectTrigger className="w-36" aria-label={t("moji.sortRecent")}>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="recent">{t("moji.sortRecent")}</SelectItem>
                <SelectItem value="title">{t("moji.sortTitle")}</SelectItem>
                <SelectItem value="pages">{t("moji.sortPages")}</SelectItem>
              </SelectContent>
            </Select>
          </div>

          {loading && !shelf ? (
            <div className="grid gap-3 md:grid-cols-2">
              <Skeleton className="h-24 w-full" />
              <Skeleton className="h-24 w-full" />
            </div>
          ) : null}

          {shelf && shelf.books.length === 0 ? (
            <Card className="border-dashed">
              <CardHeader className="items-center text-center">
                <BookOpen className="size-8 text-muted-foreground" />
                <CardTitle className="text-sm">{t("moji.empty")}</CardTitle>
                <CardDescription className="text-xs">
                  {t("moji.emptyHint")}
                </CardDescription>
                <Button onClick={() => setTab("import")}>
                  {t("home.import")}
                </Button>
              </CardHeader>
            </Card>
          ) : null}

          {shelf && shelf.books.length > 0 && visible.length === 0 ? (
            <Card className="border-dashed">
              <CardContent className="py-6 text-center text-xs text-muted-foreground">
                {t("moji.noMatch")}
              </CardContent>
            </Card>
          ) : null}

          {grouped ? (
            <div className="space-y-3">
              {groups.map((g) => (
                <section key={g.key} className="rounded-lg border">
                  <header className="flex flex-wrap items-center justify-between gap-2 border-b px-3 py-2">
                    <div className="flex min-w-0 items-center gap-2">
                      <Layers className="size-3.5 shrink-0 text-muted-foreground" />
                      <span className="truncate text-sm font-medium">
                        {g.key}
                      </span>
                      {g.multi ? (
                        <Badge
                          variant="outline"
                          className="shrink-0 text-[10px]"
                        >
                          {t("moji.volumes", { n: g.books.length })}
                        </Badge>
                      ) : null}
                    </div>
                    <span className="truncate text-[11px] text-muted-foreground">
                      {g.latest
                        ? t("moji.seriesReadAt", {
                            title: g.latest.title,
                            n: g.latest.page,
                          })
                        : t("moji.seriesUnread")}
                      {" · "}
                      {t("moji.pages", { total: g.pages })}
                    </span>
                  </header>
                  <div className="grid gap-3 p-3 md:grid-cols-2 xl:grid-cols-3">
                    {g.books.map((b) => {
                      const book = shelf?.books.find((x) => x.id === b.id);
                      if (!book) return null;
                      return (
                        <BookCard
                          key={book.id}
                          book={book}
                          page={b.page}
                          bookmarks={bookmarksOf.get(book.id) ?? []}
                          cache={perBook[book.id] ?? null}
                          onOpen={() => setOpenId(book.id)}
                          onJump={(p) => openAt(book.id, p)}
                          onRemove={() => void removeBookWithConfirm(book)}
                          onRename={() => void renameWithPrompt(book)}
                          onExport={() => void exportPackFor(book)}
                          t={t}
                        />
                      );
                    })}
                  </div>
                </section>
              ))}
            </div>
          ) : null}

          {!grouped ? (
            <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
              {visible.map((book) => (
                <BookCard
                  key={book.id}
                  book={book}
                  page={progressOf(book.id)}
                  bookmarks={bookmarksOf.get(book.id) ?? []}
                  cache={perBook[book.id] ?? null}
                  onOpen={() => setOpenId(book.id)}
                  onJump={(p) => openAt(book.id, p)}
                  onRemove={() => void removeBookWithConfirm(book)}
                  onRename={() => void renameWithPrompt(book)}
                  onExport={() => void exportPackFor(book)}
                  t={t}
                />
              ))}
            </div>
          ) : null}
        </div>
      )}
      <div hidden={tab !== "swap"}>
        <MojiSwap knownBook={shelf?.books[0]?.id} />
      </div>
    </Home>
  );
}

function BookCard({
  book,
  page,
  bookmarks,
  cache,
  onOpen,
  onJump,
  onRemove,
  onRename,
  onExport,
  t,
}: {
  book: Book;
  page: number;
  /** 这本书的书签页码（升序） */
  bookmarks: number[];
  cache: CacheBody | null;
  onOpen: () => void;
  onJump: (page: number) => void;
  onRemove: () => void;
  onRename: () => void;
  onExport: () => void;
  t: (key: string, vars?: Record<string, string | number>) => string;
}) {
  const percent =
    book.pages > 0 ? Math.min(100, Math.round((page / book.pages) * 100)) : 0;
  // 封面就是第 1 页：后端只递字节，解码交给浏览器；懒加载避免一次拉满整架
  const [coverOk, setCoverOk] = React.useState(true);
  return (
    <Card className="overflow-hidden transition-colors hover:border-primary/40">
      <div className="flex gap-3 p-3">
        <button
          type="button"
          onClick={onOpen}
          className="relative size-24 shrink-0 overflow-hidden rounded-md border bg-muted"
          aria-label={t("moji.read")}
        >
          {coverOk ? (
            <img
              src={pageUrl(book.id, 1)}
              alt=""
              loading="lazy"
              className="size-full object-cover"
              onError={() => setCoverOk(false)}
            />
          ) : (
            <span className="flex size-full items-center justify-center">
              <BookOpen className="size-6 text-muted-foreground" />
            </span>
          )}
        </button>
        <div className="min-w-0 flex-1 space-y-1.5">
          <div className="flex items-start justify-between gap-2">
            <CardTitle className="truncate text-sm">{book.title}</CardTitle>
            <Badge variant="outline" className="shrink-0 text-[10px]">
              {book.kind === "comic"
                ? t("moji.kindComic")
                : t("moji.kindMusic")}
            </Badge>
          </div>
          <CardDescription className="truncate whitespace-nowrap text-xs">
            {t("moji.pages", { total: book.pages })}
            {page > 0 ? ` · ${t("moji.resumeAt", { n: page })}` : ""}
          </CardDescription>
          <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
            <div
              className="h-full rounded-full bg-primary transition-all"
              style={{ width: `${percent}%` }}
            />
          </div>
          <div className="flex flex-wrap items-center gap-1">
            <span className="truncate text-[11px] text-muted-foreground">
              {cache
                ? t("moji.cachedPages", { n: cache.pages, total: cache.total })
                : t("moji.cacheUnknown")}
            </span>
            {bookmarks.length > 0 ? (
              <button
                type="button"
                onClick={() => onJump(bookmarks[bookmarks.length - 1]!)}
                className="ml-auto flex shrink-0 items-center gap-0.5 rounded border px-1 py-0.5 font-mono text-[10px] tabular-nums text-muted-foreground hover:border-primary/40 hover:text-foreground"
                title={t("moji.bookmarkCountJump", {
                  n: bookmarks[bookmarks.length - 1]!,
                })}
                aria-label={t("moji.bookmarkCountJump", {
                  n: bookmarks[bookmarks.length - 1]!,
                })}
              >
                <BookmarkIcon className="size-2.5" />
                {bookmarks.length}
              </button>
            ) : null}
          </div>
          <div className="flex items-center justify-end gap-1">
            <Button
              size="icon"
              variant="ghost"
              className="size-8 text-muted-foreground hover:text-foreground"
              onClick={onExport}
              aria-label={t("moji.exportPack")}
              title={t("moji.exportPackHint", { title: book.title })}
            >
              <Download className="size-3.5" />
            </Button>
            <Button
              size="icon"
              variant="ghost"
              className="size-8 text-muted-foreground hover:text-foreground"
              onClick={onRename}
              aria-label={t("moji.rename")}
              title={t("moji.rename")}
            >
              <Pencil className="size-3.5" />
            </Button>
            <Button
              size="icon"
              variant="ghost"
              className="size-8 text-muted-foreground hover:text-destructive"
              onClick={onRemove}
              aria-label={t("moji.deleteBook")}
              title={t("moji.deleteBook")}
            >
              <Trash2 className="size-3.5" />
            </Button>
            <Button size="sm" variant="secondary" onClick={onOpen}>
              <BookmarkIcon className="size-3.5" />
              {page > 0 ? t("moji.read") : t("moji.start")}
            </Button>
          </div>
        </div>
      </div>
    </Card>
  );
}

function AddBookForm({
  onAdded,
  t,
}: {
  onAdded: () => void;
  t: (key: string, vars?: Record<string, string | number>) => string;
}) {
  const [title, setTitle] = React.useState("");
  const [pages, setPages] = React.useState("");
  const [busy, setBusy] = React.useState(false);
  const [cbzPath, setCbzPath] = React.useState("");
  // 导入路径示例：默认用 i18n 里的桌面文案，拿到 `/api/reader/env` 后换成这台机器真实可用的路径
  const [importHint, setImportHint] = React.useState("");
  const [importing, setImporting] = React.useState(false);

  // 只取一次：平台与库目录在进程生命周期内不会变
  React.useEffect(() => {
    let alive = true;
    void fetchEnv()
      .then((env: EnvBody) => {
        if (alive) setImportHint(env.import_example);
      })
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, []);

  /** 导入本机 CBZ：页数与书名都由后端从容器里读，前端不再手填 */
  const importFile = async () => {
    const raw = cbzPath.trim();
    if (!raw) {
      toast.error(t("moji.importEmpty"));
      return;
    }
    setImporting(true);
    try {
      const book = await importCbz(raw);
      setCbzPath("");
      toast.success(
        t("moji.imported", { title: book.title, pages: book.pages }),
      );
      onAdded();
    } catch (err) {
      toast.error(
        t("moji.err", {
          msg: err instanceof Error ? err.message : String(err),
        }),
      );
    } finally {
      setImporting(false);
    }
  };

  const submit = async () => {
    const total = Number.parseInt(pages, 10);
    const name = title.trim();
    if (!name || !Number.isFinite(total) || total <= 0) {
      toast.error(t("moji.needTitleAndPages"));
      return;
    }
    // id 由标题派生：同一本书重复添加就覆盖，不会在书架里留下两个同名条目。
    const id = name
      .toLowerCase()
      .replace(/\s+/g, "-")
      .replace(/[^\p{L}\p{N}-]/gu, "");
    setBusy(true);
    try {
      await addBook({
        id: id || `book-${Date.now()}`,
        title: name,
        pages: total,
        kind: "comic",
      });
      setTitle("");
      setPages("");
      onAdded();
    } catch (err) {
      toast.error(
        t("moji.err", {
          msg: err instanceof Error ? err.message : String(err),
        }),
      );
    } finally {
      setBusy(false);
    }
  };

  return (
    <Card>
      <CardContent className="flex flex-wrap items-center gap-2 py-3">
        <Plus className="size-4 text-muted-foreground" />
        <Input
          value={title}
          onChange={(e) => setTitle(e.target.value)}
          placeholder={t("moji.titlePlaceholder")}
          className="h-8 max-w-60 flex-1"
        />
        <Input
          value={pages}
          onChange={(e) => setPages(e.target.value.replace(/\D/g, ""))}
          placeholder={t("moji.pagesPlaceholder")}
          inputMode="numeric"
          className="h-8 w-28"
        />
        <Button size="sm" onClick={() => void submit()} disabled={busy}>
          {t("moji.addBook")}
        </Button>
      </CardContent>
      <CardContent className="flex flex-wrap items-center gap-2 border-t py-3">
        <HardDriveDownload className="size-4 text-muted-foreground" />
        <Input
          value={cbzPath}
          onChange={(e) => setCbzPath(e.target.value)}
          placeholder={
            importHint ? `CBZ：${importHint}` : t("moji.importPlaceholder")
          }
          className="h-8 max-w-96 flex-1 font-mono text-xs"
        />
        <Button
          size="sm"
          variant="secondary"
          onClick={() => void importFile()}
          disabled={importing}
        >
          {t("moji.import")}
        </Button>
        <span className="text-[11px] text-muted-foreground">
          {t("moji.importHint")}
        </span>
      </CardContent>
    </Card>
  );
}

function Reader({
  book,
  startPage,
  cache,
  onClose,
  onProgress,
  t,
}: {
  book: Book;
  startPage: number;
  cache: CacheBody | null;
  onClose: () => void;
  onProgress: () => void;
  t: (key: string, vars?: Record<string, string | number>) => string;
}) {
  const [page, setPage] = React.useState(() =>
    Math.min(book.pages, Math.max(1, startPage || 1)),
  );
  const [notes, setNotes] = React.useState<Notes>({});
  const [jump, setJump] = React.useState("");
  const [busy, setBusy] = React.useState(false);
  const [prefetched, setPrefetched] = React.useState<number[]>([]);
  // 显示偏好按书存：日漫右翻、国漫左翻经常混着看，全局一个开关会一直拧来拧去
  const [double, setDouble] = React.useState(() => readView(book.id).double);
  const [dir, setDir] = React.useState<Dir>(() => readView(book.id).dir);
  const [fitWidth, setFitWidth] = React.useState(
    () => readView(book.id).fitWidth,
  );
  const [mode, setMode] = React.useState<Mode>(() => readView(book.id).mode);
  React.useEffect(() => {
    writeView(book.id, { double, dir, fitWidth, mode });
  }, [book.id, double, dir, fitWidth, mode]);

  // 滚动模式要拿到两个东西：滚动容器本身，和每页节点的 offsetTop
  const scrollerRef = React.useRef<HTMLDivElement | null>(null);
  const pageRefs = React.useRef<Array<HTMLImageElement | null>>([]);
  // 一页取不到（没源文件/解压失败）就回落成页码占位；换页再试一次。
  const [broken, setBroken] = React.useState(false);
  const [marks, setMarks] = React.useState<Bookmark[]>([]);

  /** 翻页：先动 UI，再落盘——卡住的是网络，不该是阅读手感 */
  const goto = React.useCallback(
    (next: number) => {
      const clamped = Math.min(book.pages, Math.max(1, next));
      if (clamped === page) return;
      setPage(clamped);
      setBroken(false);
      if (mode === "scroll") {
        pageRefs.current[clamped - 1]?.scrollIntoView({
          block: "start",
          behavior: "auto",
        });
      }
      saveProgress(book.id, clamped)
        .then(onProgress)
        .catch((err) => {
          toast.error(
            t("moji.err", {
              msg: err instanceof Error ? err.message : String(err),
            }),
          );
        });
    },
    [book.id, book.pages, mode, page, onProgress, t],
  );

  // 滚动模式：视口中线落在哪页就把进度记到哪页（350ms 防抖，滚一屏只写一次库）。
  //
  // 当前页与 timer 都走 ref，effect 只随 mode 绑定一次。如果依赖里放 `page`，
  // setPage 会触发重渲染 → 清理函数 clearTimeout 掉刚设的定时器 → 进度永远写不进去。
  const pageForScroll = React.useRef(page);
  React.useEffect(() => {
    pageForScroll.current = page;
  }, [page]);
  const scrollTimer = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  React.useEffect(() => {
    if (mode !== "scroll") return;
    const el = scrollerRef.current;
    if (!el) return;
    const onScroll = () => {
      const tops = pageRefs.current.map((node) => node?.offsetTop ?? 0);
      const next = pageAtCenter(tops, el.scrollTop, el.clientHeight);
      if (next === pageForScroll.current) return;
      pageForScroll.current = next;
      setPage(next);
      if (scrollTimer.current) clearTimeout(scrollTimer.current);
      scrollTimer.current = setTimeout(() => {
        saveProgress(book.id, next)
          .then(onProgress)
          .catch((err) => {
            console.error("moji: 滚动进度没写进去", err);
            toast.error(
              t("moji.err", {
                msg: err instanceof Error ? err.message : String(err),
              }),
            );
          });
      }, 350);
    };
    el.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      el.removeEventListener("scroll", onScroll);
      if (scrollTimer.current) clearTimeout(scrollTimer.current);
    };
  }, [book.id, mode, onProgress, t]);

  // 书签随书加载；翻页不重拉（书签只在用户增删时变），省一次请求
  React.useEffect(() => {
    let alive = true;
    void fetchBookmarks(book.id)
      .then((list) => {
        if (alive) setMarks(list);
      })
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, [book.id]);

  const marked = marks.some((m) => m.page === page);

  const toggleMark = async () => {
    try {
      if (marked) {
        await removeBookmark(book.id, page);
        setMarks((prev) => prev.filter((m) => m.page !== page));
        toast.success(t("moji.bookmarkGone", { n: page }));
      } else {
        const bm = await addBookmark(book.id, page);
        setMarks((prev) =>
          [...prev.filter((m) => m.page !== page), bm].sort(
            (a, b) => a.page - b.page,
          ),
        );
        toast.success(t("moji.bookmark"));
      }
    } catch (err) {
      toast.error(
        t("moji.err", {
          msg: err instanceof Error ? err.message : String(err),
        }),
      );
    }
  };

  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (
        document.querySelector("dialog[open]") ||
        e.target instanceof HTMLInputElement
      )
        return;
      const turn = keyToTurn(e.key, dir);
      if (turn === "next") goto(nextPage(page, book.pages, double));
      if (turn === "prev") goto(prevPage(page, book.pages, double));
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [book.pages, dir, double, goto, page]);

  const doPrefetch = async () => {
    setBusy(true);
    try {
      const plan = await fetchPrefetch(book.id, page);
      // 真预取就是真取一遍：服务端解压 → 落盘 → 按真实字节记账 → 超额度就淘汰。
      await Promise.all(
        plan.map((p) => fetch(pageUrl(book.id, p), { cache: "no-store" })),
      );
      setPrefetched(plan);
      toast.success(t("moji.prefetched", { n: plan.length }));
      onProgress();
    } catch (err) {
      toast.error(
        t("moji.err", {
          msg: err instanceof Error ? err.message : String(err),
        }),
      );
    } finally {
      setBusy(false);
    }
  };

  const offline = cache?.offline ?? false;
  const spread = spreadOf(page, book.pages, double, dir);

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          <Button variant="ghost" size="sm" onClick={onClose}>
            <ArrowLeft className="size-4" />
            {t("moji.back")}
          </Button>
          <Separator orientation="vertical" className="h-4" />
          <span className="text-sm font-medium">{book.title}</span>
          <Badge
            variant={offline ? "default" : "secondary"}
            className="gap-1 text-[10px]"
          >
            {offline ? (
              <HardDriveDownload className="size-3" />
            ) : (
              <WifiOff className="size-3" />
            )}
            {offline ? t("moji.offlineReady") : t("moji.onlineOnly")}
          </Badge>
          {/* 只标「仅在线」会让人以为一页都没缓存——预取过的页数要看得见。 */}
          {cache ? (
            <span className="text-[11px] text-muted-foreground">
              {t("moji.cachedPages", { n: cache.pages, total: cache.total })}
            </span>
          ) : null}
        </div>
        <div className="flex items-center gap-2">
          <Button
            size="sm"
            variant={marked ? "secondary" : "outline"}
            onClick={() => void toggleMark()}
            title={marked ? t("moji.bookmarkOn") : t("moji.bookmarkAdd")}
            aria-pressed={marked}
          >
            {marked ? (
              <BookmarkX className="size-4" />
            ) : (
              <BookmarkIcon className="size-4" />
            )}
          </Button>
          <Input
            value={jump}
            onChange={(e) => setJump(e.target.value.replace(/\D/g, ""))}
            onKeyDown={(e) => {
              if (e.key === "Enter" && jump) {
                goto(Number.parseInt(jump, 10));
                setJump("");
              }
            }}
            placeholder={t("moji.jumpPlaceholder")}
            inputMode="numeric"
            className="h-8 w-20"
          />
          <Button
            size="sm"
            variant={mode === "scroll" ? "secondary" : "outline"}
            onClick={() =>
              setMode((m) => (m === "scroll" ? "paged" : "scroll"))
            }
            title={
              mode === "scroll" ? t("moji.modeScroll") : t("moji.modePaged")
            }
            aria-pressed={mode === "scroll"}
          >
            <Rows3 className="size-4" />
          </Button>
          <Button
            size="sm"
            variant={double ? "secondary" : "outline"}
            onClick={() => setDouble((v) => !v)}
            title={t("moji.double")}
            aria-pressed={double}
            disabled={mode === "scroll"}
          >
            <Columns2 className="size-4" />
          </Button>
          <Button
            size="sm"
            variant={dir === "rtl" ? "secondary" : "outline"}
            onClick={() => setDir((d) => (d === "rtl" ? "ltr" : "rtl"))}
            title={t("moji.rtl")}
            aria-pressed={dir === "rtl"}
          >
            <FlipHorizontal2 className="size-4" />
          </Button>
          <Button
            size="sm"
            variant={fitWidth ? "secondary" : "outline"}
            onClick={() => setFitWidth((v) => !v)}
            title={fitWidth ? t("moji.fitWidth") : t("moji.fitHeight")}
            aria-pressed={fitWidth}
          >
            <Expand className="size-4" />
          </Button>
          <Button
            size="sm"
            variant="outline"
            onClick={() => void doPrefetch()}
            disabled={busy}
          >
            <CloudDownload className={cn("size-4", busy && "animate-pulse")} />
            {t("moji.prefetch", { n: PREFETCH_PAGES })}
          </Button>
        </div>
      </div>

      <PageTools book={book.id} page={page} notes={notes} change={setNotes} />
      <Card className="overflow-hidden">
        {mode === "scroll" ? (
          <div
            ref={scrollerRef}
            className="relative max-h-[75vh] overflow-y-auto bg-muted/40 p-2"
          >
            <div className="mx-auto flex w-full max-w-3xl flex-col items-center gap-0.5">
              {Array.from({ length: book.pages }, (_, i) => i + 1).map((n) => (
                <MarkedPage
                  marks={notes[n]}
                  key={n}
                  ref={(node) => {
                    pageRefs.current[n - 1] = node;
                  }}
                  src={pageUrl(book.id, n)}
                  alt={t("moji.page", { n, total: book.pages })}
                  loading="lazy"
                  className={cn(
                    "w-full object-contain [aspect-ratio:auto_5/7]",
                    fitWidth ? "h-auto" : "max-h-[70vh]",
                  )}
                />
              ))}
            </div>
            <span className="sticky bottom-1 float-right mr-1 rounded bg-background/85 px-2 py-0.5 font-mono text-[11px] tabular-nums text-muted-foreground">
              {page} / {book.pages}
            </span>
          </div>
        ) : (
          <div className="relative flex min-h-[22rem] items-center justify-center bg-muted/40 p-2">
            {broken ? (
              // 没源文件 / 解压失败：明确回落成页码占位，别给用户一个空白框
              <div className="flex flex-col items-center justify-center gap-2 p-6">
                <BookOpen className="size-10 text-muted-foreground/60" />
                <span className="font-mono text-4xl tabular-nums">{page}</span>
                <span className="max-w-md text-center text-[11px] text-muted-foreground/80">
                  {t("moji.previewNote")}
                </span>
              </div>
            ) : (
              <div
                className="flex w-full items-center justify-center gap-1"
                onClick={(e) => {
                  const rect = e.currentTarget.getBoundingClientRect();
                  const zone = hitZone(e.clientX - rect.left, rect.width, dir);
                  if (zone === "next") goto(nextPage(page, book.pages, double));
                  if (zone === "prev") goto(prevPage(page, book.pages, double));
                }}
              >
                {[spread.left, spread.right]
                  .filter((n): n is number => n != null)
                  .map((n) => (
                    <MarkedPage
                      marks={notes[n]}
                      key={n}
                      src={pageUrl(book.id, n)}
                      alt={t("moji.page", { n, total: book.pages })}
                      className={cn(
                        "object-contain",
                        fitWidth
                          ? "h-auto w-full max-w-full"
                          : "max-h-[70vh] w-auto max-w-full",
                      )}
                      onError={() => setBroken(true)}
                    />
                  ))}
              </div>
            )}
            <span className="absolute bottom-1 right-2 rounded bg-background/85 px-2 py-0.5 font-mono text-[11px] tabular-nums text-muted-foreground">
              {page} / {book.pages}
            </span>
          </div>
        )}
        <CardContent className="flex items-center justify-between gap-2 py-2">
          <Button
            variant="outline"
            size="sm"
            onClick={() => goto(prevPage(page, book.pages, double))}
            disabled={page <= 1}
          >
            <ArrowLeft className="size-4" />
            {t("moji.prev")}
          </Button>
          <span className="text-[11px] text-muted-foreground">
            {t("moji.keyboard")}
          </span>
          <Button
            variant="outline"
            size="sm"
            onClick={() => goto(nextPage(page, book.pages, double))}
            disabled={page >= book.pages}
          >
            {t("moji.next")}
            <ArrowRight className="size-4" />
          </Button>
        </CardContent>
      </Card>

      {marks.length > 0 ? (
        <div className="flex flex-wrap items-center gap-1.5">
          <span className="text-[11px] text-muted-foreground">
            {t("moji.bookmark")}
          </span>
          {marks.map((m) => (
            <button
              key={m.page}
              type="button"
              onClick={() => goto(m.page)}
              className={cn(
                "group flex items-center gap-1 rounded border px-1.5 py-0.5 font-mono text-[11px] tabular-nums",
                m.page === page
                  ? "border-primary/60 bg-primary/10"
                  : "hover:bg-muted",
              )}
              title={m.note || t("moji.bookmark")}
            >
              p.{m.page}
              <BookmarkX
                className="size-3.5 shrink-0 text-muted-foreground hover:text-foreground"
                onClick={(e) => {
                  e.stopPropagation();
                  void (async () => {
                    try {
                      await removeBookmark(book.id, m.page);
                      setMarks((prev) => prev.filter((x) => x.page !== m.page));
                      toast.success(t("moji.bookmarkGone", { n: m.page }));
                    } catch (err) {
                      toast.error(
                        t("moji.err", {
                          msg: err instanceof Error ? err.message : String(err),
                        }),
                      );
                    }
                  })();
                }}
              />
            </button>
          ))}
        </div>
      ) : null}

      {prefetched.length > 0 ? (
        <p className="text-[11px] text-muted-foreground">
          {t("moji.prefetchPlan", { pages: prefetched.join(", ") })}
        </p>
      ) : null}
    </div>
  );
}

/**
 * 目录批量导入：扫一个目录 → 勾选 → 一次导入。
 *
 * 为什么是「先扫再选」而不是「给个目录直接全导」：漫画目录里通常混着没下完的包、
 * 别人的压缩包、甚至是 `.zip` 别的用途。让用户看见页数再决定，比导完再删省事。
 */
function ScanPanel({
  onImported,
  t,
}: {
  onImported: () => void;
  t: (key: string, vars?: Record<string, string | number>) => string;
}) {
  const [dir, setDir] = React.useState("");
  const [entries, setEntries] = React.useState<ScanEntry[] | null>(null);
  const [picked, setPicked] = React.useState<Record<string, boolean>>({});
  const [scanning, setScanning] = React.useState(false);
  const [importing, setImporting] = React.useState(false);
  const [scannedDir, setScannedDir] = React.useState("");

  const scan = async () => {
    const raw = dir.trim();
    if (!raw) {
      toast.error(t("moji.importEmpty"));
      return;
    }
    setScanning(true);
    try {
      const body = await scanDir(raw);
      setEntries(body.files);
      setScannedDir(body.dir);
      // 已在书架的默认不勾，避免手一滑就重复导
      setPicked(
        Object.fromEntries(
          body.files.filter((f) => !f.on_shelf).map((f) => [f.path, true]),
        ),
      );
      if (body.files.length === 0) toast.message(t("moji.scanEmpty"));
    } catch (err) {
      toast.error(
        t("moji.err", {
          msg: err instanceof Error ? err.message : String(err),
        }),
      );
      setEntries(null);
    } finally {
      setScanning(false);
    }
  };

  const selected = Object.entries(picked)
    .filter(([, on]) => on)
    .map(([path]) => path);

  const doImport = async () => {
    if (selected.length === 0) return;
    setImporting(true);
    try {
      const results = await importBatch(selected);
      const ok = results.filter((r) => r.book).length;
      const fail = results.length - ok;
      if (fail === 0) toast.success(t("moji.importDone", { ok, fail }));
      else toast.error(t("moji.importDone", { ok, fail }));
      onImported();
      // 重新扫一次：刚才导入的那些应当变成「已在书架」
      const body = await scanDir(scannedDir);
      setEntries(body.files);
      setPicked(
        Object.fromEntries(
          body.files.filter((f) => !f.on_shelf).map((f) => [f.path, true]),
        ),
      );
    } catch (err) {
      toast.error(
        t("moji.err", {
          msg: err instanceof Error ? err.message : String(err),
        }),
      );
    } finally {
      setImporting(false);
    }
  };

  const toggle = (path: string) =>
    setPicked((prev) => ({ ...prev, [path]: !prev[path] }));

  const allOn =
    entries != null &&
    entries.length > 0 &&
    entries.every((f) => (!f.on_shelf ? picked[f.path] : true));

  return (
    <Card>
      <CardHeader className="gap-1 pb-2">
        <CardTitle className="flex items-center gap-2 text-sm">
          <FolderSearch className="size-4 text-muted-foreground" />
          {t("moji.scanTitle")}
        </CardTitle>
        <CardDescription className="text-xs">
          {t("moji.scanHint")}
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-2">
        <div className="flex flex-wrap gap-2">
          <Input
            value={dir}
            onChange={(e) => setDir(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") void scan();
            }}
            placeholder={t("moji.scanPlaceholder")}
            className="min-w-48 flex-1 font-mono text-xs"
            aria-label={t("moji.scanPlaceholder")}
          />
          <Button
            variant="outline"
            onClick={() => void scan()}
            disabled={scanning}
          >
            <FolderSearch
              className={cn("size-4", scanning && "animate-pulse")}
            />
            {scanning ? t("moji.scanning") : t("moji.scan")}
          </Button>
        </div>

        {entries != null ? (
          <div className="space-y-2">
            <div className="flex items-center justify-between gap-2 text-[11px] text-muted-foreground">
              <span>
                {t("moji.scanFound", { n: entries.length })} ·{" "}
                {t("moji.selected", { n: selected.length })}
              </span>
              <button
                type="button"
                className="rounded px-1.5 py-0.5 hover:bg-muted"
                onClick={() =>
                  setPicked(
                    Object.fromEntries(
                      entries
                        .filter((f) => !f.on_shelf)
                        .map((f) => [f.path, !allOn]),
                    ),
                  )
                }
              >
                {t("moji.selectAll")}
              </button>
            </div>
            <div className="max-h-56 space-y-1 overflow-y-auto rounded-md border p-1">
              {entries.map((f) => (
                <label
                  key={f.path}
                  className={cn(
                    "flex cursor-pointer items-center gap-2 rounded px-1.5 py-1 text-xs hover:bg-muted/60",
                    f.on_shelf && "opacity-50",
                  )}
                >
                  <input
                    type="checkbox"
                    className="size-3.5 accent-primary"
                    checked={f.on_shelf ? false : Boolean(picked[f.path])}
                    disabled={f.on_shelf}
                    onChange={() => toggle(f.path)}
                  />
                  <span className="min-w-0 flex-1 truncate" title={f.path}>
                    {f.title}
                  </span>
                  <span className="shrink-0 text-[10px] text-muted-foreground">
                    {f.on_shelf
                      ? t("moji.onShelf")
                      : `${f.pages}p · ${formatBytes(f.bytes)}`}
                  </span>
                </label>
              ))}
            </div>
            <Button
              onClick={() => void doImport()}
              disabled={importing || selected.length === 0}
            >
              <Plus className="size-4" />
              {importing ? t("moji.importing") : t("moji.importSelected")}
            </Button>
          </div>
        ) : null}
      </CardContent>
    </Card>
  );
}
