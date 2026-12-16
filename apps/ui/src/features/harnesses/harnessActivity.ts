/**
 * Harness updates and installs on the computer in front, for the sidebar's
 * pill (ADR-161), as T3 Code's provider update pill shows them: what runs
 * now, and for a moment how it ended. A failure, an update that still needs
 * doing, and a run this app lost track of stay until opened.
 *
 * It listens to the front's own frames, so it follows a run whoever started
 * it (this page, Update all, another device) without opening anything, and
 * keeps each run's log (`harnessLogs`) so the pill can open it after the
 * page that showed it is gone. A run whose end is not heard settles: past
 * the daemon's own limit, or when the same connection comes back (its end
 * may have been sent while it was down).
 */

import { useSyncExternalStore } from "react";

import type {
  HarnessKind,
  HarnessSetupEvent,
  HarnessUpdateEvent,
  HarnessUpdateOutcome,
} from "@/gen";
import { onHarnessFrame, onHarnessSetupFrame } from "@/lib/client/frames";
import type { ReadyInfo } from "@/lib/client/types";
import { onClientChange } from "@/lib/store/appStore";

import { logFinished, logLine, logStarted } from "./harnessLogs";

export type HarnessRunKind = "update" | "install";

/** How a run ended, as the pill words it. */
export type HarnessRunEnd = "done" | "current" | "failed" | "outdated" | "lost";

export type HarnessActivity = {
  /** Harnesses with an update or install running, in the order they started. */
  running: ReadonlyArray<{ harness: HarnessKind; kind: HarnessRunKind }>;
  /** The last run that ended, until it fades (success) or is opened (anything else). */
  last: { harness: HarnessKind; kind: HarnessRunKind; ok: boolean; end: HarnessRunEnd } | null;
};

/** How long a finished run stays in the pill. */
export const FINISHED_VISIBLE_MS = 6_000;

/**
 * How long a run may go without its end before the pill stops showing it as
 * running: longer than the daemon's own 15-minute limit on an update or an
 * install, which ends either with a `finished`.
 */
export const RUN_UNHEARD_MS = 17 * 60_000;

const empty: HarnessActivity = { running: [], last: null };
let state = empty;
const listeners = new Set<() => void>();
let fade: ReturnType<typeof setTimeout> | null = null;
const unheard = new Map<HarnessKind, ReturnType<typeof setTimeout>>();

/** The front machine's key for its kept logs; set by the fleet store. */
let frontMachine: () => string = () => "@this";

export function setActivityMachine(resolve: () => string): void {
  frontMachine = resolve;
}

function set(next: HarnessActivity): void {
  state = next;
  for (const listener of [...listeners]) listener();
}

function watchUnheard(harness: HarnessKind): void {
  const timer = unheard.get(harness);
  if (timer) clearTimeout(timer);
  unheard.set(
    harness,
    setTimeout(() => {
      unheard.delete(harness);
      const run = state.running.find((candidate) => candidate.harness === harness);
      if (run) ended(harness, run.kind, false, "lost");
    }, RUN_UNHEARD_MS),
  );
}

function started(harness: HarnessKind, kind: HarnessRunKind): void {
  watchUnheard(harness);
  if (state.running.some((run) => run.harness === harness)) return;
  set({ ...state, running: [...state.running, { harness, kind }] });
}

function ended(harness: HarnessKind, kind: HarnessRunKind, ok: boolean, end: HarnessRunEnd): void {
  const timer = unheard.get(harness);
  if (timer) clearTimeout(timer);
  unheard.delete(harness);
  if (fade) clearTimeout(fade);
  fade = null;
  set({
    running: state.running.filter((run) => run.harness !== harness),
    last: { harness, kind, ok, end },
  });
  if (ok) {
    fade = setTimeout(() => {
      fade = null;
      if (state.last?.harness === harness && state.last.ok) set({ ...state, last: null });
    }, FINISHED_VISIBLE_MS);
  }
}

function updateEnd(ok: boolean, outcome: HarnessUpdateOutcome | undefined): HarnessRunEnd {
  // Nothing was installed: the pill says it is up to date, not "updated".
  if (ok) return outcome === "already_current" ? "current" : "done";
  return outcome === "still_outdated" ? "outdated" : "failed";
}

/** Applies one update frame from the computer in front. */
export function applyUpdateFrame(event: HarnessUpdateEvent): void {
  const machine = frontMachine();
  if (event.type === "output") {
    if (!state.running.some((run) => run.harness === event.harness)) {
      logStarted(machine, event.harness, "update");
    }
    logLine(machine, event.harness, "update", event.line);
    started(event.harness, "update");
    return;
  }
  logFinished(machine, event.harness, "update", {
    ok: event.ok,
    message: event.message,
    ...(event.outcome ? { outcome: event.outcome } : {}),
    ...(event.reason ? { reason: event.reason } : {}),
  });
  ended(event.harness, "update", event.ok, updateEnd(event.ok, event.outcome));
}

/** Applies one setup frame from the computer in front; sign-ins are not shown. */
export function applySetupFrame(event: HarnessSetupEvent): void {
  if (event.type === "prompt" || event.step !== "install") return;
  const machine = frontMachine();
  if (event.type === "started") {
    logStarted(machine, event.harness, "install");
    started(event.harness, "install");
    return;
  }
  if (event.type === "output") {
    logLine(machine, event.harness, "install", event.line);
    started(event.harness, "install");
    return;
  }
  const ok = event.outcome === "done";
  logFinished(machine, event.harness, "install", { ok, message: event.message });
  ended(event.harness, "install", ok, ok ? "done" : "failed");
}

/**
 * The connection to the computer in front came back: what ran may have
 * ended while it was down. Those runs settle as "lost track"; one still
 * running shows again with its next line.
 */
export function settleUnheard(): void {
  const [first] = state.running;
  if (!first) return;
  for (const timer of unheard.values()) clearTimeout(timer);
  unheard.clear();
  if (fade) clearTimeout(fade);
  fade = null;
  set({ running: [], last: { harness: first.harness, kind: first.kind, ok: false, end: "lost" } });
}

/** The pill was opened: what it showed has been seen. */
export function dismissHarnessActivity(): void {
  if (state.last && !state.last.ok) set({ ...state, last: null });
}

let stop: (() => void) | null = null;
/** The front client's handshake listener. */
let stopReady: (() => void) | null = null;
/** The client `stopReady` listens to. */
let followed: ReadySource | null = null;

/** What this listens to on the front's client. */
type ReadySource = { onReady?: (listener: (info: ReadyInfo) => void) => () => void };

/**
 * Follows the handshakes of the client in front: a reconnect of that same
 * client settles what ran while it was down (`settleUnheard`).
 */
export function followHarnessClient(client: ReadySource | null | undefined): void {
  if (client && client === followed) return;
  stopReady?.();
  stopReady = null;
  followed = client ?? null;
  if (typeof client?.onReady !== "function") return;
  stopReady = client.onReady((info) => {
    if (info.reconnected) settleUnheard();
  });
}

/** Starts listening once, however many sidebars mount. */
export function ensureHarnessActivity(): void {
  if (stop) return;
  const stops = [
    onHarnessFrame((event) => applyUpdateFrame(event)),
    onHarnessSetupFrame((event) => applySetupFrame(event)),
    // Another computer came to the front: these were the last one's, and
    // its handshakes are the ones to follow now.
    onClientChange((client) => {
      resetHarnessActivity();
      followHarnessClient(client);
    }),
  ];
  stop = () => {
    for (const each of stops) each();
    followHarnessClient(null);
  };
}

function resetHarnessActivity(): void {
  if (fade) clearTimeout(fade);
  fade = null;
  for (const timer of unheard.values()) clearTimeout(timer);
  unheard.clear();
  set(empty);
}

/** The activity now. */
export function getHarnessActivity(): HarnessActivity {
  return state;
}

export function useHarnessActivity(): HarnessActivity {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => state,
    () => state,
  );
}

/** Test hook. */
export function resetHarnessActivityForTests(): void {
  stop?.();
  stop = null;
  resetHarnessActivity();
}
