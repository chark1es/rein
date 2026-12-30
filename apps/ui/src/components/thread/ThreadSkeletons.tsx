import { createContext, type ReactNode, useContext, useState } from "react";
import { useTranslation } from "react-i18next";

import { LOADING_DELAY_MS, LoadingState, Skeleton } from "@/components/ui/skeleton";

/**
 * When the mounted thread view started waiting for a thread (its code, then
 * its data), so handing off from `lazyPanes`'s Suspense fallback to
 * `ThreadPane`'s own data skeleton never restarts the 180 ms reveal delay.
 * One clock lives in the lazy `ThreadPane` wrapper, which stays mounted
 * through the handoff; leaving the view drops it, and switching threads or
 * finishing a load starts it afresh, so nothing outlives the view.
 */
export type ThreadLoadClock = {
  /** When `threadId` started loading in this view; starts it now if new. */
  startedAt: (threadId: string, now?: number) => number;
  /** The thread loaded (or failed): its next load waits the full delay. */
  clear: (threadId: string) => void;
};

export function createThreadLoadClock(): ThreadLoadClock {
  let current: { threadId: string; at: number } | null = null;
  return {
    startedAt(threadId, now = Date.now()) {
      if (current?.threadId !== threadId) current = { threadId, at: now };
      return current.at;
    },
    clear(threadId) {
      if (current?.threadId === threadId) current = null;
    },
  };
}

const ThreadLoadClockContext = createContext<ThreadLoadClock | null>(null);

/** Gives the thread view one load clock for as long as it stays mounted. */
export function ThreadLoadClockProvider({ children }: { children: ReactNode }) {
  const [clock] = useState(createThreadLoadClock);
  return <ThreadLoadClockContext value={clock}>{children}</ThreadLoadClockContext>;
}

export function useThreadLoadClock(): ThreadLoadClock | null {
  return useContext(ThreadLoadClockContext);
}

/** The delay left before `elapsed` ms of waiting shows the skeleton. */
export function remainingDelay(startedAt: number, now: number = Date.now()): number {
  return Math.max(0, LOADING_DELAY_MS - (now - startedAt));
}

/**
 * The reveal delay for a skeleton mounting now, worked out once per mount:
 * the CSS animation starts at mount, so its delay must not change on a later
 * render (a shorter `animation-delay` would show the skeleton at once).
 */
export function useThreadLoadDelay(threadId: string): number {
  const clock = useThreadLoadClock();
  const [delay] = useState(() =>
    clock ? remainingDelay(clock.startedAt(threadId)) : LOADING_DELAY_MS,
  );
  return delay;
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
  const { t } = useTranslation("threadShell");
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
  const delayMs = useThreadLoadDelay(threadId);
  return (
    <>
      <ThreadHeaderSkeleton delayMs={delayMs} />
      <ThreadStreamSkeleton delayMs={delayMs} />
      <ThreadComposerSkeleton delayMs={delayMs} />
    </>
  );
}

/** The stream placeholder under a loaded header, on the same clock. */
export function ThreadLoadingStream({ threadId }: { threadId: string }) {
  return <ThreadStreamSkeleton delayMs={useThreadLoadDelay(threadId)} />;
}
