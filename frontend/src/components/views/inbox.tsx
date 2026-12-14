import { useCallback, useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { useI18n } from "@/lib/i18n";
import { fetchEnv, importBatch, scanDir } from "@/lib/moji";

export function Inbox({ reload, hasBooks }: { reload: () => Promise<void>; hasBooks: boolean }) {
  const { t } = useI18n();
  const [android, setAndroid] = useState(false);
  const [status, setStatus] = useState("");
  const [busy, setBusy] = useState(false);
  const running = useRef(false);
  const pending = useRef(false);

  const scan = useCallback(async (manual = false) => {
    if (running.current) { pending.current = true; return; }
    running.current = true;
    setBusy(true);
    try {
      do {
        pending.current = false;
        const { files } = await scanDir("@moji-inbox", 0);
        const paths = files.filter(f => !f.on_shelf).map(f => f.path);
        if (!paths.length) {
          if (manual) setStatus(t("inbox.none"));
          continue;
        }
        let ok = 0;
        for (let i = 0; i < paths.length; i += 50) {
          const results = await importBatch(paths.slice(i, i + 50));
          ok += results.filter(r => r.book).length;
        }
        setStatus(t("moji.importDone", { ok, fail: paths.length - ok }));
        await reload();
      } while (pending.current);
    } catch { setStatus(t("inbox.failed")); }
    finally { running.current = false; setBusy(false); }
  }, [reload, t]);

  useEffect(() => {
    let active = true;
    void fetchEnv().then(env => {
      if (!active) return;
      setAndroid(env.platform === "android");
      void scan();
    }).catch(() => { if (active) setStatus(t("inbox.failed")); });
    const focus = () => { if (!document.hidden) void scan(); };
    const changed = (e: Event) => {
      if ((e as CustomEvent).detail === "error") setStatus(t("inbox.failed"));
      else void scan(true);
    };
    window.addEventListener("focus", focus);
    window.addEventListener("moji-inbox", changed);
    return () => {
      active = false;
      window.removeEventListener("focus", focus);
      window.removeEventListener("moji-inbox", changed);
    };
  }, [scan, t]);

  return (
    <section className="space-y-3 rounded-xl border bg-gradient-to-br from-teal-500/10 via-card to-card p-4 text-sm">
      <details open={!hasBooks}>
        <summary className="cursor-pointer font-semibold">{t("inbox.title")}</summary>
      <ol className="list-decimal space-y-1.5 pl-5 leading-relaxed">
        <li>{t("inbox.save")}
          <div className="flex flex-wrap gap-x-4 gap-y-2 py-2 font-medium underline underline-offset-4">
            <a href="https://pan.quark.cn/s/bca2b943137e">Pepper &amp; Carrot</a>
            <a href="https://pan.quark.cn/s/610a7580be9d">Miss Lonely</a>
            <a href="https://moji.lilyco42.top/#/offline">{t("inbox.all")}</a>
          </div>
        </li>
        <li>{t(android ? "inbox.android" : "inbox.desktop")}</li>
        <li>{t("inbox.open")}</li>
      </ol>
      <div className="flex flex-wrap items-center gap-2">
        {android ? <>
          <Button asChild><a href="/moji-native/file">{t("inbox.pick")}</a></Button>
          <Button asChild variant="outline"><a href="/moji-native/folder">{t("inbox.folder")}</a></Button>
          <Button asChild variant="outline"><a href="/moji-native/scan">{t("inbox.refresh")}</a></Button>
          <Button asChild variant="ghost"><a href="/moji-native/stop">{t("inbox.stop")}</a></Button>
        </> : <Button disabled={busy} onClick={() => void scan(true)}>{t(busy ? "moji.scanning" : "inbox.refresh")}</Button>}
        <a className="underline underline-offset-4" href="https://github.com/lilyco-42/moji/releases/latest">{t("inbox.install")}</a>
      </div>
      </details>
      <div role="status" aria-live="polite" className="text-xs">{status}</div>
    </section>
  );
}
