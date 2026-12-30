import { createAsLoaded } from "@/lib/asLoaded";
import { installDraftFlushHandlers } from "@/lib/drafts";
import { joinMoves, KeptMap, keyNow, slotPlace } from "@/lib/keptHost";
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

export type ComposerReference = ThreadReference | PullRequestReference;

/** Most chips one message carries. */
export const MAX_REFERENCES = 12;

/** Identity of a reference: one chip per thread or pull request. */
export function referenceKey(reference: ComposerReference): string {
  return reference.kind === "thread"
    ? `thread:${reference.threadId}`
    : `pr:${reference.url || `${reference.repo}#${reference.number}`}`;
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
const listeners = new KeptMap<Set<Listener>>();
const memory = new KeptMap<ComposerReference[]>();
const EMPTY: ComposerReference[] = [];

/** The storage key for one draft: a thread's, or a new-thread slot's. */
export function referencesKey(
  scope: "thread" | "new-thread",
  host: string,
  target: string,
): string {
  const place = slotPlace(scope, host, target);
  return keyNow(`${STORAGE_PREFIX}${scope}.${place.map(encodeURIComponent).join(".")}`);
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
    // Host ids have no dots; a folder may.
    const rest = key.slice(NEW_THREAD_PREFIX.length);
    const dot = rest.indexOf(".");
    if (dot < 0) return [];
    try {
      const host = decodeURIComponent(rest.slice(0, dot));
      return hosts.has(host) ? [{ host, target: decodeURIComponent(rest.slice(dot + 1)) }] : [];
    } catch {
      return [];
    }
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

function readStored(key: string): string | null {
  try {
    return storage()?.getItem(keyNow(key)) ?? null;
  } catch {
    return null;
  }
}

export function readReferences(asked: string): ComposerReference[] {
  const key = keyNow(asked);
  const cached = memory.get(key);
  if (cached) return cached;
  loadedAs.note(key);
  const stored = parseReferences(readStored(key));
  const value = stored.length === 0 ? EMPTY : stored;
  memory.set(key, value);
  return value;
}

/** Lists storage did not take, tried again when the page is about to go. */
const unstored = new Set<string>();

function store(key: string, value: readonly ComposerReference[]): void {
  unstored.delete(key);
  try {
    const place = storage();
    if (value.length === 0) place?.removeItem(key);
    else if (place) setFreeingSpares(place, key, JSON.stringify(value));
    loadedAs.note(key);
  } catch {
    // Storage full or blocked: the chips still hold for this session.
    unstored.add(key);
  }
}

const loadedAs = createAsLoaded(readStored);
export const areReferencesAsLoaded = (key: string): boolean => loadedAs.isSame(keyNow(key));

/** The chips a box that opens now would show, without loading them for one. */
export function peekReferences(key: string): readonly ComposerReference[] {
  const cached = memory.get(key);
  return cached && areReferencesAsLoaded(key) ? cached : parseReferences(readStored(key));
}

/** Reads the list again for a box that opens, when another tab changed it. */
export function reopenReferences(asked: string): void {
  const key = keyNow(asked);
  if (areReferencesAsLoaded(key)) return;
  memory.delete(key);
  readReferences(key);
  for (const listener of listeners.get(key) ?? []) listener();
}

/** Keeps a draft's chips. */
export function writeReferences(asked: string, references: readonly ComposerReference[]): void {
  const key = keyNow(asked);
  const value = references.length === 0 ? EMPTY : [...references];
  memory.set(key, value);
  store(key, value);
  for (const listener of listeners.get(key) ?? []) listener();
}

/** Whether a reload would find exactly `expected`. Writes what waits first. */
export function areReferencesStored(
  asked: string,
  expected: readonly ComposerReference[],
): boolean {
  const key = keyNow(asked);
  if (unstored.has(key)) store(key, readReferences(key));
  const found = parseReferences(readStored(key));
  return !unstored.has(key) && JSON.stringify(found) === JSON.stringify(expected);
}

joinMoves({
  isWaiting: (key) => unstored.has(key),
  store: (key) => store(key, readReferences(key)),
  follow: (from, to) => {
    const list = memory.get(from);
    memory.delete(from);
    if (list) memory.set(to, list);
    else memory.delete(to);
    if (unstored.delete(from)) unstored.add(to);
    loadedAs.follow(from, to);
    const [showing, there] = [listeners.get(from), listeners.get(to)];
    if (!showing && !there) return;
    listeners.delete(from);
    const all = new Set([...(there ?? []), ...(showing ?? [])]);
    listeners.set(to, all);
    queueMicrotask(() => {
      for (const listener of [...all]) listener();
    });
  },
});

if (typeof window !== "undefined") {
  installDraftFlushHandlers(
    window,
    () => typeof document !== "undefined" && document.visibilityState === "hidden",
    () => {
      for (const key of [...unstored]) {
        if (areReferencesAsLoaded(key)) store(key, readReferences(key));
      }
    },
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
    // Another set by now, where the draft went to another key.
    const now = listeners.get(key);
    now?.delete(listener);
    // The last composer showing this draft left: forget its set, and an
    // empty list too (storage has nothing for it, so a later read is free).
    if (now?.size === 0) {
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
    if (!event.key.startsWith(`${STORAGE_PREFIX}thread.`) || keyNow(event.key) !== event.key)
      return;
    memory.delete(event.key);
    for (const listener of listeners.get(event.key) ?? []) listener();
  });
}

/** Drafts with listeners and drafts held in memory; for tests. */
export function referenceMemorySizes(): { listeners: number; memory: number } {
  return { listeners: listeners.size, memory: memory.size };
}

/** Test hook: forget what this module read. */
export function resetReferenceMemory(): void {
  memory.clear();
  unstored.clear();
}
