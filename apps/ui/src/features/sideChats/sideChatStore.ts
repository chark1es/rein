/**
 * Which side chat the right panel shows for each thread, on this device.
 * `null` shows the "ask a side question" form.
 */
import { useSyncExternalStore } from "react";

import { stampEntry } from "@/lib/router";
import {
  focusMachine,
  getState,
  openThread,
  panelCanOpen,
  panelPlacement,
  setPanelTab,
  summaryOf,
  useApp,
} from "@/lib/store/appStore";
import { scopedThreadId, splitThreadId, stableThreadId } from "@/lib/store/machines";
import { activeThread } from "@/lib/thread-selection";
import { shownSideChat } from "./sideChats";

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
  // A thread on another computer brings that computer to the front first
  // (ADR-115), as opening it does; from then on both ids are its own.
  const { machine } = splitThreadId(parentId);
  // A scoped id of the computer already in front names its open thread too.
  const wasInFront = machine === null || machine === getState().focus;
  // Back finds the screen being left on the computer it belongs to.
  stampEntry(getState().focus);
  if (machine !== null && !focusMachine(machine)) return;
  const parent = splitThreadId(parentId).threadId;
  const side = sideChatId === null ? null : splitThreadId(sideChatId).threadId;
  const route = getState().ui.route;
  const parentOpen = route.kind === "thread" && route.threadId === parent && wasInFront;
  selectSideChat(parent, side);
  if (side && (onPhone() || !panelCanOpen(getState(), viewportWidth()))) {
    openThread(side);
    return;
  }
  // After a computer came to the front, the route still names the thread
  // that was open on the one before: the parent is opened on its own.
  if (!parentOpen) openThread(parent);
  setPanelTab("side-chat");
}

/**
 * Opens a thread named by a notification: a side chat opens where it is
 * shown (its parent's Side chat tab, or its own screen where the panel has
 * no room), since it has no row of its own (ADR-112).
 */
export function openThreadOrSideChat(threadId: string): void {
  // The notifier names threads on every computer by scoped ids (ADR-115);
  // the summary's own `side_chat_of` is the id on that same computer.
  const parentId = summaryOf(threadId)?.side_chat_of;
  const { machine } = splitThreadId(threadId);
  if (parentId)
    showSideChat(machine === null ? parentId : scopedThreadId(machine, parentId), threadId);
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
  const shown = shownSideChat(
    state.threads,
    route.threadId,
    selectedSideChat(route.threadId),
  )?.thread_id;
  // Named as the notifier names threads: with the computer it is on.
  return shown ? stableThreadId(shown, state.focus) : null;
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
