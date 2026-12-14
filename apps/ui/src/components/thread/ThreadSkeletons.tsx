import { useTranslation } from "react-i18next";

import { LOADING_DELAY_MS, LoadingState, Skeleton } from "@/components/ui/skeleton";

/**
 * Remembers when a thread first entered a loading placeholder (code or data)
 * so handing off from `lazyPanes`'s Suspense fallback to `ThreadPane`'s own
 * data-loading skeleton never restarts the 180 ms reveal delay.
 */
const loadStartedAt = new Map<string, number>();

export function markThreadLoadStart(threadId: string, now: number = Date.now()): number {
  const existing = loadStartedAt.get(threadId);
  if (existing !== undefined) return existing;
  loadStartedAt.set(threadId, now);
  return now;
}

export function remainingThreadLoadDelay(threadId: string, now: number = Date.now()): number {
  const started = loadStartedAt.get(threadId);
  if (started === undefined) return LOADING_DELAY_MS;
  return Math.max(0, LOADING_DELAY_MS - (now - started));
}

export function clearThreadLoadStart(threadId: string): void {
  loadStartedAt.delete(threadId);
}

function waitStyle(delayMs: number | undefined): { animationDelay: string } | undefined {
  if (delayMs === undefined) return undefined;
  const clamped = Math.max(0, Math.round(delayMs));
  return clamped !== LOADING_DELAY_MS ? { animationDelay: `${clamped}ms` } : undefined;
}

/**
 * The header while the thread is first read: bars for the title, the meta
 * line and the state on the right. The stream below announces the load.
 */
export function ThreadHeaderSkeleton({ delayMs }: { delayMs?: number | undefined } = {}) {
  const style = waitStyle(delayMs);
  return (
    <header className="q-th-head">
      <div className="q-th-titles q-skel-wait" style={style}>
        <Skeleton height={12} className="mb-2 w-60" />
        <Skeleton height={10} className="w-90 max-w-full" />
      </div>
      <div className="q-th-state q-skel-wait" style={style}>
        <Skeleton width={72} height={10} />
      </div>
    </header>
  );
}

/**
 * A user message, the agent's reply and two tool rows, at the stream's own
 * column width and spacing. Shared between chunk loading and data loading.
 */
export function ThreadStreamSkeleton({ delayMs }: { delayMs?: number | undefined } = {}) {
  const { t } = useTranslation("thread");
  return (
    <LoadingState label={t("pane.loading")} className="q-stream" delayMs={delayMs}>
      <div className="q-col">
        <div style={{ display: "flex", justifyContent: "flex-end", marginBottom: 32 }}>
          <Skeleton shape="block" width="58%" height={62} style={{ borderRadius: 12 }} />
        </div>
        <Skeleton width={240} height={12} style={{ marginBottom: 10 }} />
        <Skeleton width="92%" height={10} style={{ marginBottom: 10 }} />
        <Skeleton width="84%" height={10} style={{ marginBottom: 10 }} />
        <Skeleton width="66%" height={10} style={{ marginBottom: 14 }} />
        <div style={{ display: "flex", gap: 8, marginBottom: 14 }}>
          <Skeleton shape="block" width={14} height={14} style={{ borderRadius: 4 }} />
          <Skeleton width="54%" height={11} />
        </div>
        <Skeleton shape="block" width="100%" height={76} style={{ marginBottom: 22 }} />
        <div style={{ display: "flex", gap: 8, marginBottom: 14 }}>
          <Skeleton shape="block" width={14} height={14} style={{ borderRadius: 4 }} />
          <Skeleton width="42%" height={11} />
        </div>
        <Skeleton width="88%" height={10} style={{ marginBottom: 10 }} />
        <Skeleton width="72%" height={10} />
      </div>
    </LoadingState>
  );
}

/** The composer dock placeholder at the bottom of a loading thread. */
export function ThreadComposerSkeleton({ delayMs }: { delayMs?: number | undefined } = {}) {
  return (
    <div className="q-dock">
      <div className="q-col q-skel-wait" aria-hidden style={waitStyle(delayMs)}>
        <Skeleton shape="block" height={84} style={{ borderRadius: 12, opacity: 0.6 }} />
      </div>
    </div>
  );
}

/** Complete thread loading placeholder shared across lazy chunk load and data load. */
export function ThreadLoadingSkeleton({ threadId }: { threadId: string }) {
  markThreadLoadStart(threadId);
  const delayMs = remainingThreadLoadDelay(threadId);
  return (
    <>
      <ThreadHeaderSkeleton delayMs={delayMs} />
      <ThreadStreamSkeleton delayMs={delayMs} />
      <ThreadComposerSkeleton delayMs={delayMs} />
    </>
  );
}
