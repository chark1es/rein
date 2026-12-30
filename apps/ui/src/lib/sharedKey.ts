/**
 * One `localStorage` key that is read, changed and written back: by several windows,
 * and with entries of several kinds in one value.
 *
 * A read the browser refuses is not an empty key. Taken for one, the write that
 * follows replaces everything the key holds with the one new entry. So whatever
 * changes part of a value goes through here: it starts from what is stored now, and
 * where storage does not say what that is, nothing is written.
 */
import { type QuotaStorage, setFreeingSpares } from "./spareBytes";

/** The part of a storage that this needs, asked for each time: access to it can throw. */
export type KeyArea = () => QuotaStorage;
const localArea: KeyArea = () => window.localStorage;

/** What a key holds: its text, null for nothing, undefined where storage does not say. */
export function readKey(key: string, area: KeyArea = localArea): string | null | undefined {
  // No browser, so nothing is stored.
  if (area === localArea && typeof window === "undefined") return null;
  try {
    return area().getItem(key);
  } catch {
    return undefined;
  }
}

/** Writes a key, or removes it for null. Throws when storage refuses that. */
function writeKey(key: string, text: string | null, area: KeyArea): void {
  if (text === null) area().removeItem(key);
  else setFreeingSpares(area(), key, text);
}

/**
 * Changes what a key holds, from what is stored now to what `change` makes of it; null
 * removes it. False, with nothing written, where storage refuses the write or does
 * not say what is there.
 */
export function changeKey(
  key: string,
  change: (stored: string | null) => string | null,
  area: KeyArea = localArea,
): boolean {
  const stored = readKey(key, area);
  if (stored === undefined) return false;
  const next = change(stored);
  if (next === stored) return true;
  try {
    writeKey(key, next, area);
    return true;
  } catch {
    return false;
  }
}

/** The object a key's text holds, for a record of entries by name; anything else is empty. */
export function recordIn(stored: string | null): Record<string, unknown> {
  try {
    const value: unknown = JSON.parse(stored ?? "null");
    return value && typeof value === "object" && !Array.isArray(value)
      ? (value as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}

/** The texts in the list a key holds; anything else is empty. */
export function textsIn(stored: string | null): string[] {
  try {
    const value: unknown = JSON.parse(stored ?? "null");
    return Array.isArray(value) ? value.filter((entry) => typeof entry === "string") : [];
  } catch {
    return [];
  }
}

/** How long a value storage refused is not offered again by a mere look at it. */
const REFUSED_RETRY_MS = 5_000;

/** Stores what every key still has to store; run when the page is put away. */
const waitingKeys = new Set<() => void>();
let isWatchingPage = false;
function storeWhenPutAway(store: () => void): void {
  waitingKeys.add(store);
  if (isWatchingPage || typeof window === "undefined") return;
  if (typeof window.addEventListener !== "function") return;
  isWatchingPage = true;
  window.addEventListener("pagehide", () => {
    for (const each of [...waitingKeys]) each();
  });
}

/** A value of one key, with the changes that storage did not take. */
export type SharedKey<T> = {
  /**
   * The value as it is stored now, with the changes on top that this window could not
   * store; what it had last where storage does not say. The same object until it changes.
   */
  read(): T;
  /** Changes it, here in any case. False while that is not stored. */
  change(next: (latest: T) => T): boolean;
  /** The same, all or nothing: what cannot be stored is not made here either. */
  save(next: (latest: T) => T): boolean;
  /** Whether everything this window changed is stored. */
  isStored(): boolean;
  /** Forgets what is only here, as a new page has. */
  reset(): void;
};

/**
 * A change that storage refused, or that it did not say the value for, is kept as what
 * it does and not as the value it made: another window can store something else before
 * it works again. It runs on what is stored by then, so `next` depends on nothing but
 * the value it is given, and the owner of the key looks at the result (`validate`).
 */
export function sharedKey<T>(options: {
  key: string;
  /** Reads the stored text, null for none; never throws. */
  parse: (stored: string | null) => T;
  /** The text to store, or null to remove the key. JSON unless given. */
  format?: (value: T) => string | null;
  /**
   * What of a changed value may be used and stored beside what is `stored`. For a rule
   * between entries, which held when a change was made and may not on another value.
   */
  validate?: (value: T, stored: T) => T;
}): SharedKey<T> {
  const {
    key,
    parse,
    format = (value: T) => JSON.stringify(value),
    validate = (value: T) => value,
  } = options;
  /** The text last read or written, and its value. */
  let known: { text: string | null; value: T } | null = null;
  /** The changes that are only here, in their order, and since when storage refuses them. */
  let waiting: ((latest: T) => T)[] = [];
  let refusedAt: number | null = null;
  /** They are being run: a change that asks for the value meanwhile gets the one shown. */
  let isRunning = false;
  /** What this window shows, and the text it was made from; undefined for none. */
  let here = parse(null);
  let from: string | null | undefined;

  /** The value stored now with everything that waits on top, or null where storage does not say. */
  const latest = (): { stored: T; value: T } | null => {
    const text = readKey(key);
    if (text === undefined) return null;
    if (known === null || known.text !== text) known = { text, value: parse(text) };
    const stored = known.value;
    if (waiting.length === 0) return { stored, value: stored };
    // Not run again for every letter typed while storage is full.
    if (from === text) return { stored, value: here };
    isRunning = true;
    try {
      const value = waiting.reduce((made, change) => change(made), stored);
      return { stored, value: validate(value, stored) };
    } finally {
      isRunning = false;
    }
  };
  const show = (value: T): void => {
    here = value;
    from = known?.text;
  };
  const store = (value: T): boolean => {
    const text = format(value);
    try {
      writeKey(key, text, localArea);
    } catch {
      refusedAt = Date.now();
      return false;
    }
    known = { text, value };
    waiting = [];
    refusedAt = null;
    waitingKeys.delete(storeWaiting);
    show(value);
    return true;
  };
  function storeWaiting(): void {
    const now = waiting.length > 0 ? latest() : null;
    if (now && !store(now.value)) show(now.value);
  }

  return {
    read() {
      if (isRunning) return here;
      const now = latest();
      if (!now) return here;
      const isDue = refusedAt === null || Date.now() - refusedAt >= REFUSED_RETRY_MS;
      if (waiting.length === 0 || !isDue || !store(now.value)) show(now.value);
      return here;
    },
    change(next) {
      const now = latest();
      const value = now ? validate(next(now.value), now.stored) : next(here);
      if (now && waiting.length === 0 && value === now.stored) {
        // Nothing to change: refused, it would wait for nothing.
        show(value);
        return true;
      }
      if (now && store(value)) return true;
      waiting.push(next);
      storeWhenPutAway(storeWaiting);
      if (now) show(value);
      else {
        here = value;
        from = undefined;
      }
      return false;
    },
    save(next) {
      const now = latest();
      return now !== null && store(validate(next(now.value), now.stored));
    },
    isStored: () => waiting.length === 0,
    reset() {
      known = null;
      waiting = [];
      refusedAt = null;
      from = undefined;
      waitingKeys.delete(storeWaiting);
      here = latest()?.value ?? parse(null);
    },
  };
}
