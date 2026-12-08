/**
 * Which side chat the right panel shows for each thread, on this device.
 * `null` shows the "ask a side question" form.
 */
import { useSyncExternalStore } from "react";

import { getState, openThread, setPanelTab } from "@/lib/store/appStore";

let selected: Readonly<Record<string, string | null>> = {};
const listeners = new Set<() => void>();

function notify(): void {
  for (const listener of listeners) listener();
}

export function selectSideChat(parentId: string, sideChatId: string | null): void {
  selected = { ...selected, [parentId]: sideChatId };
  notify();
}

export function selectedSideChat(parentId: string): string | null | undefined {
  return selected[parentId];
}

export function useSelectedSideChat(parentId: string): string | null | undefined {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selected[parentId],
    () => undefined,
  );
}

/**
 * Shows a side chat: in the right panel beside its thread on desktop, or as
 * its own screen on a phone, which has no room beside the thread (T3 opens
 * side chats full screen there too). `null` opens the ask form.
 *
 * The panel belongs to the open thread, so a side chat asked from another
 * thread's menu or the palette opens that thread first; otherwise the panel
 * would show the open thread's side chats and the new one would be nowhere.
 */
export function showSideChat(parentId: string, sideChatId: string | null): void {
  selectSideChat(parentId, sideChatId);
  const phone =
    typeof window !== "undefined" && window.matchMedia?.("(max-width: 639px)").matches === true;
  if (sideChatId && phone) {
    openThread(sideChatId);
    return;
  }
  const route = getState().ui.route;
  if (route.kind !== "thread" || route.threadId !== parentId) openThread(parentId);
  setPanelTab("side-chat");
}

let asking: string | null = null;
const askListeners = new Set<() => void>();

/** Opens the "Ask a side question" dialog for one thread. */
export function openSideChatAsk(parentId: string): void {
  asking = parentId;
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
    () => asking,
    () => null,
  );
}
