/**
 * Prompt stash (T3 Code's): Cmd/Ctrl+S in a composer with text, files or
 * chips puts them aside; the same chord in an empty composer brings the newest
 * back. Each draft (a thread, or a new-thread slot) keeps a short list in this
 * device's storage, so it survives a reload and a second stash never replaces
 * the first (ADR-119). What storage does not take is not stashed; a prompt
 * that has no other place (a refused start's) waits in the page's memory.
 *
 * Files are kept by their committed upload, so stashing never re-uploads.
 * The daemon still sweeps uploads nobody sent after its retention window; a
 * stash restored after that is checked before it is sent, like any draft.
 */
import { useSyncExternalStore } from "react";

import type { Attachment } from "@/gen";
import { parseReferences } from "@/lib/composerReferences";
import { installDraftFlushHandlers } from "@/lib/drafts";
import { type IsAsked, parseKeptKey } from "@/lib/keptHost";
import { addBusyCheck } from "@/lib/platform/otaSafeApply";
import { parsePullStart } from "@/lib/pullStart";
import { isRuntimeMode } from "@/lib/runtimeMode";
import { readKey } from "@/lib/sharedKey";
import { setFreeingSpares } from "@/lib/spareBytes";
import {
  type Draft,
  type DraftReceipt,
  isOccupied,
  STASH_KEY_PREFIX,
  stashKey,
} from "./draftContents";

export { type Draft, type DraftReceipt, isOccupied, stashKey };

export type PromptStash = Draft & {
  /** When it was stashed, milliseconds since the epoch. */
  at: number;
};

/**
 * How many prompts a person can put aside in one draft. A stash past this is
 * refused (and the composer says so) rather than dropping the oldest.
 */
export const MAX_STASHES = 20;

const NONE: readonly PromptStash[] = Object.freeze([]);
const listeners = new Map<string, Set<() => void>>();
/** Told of a change to any list. */
const everyListener = new Set<(key: string) => void>();
/** The last parse of each key, so a render sees the same array until it changes. */
const parsed = new Map<
  string,
  { raw: string | null; held: readonly PromptStash[]; value: readonly PromptStash[] }
>();
/** What {@link keepStash} has and storage does not take, after the stored ones. */
const heldBack = new Map<string, readonly PromptStash[]>();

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
  return isOccupied(stash) ? stash : null;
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
    return entries.map(parseEntry).filter((entry): entry is PromptStash => entry !== null);
  } catch {
    return [];
  }
}

const readRaw = (key: string): string | null => readKey(key) ?? null;

/**
 * The draft's stashed prompts, oldest first. Read from storage every time,
 * so a push or a restore never works from a list another tab has changed.
 */
export function readStashes(key: string): readonly PromptStash[] {
  const raw = readRaw(key);
  const held = heldBack.get(key) ?? NONE;
  const cached = parsed.get(key);
  if (cached && cached.raw === raw && cached.held === held) return cached.value;
  const value = raw ? [...parseStashes(raw), ...held] : held;
  parsed.set(key, { raw, held, value });
  return value;
}

function tell(key: string): void {
  for (const listener of [...(listeners.get(key) ?? [])]) listener();
  for (const listener of [...everyListener]) listener(key);
}

/** Stores the list; false when storage did not take it, and holds what it held. */
function write(key: string, entries: readonly PromptStash[]): boolean {
  try {
    const store = storage();
    if (!store) return false;
    if (entries.length === 0) store.removeItem(key);
    else {
      const plain = entries.map(({ receipt: _receipt, ...entry }) => entry);
      setFreeingSpares(store, key, JSON.stringify({ entries: plain }));
    }
  } catch {
    return false;
  }
  tell(key);
  return true;
}

/**
 * Puts `stash` in the stored list at `at`; false, changing nothing, when it cannot be
 * read back, or storage does not say what the list has: it would be replaced then.
 */
function insert(key: string, stash: PromptStash, at?: number): boolean {
  const stored = readKey(key);
  if (stored === undefined) return false;
  const entries = parseStashes(stored);
  const index = at ?? entries.length;
  if (!write(key, [...entries.slice(0, index), stash, ...entries.slice(index)])) return false;
  const after = parseStashes(readRaw(key));
  const same = JSON.stringify(after[index]) === JSON.stringify(parseEntry(stash));
  if (after.length === entries.length + 1 && same) return true;
  write(key, entries);
  return false;
}

/** Stores what the page holds for `key`, oldest first. True when nothing is left. */
function storeHeld(key: string): boolean {
  for (;;) {
    const [oldest, ...rest] = heldBack.get(key) ?? NONE;
    if (!oldest) return true;
    if (!insert(key, oldest)) return false;
    if (rest.length === 0) heldBack.delete(key);
    else heldBack.set(key, rest);
    oldest.receipt?.safe();
    tell(key);
  }
}

/**
 * Keeps a draft that has no other place: the slot it belongs in has another
 * one by now. Never refused. False while storage does not take it: it is in
 * the list all the same, in this page's memory, and is tried again with the
 * next stash and when the page is about to go. Who waits for it waits on.
 */
export function keepStash(key: string, stash: PromptStash): boolean {
  heldBack.set(key, [...(heldBack.get(key) ?? NONE), stash]);
  const stored = storeHeld(key);
  tell(key);
  return stored;
}

/**
 * Puts a prompt aside, below the newest one with `below` (which is about to
 * leave the list, so its place counts as free). True only when this
 * device's storage has it, so a caller may then clear the composer. False,
 * keeping everything as it was, when it is empty, the list is full, or
 * storage refuses it: the page's memory alone would lose what a stored draft
 * does not (ADR-270).
 */
export function pushStash(key: string, stash: PromptStash, { below = false } = {}): boolean {
  // What waits for storage is older, and says that this one would not fit.
  if (!isOccupied(stash) || !storeHeld(key)) return false;
  const count = readStashes(key).length;
  if (!below && count >= MAX_STASHES) return false;
  return insert(key, stash, below ? Math.max(0, count - 1) : count);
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
  const newest = readStashes(key).at(-1);
  if (!newest) return null;
  put(newest);
  const held = heldBack.get(key);
  if (held) {
    // The list's copy is in memory, too: no safer than the draft.
    if (held.length === 1) heldBack.delete(key);
    else heldBack.set(key, held.slice(0, -1));
    tell(key);
  } else if (stored(newest)) {
    const list = readKey(key);
    // One that cannot be read now keeps its copy.
    if (list !== undefined) write(key, parseStashes(list).slice(0, -1));
  }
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

// What the page holds because storage did not take it goes with the page.
addBusyCheck(() => [...heldBack.keys()].map(storeHeld).includes(false));

// Another tab's stash or restore shows here too.
if (typeof window !== "undefined") {
  installDraftFlushHandlers(
    window,
    () => typeof document !== "undefined" && document.visibilityState === "hidden",
    () => {
      for (const key of [...heldBack.keys()]) storeHeld(key);
    },
  );
  window.addEventListener("storage", (event) => {
    if (event.key?.startsWith(STASH_KEY_PREFIX)) tell(event.key);
  });
}

/** Told the key of any list that changes, in this window or another. */
export function onStashes(listener: (key: string) => void): () => void {
  everyListener.add(listener);
  return () => everyListener.delete(listener);
}

/** Every prompt put aside for the threads and projects `isAsked` says yes to. */
export function stashesOf(isAsked: IsAsked): { key: string; stash: PromptStash }[] {
  const keys = new Set(heldBack.keys());
  try {
    const store = storage();
    for (let index = 0; index < (store?.length ?? 0); index += 1) keys.add(store?.key(index) ?? "");
  } catch {
    // Unreadable: what this page holds.
  }
  return [...keys].sort().flatMap((key) => {
    const slot = key.startsWith(STASH_KEY_PREFIX) ? parseKeptKey(key) : null;
    if (slot === null || !isAsked(slot)) return [];
    // One list can hold prompts of two people: each is asked for by its own time.
    return readStashes(key)
      .filter((stash) => isAsked(slot, stash.at))
      .map((stash) => ({ key, stash }));
  });
}

/** Throws one of {@link stashesOf} away: the person asked. */
export function dropStash(key: string, stash: PromptStash): void {
  const isIt = (other: PromptStash) => other.at === stash.at && other.text === stash.text;
  const stored = parseStashes(readRaw(key));
  const index = stored.findIndex(isIt);
  if (index >= 0) {
    write(
      key,
      stored.filter((_, at) => at !== index),
    );
    return;
  }
  heldBack.set(
    key,
    (heldBack.get(key) ?? NONE).filter((other) => !isIt(other)),
  );
  tell(key);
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
 * replaced); restore the newest when it is empty and something is stashed. A
 * pull request alone makes way for a prompt, and goes to the list itself.
 */
export function stashAction(
  { pull, ...typed }: Parameters<typeof isOccupied>[0],
  stashed: number,
): StashAction {
  if (isOccupied(typed)) return "stash";
  if (stashed > 0) return "restore";
  return pull ? "stash" : "none";
}

/** Test hook. */
export function resetStashMemory(): void {
  parsed.clear();
  heldBack.clear();
}
