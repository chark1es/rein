/**
 * The iPhone's glance surfaces (ADR-118): a home-screen widget and a Live
 * Activity that show which agents need you and which are working.
 *
 * Both are drawn by an iOS extension that cannot run the shared UI, so the
 * app hands the shell a small snapshot, already worded in the app's language,
 * whenever the connected machine's thread list changes. The shell writes it
 * where the widget reads it (an App Group) and starts, updates or ends the
 * one Live Activity from it.
 *
 * The snapshot only ever holds what a phone alert already shows (ADR-051):
 * thread titles, project names and a state word. No prompt, reply or output.
 * It is only as fresh as the last time the app ran; the extension greys it
 * and says so once it is old (see `GlanceSnapshot.staleAfter` in Swift).
 */

import { isDemoMode } from "@/features/demo/demoMode";
import type { ThreadSummary } from "@/gen";
import { APP_RESUMED_EVENT } from "@/lib/client/client";
import { i18n } from "@/lib/i18n";
import { isSettled, isSnoozed, isWorking, needsAttention } from "@/lib/inbox";
import { deviceAlertsPlatform } from "@/lib/platform/push";
import { tauriInternals } from "@/lib/platform/tauri";
import { store } from "@/lib/store/appStore";
import { everyThreadScoped, type MachineKey } from "@/lib/store/machines";

/** Rows the widget and the Live Activity can show; the large widget's limit. */
export const GLANCE_ROWS = 4;
const LIVE_ACTIVITY_KEY = "rein.glance.liveActivity";

export type GlanceState = "approval" | "attention" | "working";

export type GlanceRow = {
  id: string;
  title: string;
  /** "project · state word", ready to draw. */
  detail: string;
  state: GlanceState;
  /** Opens the thread: the same link a phone alert uses. */
  url: string;
};

/** The shape the Swift side decodes (`GlanceSnapshot`); keep both in step. */
export type GlanceSnapshot = {
  v: 1;
  /** When the app wrote it, in milliseconds since the epoch. */
  at: number;
  needsYou: number;
  working: number;
  /** "2 need you · 3 working", or the empty sentence. */
  headline: string;
  rows: GlanceRow[];
  words: { empty: string; stale: string; title: string };
};

function folder(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

function stateOf(thread: ThreadSummary, now: number): GlanceState | null {
  if (thread.parent_thread_id) return null;
  if (isSettled(thread) || isSnoozed(thread, now)) return null;
  if (thread.agent_state === "awaiting_approval") return "approval";
  if (needsAttention(thread, now)) return "attention";
  if (isWorking(thread)) return "working";
  return null;
}

const ORDER: Record<GlanceState, number> = { approval: 0, attention: 1, working: 2 };

/**
 * The snapshot for one machine's threads: everything that needs the person
 * first (approvals, then the rest), then what is working, newest activity
 * first within each.
 */
export function buildGlance(
  threads: Record<string, ThreadSummary>,
  now: number,
  t: (key: string, options?: Record<string, unknown>) => string = (key, options) =>
    String(i18n.t(key as never, options as never)),
): GlanceSnapshot {
  const listed = Object.values(threads)
    .map((thread) => ({ thread, state: stateOf(thread, now) }))
    .filter((entry): entry is { thread: ThreadSummary; state: GlanceState } => entry.state !== null)
    .sort(
      (a, b) =>
        ORDER[a.state] - ORDER[b.state] ||
        Date.parse(b.thread.last_activity) - Date.parse(a.thread.last_activity) ||
        a.thread.thread_id.localeCompare(b.thread.thread_id),
    );
  const needsYou = listed.filter((entry) => entry.state !== "working").length;
  const working = listed.length - needsYou;
  const parts = [
    needsYou > 0 ? t("settings:glance.needsYou", { count: needsYou }) : null,
    working > 0 ? t("settings:glance.working", { count: working }) : null,
  ].filter((part): part is string => part !== null);
  return {
    v: 1,
    at: now,
    needsYou,
    working,
    headline: parts.length > 0 ? parts.join(" · ") : t("settings:glance.empty"),
    rows: listed.slice(0, GLANCE_ROWS).map(({ thread, state }) => ({
      id: thread.thread_id,
      title: thread.title.trim() || t("settings:glance.untitled"),
      detail: `${folder(thread.workspace_path)} · ${t(`settings:glance.state.${state}`)}`,
      state,
      url: `rein://thread/${encodeURIComponent(thread.thread_id)}`,
    })),
    words: {
      empty: t("settings:glance.empty"),
      stale: t("settings:glance.stale"),
      title: t("settings:glance.title"),
    },
  };
}

/** What `glanceThreads` reads: the store's fields for every connected computer. */
type GlanceSource = {
  focus?: MachineKey | null;
  threads: Record<string, ThreadSummary>;
  lastSyncAt: number | null;
  elsewhere?: Record<
    MachineKey,
    { threads: Record<string, ThreadSummary>; lastSyncAt: number | null }
  >;
};

/**
 * The threads the widget shows: every connected computer's (ADR-115), so a
 * thread that needs the person on a computer in the background is on the
 * Home Screen too. With more than one computer their ids are scoped, so the
 * row's link opens the thread on its own computer and two computers' equal
 * ids never merge. `null` until some computer has sent its list: an empty
 * snapshot then would say nothing runs when something may.
 */
export function glanceThreads(state: GlanceSource): Record<string, ThreadSummary> | null {
  const others = Object.values(state.elsewhere ?? {});
  if (state.lastSyncAt === null && others.every((slice) => slice.lastSyncAt === null)) return null;
  return others.length === 0 ? state.threads : everyThreadScoped(state);
}

/** What the iOS shell can show. Every field is false off iOS or in an older shell. */
export type GlanceSupport = {
  /** The widget extension is in this build and the App Group is reachable. */
  widgets: boolean;
  /** This build can start a Live Activity (iOS 16.1 or later, extension present). */
  liveActivities: boolean;
  /** The person allows rein's Live Activities in iOS Settings. */
  liveActivitiesAllowed: boolean;
};

const NONE: GlanceSupport = { widgets: false, liveActivities: false, liveActivitiesAllowed: false };

export async function glanceSupport(): Promise<GlanceSupport> {
  const shell = tauriInternals();
  if (!shell || deviceAlertsPlatform() !== "ios") return NONE;
  try {
    const status = await shell.invoke<Partial<GlanceSupport>>("glance_status");
    return {
      widgets: status.widgets === true,
      liveActivities: status.liveActivities === true,
      liveActivitiesAllowed: status.liveActivitiesAllowed === true,
    };
  } catch {
    return NONE;
  }
}

/** The Live Activity switch; off by default, like Android's Live Updates. */
export function glanceLiveActivityEnabled(): boolean {
  try {
    return window.localStorage.getItem(LIVE_ACTIVITY_KEY) === "1";
  } catch {
    return false;
  }
}

let resync: (() => void) | null = null;

export function setGlanceLiveActivity(enabled: boolean): void {
  try {
    if (enabled) window.localStorage.setItem(LIVE_ACTIVITY_KEY, "1");
    else window.localStorage.removeItem(LIVE_ACTIVITY_KEY);
  } catch {
    // Without storage the switch applies to this session only.
  }
  resync?.();
}

/** Coalesces a burst of thread updates (a streaming turn) into one write. */
const SYNC_DELAY_MS = 1_000;
/** Well inside the extension's 30-minute staleness limit. */
const REFRESH_MS = 5 * 60_000;

let warnedSyncFailure = false;

/**
 * Keeps the shell's snapshot in step with the connected machine's threads.
 * Only on iOS, only when the build has the extension, and never in demo mode
 * (ADR-069), whose threads are not the person's.
 */
export function startGlance(): void {
  if (resync || deviceAlertsPlatform() !== "ios" || isDemoMode()) return;
  const shell = tauriInternals();
  if (!shell) return;
  resync = () => undefined;
  void glanceSupport().then((support) => {
    if (!support.widgets && !support.liveActivities) return;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let lastThreads: unknown = null;
    let lastSent = "";
    const send = (force: boolean) => {
      timer = null;
      const threads = glanceThreads(store.getState());
      if (threads === null) return;
      const snapshot = buildGlance(threads, Date.now());
      const liveActivity = glanceLiveActivityEnabled();
      // The time alone changing is not news; the rows, words or switch are.
      const key = JSON.stringify({ ...snapshot, at: 0, liveActivity });
      if (!force && key === lastSent) return;
      lastSent = key;
      void shell.invoke("glance_sync", { snapshot, liveActivity }).catch((error: unknown) => {
        // The widget just keeps its last snapshot; nothing for the person to
        // do. Say why once for whoever reads the log, not on every write.
        if (warnedSyncFailure) return;
        warnedSyncFailure = true;
        console.warn("rein: the glance snapshot was not written", error);
      });
    };
    const schedule = () => {
      const threads = glanceThreads(store.getState());
      if (threads === lastThreads) return;
      lastThreads = threads;
      if (timer === null) timer = setTimeout(() => send(false), SYNC_DELAY_MS);
    };
    resync = () => {
      if (timer) clearTimeout(timer);
      send(true);
    };
    store.subscribe(schedule);
    schedule();
    // Coming back to the app, and every few minutes while it is on screen,
    // refreshes the time the widget shows, so a quiet machine does not look
    // stale while the app is open.
    window.addEventListener(APP_RESUMED_EVENT, () => send(true));
    setInterval(() => {
      if (document.visibilityState === "visible") send(true);
    }, REFRESH_MS);
  });
}
