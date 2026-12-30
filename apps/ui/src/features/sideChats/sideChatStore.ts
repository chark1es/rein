/**
 * Which side chat the right panel shows for each thread, on this device.
 * `null` shows the "ask a side question" form.
 */
import { useSyncExternalStore } from "react";

import { getState, useApp } from "@/lib/store/appStore";
import { splitThreadId, stableThreadId } from "@/lib/store/machines";
import { type OfFront, ofFront, whileFront } from "@/lib/store/pageOwner";

/**
 * The choice per thread, keyed by host and thread (ADR-115): thread ids are
 * unique per computer only, so a choice is kept under the id that names the
 * thread's computer too. Callers pass the id they hold (a plain one names the
 * computer in front) and get side chat ids back in the same, plain form.
 */
let selected: Readonly<Record<string, string | null>> = {};
const listeners = new Set<() => void>();

function notify(): void {
  for (const listener of listeners) listener();
}

function keyOf(parentId: string, focus = getState().focus): string {
  return stableThreadId(parentId, focus);
}

export function selectSideChat(parentId: string, sideChatId: string | null): void {
  const own = sideChatId === null ? null : splitThreadId(sideChatId).threadId;
  selected = { ...selected, [keyOf(parentId)]: own };
  notify();
}

export function selectedSideChat(parentId: string): string | null | undefined {
  return selected[keyOf(parentId)];
}

export function useSelectedSideChat(parentId: string): string | null | undefined {
  const focus = useApp((state) => state.focus);
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selected[keyOf(parentId, focus)],
    () => undefined,
  );
}

let asking: OfFront<string> | null = null;
const askListeners = new Set<() => void>();

/** Opens the "Ask a side question" dialog for one thread. */
export function openSideChatAsk(parentId: string): void {
  asking = ofFront(parentId);
  for (const listener of askListeners) listener();
}

export function closeSideChatAsk(): void {
  asking = null;
  for (const listener of askListeners) listener();
}

export function useSideChatAsk(): string | null {
  return useSyncExternalStore(
    (listener) => {
      askListeners.add(listener);
      return () => askListeners.delete(listener);
    },
    () => whileFront(asking),
    () => null,
  );
}
