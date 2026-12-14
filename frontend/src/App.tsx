import { useState, useEffect } from "react";
import { MojiView } from "@/components/views/moji-view";
import { boot } from "@/lib/api";
import { useI18n } from "@/lib/i18n";
import "./paper.css";

export default function App() {
  const { t } = useI18n();
  const [state, setState] = useState("boot");
  useEffect(() => {
    let live = true;
    boot()
      .then(() => live && setState("ready"))
      .catch(() => live && setState("error"));
    return () => {
      live = false;
    };
  }, []);
  if (state === "ready") return <MojiView />;
  return (
    <main className="starting">
      {state === "boot" ? (
        t("moji.connecting")
      ) : (
        <button onClick={() => location.reload()}>
          {t("moji.bootFailed")} · {t("moji.refresh")}
        </button>
      )}
    </main>
  );
}
