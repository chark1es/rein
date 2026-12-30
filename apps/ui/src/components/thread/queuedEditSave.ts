import { useSyncExternalStore } from "react";

/**
 * The queued messages being saved, one per thread (ADR-310). It belongs to the
 * thread, not to the box: leaving and coming back must not save twice.
 */
const saving = new Map<string, symbol>();
const listeners = new Set<() => void>();

function changed(): void {
  for (const listener of [...listeners]) listener();
}

/** Starts a save of `thread`'s queue; null while another is on its way. The answer ends it. */
export function beginEditSave(thread: string): (() => void) | null {
  if (saving.has(thread)) return null;
  const mine = Symbol(thread);
  saving.set(thread, mine);
  changed();
  return () => {
    if (saving.get(thread) !== mine) return;
    saving.delete(thread);
    changed();
  };
}

export function useSavingEdit(thread: string): boolean {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => saving.has(thread),
    () => false,
  );
}

/** Forgets every save; for tests. */
export function resetEditSaves(): void {
  saving.clear();
}
