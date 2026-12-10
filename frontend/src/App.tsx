import * as React from "react";
import { BookOpen, Languages } from "lucide-react";

import { MojiView } from "@/components/views/moji-view";
import { boot } from "@/lib/api";
import { useI18n } from "@/lib/i18n";

/**
 * moji 的外壳：没有侧栏、没有网盘——只有阅读器本身。
 *
 * 令牌握手放在这里做一次（`boot()`），失败时给出可读的提示而不是白屏：最常见的
 * 情况是 Rust 服务还没起来（Electron 冷启动）或者用户直接开了 dist 里的 index.html。
 */
export default function App() {
  const { lang, setLang, t } = useI18n();
  const [error, setError] = React.useState<string | null>(null);
  const [ready, setReady] = React.useState(false);

  React.useEffect(() => {
    let alive = true;
    boot()
      .then(() => alive && setReady(true))
      .catch((err: unknown) => {
        if (!alive) return;
        setError(err instanceof Error ? err.message : String(err));
      });
    return () => {
      alive = false;
    };
  }, []);

  return (
    <div className="min-h-screen bg-background text-foreground">
      <header className="sticky top-0 z-10 border-b bg-background/80 backdrop-blur">
        <div className="mx-auto flex max-w-4xl items-center justify-between gap-3 px-4 py-3">
          <div className="flex items-center gap-2">
            <BookOpen className="h-5 w-5" aria-hidden />
            <span className="font-medium">moji</span>
            <span className="text-xs text-muted-foreground">{t("moji.subtitle")}</span>
          </div>
          <button
            type="button"
            className="flex items-center gap-1 rounded-md border px-2 py-1 text-xs hover:bg-accent"
            onClick={() => setLang(lang === "zh-CN" ? "en" : "zh-CN")}
            title={lang === "zh-CN" ? "Switch to English" : "切换到中文"}
          >
            <Languages className="h-3.5 w-3.5" aria-hidden />
            {lang === "zh-CN" ? "EN" : "中文"}
          </button>
        </div>
      </header>
      <main className="mx-auto max-w-4xl px-4 py-6">
        {error ? (
          <div className="rounded-lg border border-destructive/40 bg-destructive/10 p-4 text-sm">
            <p className="font-medium">{t("moji.bootFailed")}</p>
            <p className="mt-1 text-muted-foreground">{error}</p>
          </div>
        ) : ready ? (
          <MojiView />
        ) : (
          <p className="text-sm text-muted-foreground">{t("moji.connecting")}</p>
        )}
      </main>
    </div>
  );
}
