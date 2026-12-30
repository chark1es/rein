import "./instructions.css";

import { ScrollTextIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import type { EffectiveInstructions, ThreadSummary } from "@/gen";
import { settingsPath } from "@/lib/settings";
import { getClient, navigate } from "@/lib/store/appStore";
import { cn } from "@/lib/utils";

import { instructionsSupported, readEffective } from "./store";

/**
 * The thread's instructions chip under the composer (ADR-242): whether its
 * conversation holds the person's current instructions, or the update goes
 * with the next message, and what was sent. Shown only while the person has
 * instructions in force or an update is waiting: a thread with nothing to
 * say about them stays quiet.
 */
export function ThreadInstructions({ summary }: { summary: ThreadSummary }) {
  const [view, setView] = useState<EffectiveInstructions | null>(null);

  // Read again when the thread moves on: a turn may have carried the update.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `last_activity` is the trigger
  useEffect(() => {
    const client = getClient();
    if (!instructionsSupported(client)) return;
    let live = true;
    readEffective(client, { harness: summary.harness, threadId: summary.thread_id })
      .then((next) => live && setView(next))
      .catch(() => live && setView(null));
    return () => {
      live = false;
    };
  }, [summary.harness, summary.thread_id, summary.last_activity]);

  if (!view?.thread) return null;
  const pending = view.thread.status === "update_pending";
  const layers = view.blocks.some((block) => block.source !== "core" && block.state === "included");
  if (!pending && !layers) return null;
  return <Chip view={view} pending={pending} />;
}

function Chip({ view, pending }: { view: EffectiveInstructions; pending: boolean }) {
  const { t } = useTranslation("instructions");
  const [showSent, setShowSent] = useState(false);
  const label = pending ? t("thread.pending") : t("thread.current");
  const sent = view.thread?.sent_text ?? null;
  return (
    <Popover>
      <PopoverTrigger className={cn("q-ins-ind", pending && "pending")} aria-label={label}>
        <ScrollTextIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        <SwapLabel className="lbl" labels={[t("thread.label"), t("thread.pending")]} on={pending} />
      </PopoverTrigger>
      <PopoverContent side="top" align="end" className="q-ins-pop">
        <span className="ttl">{label}</span>
        <span className="q-ins-note">
          {pending ? t("thread.pendingBody") : t("thread.currentBody")}
        </span>
        <div className="acts">
          <button
            type="button"
            className="q-link"
            aria-expanded={showSent}
            onClick={() => setShowSent(!showSent)}
          >
            <SwapLabel labels={[t("thread.view"), t("thread.hide")]} on={showSent} />
          </button>
          <button
            type="button"
            className="q-link"
            onClick={() =>
              navigate({
                kind: "placeholder",
                surface: "settings",
                path: settingsPath("instructions"),
              })
            }
          >
            {t("thread.edit")}
          </button>
        </div>
        {showSent ? (
          sent ? (
            <pre className="q-ins-text">{sent}</pre>
          ) : (
            <span className="q-ins-note">
              {view.thread?.sent_fp ? t("thread.notKept") : t("thread.nothingSent")}
            </span>
          )
        ) : null}
      </PopoverContent>
    </Popover>
  );
}
