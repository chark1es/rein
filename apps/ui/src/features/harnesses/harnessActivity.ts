/**
 * Harness updates and installs on the computer in front, for the sidebar's
 * pill (ADR-161), as T3 Code's provider update pill shows them: what runs
 * now, and for a moment how it ended. A failure stays until it is opened.
 *
 * It listens to the front's own frames, so it follows a run whoever started
 * it (this page, Update all, another device) without opening anything.
 */

import { useSyncExternalStore } from "react";

import type { HarnessKind, HarnessSetupEvent, HarnessUpdateEvent } from "@/gen";
import { onHarnessFrame, onHarnessSetupFrame } from "@/lib/client/frames";
import { onClientChange } from "@/lib/store/appStore";

export type HarnessRunKind = "update" | "install";

export type HarnessActivity = {
  /** Harnesses with an update or install running, in the order they started. */
  running: ReadonlyArray<{ harness: HarnessKind; kind: HarnessRunKind }>;
  /** The last run that ended, until it fades (success) or is opened (failure). */
  last: { harness: HarnessKind; kind: HarnessRunKind; ok: boolean } | null;
};

/** How long a finished run stays in the pill. */
export const FINISHED_VISIBLE_MS = 6_000;

const empty: HarnessActivity = { running: [], last: null };
let state = empty;
const listeners = new Set<() => void>();
let fade: ReturnType<typeof setTimeout> | null = null;

function set(next: HarnessActivity): void {
  state = next;
  for (const listener of [...listeners]) listener();
}

function started(harness: HarnessKind, kind: HarnessRunKind): void {
  if (state.running.some((run) => run.harness === harness)) return;
  set({ ...state, running: [...state.running, { harness, kind }] });
}

function ended(harness: HarnessKind, kind: HarnessRunKind, ok: boolean): void {
  if (fade) clearTimeout(fade);
  fade = null;
  set({
    running: state.running.filter((run) => run.harness !== harness),
    last: { harness, kind, ok },
  });
  if (ok) {
    fade = setTimeout(() => {
      fade = null;
      if (state.last?.harness === harness && state.last.ok) set({ ...state, last: null });
    }, FINISHED_VISIBLE_MS);
  }
}

/** Applies one update frame from the computer in front. */
export function applyUpdateFrame(event: HarnessUpdateEvent): void {
  if (event.type === "output") started(event.harness, "update");
  else ended(event.harness, "update", event.ok);
}

/** Applies one setup frame from the computer in front; sign-ins are not shown. */
export function applySetupFrame(event: HarnessSetupEvent): void {
  if (event.type === "prompt" || event.step !== "install") return;
  if (event.type === "started" || event.type === "output") started(event.harness, "install");
  else ended(event.harness, "install", event.outcome === "done");
}

/** The pill was opened: a failure it showed has been seen. */
export function dismissHarnessActivity(): void {
  if (state.last && !state.last.ok) set({ ...state, last: null });
}

let stop: (() => void) | null = null;

/** Starts listening once, however many sidebars mount. */
export function ensureHarnessActivity(): void {
  if (stop) return;
  const stops = [
    onHarnessFrame((event) => applyUpdateFrame(event)),
    onHarnessSetupFrame((event) => applySetupFrame(event)),
    // Another computer came to the front: these were the last one's.
    onClientChange(() => resetHarnessActivity()),
  ];
  stop = () => {
    for (const each of stops) each();
  };
}

function resetHarnessActivity(): void {
  if (fade) clearTimeout(fade);
  fade = null;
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
