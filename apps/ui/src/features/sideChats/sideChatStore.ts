/**
 * Which side chat the right panel shows for each thread, on this device.
 * `null` shows the "ask a side question" form.
 */
import { useSyncExternalStore } from "react";

import { getState, openThread, setPanelTab } from "@/lib/store/appStore";
import { shownSideChat } from "./sideChats";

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

/**
 * Opens a thread named by a notification: a side chat opens where it is
 * shown (its parent's Side chat tab, or its own screen on a phone), since it
 * has no row of its own (ADR-112).
 */
export function openThreadOrSideChat(threadId: string): void {
  const parentId = getState().threads[threadId]?.side_chat_of;
  if (parentId) showSideChat(parentId, threadId);
  else openThread(threadId);
}

/**
 * The side chat on screen beside the open thread, or `null`: the right
 * panel is open on its Side chat tab. A person looking at it needs no
 * notification for it.
 */
export function visibleSideChat(): string | null {
  const state = getState();
  const route = state.ui.route;
  const layout = state.ui.layout;
  if (route.kind !== "thread" || !layout.panelOpen || layout.panelTab !== "side-chat") {
    return null;
  }
  return (
    shownSideChat(state.threads, route.threadId, selectedSideChat(route.threadId))?.thread_id ??
    null
  );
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
