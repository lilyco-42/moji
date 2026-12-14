import { useCallback, useEffect, useRef, useState } from "react";

export const site = "https://moji.lilyco42.top/";
export type Mirror = {
  id: string;
  title: string;
  pages: number;
  quarkUrl: string;
};
export function cleanIndex(raw: unknown): Mirror[] {
  if (!Array.isArray(raw)) throw Error("Invalid index");
  const items = raw
    .filter(
      (v) =>
        v &&
        typeof v.title === "string" &&
        typeof v.id === "string" &&
        /^[\w-]+$/.test(v.id) &&
        Number.isSafeInteger(v.pages) &&
        v.pages > 0 &&
        typeof v.quarkUrl === "string" &&
        /^https:\/\/pan\.quark\.cn\/s\/[\w-]+$/.test(v.quarkUrl),
    )
    .slice(0, 100);
  if (raw.length && !items.length) throw Error("No valid entries");
  return items;
}

export function useNetwork() {
  const [items, setItems] = useState<Mirror[] | null>(null);
  const [forced, setForced] = useState(() => {
    try {
      return localStorage.getItem("moji.offline") === "1";
    } catch {
      return false;
    }
  });
  useEffect(() => {
    try {
      localStorage.setItem("moji.offline", forced ? "1" : "0");
    } catch {}
  }, [forced]);
  const [checking, setChecking] = useState(false);
  const generation = useRef(0);
  const check = useCallback(async () => {
    const id = ++generation.current;
    if (forced || !navigator.onLine) {
      setItems(null);
      setChecking(false);
      return;
    }
    const abort = new AbortController();
    const timer = setTimeout(() => abort.abort(), 4500);
    setChecking(true);
    try {
      const res = await fetch(site + "api/offline-index", {
        credentials: "omit",
        redirect: "error",
        cache: "no-store",
        signal: abort.signal,
      });
      if (!res.ok) throw Error();
      const data = cleanIndex(await res.json());
      if (id === generation.current) setItems(data);
    } catch {
      if (id === generation.current) setItems(null);
    } finally {
      clearTimeout(timer);
      if (id === generation.current) setChecking(false);
    }
  }, [forced]);
  useEffect(() => {
    const initial = setTimeout(check, 0);
    const revisit = () => {
      if (!document.hidden) void check();
    };
    const timer = setInterval(revisit, 60000);
    window.addEventListener("offline", check);
    window.addEventListener("online", check);
    document.addEventListener("visibilitychange", revisit);
    return () => {
      generation.current++;
      clearTimeout(initial);
      clearInterval(timer);
      window.removeEventListener("offline", check);
      window.removeEventListener("online", check);
      document.removeEventListener("visibilitychange", revisit);
    };
  }, [check]);
  return {
    items,
    online: items !== null && !forced,
    check,
    checking,
    forced,
    setForced,
  };
}
