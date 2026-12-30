import { RotateCcwIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import type { ThreadSummary } from "@/gen";
import { continueThread, restartContinueSupported, useApp } from "@/lib/store/appStore";

/**
 * The strip above the composer while a turn a restart of rein cut short waits
 * to continue (ADR-117): what happened, and Continue. It shares the slim
 * usage-limit strip's shape, on a neutral surface, since nothing failed. A
 * harness that cannot resume its conversation says what Continue does
 * instead.
 */
export function RestartContinueBar({ summary }: { summary: ThreadSummary }) {
  const { t } = useTranslation("thread");
  const supported = useApp((state) => restartContinueSupported(state));
  const continuing = useApp((state) => state.pendingActions[summary.thread_id] === "continue");
  const interrupted = summary.restart_interrupted;
  if (!supported || !interrupted || summary.active_turn_id) return null;
  return (
    <div className="q-resume-bar q-restart-bar" role="status" aria-live="polite">
      <RotateCcwIcon className="q-icon s14 q-restart-ic" strokeWidth={1.75} aria-hidden />
      <div className="q-resume-text">
        <span className="q-resume-ttl">{t("restart.cutShort")}</span>
        {interrupted.native_resume ? null : (
          <span className="q-restart-note">{t("restart.noResume")}</span>
        )}
      </div>
      <div className="q-resume-acts">
        <button
          type="button"
          className="q-resume-act primary"
          disabled={continuing}
          onClick={() => void continueThread(summary.thread_id, interrupted.turn_id)}
        >
          <SwapLabel labels={[t("restart.continue"), t("restart.continuing")]} on={continuing} />
        </button>
      </div>
    </div>
  );
}
