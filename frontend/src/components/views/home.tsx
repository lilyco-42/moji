import { useState, type ReactNode } from "react";
import {
  ArrowUpRight,
  BookOpen,
  BookOpenCheck,
  CloudDownload,
  Compass,
  FolderPlus,
  Languages,
  LibraryBig,
  Menu,
  Network,
  Search,
  Wifi,
  WifiOff,
  X,
  RotateCw,
  ChevronRight,
  ArrowRight,
  LoaderCircle,
} from "lucide-react";
import { useI18n } from "@/lib/i18n";
import { type Book, pageUrl } from "@/lib/moji";
import { site, useNetwork } from "@/lib/network";
import editions from "@/lib/editions.json";

export type Tab = "home" | "shelf" | "import" | "swap";
type Props = {
  tab: Tab;
  select: (tab: Tab) => void;
  books: Book[];
  progress: (id: string) => number;
  open: (book: Book) => void;
  sample: (id: string) => Promise<void>;
  children: ReactNode;
  importer: ReactNode;
};

export function Home({
  tab,
  select,
  books,
  progress,
  open,
  sample,
  children,
  importer,
}: Props) {
  const { lang, setLang, t } = useI18n();
  const zh = lang === "zh-CN";
  const net = useNetwork();
  const [drawer, setDrawer] = useState(false);
  const [query, setQuery] = useState("");
  const [busy, setBusy] = useState("");
  const nav = (next: Tab) => {
    select(next);
    setDrawer(false);
    window.scrollTo(0, 0);
  };
  const term = query.trim().toLowerCase();
  const hits = books.filter((b) => b.title.toLowerCase().includes(term));
  const examples = editions.filter((e) =>
    [e.zh, e.en, e.author].join(" ").toLowerCase().includes(term),
  );
  const links =
    net.items?.filter((x) => x.title.toLowerCase().includes(term)) ?? [];
  const tabs = [
    ["home", Compass],
    ["shelf", LibraryBig],
    ["import", FolderPlus],
    ["swap", Network],
  ] as const;
  const openSample = async (id: string) => {
    if (busy) return;
    setBusy(id);
    try {
      await sample(id);
    } finally {
      setBusy("");
    }
  };
  const recent = books.filter((b) => progress(b.id) > 0).slice(0, 6);
  return (
    <div
      className="paper"
      onKeyDown={(e) => {
        if (e.key === "Escape") setDrawer(false);
      }}
    >
      {drawer && (
        <button
          aria-label={t("home.close")}
          className="scrim"
          onClick={() => setDrawer(false)}
        />
      )}
      <aside className={drawer ? "rail shown" : "rail"}>
        <div className="brand">
          <BookOpen size={22} />
          {t("home.name")}
          <button
            className="small-screen"
            onClick={() => setDrawer(false)}
            aria-label={t("home.close")}
          >
            <X size={19} />
          </button>
        </div>
        <nav>
          {tabs.map(([id, Icon]) => (
            <button
              key={id}
              onClick={() => nav(id)}
              aria-current={tab === id ? "page" : undefined}
            >
              <Icon size={18} />
              {t("home." + id)}
              {id === "shelf" && <small>{books.length}</small>}
            </button>
          ))}
        </nav>
        <div className="rail-label">{t("home.recent")}</div>
        <div className="rail-books">
          {(recent.length ? recent : books).slice(0, 6).map((b) => (
            <button key={b.id} onClick={() => open(b)}>
              <img src={pageUrl(b.id, 1)} alt="" />
              <span>
                {b.title}
                <small>
                  {progress(b.id) || 1} / {b.pages}
                </small>
              </span>
            </button>
          ))}
          {!books.length && <p>{t("home.notYet")}</p>}
        </div>
        <div className="rail-foot">
          <button
            aria-pressed={net.forced}
            onClick={() => net.setForced(!net.forced)}
          >
            <WifiOff size={16} />
            {t("home.force")}
            <span className="switch" />
          </button>
          <a href="https://github.com/lilyco-42/moji/releases/latest">
            {t("home.release")}
            <ArrowUpRight size={15} />
          </a>
        </div>
      </aside>
      <main className="desk">
        <header className="desk-head">
          <button
            className="small-screen"
            aria-label={t("home.menu")}
            onClick={() => setDrawer(true)}
          >
            <Menu size={20} />
          </button>
          <span>{t("home." + tab)}</span>
          <button
            className="network"
            title={t("moji.refresh")}
            onClick={() => {
              if (net.forced) net.setForced(false);
              else void net.check();
            }}
          >
            {net.online ? <Wifi size={15} /> : <WifiOff size={15} />}
            {t(
              net.online
                ? "home.online"
                : net.checking
                  ? "home.check"
                  : "home.offline",
            )}
            {net.checking && <RotateCw className="animate-spin" size={12} />}
          </button>
          <button onClick={() => setLang(zh ? "en" : "zh-CN")}>
            <Languages size={16} />
            {zh ? "EN" : "中文"}
          </button>
        </header>
        <div className="desk-inner">
          {tab === "home" && (
            <div className="discovery">
              <div className="splash">
                <h1>{t("home.name")}</h1>
                <p>{t(net.online ? "home.tag" : "home.localTag")}</p>
                <form
                  className="composer"
                  onSubmit={(e) => {
                    e.preventDefault();
                    if (hits.length) open(hits[0]);
                    else if (examples.length) void openSample(examples[0].id);
                    else if (net.online)
                      location.href =
                        site + "#/search/" + encodeURIComponent(query.trim());
                  }}
                >
                  <Search size={20} />
                  <input
                    value={query}
                    onChange={(e) => setQuery(e.target.value)}
                    placeholder={t("home.searchHint")}
                    aria-label={t("moji.search")}
                  />
                  {query && (
                    <button
                      type="button"
                      aria-label={t("home.close")}
                      onClick={() => setQuery("")}
                    >
                      <X size={16} />
                    </button>
                  )}
                  <button
                    type="submit"
                    aria-label={t("moji.search")}
                    disabled={!term}
                  >
                    <ArrowRight size={18} />
                  </button>
                </form>
              </div>
              <div className="shortcuts">
                <button onClick={() => nav("import")}>
                  <FolderPlus />
                  <span>
                    {t("home.import")}
                    <small>CBZ · CBR</small>
                  </span>
                  <ChevronRight />
                </button>
                {net.online ? (
                  <a
                    href={
                      site +
                      (term
                        ? "#/search/" + encodeURIComponent(query.trim())
                        : "#/rank")
                    }
                  >
                    <Compass />
                    <span>
                      {t(term ? "home.searchWeb" : "home.rank")}
                      <small>moji.lilyco42.top</small>
                    </span>
                    <ArrowUpRight />
                  </a>
                ) : (
                  <button onClick={() => nav("shelf")}>
                    <LibraryBig />
                    <span>
                      {t("home.shelf")}
                      <small>{t("home.local")}</small>
                    </span>
                    <ChevronRight />
                  </button>
                )}
              </div>
              {!!hits.length && (
                <>
                  <div className="section-head">
                    <h2>{t(term ? "home.shelf" : "home.continue")}</h2>
                    <button onClick={() => nav("shelf")}>
                      {t("home.more")} <ChevronRight size={14} />
                    </button>
                  </div>
                  <div className="resume-grid">
                    {hits.slice(0, term ? 12 : 3).map((b) => (
                      <button key={b.id} onClick={() => open(b)}>
                        <img src={pageUrl(b.id, 1)} alt="" />
                        <span>
                          {b.title}
                          <small>
                            {progress(b.id) || 1} / {b.pages}
                          </small>
                          <progress max={b.pages} value={progress(b.id)} />
                        </span>
                      </button>
                    ))}
                  </div>
                </>
              )}
              {!!examples.length && (
                <>
                  <div className="section-head">
                    <h2>{t("home.picks")}</h2>
                    <small>{t("home.bundled")}</small>
                  </div>
                  <div className="covers">
                    {examples.map((e) => (
                      <button
                        key={e.id}
                        disabled={!!busy}
                        onClick={() => void openSample(e.id)}
                        title={e.author + " · " + e.license}
                      >
                        <div>
                          <img src={"/editions/" + e.id + ".webp"} alt="" />
                          <span>
                            {busy === e.id ? (
                              <LoaderCircle
                                size={16}
                                className="animate-spin"
                              />
                            ) : (
                              <BookOpenCheck size={13} />
                            )}{" "}
                            {e.pages} {t("home.pages")}
                          </span>
                        </div>
                        <strong>{zh ? e.zh : e.en}</strong>
                        <small>{e.author}</small>
                      </button>
                    ))}
                  </div>
                </>
              )}
              {net.online && (
                <>
                  <div className="section-head">
                    <h2>{t("home.cloud")}</h2>
                    <a href={site}>
                      {t("home.site")} <ArrowUpRight size={14} />
                    </a>
                  </div>
                  <div className="mirror-list">
                    {links.map((item) => (
                      <a key={item.id} href={item.quarkUrl}>
                        <CloudDownload size={18} />
                        <strong>{item.title}</strong>
                        <small>
                          {item.pages} {t("home.pages")} · CBZ
                        </small>
                        <ArrowUpRight size={16} />
                      </a>
                    ))}
                  </div>
                </>
              )}
              {term && !examples.length && !hits.length && !links.length && (
                <p className="nothing">{t("moji.noMatch")}</p>
              )}
              <p className="fine">{t("home.credits")}</p>
            </div>
          )}
          <div hidden={tab !== "import"}>{importer}</div>
          {children}
        </div>
      </main>
    </div>
  );
}
