/**
 * A device setting kept in `localStorage` as one value, safe with several
 * tabs or windows open on it.
 *
 * Kept as a copy read once at load and written back whole, a setting loses
 * another tab's change: tab A rebinds a shortcut, tab B rebinds another, and
 * B's write (without A's) is what the next load reads. Here every change
 * starts from the value stored now, and another tab's write reaches this one
 * through the `storage` event. Where storage does not say what it holds, nothing is
 * written over it (`sharedKey.ts`).
 */

import { sharedKey } from "./sharedKey";

export type StoredSetting<T> = {
  /** The value this tab shows. */
  get(): T;
  /**
   * Changes the value, starting from what is stored now, writes it and tells
   * `onChange`. While storage refuses it `change` waits, and runs again on what is
   * stored by then.
   */
  update(change: (latest: T) => T): T;
  /**
   * The same, all or nothing: a change storage refuses, or does not say what it is
   * a change to, is not made here either, and the answer is false. For words a person must not believe kept.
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
  /** The `localStorage` key. */
  key: string;
  /** Reads the stored text, null for none, falling back to defaults; never throws. */
  parse: (stored: string | null) => T;
  /** The text to store; JSON unless given. */
  format?: (value: T) => string;
  /** What of a changed value may be stored beside what is (`sharedKey.ts`). */
  validate?: (value: T, stored: T) => T;
  /** Runs after every change of the value this tab shows. */
  onChange: () => void;
}): StoredSetting<T> {
  const { onChange, ...rest } = options;
  const { key } = rest;
  const shared = sharedKey<T>(rest);
  let value = shared.read();
  const show = () => {
    value = shared.read();
    onChange();
  };

  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("storage", (event) => {
      if (event.key !== key && event.key !== null) return;
      show();
    });
  }

  return {
    get: () => value,
    update(change) {
      shared.change(change);
      show();
      return value;
    },
    save(change) {
      if (!shared.save(change)) return false;
      show();
      return true;
    },
    isStored: shared.isStored,
    sync() {
      const stored = shared.read();
      if (stored === value || JSON.stringify(stored) === JSON.stringify(value)) return;
      show();
    },
    reload() {
      shared.reset();
      show();
    },
  };
}
