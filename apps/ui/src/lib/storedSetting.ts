/**
 * A device setting kept in `localStorage` as one value, safe with several
 * tabs or windows open on it.
 *
 * Kept as a copy read once at load and written back whole, a setting loses
 * another tab's change: tab A rebinds a shortcut, tab B rebinds another, and
 * B's write (without A's) is what the next load reads. Here every change
 * starts from the value stored now, and another tab's write reaches this one
 * through the `storage` event.
 */

import { browserStorage, freeSpareBytes } from "./spareBytes";

export type StoredSetting<T> = {
  /** The value this tab shows. */
  get(): T;
  /**
   * Changes the value, starting from what is stored now (unless this tab
   * holds a change storage refused), writes it and tells `onChange`.
   */
  update(change: (latest: T) => T): T;
  /**
   * The same, all or nothing: a change storage refuses is not made here
   * either, and the answer is false. For words a person must not believe kept.
   */
  save(change: (latest: T) => T): boolean;
  /** Whether what this tab shows is stored; not after a change was refused. */
  isStored(): boolean;
  /**
   * Takes up a newer stored value before a change is checked against it.
   * Compares as JSON, so only for plain values.
   */
  sync(): void;
  /** Reads the stored value again (another tab wrote it, or a test). */
  reload(): void;
};

export function storedSetting<T>(options: {
  /** The `localStorage` key, for telling its `storage` events apart. */
  key: string;
  /** Reads the stored value, falling back to defaults; never throws. */
  read: () => T;
  /** Stores a value; may throw when storage refuses it. */
  write: (value: T) => void;
  /** Runs after every change of the value this tab shows. */
  onChange: () => void;
}): StoredSetting<T> {
  const { key, read, write, onChange } = options;
  let value = read();
  // A change storage refused still applies for this session; until a write
  // succeeds it is the newest value, not the stored one.
  let unsaved = false;

  const reload = () => {
    value = read();
    unsaved = false;
    onChange();
  };

  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("storage", (event) => {
      if (event.key === key || event.key === null) reload();
    });
  }

  return {
    get: () => value,
    update(change) {
      value = change(unsaved ? value : read());
      try {
        writeFreeingSpares(write, value);
        unsaved = false;
      } catch {
        unsaved = true;
      }
      onChange();
      return value;
    },
    save(change) {
      const next = change(unsaved ? value : read());
      try {
        writeFreeingSpares(write, next);
      } catch {
        return false;
      }
      value = next;
      unsaved = false;
      onChange();
      return true;
    },
    isStored: () => !unsaved,
    sync() {
      if (unsaved) return;
      const stored = read();
      if (JSON.stringify(stored) === JSON.stringify(value)) return;
      value = stored;
      onChange();
    },
    reload,
  };
}

/**
 * Writes a setting; when the quota refuses it, the spare file copies kept
 * with attachment trays are given up and the write tried once more: a
 * setting outranks a copy of a file the daemon already has.
 */
function writeFreeingSpares<T>(write: (value: T) => void, value: T): void {
  try {
    write(value);
  } catch (error) {
    if (!freeSpareBytes(browserStorage())) throw error;
    write(value);
  }
}
