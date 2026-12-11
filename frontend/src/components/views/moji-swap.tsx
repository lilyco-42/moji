import * as React from "react";
import { Check, Copy, Handshake, Link2, Radio, Send, Users } from "lucide-react";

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
import { Label } from "@/components/ui/label";
import { Textarea } from "@/components/ui/textarea";
import { toast } from "sonner";
import { useI18n } from "@/lib/i18n";
import {
  fetchSwapState,
  swapAnswer,
  swapFinish,
  swapOffer,
  swapWant,
  type SwapState,
} from "@/lib/moji";

/**
 * P2P 换页面板。
 *
 * 信令是手动的：两段 SDP 文本自己传给对方（复制粘贴 / 截图 / 深链都行）。
 * 后端不假设两边能互通 HTTP —— 真能互通的话也不需要 P2P 了。
 * 连上之后，收到的页会直接落进本机缓存，书架里就能读。
 */
export function MojiSwap({ knownBook }: { knownBook?: string }) {
  const { t } = useI18n();
  const [offer, setOffer] = React.useState("");
  const [answerIn, setAnswerIn] = React.useState("");
  const [answerOut, setAnswerOut] = React.useState("");
  const [invite, setInvite] = React.useState("");
  const [book, setBook] = React.useState(knownBook ?? "");
  const [page, setPage] = React.useState("1");
  const [state, setState] = React.useState<SwapState | null>(null);
  const [busy, setBusy] = React.useState<string | null>(null);
  const [copied, setCopied] = React.useState<string | null>(null);

  // 后端把驱动 socket 的活挂在 /state 上：只要面板开着就 500ms 轮一次。
  React.useEffect(() => {
    let alive = true;
    const tick = async () => {
      try {
        const next = await fetchSwapState();
        if (alive) setState(next);
      } catch {
        // 会话还没建或网络抖一下都无所谓，下一轮再来
      }
    };
    void tick();
    const timer = window.setInterval(() => void tick(), 500);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, []);

  const copy = async (text: string, tag: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(tag);
      window.setTimeout(() => setCopied(null), 1500);
    } catch {
      toast.error(t("moji.copyFailed"));
    }
  };

  const run = async (tag: string, fn: () => Promise<void>) => {
    setBusy(tag);
    try {
      await fn();
    } catch (err) {
      toast.error(t("moji.err", { msg: err instanceof Error ? err.message : String(err) }));
    } finally {
      setBusy(null);
    }
  };

  const status = state?.channel
    ? t("moji.swapOn")
    : state?.connected
      ? t("moji.swapHandshaking")
      : t("moji.swapOff");

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2 text-sm">
          <Handshake className="size-4 text-muted-foreground" />
          {t("moji.swapTitle")}
        </CardTitle>
        <CardDescription className="flex items-center gap-2">
          {t("moji.swapHint")}
          <Badge variant={state?.channel ? "default" : "secondary"}>{status}</Badge>
        </CardDescription>
      </CardHeader>

      <CardContent className="grid gap-4 md:grid-cols-2">
        {/* 发起方：生成邀请 → 收 answer */}
        <div className="space-y-2 rounded-md border p-3">
          <div className="flex items-center gap-2 text-xs font-medium">
            <Radio className="size-3.5 text-muted-foreground" />
            {t("moji.swapHost")}
          </div>
          <Button
            size="sm"
            variant="secondary"
            disabled={busy !== null}
            onClick={() =>
              void run("offer", async () => {
                const sdp = await swapOffer();
                setInvite(sdp);
                toast.success(t("moji.swapOfferReady"));
              })
            }
          >
            <Link2 className="size-3.5" />
            {t("moji.swapMakeOffer")}
          </Button>
          <Textarea
            readOnly
            value={invite}
            placeholder={t("moji.swapOfferPlaceholder")}
            className="h-20 font-mono text-[10px]"
          />
          <Button
            size="sm"
            variant="ghost"
            disabled={!invite}
            onClick={() => void copy(invite, "offer")}
          >
            {copied === "offer" ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
            {t("moji.swapCopy")}
          </Button>
          <Label className="pt-1 text-[11px] text-muted-foreground">{t("moji.swapPasteAnswer")}</Label>
          <Textarea
            value={answerIn}
            onChange={(e) => setAnswerIn(e.target.value.trim())}
            placeholder={t("moji.swapAnswerPlaceholder")}
            className="h-16 font-mono text-[10px]"
          />
          <Button
            size="sm"
            disabled={!answerIn || busy !== null}
            onClick={() =>
              void run("finish", async () => {
                await swapFinish(answerIn);
                toast.success(t("moji.swapFinished"));
              })
            }
          >
            {t("moji.swapFinish")}
          </Button>
        </div>

        {/* 对端：吃 offer → 回 answer */}
        <div className="space-y-2 rounded-md border p-3">
          <div className="flex items-center gap-2 text-xs font-medium">
            <Users className="size-3.5 text-muted-foreground" />
            {t("moji.swapGuest")}
          </div>
          <Label className="text-[11px] text-muted-foreground">{t("moji.swapPasteOffer")}</Label>
          <Textarea
            value={offer}
            onChange={(e) => setOffer(e.target.value.trim())}
            placeholder={t("moji.swapOfferPlaceholder")}
            className="h-16 font-mono text-[10px]"
          />
          <Button
            size="sm"
            variant="secondary"
            disabled={!offer || busy !== null}
            onClick={() =>
              void run("answer", async () => {
                const sdp = await swapAnswer(offer);
                setAnswerOut(sdp);
                toast.success(t("moji.swapAnswerReady"));
              })
            }
          >
            {t("moji.swapAccept")}
          </Button>
          <Textarea
            readOnly
            value={answerOut}
            placeholder={t("moji.swapAnswerPlaceholder")}
            className="h-20 font-mono text-[10px]"
          />
          <Button size="sm" variant="ghost" disabled={!answerOut} onClick={() => void copy(answerOut, "answer")}>
            {copied === "answer" ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
            {t("moji.swapCopy")}
          </Button>
        </div>

        {/* 取页 */}
        <div className="flex flex-wrap items-end gap-2 md:col-span-2">
          <div className="space-y-1">
            <Label className="text-[11px] text-muted-foreground">{t("moji.swapBook")}</Label>
            <Input
              value={book}
              onChange={(e) => setBook(e.target.value)}
              placeholder="book-xxxxxxxx"
              className="h-8 w-52 font-mono text-xs"
            />
          </div>
          <div className="space-y-1">
            <Label className="text-[11px] text-muted-foreground">{t("moji.swapPage")}</Label>
            <Input
              value={page}
              onChange={(e) => setPage(e.target.value)}
              className="h-8 w-20 font-mono text-xs"
            />
          </div>
          <Button
            size="sm"
            disabled={!state?.channel || busy !== null}
            onClick={() =>
              void run("want", async () => {
                const n = Number.parseInt(page, 10);
                const sent = await swapWant(book, Number.isFinite(n) ? n : 1);
                toast[sent ? "success" : "error"](
                  sent ? t("moji.swapWanted", { page: String(n) }) : t("moji.swapWantRejected"),
                );
              })
            }
          >
            <Send className="size-3.5" />
            {t("moji.swapWant")}
          </Button>
          <span className="text-[11px] text-muted-foreground">
            {t("moji.swapStats", {
              wants: String(state?.wants ?? 0),
              served: String(state?.served ?? 0),
              got: String(state?.inbox.length ?? 0),
            })}
          </span>
          {/* 多对端：几个人连着要直接看见，否则「我明明只连了一台」会变成排障悬案 */}
          {state && state.peers > 1 ? (
            <span className="text-[11px] text-muted-foreground">
              {t("moji.swapPeers", { n: String(state.peers) })}
            </span>
          ) : null}
          {/* 配额要说出来：配额满了的新对端会被静默跳过（只剩直连），
              不说的话「第三台连不上」会变成悬案 */}
          {state && state.relay_limit > 0 ? (
            <span
              className={
                state.relay_used >= state.relay_limit
                  ? "text-[11px] text-amber-600 dark:text-amber-500"
                  : "text-[11px] text-muted-foreground"
              }
            >
              {t("moji.swapRelayQuota", {
                used: String(state.relay_used),
                limit: String(state.relay_limit),
              })}
            </span>
          ) : null}
          {/* 排队中要说出来：不然「发了没反应」和「在限速排队」看起来一模一样 */}
          {state && state.deferred > 0 ? (
            <span className="text-[11px] text-amber-600 dark:text-amber-500">
              {t("moji.swapDeferred", { n: String(state.deferred) })}
            </span>
          ) : null}
        </div>

        {state && state.log.length > 0 && (
          <div className="md:col-span-2">
            <div className="mb-1 text-[11px] text-muted-foreground">{t("moji.swapLog")}</div>
            <ol className="space-y-0.5 font-mono text-[10px] text-muted-foreground">
              {state.log.map((line, i) => (
                <li key={`${i}-${line}`} className="truncate">
                  · {line}
                </li>
              ))}
            </ol>
          </div>
        )}
      </CardContent>
    </Card>
  );
}
