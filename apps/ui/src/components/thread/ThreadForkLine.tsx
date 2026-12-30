import { GitForkIcon } from "lucide-react";
import { Trans, useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import type { ThreadSummary } from "@/gen";
import { openThread, useApp } from "@/lib/store/appStore";

/**
 * The quiet lineage line under a forked thread's title.
 *
 * The origin is resolved from the thread list so a rename shows here without
 * rewriting the fork. A source that is gone keeps the fact but loses the link.
 */
export function ThreadForkLine({ summary }: { summary: ThreadSummary }) {
  const { t } = useTranslation("thread");
  const forkedFrom = summary.forked_from;
  const originId = forkedFrom?.thread_id ?? null;
  const origin = useApp((state) => (originId ? state.threads[originId] : undefined));

  if (!forkedFrom) return null;
  return (
    <div className="q-fork-line">
      <GitForkIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      {origin ? (
        <Tip lazy label={t("fork.open", { title: origin.title })}>
          <button
            type="button"
            className="q-fork-link"
            onClick={() => openThread(origin.thread_id)}
          >
            <Trans
              t={t}
              i18nKey="fork.from"
              values={{ title: origin.title }}
              components={{ name: <bdi /> }}
            />
          </button>
        </Tip>
      ) : (
        <span>{t("fork.gone")}</span>
      )}
    </div>
  );
}
