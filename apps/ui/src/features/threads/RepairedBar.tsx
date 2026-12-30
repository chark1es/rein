import { RotateCcwIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import type { ThreadId } from "@/gen";
import { useApp } from "@/lib/store/appStore";
import { useIsRepaired } from "./repaired";

/** Over the message box of a repaired conversation: it takes messages after the next start (ADR-302). */
export function RepairedBar({ threadId, host }: { threadId: ThreadId; host: string }) {
  const { t } = useTranslation("thread");
  const boot = useApp((state) => state.daemonBootId);
  if (!useIsRepaired(boot, threadId)) return null;
  return (
    <div className="q-resume-bar q-restart-bar" role="status">
      <RotateCcwIcon className="q-icon s14 q-restart-ic" strokeWidth={1.75} aria-hidden />
      <div className="q-resume-text">
        <span className="q-resume-ttl">{t("repaired", { host })}</span>
      </div>
    </div>
  );
}
