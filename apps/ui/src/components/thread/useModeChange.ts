import { useCallback, useEffect, useSyncExternalStore } from "react";

import type { RuntimeMode, ThreadSummary } from "@/gen";
import { setThreadRuntimeMode, useApp } from "@/lib/store/appStore";
import { scopedThreadId, splitThreadId } from "@/lib/store/machines";
import { heldTurnMode, onTurnModes, turnModeUnknown } from "@/lib/store/turnModes";

/**
 * A permission mode a person asked for. It decides what an agent may do without
 * asking, so it is shown as on its way, never as the thread's own, until the
 * thread's summary has it (ADR-319).
 */
type Asked = {
  readonly mode: RuntimeMode;
  /** The computer took it; its summary has not come yet. */
  accepted: boolean;
  /** The summary came before the answer. */
  seen: boolean;
};

/** How long an accepted change waits for the summary: another device may have changed it since. */
export const SUMMARY_WAIT_MS = 4_000;

// By merged-list id. A request outlives the composer it was picked in.
const asks = new Map<string, Asked>();
const listeners = new Set<() => void>();

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function put(id: string, asked: Asked | null): void {
  if (asked) asks.set(id, asked);
  else asks.delete(id);
  for (const listener of [...listeners]) listener();
}

/**
 * Sends the choice at once, so it stays ahead of a message sent after it. Only
 * the newest choice of a thread is shown; a refusal says why by itself.
 */
async function ask(id: string, mode: RuntimeMode): Promise<void> {
  if (asks.get(id)?.mode === mode) return;
  const mine: Asked = { mode, accepted: false, seen: false };
  put(id, mine);
  const taken = await setThreadRuntimeMode(id, mode);
  if (asks.get(id) !== mine) return;
  if (!taken || mine.seen) {
    put(id, null);
    return;
  }
  mine.accepted = true;
  setTimeout(() => {
    if (asks.get(id) === mine) put(id, null);
  }, SUMMARY_WAIT_MS);
}

/** What a thread's permission control shows. */
export type ModeChange = {
  /** The mode the agent may be working in now. */
  mode: RuntimeMode;
  /** The one asked for that the computer has not confirmed; null for none. */
  asked: RuntimeMode | null;
  /** The thread's own mode, which counts from the next turn only; null when it counts now. */
  next: RuntimeMode | null;
  /** What was missed while the connection was down may have given the turn any mode. */
  unknown: boolean;
  ask: (mode: RuntimeMode) => void;
};

export function useModeChange(summary: ThreadSummary): ModeChange {
  const focus = useApp((state) => state.focus);
  const own = summary.thread_id;
  const id = focus && !splitThreadId(own).machine ? scopedThreadId(focus, own) : own;
  const saved = summary.runtime_mode ?? "approval_required";
  const asked = useSyncExternalStore(subscribe, () => asks.get(id)?.mode ?? null);
  const held = useSyncExternalStore(onTurnModes, () => heldTurnMode(id));
  const unknown = useSyncExternalStore(onTurnModes, () => turnModeUnknown(id));

  useEffect(() => {
    const current = asks.get(id);
    if (current?.mode !== saved) return;
    if (current.accepted) put(id, null);
    else current.seen = true;
  }, [id, saved]);

  return {
    mode: held ?? saved,
    asked: asked === saved ? null : asked,
    next: held === null ? null : saved,
    unknown,
    ask: useCallback((next: RuntimeMode) => void ask(id, next), [id]),
  };
}
