import { createAsLoaded } from "@/lib/asLoaded";
import { DRAFT_KEY_PREFIX, drafts, installDraftFlushHandlers } from "@/lib/drafts";
import { keyPart, parseKeptKey, threadPlace } from "@/lib/keptHost";
import { addBusyCheck } from "@/lib/platform/otaSafeApply";
import { readKey } from "@/lib/sharedKey";
import { setFreeingSpares } from "@/lib/spareBytes";

export type ThreadReference = {
  kind: "thread";
  threadId: string;
  host: string;
  /** The title when the chip was made; the live one is shown when known. */
  title: string;
};

export type PullRequestReference = {
  kind: "pr";
  number: number;
  title: string;
  url: string;
  /** `owner/name`, for the chip's hover. */
  repo: string;
};

export type ComposerReference = (ThreadReference | PullRequestReference) & {
  /** Tells this chip from one of the same reference that was added at another time. */
  added?: string;
};

/** Most chips one message carries. */
export const MAX_REFERENCES = 12;

/** Identity of a reference: one chip per thread or pull request. */
export function referenceKey(reference: ComposerReference): string {
  return reference.kind === "thread"
    ? `thread:${reference.threadId}`
    : `pr:${reference.url || `${reference.repo}#${reference.number}`}`;
}

/** Identity of a chip. One taken out and added again is another one of the same reference. */
export function chipKey(reference: ComposerReference): string {
  return `${referenceKey(reference)}\n${reference.added ?? ""}`;
}

/** `list` with `reference` added at the end, unless it is already there or full. */
export function addReference(
  list: readonly ComposerReference[],
  reference: ComposerReference,
): ComposerReference[] {
  const key = referenceKey(reference);
  if (list.some((existing) => referenceKey(existing) === key)) return [...list];
  if (list.length >= MAX_REFERENCES) return [...list];
  return [...list, reference];
}

/** The chip of a reference the person adds now ({@link chipKey}). */
export function newChip(reference: ComposerReference): ComposerReference {
  return { ...reference, added: Math.random().toString(36).slice(2, 10) };
}

/** `list` followed by `more`, one chip per reference and at most [`MAX_REFERENCES`]. */
export function mergeReferences(
  list: readonly ComposerReference[],
  more: readonly ComposerReference[],
): ComposerReference[] {
  return [...list, ...more].reduce<ComposerReference[]>(addReference, []);
}

export function removeReference(
  list: readonly ComposerReference[],
  key: string,
): ComposerReference[] {
  return list.filter((reference) => referenceKey(reference) !== key);
}

/** Lines the agent reads for each reference, in the person's language. */
export type ReferenceWords = {
  thread: (values: { title: string; id: string; harness: string; workspace: string }) => string;
  threadLatest: (values: { text: string }) => string;
  pr: (values: { number: number; title: string; url: string }) => string;
};

/** A sidebar thread dropped on a composer (`useThreadDrag` sends it). */
export const REFERENCE_THREAD_EVENT = "rein:reference-thread";
export type ReferenceThreadDetail = { threadId: string; target: Element | null };

/**
 * The composer under a point, when it takes this dropped thread: one that
 * can add chips (it marks itself `data-composer-drop` only then) and is not
 * the thread's own composer.
 */
export function composerDropTarget(x: number, y: number, threadId: string): HTMLElement | null {
  if (typeof document === "undefined" || !document.elementFromPoint) return null;
  const target = document.elementFromPoint(x, y)?.closest<HTMLElement>("[data-composer-drop]");
  if (!target || target.dataset.composerThread === threadId) return null;
  return target;
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

const STORAGE_PREFIX = "rein.composer-refs.v1.";

type Listener = () => void;
const listeners = new Map<string, Set<Listener>>();
const memory = new Map<string, ComposerReference[]>();
const EMPTY: ComposerReference[] = [];

/** The storage key for one draft: a thread's, or a new-thread slot's. */
export function referencesKey(
  scope: "thread" | "new-thread",
  host: string,
  target: string,
): string {
  const place = scope === "thread" ? threadPlace(host, target) : [host, target];
  return `${STORAGE_PREFIX}${scope}.${place.map(keyPart).join(".")}`;
}

const NEW_THREAD_PREFIX = `${STORAGE_PREFIX}new-thread.`;

/** Whether a storage key holds a new-thread draft's chips. */
export function isNewThreadReferencesKey(key: string): boolean {
  return key.startsWith(NEW_THREAD_PREFIX);
}

/** The new-thread slots of `hosts` whose chips are kept on this device. */
export function newThreadReferenceSlots(
  hosts: ReadonlySet<string>,
): { host: string; target: string }[] {
  const keys = new Set(memory.keys());
  try {
    const place = storage();
    for (let index = 0; index < (place?.length ?? 0); index += 1) {
      const key = place?.key(index);
      if (key) keys.add(key);
    }
  } catch {
    // Storage blocked: only what this session holds.
  }
  return [...keys].flatMap((key) => {
    if (!isNewThreadReferencesKey(key)) return [];
    const slot = parseKeptKey(key);
    return slot && hosts.has(slot.host) ? [{ host: slot.host, target: slot.target }] : [];
  });
}

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

function isReference(value: unknown): value is ComposerReference {
  if (!value || typeof value !== "object") return false;
  const entry = value as Record<string, unknown>;
  if (entry.kind === "thread") {
    return (
      typeof entry.threadId === "string" &&
      typeof entry.host === "string" &&
      typeof entry.title === "string"
    );
  }
  if (entry.kind === "pr") {
    return (
      typeof entry.number === "number" &&
      typeof entry.title === "string" &&
      typeof entry.url === "string" &&
      typeof entry.repo === "string"
    );
  }
  return false;
}

/** Parses a stored list, dropping anything malformed. */
export function parseReferences(raw: string | null): ComposerReference[] {
  if (!raw) return [];
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter(isReference).slice(0, MAX_REFERENCES);
  } catch {
    return [];
  }
}

const readStored = (key: string): string | null => readKey(key) ?? null;

export function readReferences(key: string): ComposerReference[] {
  const cached = memory.get(key);
  if (cached) return cached;
  loadedAs.note(key);
  const raw = readKey(key);
  // Asked again the next time, rather than taken for an empty list.
  if (raw === undefined) {
    unread.add(key);
    return EMPTY;
  }
  unread.delete(key);
  const stored = parseReferences(raw);
  const value = stored.length === 0 ? EMPTY : stored;
  memory.set(key, value);
  return value;
}

/** The key of the draft whose chips are under `key`. */
const draftKeyOf = (key: string) => `${DRAFT_KEY_PREFIX}${key.slice(STORAGE_PREFIX.length)}`;

/** Lists that storage did not say, so nobody has seen what is in them. */
const unread = new Set<string>();
/** Lists storage did not take, tried again when the page is about to go. */
const unstored = new Set<string>();

function store(key: string, value: readonly ComposerReference[]): void {
  unstored.delete(key);
  // Written now, it would replace the chips that could not be read.
  if (unread.has(key)) {
    unstored.add(key);
    return;
  }
  try {
    const place = storage();
    // Another window reads both, and takes a chip without new words for one of the
    // message it is about to send. So the words that were typed before it go first; it
    // waits with them where storage does not take them.
    if (value.length > 0 && !drafts.isWritten(draftKeyOf(key))) {
      unstored.add(key);
      return;
    }
    if (value.length === 0) place?.removeItem(key);
    else if (place) setFreeingSpares(place, key, JSON.stringify(value));
    else unstored.add(key);
    loadedAs.note(key);
  } catch {
    // Storage full or blocked: the chips still hold for this session.
    unstored.add(key);
  }
}

const loadedAs = createAsLoaded(readStored);
export const areReferencesAsLoaded = loadedAs.isSame;

/** The chips a box that opens now would show, without loading them for one. */
export function peekReferences(key: string): readonly ComposerReference[] {
  const cached = memory.get(key);
  return cached && areReferencesAsLoaded(key) ? cached : parseReferences(readStored(key));
}

/** Reads the list again for a box that opens, when another tab changed it. */
export function reopenReferences(key: string): void {
  if (areReferencesAsLoaded(key)) return;
  forgetList(key);
  readReferences(key);
  for (const listener of listeners.get(key) ?? []) listener();
}

/** Keeps a draft's chips. */
export function writeReferences(key: string, references: readonly ComposerReference[]): void {
  let value = references.length === 0 ? EMPTY : [...references];
  const missing = unread.has(key) ? readKey(key) : undefined;
  if (missing !== undefined) {
    // It says so now: what nobody saw stays, above what was added since.
    unread.delete(key);
    const known = new Set(value.map(referenceKey));
    const unseen = parseReferences(missing).filter((chip) => !known.has(referenceKey(chip)));
    if (unseen.length > 0) value = [...unseen, ...value].slice(0, MAX_REFERENCES);
  }
  memory.set(key, value);
  store(key, value);
  for (const listener of listeners.get(key) ?? []) listener();
}

/** Whether a reload would find exactly `expected`. Writes what waits first. */
export function areReferencesStored(key: string, expected: readonly ComposerReference[]): boolean {
  if (unread.has(key)) writeReferences(key, memory.get(key) ?? EMPTY);
  else if (unstored.has(key)) store(key, readReferences(key));
  const found = parseReferences(readStored(key));
  return !unstored.has(key) && JSON.stringify(found) === JSON.stringify(expected);
}

/** The list in storage counts from now on, and what this page had of it waits for nothing. */
function forgetList(key: string): void {
  memory.delete(key);
  unstored.delete(key);
}

/**
 * Tries the lists storage did not take again. One that another tab changed since is not
 * written over that: it is for the box that shows it, and over with once none does.
 */
function storeWaiting(): void {
  for (const key of [...unstored]) {
    if (unread.has(key)) writeReferences(key, memory.get(key) ?? EMPTY);
    else if (areReferencesAsLoaded(key)) store(key, readReferences(key));
    else if (!listeners.has(key)) forgetList(key);
  }
}

// Those are on this page alone.
addBusyCheck(() => {
  storeWaiting();
  return unstored.size > 0;
});

if (typeof window !== "undefined") {
  installDraftFlushHandlers(
    window,
    () => typeof document !== "undefined" && document.visibilityState === "hidden",
    storeWaiting,
  );
}

export function subscribeReferences(key: string, listener: Listener): () => void {
  let set = listeners.get(key);
  if (!set) {
    set = new Set();
    listeners.set(key, set);
  }
  set.add(listener);
  return () => {
    set?.delete(listener);
    // The last composer showing this draft left: forget its set, and an
    // empty list too (storage has nothing for it, so a later read is free).
    if (set && set.size === 0 && listeners.get(key) === set) {
      listeners.delete(key);
      if (memory.get(key) === EMPTY) memory.delete(key);
    }
  };
}

// Another tab's chips show in a thread's composer too, like its words. A
// new-thread draft is shown as it was when its box opened (ADR-270).
if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if (event.key === null) {
      // Storage was cleared: every list is read again.
      const keys = [...memory.keys()];
      memory.clear();
      for (const key of keys) for (const listener of listeners.get(key) ?? []) listener();
      return;
    }
    if (!event.key.startsWith(`${STORAGE_PREFIX}thread.`)) return;
    forgetList(event.key);
    for (const listener of listeners.get(event.key) ?? []) listener();
  });
}

/** Drafts with listeners and drafts held in memory; for tests. */
export function referenceMemorySizes(): { listeners: number; memory: number } {
  return { listeners: listeners.size, memory: memory.size };
}

/** Test hook: forget what this module read. */
export function resetReferenceMemory(): void {
  for (const key of memory.keys()) loadedAs.forget(key);
  memory.clear();
  unstored.clear();
  unread.clear();
}
