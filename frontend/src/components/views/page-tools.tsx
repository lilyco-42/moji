import {
  forwardRef,
  useState,
  useEffect,
  useRef,
  type ImgHTMLAttributes,
  type PointerEvent,
} from "react";
import { readerFetch, pageUrl } from "@/lib/moji";
import { useI18n } from "@/lib/i18n";
import { Button } from "@/components/ui/button";
import { toast } from "sonner";

type Box = { x: number; y: number; w: number; h: number; text?: string };
export type Notes = Record<number, Box[]>;
const languages = { jpn: "ja", eng: "en", kor: "ko", chi_sim: "zh-CN" };
type Language = keyof typeof languages;
function paint(
  img: HTMLImageElement,
  boxes: Box[],
  canvas = document.createElement("canvas"),
) {
  const width = (canvas.width = img.naturalWidth),
    height = (canvas.height = img.naturalHeight);
  const ctx = canvas.getContext("2d")!;
  ctx.drawImage(img, 0, 0);
  for (const box of boxes) {
    const x = width * box.x,
      y = height * box.y,
      w = width * box.w,
      h = height * box.h;
    ctx.fillStyle = "#fff";
    ctx.fillRect(x, y, w, h);
    if (!box.text) continue;
    const letters = Array.from(box.text);
    const size = Math.min(
      h * 0.72,
      w * 0.9,
      Math.sqrt((w * h) / (letters.length + 1)) * 0.8,
    );
    const cols = Math.max(1, Math.floor((w * 0.95) / size));
    const rows = Math.ceil(letters.length / cols);
    ctx.fillStyle = "#161616";
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.font = size + "px sans-serif";
    for (let i = 0; i < rows; i++)
      ctx.fillText(
        letters.slice(i * cols, (i + 1) * cols).join(""),
        x + w / 2,
        y + (h * (i + 0.5)) / rows,
        w,
      );
  }
  return canvas;
}
export const MarkedPage = forwardRef<
  HTMLImageElement,
  ImgHTMLAttributes<HTMLImageElement> & { marks?: Box[] }
>(({ marks, src, ...props }, ref) => {
  const [url, setUrl] = useState("");
  useEffect(() => {
    setUrl("");
    if (!marks?.length || !src) return;
    const img = new Image();
    let alive = true,
      blobUrl = "";
    img.onload = () =>
      paint(img, marks).toBlob((blob) => {
        if (blob && alive) {
          blobUrl = URL.createObjectURL(blob);
          setUrl(blobUrl);
        }
      });
    img.src = src;
    return () => {
      alive = false;
      img.onload = null;
      if (blobUrl) URL.revokeObjectURL(blobUrl);
    };
  }, [src, marks]);
  return <img {...props} ref={ref} src={url || src} />;
});
async function recognize(img: HTMLImageElement, box: Box, lang: Language) {
  const c = document.createElement("canvas");
  const w = img.naturalWidth,
    h = img.naturalHeight;
  c.width = Math.ceil(box.w * w);
  c.height = Math.ceil(box.h * h);
  c.getContext("2d")!.drawImage(img, -box.x * w, -box.y * h);
  const { createWorker, PSM } = await import("tesseract.js");
  const root = location.origin + "/ocr";
  const worker = await createWorker(lang, 1, {
    workerPath: root + "/worker.min.js",
    corePath: root + "/tesseract-core-lstm.wasm.js",
    workerBlobURL: false,
    langPath: root,
    cacheMethod: "none",
    gzip: true,
  });
  try {
    await worker.setParameters({ tessedit_pageseg_mode: PSM.SINGLE_BLOCK });
    return (await worker.recognize(c)).data.text.trim();
  } finally {
    await worker.terminate();
  }
}
export function PageTools({
  book,
  page,
  notes,
  change,
}: {
  book: string;
  page: number;
  notes: Notes;
  change: (value: Notes) => void;
}) {
  const { t, lang } = useI18n();
  const endpoint = "/api/reader/overlays/" + encodeURIComponent(book);
  const dialog = useRef<HTMLDialogElement>(null),
    canvas = useRef<HTMLCanvasElement>(null);
  const start = useRef<number[] | null>(null);
  const [ready, setReady] = useState(false),
    [busy, setBusy] = useState(false);
  const [original, setOriginal] = useState<HTMLImageElement>();
  const [draft, setDraft] = useState<Box[]>([]);
  const [box, select] = useState<Box>();
  const [source, setSource] = useState<Language>("jpn"),
    [dest, setDest] = useState<Language>(lang === "en" ? "eng" : "chi_sim");
  const [input, setInput] = useState(""),
    [output, setOutput] = useState(""),
    [error, setError] = useState("");
  useEffect(() => {
    let live = true;
    readerFetch(endpoint)
      .then(async (res) => {
        if (!res.ok) throw Error();
        const value = await res.json();
        if (live) {
          change(value);
          setReady(true);
        }
      })
      .catch(() => {
        if (live) toast.error(t("home.fail"));
      });
    return () => {
      live = false;
    };
  }, [endpoint, change, t]);
  useEffect(() => {
    if (original && canvas.current) paint(original, draft, canvas.current);
  }, [draft, original]);
  function open() {
    const img = new Image();
    img.onload = () => {
      setOriginal(img);
      setDraft(notes[page] ?? []);
      select(undefined);
      setInput("");
      setOutput("");
      setError("");
      dialog.current?.showModal();
    };
    img.onerror = () => toast.error(t("home.fail"));
    img.src = pageUrl(book, page);
  }
  function point(e: PointerEvent<HTMLCanvasElement>) {
    const r = e.currentTarget.getBoundingClientRect();
    return [
      Math.min(1, Math.max(0, (e.clientX - r.left) / r.width)),
      Math.min(1, Math.max(0, (e.clientY - r.top) / r.height)),
    ];
  }
  function drag(e: PointerEvent<HTMLCanvasElement>) {
    if (!start.current) return;
    const [a, b] = start.current,
      [x, y] = point(e);
    select({
      x: Math.min(x, a),
      y: Math.min(y, b),
      w: Math.abs(x - a),
      h: Math.abs(y - b),
    });
  }
  async function run(action: () => Promise<void>) {
    setBusy(true);
    setError("");
    try {
      await action();
    } catch {
      setError(t("home.fail"));
    } finally {
      setBusy(false);
    }
  }
  async function translate() {
    if (new TextEncoder().encode(input).length > 480) {
      setError(t("home.limit"));
      return;
    }
    const q = new URLSearchParams({
      q: input,
      langpair: languages[source] + "|" + languages[dest],
    });
    const res = await fetch("https://api.mymemory.translated.net/get?" + q, {
      credentials: "omit",
      referrerPolicy: "no-referrer",
      signal: AbortSignal.timeout(12000),
    });
    const data = await res.json();
    if (
      !res.ok ||
      Number(data.responseStatus) !== 200 ||
      !data.responseData?.translatedText
    )
      throw Error();
    setOutput(data.responseData.translatedText);
  }
  async function save() {
    const next = { ...notes, [page]: draft };
    const result = await readerFetch(endpoint, {
      method: "POST",
      body: JSON.stringify(next),
    });
    if (!result.ok) throw Error();
    change(next);
    dialog.current?.close();
  }
  const valid = box && box.w > 0.002 && box.h > 0.002;
  const options = Object.entries(languages).map(([key, value]) => (
    <option value={key} key={key}>
      {value}
    </option>
  ));
  return (
    <>
      <Button size="sm" variant="outline" disabled={!ready} onClick={open}>
        {t("home.tools")}
      </Button>
      <dialog
        className="workshop"
        ref={dialog}
        aria-label={t("home.tools")}
        onClose={() => setOriginal(undefined)}
      >
        <div className="edit-grid">
          <div
            style={{
              position: "relative",
              margin: "auto",
              width: "fit-content",
              maxWidth: "100%",
            }}
          >
            <canvas
              ref={canvas}
              onPointerDown={(e) => {
                if (busy) return;
                e.currentTarget.setPointerCapture(e.pointerId);
                start.current = point(e);
                select(undefined);
              }}
              onPointerMove={drag}
              onPointerUp={(e) => {
                drag(e);
                start.current = null;
              }}
              onPointerCancel={() => {
                start.current = null;
              }}
            />
            {box && (
              <div
                style={{
                  position: "absolute",
                  pointerEvents: "none",
                  background: "#379dff44",
                  outline: "2px dashed #0082ff",
                  left: box.x * 100 + "%",
                  top: box.y * 100 + "%",
                  width: box.w * 100 + "%",
                  height: box.h * 100 + "%",
                }}
              />
            )}
          </div>
          <fieldset disabled={busy}>
            <strong>
              {t("home.tools")} · {page}
            </strong>
            <p>{t("home.hint")}</p>
            <button
              disabled={!valid}
              onClick={() => {
                if (box) setDraft([...draft, box]);
                select(undefined);
              }}
            >
              {t("home.mask")}
            </button>{" "}
            <button
              disabled={!draft.length}
              onClick={() => setDraft(draft.slice(0, -1))}
            >
              {t("home.undo")}
            </button>
            <label>
              {t("home.source")}
              <select
                value={source}
                onChange={(e) => setSource(e.target.value as Language)}
              >
                {options}
              </select>
            </label>
            <textarea
              aria-label={t("home.source")}
              value={input}
              onChange={(e) => setInput(e.target.value)}
            />
            <button
              disabled={!valid}
              onClick={() =>
                run(async () => {
                  const text = await recognize(original!, box!, source);
                  if (!text) throw Error();
                  setInput(text);
                  setOutput("");
                })
              }
            >
              {t("home.ocr")}
            </button>{" "}
            <button
              disabled={
                !input.trim() ||
                source === dest ||
                !navigator.onLine ||
                offlineOnly()
              }
              onClick={() => run(translate)}
            >
              {t("home.translate")}
            </button>
            <p>{t("home.privacy")}</p>
            <label>
              {t("home.target")}
              <select
                value={dest}
                onChange={(e) => setDest(e.target.value as Language)}
              >
                {options}
              </select>
            </label>
            <textarea
              aria-label={t("home.target")}
              value={output}
              onChange={(e) => setOutput(e.target.value)}
            />
            <button
              disabled={!valid || !output.trim()}
              onClick={() => {
                if (box) setDraft([...draft, { ...box, text: output.trim() }]);
                select(undefined);
              }}
            >
              {t("home.apply")}
            </button>
            <p role="status">{busy ? t("home.wait") : error}</p>
            <button className="action" onClick={() => run(save)}>
              {t("home.save")}
            </button>{" "}
            <button onClick={() => dialog.current?.close()}>
              {t("home.cancel")}
            </button>
          </fieldset>
        </div>
      </dialog>
    </>
  );
}
function offlineOnly() {
  try {
    return localStorage.getItem("moji.offline") === "1";
  } catch {
    return false;
  }
}
