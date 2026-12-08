/**
 * Which side chat the right panel shows for each thread, on this device.
 * `null` shows the "ask a side question" form.
 */
import { useSyncExternalStore } from "react";

import {
  getState,
  openThread,
  panelCanOpen,
  panelPlacement,
  setPanelTab,
} from "@/lib/store/appStore";
import { activeThread } from "@/lib/thread-selection";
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

function onPhone(): boolean {
  return (
    typeof window !== "undefined" && window.matchMedia?.("(max-width: 639px)").matches === true
  );
}

function viewportWidth(): number {
  return typeof window === "undefined" ? 1440 : window.innerWidth;
}

/**
 * Shows a side chat: in the right panel beside its thread on desktop, or as
 * its own screen where there is no room beside the thread (a phone, or a
 * desktop window too narrow for the panel and a 560 px main; T3 opens side
 * chats full screen there too). `null` opens the ask form.
 *
 * The panel belongs to the open thread, so a side chat asked from another
 * thread's menu or the palette opens that thread first; otherwise the panel
 * would show the open thread's side chats and the new one would be nowhere.
 */
export function showSideChat(parentId: string, sideChatId: string | null): void {
  selectSideChat(parentId, sideChatId);
  if (sideChatId && (onPhone() || !panelCanOpen(getState(), viewportWidth()))) {
    openThread(sideChatId);
    return;
  }
  const route = getState().ui.route;
  if (route.kind !== "thread" || route.threadId !== parentId) openThread(parentId);
  setPanelTab("side-chat");
}

/**
 * Opens a thread named by a notification: a side chat opens where it is
 * shown (its parent's Side chat tab, or its own screen where the panel has
 * no room), since it has no row of its own (ADR-112).
 */
export function openThreadOrSideChat(threadId: string): void {
  const parentId = getState().threads[threadId]?.side_chat_of;
  if (parentId) showSideChat(parentId, threadId);
  else openThread(threadId);
}

/**
 * The side chat on screen beside the open thread, or `null`: the shell
 * renders the right panel on its Side chat tab. A person looking at it needs
 * no notification for it.
 */
export function visibleSideChat(): string | null {
  const state = getState();
  const { route, layout } = state.ui;
  if (route.kind !== "thread" || layout.panelTab !== "side-chat") return null;
  // The shell's own predicate: an open panel it has no room to render is
  // not on screen, and its side chat's approvals must still notify.
  const placement = panelPlacement({
    route,
    layout,
    drafting: state.ui.newThreadOpen,
    panelMaximized: state.ui.panelMaximized,
    hasThread: activeThread(state.threads, state.ui.selectedThreadId) !== null,
    phone: onPhone(),
    viewportWidth: viewportWidth(),
  });
  if (placement === null) return null;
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
