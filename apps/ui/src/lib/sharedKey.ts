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

/** A value of one key, with the changes that storage did not take. */
export type SharedKey<T> = {
  /**
   * The value as it is stored now, or what this window has where its last change is
   * not stored or storage does not say. The same object until it changes.
   */
  read(): T;
  /** Changes it, here in any case. False while that is not stored. */
  change(next: (latest: T) => T): boolean;
  /** The same, all or nothing: what cannot be stored is not made here either. */
  save(next: (latest: T) => T): boolean;
  /** Whether everything this window changed is stored. */
  isStored(): boolean;
  /** Another window wrote it: that value counts, below changes storage was never asked about. */
  follow(): void;
  /** Forgets what is only here, as a new page has. */
  reset(): void;
};

/**
 * Changes that are only here are run again on what is stored once storage says what
 * that is, so `next` depends on nothing but the value it is given.
 */
export function sharedKey<T>(options: {
  key: string;
  /** Reads the stored text, null for none; never throws. */
  parse: (stored: string | null) => T;
  /** The text to store, or null to remove the key. JSON unless given. */
  format?: (value: T) => string | null;
}): SharedKey<T> {
  const { key, parse, format = (value: T) => JSON.stringify(value) } = options;
  /** The text last read or written, and its value. */
  let known: { text: string | null; value: T } | null = null;
  /** A whole value that storage refused to write: the newest there is until a write works. */
  let refused: { value: T } | null = null;
  /** Changes made while storage did not say what it holds. */
  let missed: ((latest: T) => T)[] = [];
  /** What this window shows. */
  let here = parse(null);

  /** What a change starts from; null where storage does not say. */
  const latest = (): { value: T } | null => {
    if (refused) return refused;
    const text = readKey(key);
    if (text === undefined) return null;
    if (known === null || known.text !== text) known = { text, value: parse(text) };
    if (missed.length === 0) return known;
    return { value: missed.reduce((value, change) => change(value), known.value) };
  };
  const store = (value: T): boolean => {
    const text = format(value);
    try {
      writeKey(key, text, localArea);
    } catch {
      return false;
    }
    known = { text, value };
    here = value;
    refused = null;
    missed = [];
    return true;
  };
  /** Stores a whole value, and where storage refuses it has it here alone. */
  const make = (value: T): boolean => {
    if (store(value)) return true;
    refused = { value };
    missed = [];
    here = value;
    return false;
  };

  return {
    read() {
      const now = latest();
      // Storage says again what it holds, so what was missed can go on top of it.
      if (now && missed.length > 0) make(now.value);
      else if (now) here = now.value;
      return here;
    },
    change(next) {
      const base = latest();
      if (!base) {
        missed.push(next);
        here = next(here);
        return false;
      }
      return make(next(base.value));
    },
    save(next) {
      const base = latest();
      return base !== null && store(next(base.value));
    },
    isStored: () => refused === null && missed.length === 0,
    follow() {
      if (readKey(key) === undefined) return;
      refused = null;
      here = latest()?.value ?? here;
    },
    reset() {
      known = null;
      refused = null;
      missed = [];
      here = latest()?.value ?? parse(null);
    },
  };
}
