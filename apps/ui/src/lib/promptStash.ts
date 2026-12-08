/**
 * Prompt stash (T3 Code's): Cmd/Ctrl+S in a composer with text, files or
 * chips puts them aside; the same chord in an empty composer brings them
 * back. One stash per draft (a thread, or a new-thread slot), kept in this
 * device's storage so it survives a reload (ADR-111).
 *
 * Files are kept by their committed upload, so stashing never re-uploads.
 * The daemon still sweeps uploads nobody sent after its retention window; a
 * stash restored after that is checked before it is sent, like any draft.
 */
import { useSyncExternalStore } from "react";

import type { Attachment } from "@/gen";
import { type ComposerReference, parseReferences } from "@/lib/composerReferences";

export type PromptStash = {
  text: string;
  attachments: Attachment[];
  references: ComposerReference[];
  /** When it was stashed, milliseconds since the epoch. */
  at: number;
};

const PREFIX = "rein.prompt-stash.v1.";
const listeners = new Map<string, Set<() => void>>();
const memory = new Map<string, PromptStash | null>();

export function stashKey(scope: "thread" | "new-thread", host: string, target: string): string {
  return `${PREFIX}${scope}.${encodeURIComponent(host)}.${encodeURIComponent(target)}`;
}

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

function isAttachment(value: unknown): value is Attachment {
  if (!value || typeof value !== "object") return false;
  const entry = value as Record<string, unknown>;
  return (
    typeof entry.id === "string" &&
    typeof entry.name === "string" &&
    typeof entry.mime === "string" &&
    typeof entry.size === "number"
  );
}

/** Parses a stored stash; anything malformed reads as none. */
export function parseStash(raw: string | null): PromptStash | null {
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    if (!parsed || typeof parsed !== "object" || typeof parsed.text !== "string") return null;
    const attachments = Array.isArray(parsed.attachments)
      ? parsed.attachments.filter(isAttachment)
      : [];
    const references = parseReferences(JSON.stringify(parsed.references ?? []));
    const stash: PromptStash = {
      text: parsed.text,
      attachments,
      references,
      at: typeof parsed.at === "number" ? parsed.at : 0,
    };
    return isEmptyStash(stash) ? null : stash;
  } catch {
    return null;
  }
}

export function isEmptyStash(stash: Pick<PromptStash, "text" | "attachments" | "references">) {
  return (
    stash.text.trim().length === 0 &&
    stash.attachments.length === 0 &&
    stash.references.length === 0
  );
}

export function readStash(key: string): PromptStash | null {
  if (memory.has(key)) return memory.get(key) ?? null;
  const value = parseStash(storage()?.getItem(key) ?? null);
  memory.set(key, value);
  return value;
}

export function writeStash(key: string, stash: PromptStash | null): void {
  const value = stash && !isEmptyStash(stash) ? stash : null;
  memory.set(key, value);
  try {
    if (value) storage()?.setItem(key, JSON.stringify(value));
    else storage()?.removeItem(key);
  } catch {
    // Storage full or blocked: the stash still holds for this session.
  }
  for (const listener of listeners.get(key) ?? []) listener();
}

function subscribe(key: string, listener: () => void): () => void {
  let set = listeners.get(key);
  if (!set) {
    set = new Set();
    listeners.set(key, set);
  }
  set.add(listener);
  return () => {
    set?.delete(listener);
  };
}

/** The stash for `key`, re-rendering when it changes. */
export function useStash(key: string | null): PromptStash | null {
  return useSyncExternalStore(
    (listener) => (key ? subscribe(key, listener) : () => {}),
    () => (key ? readStash(key) : null),
    () => null,
  );
}

/** What a stash chord does with the composer as it is. */
export type StashAction = "stash" | "restore" | "none";

/**
 * Stash when the composer has anything in it; restore when it is empty and a
 * stash exists. A composer with content and an older stash replaces the
 * stash (T3 keeps one per draft).
 */
export function stashAction(
  current: Pick<PromptStash, "text" | "attachments" | "references">,
  stash: PromptStash | null,
): StashAction {
  if (!isEmptyStash(current)) return "stash";
  return stash ? "restore" : "none";
}

/** Test hook. */
export function resetStashMemory(): void {
  memory.clear();
}
