/**
 * The threads picked in the list (ADR-146): Cmd/Ctrl-click and Shift-click on
 * the desktop, Select mode on the phone. The rules live in `lib/threadBulk`;
 * this holds the one selection the sidebar, the phone inbox and their menus
 * share.
 *
 * A selection is short-lived, as in T3: it clears when the person goes
 * somewhere else (any route change), presses Escape, or acts on it. It also
 * clears when another computer comes to the front, since the list then names
 * the front's threads by different ids (ADR-115).
 */
import { useSyncExternalStore } from "react";

import { renderedThreadOrder } from "@/features/threads/flow";
import { routeThreadId } from "@/lib/inbox";
import { pushBackLayer } from "@/lib/platform/backStack";
import { routePath } from "@/lib/router";
import { getState, store } from "@/lib/store/appStore";
import {
  isEmptySelection,
  NO_SELECTION,
  pruneSelection,
  rangeSelection,
  selectedInOrder,
  startSelectMode,
  type ThreadSelection,
  toggleSelection,
} from "@/lib/threadBulk";

let current: ThreadSelection = NO_SELECTION;
const listeners = new Set<() => void>();
/** Stops watching the route and Escape once the selection is empty. */
let unwatch: (() => void) | null = null;

function set(next: ThreadSelection): void {
  if (next === current) return;
  current = next;
  if (isEmptySelection(next)) {
    unwatch?.();
    unwatch = null;
  } else if (unwatch === null) {
    unwatch = watch();
  }
  for (const listener of listeners) listener();
}

/**
 * While anything is picked: a route change clears it (opening a thread, the
 * Inbox, Settings), and so does Escape that nothing else took first (an open
 * menu or dialog, a drag), and another computer coming to the front.
 */
function watch(): () => void {
  const from = routePath(getState().ui.route);
  const focus = getState().focus;
  const offRoute = store.subscribe(() => {
    const state = getState();
    if (routePath(state.ui.route) !== from || state.focus !== focus) clearThreadSelection();
  });
  const onKey = (event: KeyboardEvent) => {
    if (event.key !== "Escape" || event.defaultPrevented) return;
    clearThreadSelection();
  };
  if (typeof window !== "undefined") window.addEventListener("keydown", onKey);
  const offBack = pushBackLayer(clearThreadSelection);
  return () => {
    offRoute();
    offBack();
    if (typeof window !== "undefined") window.removeEventListener("keydown", onKey);
  };
}

/**
 * The thread on screen, which a first Cmd/Ctrl-click (or Shift-click) takes in
 * with the clicked row, only while the list shows it: a thread a search or
 * filter hides, or one open as a side chat, never joins a selection the
 * person cannot see (T3 passes the open row only when it is listed).
 */
function openKey(order: readonly string[]): string | null {
  const state = getState();
  const open = routeThreadId(state.ui.route, state.ui.selectedThreadId);
  return open !== null && order.includes(open) ? open : null;
}

/** The rows the list shows, by merged-list id, in its order. */
function listedOrder(): string[] {
  return renderedThreadOrder(getState()).map((thread) => thread.thread_id);
}

export function getThreadSelection(): ThreadSelection {
  return current;
}

/** Cmd/Ctrl-click on a row. */
export function toggleThreadPicked(id: string): void {
  set(toggleSelection(current, id, current.mode ? null : openKey(listedOrder())));
}

/** Shift-click on a row: everything from the anchor to it, as the list shows them. */
export function pickThreadRange(id: string): void {
  const order = listedOrder();
  set(rangeSelection(current, id, order, current.mode ? null : openKey(order)));
}

/** The phone's Select, from a row's menu: Select mode with that row picked. */
export function startThreadSelectMode(id?: string): void {
  set(startSelectMode(id));
}

export function clearThreadSelection(): void {
  set(NO_SELECTION);
}

/** Drops picked threads the list no longer has. */
export function pruneThreadSelection(available: ReadonlySet<string>): void {
  set(pruneSelection(current, available));
}

/** The picked ids, in the order the list shows them. */
export function pickedThreadIds(): string[] {
  return selectedInOrder(current, listedOrder());
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useThreadSelection(): ThreadSelection {
  return useSyncExternalStore(subscribe, getThreadSelection, getThreadSelection);
}

/** Whether a row is picked; a row re-renders only when its own answer changes. */
export function useThreadPicked(id: string): boolean {
  const read = () => current.keys.has(id);
  return useSyncExternalStore(subscribe, read, read);
}

/** Whether a row is one of several picked rows, so its menu acts on all of them. */
export function useThreadInBulk(id: string): boolean {
  const read = () => current.keys.size > 1 && current.keys.has(id);
  return useSyncExternalStore(subscribe, read, read);
}

/** Whether anything is picked or Select mode is on: rows then say picked, not open. */
export function useSelecting(): boolean {
  const read = () => !isEmptySelection(current);
  return useSyncExternalStore(subscribe, read, read);
}

/** Whether the phone's Select mode is on. */
export function useSelectMode(): boolean {
  const read = () => current.mode;
  return useSyncExternalStore(subscribe, read, read);
}

/** How many rows are picked. */
export function usePickedCount(): number {
  const read = () => current.keys.size;
  return useSyncExternalStore(subscribe, read, read);
}
