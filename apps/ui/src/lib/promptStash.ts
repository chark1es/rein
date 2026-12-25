/**
 * Prompt stash (T3 Code's): Cmd/Ctrl+S in a composer with text, files or
 * chips puts them aside; the same chord in an empty composer brings the newest
 * back. Each draft (a thread, or a new-thread slot) keeps a short list in this
 * device's storage, so it survives a reload and a second stash never replaces
 * the first (ADR-119). What storage does not take is not stashed.
 *
 * Files are kept by their committed upload, so stashing never re-uploads.
 * The daemon still sweeps uploads nobody sent after its retention window; a
 * stash restored after that is checked before it is sent, like any draft.
 */
import { useSyncExternalStore } from "react";

import type { Attachment } from "@/gen";
import { type ComposerReference, parseReferences } from "@/lib/composerReferences";
import type { DraftChoices } from "@/lib/drafts";
import { parsePullStart } from "@/lib/pullStart";
import { isRuntimeMode } from "@/lib/runtimeMode";
import { setFreeingSpares } from "@/lib/spareBytes";

/** Only new-thread drafts carry choices. */
export type PromptStash = DraftChoices & {
  text: string;
  attachments: Attachment[];
  references: ComposerReference[];
  /** When it was stashed, milliseconds since the epoch. */
  at: number;
};

/**
 * How many prompts one draft keeps aside. A stash past this is refused (and
 * the composer says so) rather than dropping the oldest.
 */
export const MAX_STASHES = 20;

const PREFIX = "rein.prompt-stash.v1.";
const NONE: readonly PromptStash[] = Object.freeze([]);
const listeners = new Map<string, Set<() => void>>();
/** The last parse of each key, so a render sees the same array until it changes. */
const parsed = new Map<string, { raw: string | null; value: readonly PromptStash[] }>();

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

function parseEntry(value: unknown): PromptStash | null {
  if (!value || typeof value !== "object") return null;
  const entry = value as Record<string, unknown>;
  if (typeof entry.text !== "string") return null;
  const pull = parsePullStart(entry.pull);
  const stash: PromptStash = {
    text: entry.text,
    ...(isRuntimeMode(entry.pickedMode) ? { pickedMode: entry.pickedMode } : {}),
    ...(pull ? { pull } : {}),
    attachments: Array.isArray(entry.attachments) ? entry.attachments.filter(isAttachment) : [],
    references: parseReferences(JSON.stringify(entry.references ?? [])),
    at: typeof entry.at === "number" ? entry.at : 0,
  };
  return isEmptyStash(stash) ? null : stash;
}

/**
 * Parses a stored list, oldest first; anything malformed reads as none. A
 * single stash (how the first build stored it) reads as a list of one.
 */
export function parseStashes(raw: string | null): PromptStash[] {
  if (!raw) return [];
  try {
    const value = JSON.parse(raw) as unknown;
    const entries =
      value && typeof value === "object" && Array.isArray((value as { entries?: unknown }).entries)
        ? (value as { entries: unknown[] }).entries
        : [value];
    return entries
      .map(parseEntry)
      .filter((entry): entry is PromptStash => entry !== null)
      .slice(-MAX_STASHES);
  } catch {
    return [];
  }
}

export function isEmptyStash(
  stash: Pick<PromptStash, "text" | "attachments" | "references" | "pull">,
) {
  return (
    !stash.pull &&
    stash.text.trim().length === 0 &&
    stash.attachments.length === 0 &&
    stash.references.length === 0
  );
}

function readRaw(key: string): string | null {
  try {
    return storage()?.getItem(key) ?? null;
  } catch {
    return null;
  }
}

/**
 * The draft's stashed prompts, oldest first. Read from storage every time,
 * so a push or a restore never works from a list another tab has changed.
 */
export function readStashes(key: string): readonly PromptStash[] {
  const raw = readRaw(key);
  const cached = parsed.get(key);
  if (cached && cached.raw === raw) return cached.value;
  const value = raw ? parseStashes(raw) : NONE;
  parsed.set(key, { raw, value });
  return value;
}

/** Stores the list; false when storage did not take it, and holds what it held. */
function write(key: string, entries: readonly PromptStash[]): boolean {
  try {
    const store = storage();
    if (!store) return false;
    if (entries.length === 0) store.removeItem(key);
    else setFreeingSpares(store, key, JSON.stringify({ entries }));
  } catch {
    return false;
  }
  for (const listener of listeners.get(key) ?? []) listener();
  return true;
}

/**
 * Puts a prompt aside, below the newest one with `below`. True only when this
 * device's storage has it, so a caller may then clear the composer. False,
 * keeping everything as it was, when it is empty, the list is full, or
 * storage refuses it: the page's memory alone would lose what a stored draft
 * does not (ADR-270).
 */
export function pushStash(key: string, stash: PromptStash, { below = false } = {}): boolean {
  if (isEmptyStash(stash)) return false;
  const entries = readStashes(key);
  if (entries.length >= MAX_STASHES) return false;
  const at = below ? Math.max(0, entries.length - 1) : entries.length;
  if (!write(key, [...entries.slice(0, at), stash, ...entries.slice(at)])) return false;
  const after = readStashes(key);
  if (after.length === entries.length + 1 && after[at]?.text === stash.text) return true;
  // Not readable back: put the list back as it was.
  write(key, entries);
  return false;
}

/**
 * Takes the newest stashed prompt out of the list. `put` shows it in the
 * draft, and `stored` says whether that draft is in storage: until it is, the
 * list keeps its copy, so a restart finds the prompt in one of the two.
 */
export function popStash(
  key: string,
  put: (stash: PromptStash) => void,
  stored: (stash: PromptStash) => boolean,
): PromptStash | null {
  const entries = readStashes(key);
  const newest = entries[entries.length - 1];
  if (!newest) return null;
  put(newest);
  if (stored(newest)) write(key, entries.slice(0, -1));
  return newest;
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

// Another tab's stash or restore shows here too.
if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if (!event.key?.startsWith(PREFIX)) return;
    for (const listener of listeners.get(event.key) ?? []) listener();
  });
}

/** The draft's stashed prompts, oldest first, re-rendering when they change. */
export function useStashes(key: string | null): readonly PromptStash[] {
  return useSyncExternalStore(
    (listener) => (key ? subscribe(key, listener) : () => {}),
    () => (key ? readStashes(key) : NONE),
    () => NONE,
  );
}

/** What a stash chord does with the composer as it is. */
export type StashAction = "stash" | "restore" | "none";

/**
 * Stash when the composer has anything in it (onto the list; nothing is
 * replaced); restore the newest when it is empty and something is stashed.
 */
export function stashAction(
  current: Pick<PromptStash, "text" | "attachments" | "references">,
  stashed: number,
): StashAction {
  if (!isEmptyStash(current)) return "stash";
  return stashed > 0 ? "restore" : "none";
}

/** Test hook. */
export function resetStashMemory(): void {
  parsed.clear();
}
