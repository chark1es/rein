import { useSyncExternalStore } from "react";

/**
 * The queued messages being saved, one per thread (ADR-310). It belongs to the
 * thread, not to the box: leaving and coming back must not save twice, and the
 * answer finds whichever box shows the thread by then, or none.
 */
export type EditSave = {
  readonly messageId: string;
  readonly text: string;
  /** Another message took the box since: the words are put aside if the save fails. */
  displaced: boolean;
};
const saving = new Map<string, EditSave>();
const listeners = new Set<() => void>();

function changed(): void {
  for (const listener of [...listeners]) listener();
}

/** Starts a save of `thread`'s queue; null while another is on its way. */
export function beginEditSave(thread: string, messageId: string, text: string): EditSave | null {
  if (saving.has(thread)) return null;
  const save: EditSave = { messageId, text, displaced: false };
  saving.set(thread, save);
  changed();
  return save;
}

/** The answer of `save` is there. */
export function endEditSave(thread: string, save: EditSave): void {
  if (saving.get(thread) !== save) return;
  saving.delete(thread);
  changed();
}

/** The save of `thread`'s queue on its way, if any. */
export function editSaveOf(thread: string): EditSave | null {
  return saving.get(thread) ?? null;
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

/** What an open edit replaces: a version of its message, by its text and revision. */
export type EditBase = {
  originalText: string;
  revision: number | undefined;
  /** Somebody changed it since the edit began: the next Save replaces their words. */
  isChanged?: true;
};

type Answered = (messageId: string, base: EditBase | null) => void;
const boxes = new Map<string, Set<Answered>>();

/**
 * Tells the box that shows `thread` what a save's answer made of the edit: what it
 * replaces from now on, or null when all of it is saved.
 */
export function tellEditAnswer(thread: string, messageId: string, base: EditBase | null): void {
  for (const box of [...(boxes.get(thread) ?? [])]) box(messageId, base);
}

export function onEditAnswer(thread: string, box: Answered): () => void {
  const those = boxes.get(thread) ?? new Set();
  boxes.set(thread, those);
  those.add(box);
  return () => {
    those.delete(box);
    if (those.size === 0 && boxes.get(thread) === those) boxes.delete(thread);
  };
}

/** Forgets every save; for tests. */
export function resetEditSaves(): void {
  saving.clear();
}
