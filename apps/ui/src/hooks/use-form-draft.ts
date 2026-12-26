import { useSyncExternalStore } from "react";

import { type FormDraft, formDrafts } from "@/lib/sideDrafts";

const NONE: FormDraft = {};

export type FormDraftHandle = {
  /** What was typed, by field; the same object until it changes. */
  typed: FormDraft;
  /** The same as it is now, for an answer that outlives this render. */
  read: () => FormDraft;
  /** Keeps what is typed in some of the fields; `undefined` forgets one. */
  type: (fields: Record<string, string | undefined>) => void;
  /**
   * Forgets it all. With `sent` (what `typed` was at the press) only if
   * nothing was typed since: that text was not sent.
   */
  clear: (sent?: FormDraft) => void;
};

/**
 * What is typed in one form, kept on this device until it is sent (ADR-260).
 * `parts` names the form and what it is about, so a late answer changes the
 * form it came from, whichever is on screen by then.
 */
export function useFormDraft(parts: readonly string[]): FormDraftHandle {
  const typed =
    useSyncExternalStore(
      formDrafts.subscribe,
      () => formDrafts.read(parts),
      () => null,
    ) ?? NONE;
  const read = () => formDrafts.read(parts) ?? NONE;
  return {
    typed,
    read,
    type: (fields) => {
      const next: Record<string, string> = {};
      for (const [field, text] of Object.entries({ ...read(), ...fields })) {
        if (text !== undefined) next[field] = text;
      }
      formDrafts.write(parts, Object.keys(next).length > 0 ? next : null);
    },
    clear: (sent) => {
      if (sent === undefined || read() === sent) formDrafts.write(parts, null);
    },
  };
}

/**
 * For a form that opens again: a field left empty is not text to bring back,
 * so it shows what the form offers there.
 */
export function dropEmptyFields(parts: readonly string[], fields: readonly string[]): void {
  const kept = formDrafts.read(parts);
  if (!kept || !fields.some((field) => kept[field]?.trim() === "")) return;
  const next = Object.fromEntries(
    Object.entries(kept).filter(([field, text]) => !fields.includes(field) || text.trim() !== ""),
  );
  formDrafts.write(parts, Object.keys(next).length > 0 ? next : null);
}
