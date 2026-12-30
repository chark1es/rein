/**
 * The conversations rein set apart because it could not read them (ADR-302): how
 * many there are, and whether their dialog is open. Startup has this much; the
 * dialog and what it does load when it is opened (`UnreadableDialog.tsx`).
 */
import { useState, useSyncExternalStore } from "react";
import { type AppState, sliceFor, useApp } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";

/** Every connected computer, the one in front first (`null` while it has no name yet). */
function computers(state: AppState): (MachineKey | null)[] {
  return [state.focus, ...Object.keys(state.elsewhere).filter((key) => key !== state.focus)];
}

/** The computers that tell this device about such conversations, and those that have some. */
export function unreadableComputers(state: AppState): {
  telling: (MachineKey | null)[];
  having: (MachineKey | null)[];
} {
  const count = (key: MachineKey | null) => sliceFor(key, state)?.damagedThreads ?? null;
  const telling = computers(state).filter((key) => count(key) !== null);
  return { telling, having: telling.filter((key) => (count(key) ?? 0) > 0) };
}

/** Whether every computer that has some sent its thread list; what others still load says nothing. */
export function unreadableListsRead(state: AppState): boolean {
  const { having } = unreadableComputers(state);
  return having.length > 0 && having.every((key) => sliceFor(key, state)?.lastSyncAt != null);
}

/** How many there are on every connected computer together. */
export function unreadableCount(state: AppState): number {
  return computers(state).reduce(
    (sum, key) => sum + (sliceFor(key, state)?.damagedThreads ?? 0),
    0,
  );
}

type View = {
  open: boolean;
  /** The line stays for the dialog, which gives the focus back to it. */
  held: boolean;
  /** The sidebar has free room over its folded sections, and the line is there. */
  hasRoom: boolean;
};

/** Past the dialog's way out, and the focus back on the line. */
const HELD_MS = 300;

let view: View = { open: false, held: false, hasRoom: false };
let timer: ReturnType<typeof setTimeout> | undefined;
const listeners = new Set<() => void>();

function set(patch: Partial<View>): void {
  const next = { ...view, ...patch };
  if (next.open === view.open && next.held === view.held && next.hasRoom === view.hasRoom) return;
  view = next;
  for (const listener of listeners) listener();
}

export function openUnreadable(): void {
  clearTimeout(timer);
  set({ open: true, held: true });
}

export function closeUnreadable(): void {
  if (!view.open) return;
  set({ open: false });
  timer = setTimeout(() => set({ held: false }), HELD_MS);
}

export function setUnreadableRoom(hasRoom: boolean): void {
  set({ hasRoom });
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useUnreadableView(): View {
  return useSyncExternalStore(
    subscribe,
    () => view,
    () => view,
  );
}

/** The number the line says, or 0 for no line. */
export function useUnreadableLine(): number {
  const count = useApp(unreadableCount);
  const { held } = useUnreadableView();
  const [last, setLast] = useState(count);
  if (count > 0 && count !== last) setLast(count);
  return count > 0 ? count : held ? last : 0;
}
