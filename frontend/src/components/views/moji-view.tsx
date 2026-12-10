import * as React from "react";
import { MojiSwap } from "@/components/views/moji-swap";
import {
  ArrowLeft,
  ArrowRight,
  BookOpen,
  Bookmark,
  CloudDownload,
  HardDriveDownload,
  Plus,
  RefreshCw,
  WifiOff,
} from "lucide-react";
import { toast } from "sonner";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Separator } from "@/components/ui/separator";
import { Skeleton } from "@/components/ui/skeleton";
import { useI18n } from "@/lib/i18n";
import {
  addBook,
  fetchCache,
  fetchPrefetch,
  fetchEnv,
  fetchShelf,
  importCbz,
  pageUrl,
  saveProgress,
  type Book,
  type CacheBody,
  type EnvBody,
  type ShelfBody,
} from "@/lib/moji";
import { cn } from "@/lib/utils";

/** 预取的页数：6 页是「一屏翻两下」的量，再多对首屏延迟没帮助 */
const PREFETCH_PAGES = 6;

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

export function MojiView() {
  const { t } = useI18n();
  const [shelf, setShelf] = React.useState<ShelfBody | null>(null);
  // 顶部额度条用全局账本，卡片上的「缓存 N / M 页」必须按本取——两者粒度不同，不能共用一份。
  const [cache, setCache] = React.useState<CacheBody | null>(null);
  const [perBook, setPerBook] = React.useState<Record<string, CacheBody>>({});
  const [loading, setLoading] = React.useState(true);
  const [error, setError] = React.useState<string | null>(null);
  const [openId, setOpenId] = React.useState<string | null>(null);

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

  const open = shelf?.books.find((b) => b.id === openId) ?? null;

  if (open) {
    return (
      <Reader
        book={open}
        startPage={progressOf(open.id)}
        cache={perBook[open.id] ?? cache}
        onClose={() => {
          setOpenId(null);
          void reload();
        }}
        onProgress={() => void reload()}
        t={t}
      />
    );
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h2 className="text-base font-medium">{t("moji.title")}</h2>
          <p className="text-xs text-muted-foreground">{t("moji.subtitle")}</p>
        </div>
        <div className="flex items-center gap-2">
          {cache ? (
            <Badge variant={cache.offline ? "default" : "secondary"} className="gap-1">
              <HardDriveDownload className="size-3" />
              {t("moji.cacheUsage", {
                used: formatBytes(cache.used_bytes),
                max: formatBytes(cache.max_bytes),
              })}
            </Badge>
          ) : null}
          <Button variant="outline" size="sm" onClick={() => void reload()} disabled={loading}>
            <RefreshCw className={cn("size-4", loading && "animate-spin")} />
            {t("moji.refresh")}
          </Button>
        </div>
      </div>

      {error ? (
        <Card className="border-destructive/40">
          <CardContent className="py-4 text-xs text-destructive">{error}</CardContent>
        </Card>
      ) : null}

      <AddBookForm
        onAdded={() => {
          toast.success(t("moji.added"));
          void reload();
        }}
        t={t}
      />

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
            <CardDescription className="text-xs">{t("moji.emptyHint")}</CardDescription>
          </CardHeader>
        </Card>
      ) : null}

      <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
        {shelf?.books.map((book) => (
          <BookCard
            key={book.id}
            book={book}
            page={progressOf(book.id)}
            cache={perBook[book.id] ?? null}
            onOpen={() => setOpenId(book.id)}
            t={t}
          />
        ))}
      </div>

      <MojiSwap knownBook={shelf?.books[0]?.id} />
    </div>
  );
}

function BookCard({
  book,
  page,
  cache,
  onOpen,
  t,
}: {
  book: Book;
  page: number;
  cache: CacheBody | null;
  onOpen: () => void;
  t: (key: string, vars?: Record<string, string | number>) => string;
}) {
  const percent = book.pages > 0 ? Math.min(100, Math.round((page / book.pages) * 100)) : 0;
  return (
    <Card className="transition-colors hover:border-primary/40">
      <CardHeader className="gap-1 pb-2">
        <div className="flex items-start justify-between gap-2">
          <CardTitle className="truncate text-sm">{book.title}</CardTitle>
          <Badge variant="outline" className="shrink-0 text-[10px]">
            {book.kind === "comic" ? t("moji.kindComic") : t("moji.kindMusic")}
          </Badge>
        </div>
        <CardDescription className="text-xs">
          {t("moji.pages", { total: book.pages })}
          {page > 0 ? ` · ${t("moji.resumeAt", { n: page })}` : ""}
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-2">
        <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
          <div className="h-full rounded-full bg-primary transition-all" style={{ width: `${percent}%` }} />
        </div>
        <div className="flex items-center justify-between gap-2">
          <span className="text-[11px] text-muted-foreground">
            {cache
              ? t("moji.cachedPages", { n: cache.pages, total: cache.total })
              : t("moji.cacheUnknown")}
          </span>
          <Button size="sm" variant="secondary" onClick={onOpen}>
            <Bookmark className="size-3.5" />
            {page > 0 ? t("moji.read") : t("moji.start")}
          </Button>
        </div>
      </CardContent>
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
      toast.success(t("moji.imported", { title: book.title, pages: book.pages }));
      onAdded();
    } catch (err) {
      toast.error(t("moji.err", { msg: err instanceof Error ? err.message : String(err) }));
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
      await addBook({ id: id || `book-${Date.now()}`, title: name, pages: total, kind: "comic" });
      setTitle("");
      setPages("");
      onAdded();
    } catch (err) {
      toast.error(t("moji.err", { msg: err instanceof Error ? err.message : String(err) }));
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
          placeholder={importHint ? `CBZ：${importHint}` : t("moji.importPlaceholder")}
          className="h-8 max-w-96 flex-1 font-mono text-xs"
        />
        <Button size="sm" variant="secondary" onClick={() => void importFile()} disabled={importing}>
          {t("moji.import")}
        </Button>
        <span className="text-[11px] text-muted-foreground">{t("moji.importHint")}</span>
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
  const [page, setPage] = React.useState(() => Math.min(book.pages, Math.max(1, startPage || 1)));
  const [jump, setJump] = React.useState("");
  const [busy, setBusy] = React.useState(false);
  const [prefetched, setPrefetched] = React.useState<number[]>([]);
  // 一页取不到（没源文件/解压失败）就回落成页码占位；换页再试一次。
  const [broken, setBroken] = React.useState(false);

  /** 翻页：先动 UI，再落盘——卡住的是网络，不该是阅读手感 */
  const goto = React.useCallback(
    (next: number) => {
      const clamped = Math.min(book.pages, Math.max(1, next));
      if (clamped === page) return;
      setPage(clamped);
      setBroken(false);
      saveProgress(book.id, clamped)
        .then(onProgress)
        .catch((err) => {
          toast.error(t("moji.err", { msg: err instanceof Error ? err.message : String(err) }));
        });
    },
    [book.id, book.pages, page, onProgress, t],
  );

  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.target instanceof HTMLInputElement) return;
      if (e.key === "ArrowLeft") goto(page - 1);
      if (e.key === "ArrowRight") goto(page + 1);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [goto, page]);

  const doPrefetch = async () => {
    setBusy(true);
    try {
      const plan = await fetchPrefetch(book.id, page);
      // 真预取就是真取一遍：服务端解压 → 落盘 → 按真实字节记账 → 超额度就淘汰。
      await Promise.all(plan.map((p) => fetch(pageUrl(book.id, p), { cache: "no-store" })));
      setPrefetched(plan);
      toast.success(t("moji.prefetched", { n: plan.length }));
      onProgress();
    } catch (err) {
      toast.error(t("moji.err", { msg: err instanceof Error ? err.message : String(err) }));
    } finally {
      setBusy(false);
    }
  };

  const offline = cache?.offline ?? false;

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
          <Badge variant={offline ? "default" : "secondary"} className="gap-1 text-[10px]">
            {offline ? <HardDriveDownload className="size-3" /> : <WifiOff className="size-3" />}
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
          <Button size="sm" variant="outline" onClick={() => void doPrefetch()} disabled={busy}>
            <CloudDownload className={cn("size-4", busy && "animate-pulse")} />
            {t("moji.prefetch", { n: PREFETCH_PAGES })}
          </Button>
        </div>
      </div>

      <Card className="overflow-hidden">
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
            <img
              key={page}
              src={pageUrl(book.id, page)}
              alt={t("moji.page", { n: page, total: book.pages })}
              className="max-h-[70vh] w-auto max-w-full object-contain"
              onError={() => setBroken(true)}
            />
          )}
          <span className="absolute bottom-1 right-2 rounded bg-background/85 px-2 py-0.5 font-mono text-[11px] tabular-nums text-muted-foreground">
            {page} / {book.pages}
          </span>
        </div>
        <CardContent className="flex items-center justify-between gap-2 py-2">
          <Button variant="outline" size="sm" onClick={() => goto(page - 1)} disabled={page <= 1}>
            <ArrowLeft className="size-4" />
            {t("moji.prev")}
          </Button>
          <span className="text-[11px] text-muted-foreground">{t("moji.keyboard")}</span>
          <Button
            variant="outline"
            size="sm"
            onClick={() => goto(page + 1)}
            disabled={page >= book.pages}
          >
            {t("moji.next")}
            <ArrowRight className="size-4" />
          </Button>
        </CardContent>
      </Card>

      {prefetched.length > 0 ? (
        <p className="text-[11px] text-muted-foreground">
          {t("moji.prefetchPlan", { pages: prefetched.join(", ") })}
        </p>
      ) : null}
    </div>
  );
}
