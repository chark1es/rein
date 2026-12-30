/**
 * What a person made in the IDE and has not saved or sent yet, kept on this
 * device: file edits and review comments (ADR-309).
 *
 * It holds a computer's code, so it follows the rules of saved threads
 * (ADR-094): bound to the daemon a live connection named, never to a host name
 * or an address, and forgotten with them (`instance.ts`). Forgetting retires
 * the {@link WorkOwner}, so what a page still holds is not written back.
 *
 * It lives in `localStorage`, one key per edit or comment: a page that is
 * closing can still write there, and a read needs no waiting. Two windows can
 * work on one file. Each keeps track of the row it read or wrote, and never
 * writes over or removes another one: its own work is then not kept, which
 * {@link KeptWork.holds} says, so the person is asked before leaving.
 */

import { useSyncExternalStore } from "react";
import { DRAFT_MAX_AGE_MS, DRAFT_WRITE_DELAY_MS, installDraftFlushHandlers } from "@/lib/drafts";
import { browserStorage, setFreeingSpares } from "@/lib/spareBytes";
import { type MachineKey, sshIdOf } from "../machines";

/** The daemon work belongs to, and the target it was reached through. */
export type WorkOwner = { readonly hostKey: string; readonly target: string | null };

export const KEPT_WORK_PREFIX = "rein.kept-work.v1.";
/** The longest a value waits to be written while the person types on. */
const KEPT_WORK_MAX_DELAY_MS = 2_000;
/** How long after a refused write it is tried again. */
export const KEPT_WORK_RETRY_MS = 15_000;

// ---------------------------------------------------------------------------
// Whose work it is
// ---------------------------------------------------------------------------

/** Every owner whose work may be written: handed out, and not forgotten since. */
const current = new Set<WorkOwner>();
let live: WorkOwner | null = null;
const ownerListeners = new Set<() => void>();
type ForgetListener = (
  gone: (owner: WorkOwner) => boolean,
  left: (owner: WorkOwner) => boolean,
) => void;
const forgetListeners = new Set<ForgetListener>();

function setLive(next: WorkOwner | null): void {
  if (live === next) return;
  live = next;
  for (const listener of [...ownerListeners]) listener();
}

/** Notes the daemon the live connection reached (`noteLiveIdentity`). */
export function noteWorkOwner(identity: WorkOwner | null): void {
  if (!identity) {
    setLive(null);
    return;
  }
  const { hostKey, target } = identity;
  // The same daemon again: whatever is bound to it stays bound.
  let owner = [...current].find((one) => one.hostKey === hostKey && one.target === target);
  if (!owner) {
    owner = { hostKey, target };
    current.add(owner);
  }
  setLive(owner);
}

function subscribeOwner(listener: () => void): () => void {
  ownerListeners.add(listener);
  return () => {
    ownerListeners.delete(listener);
  };
}

/**
 * Whether `owner` is the computer `key` names and may keep work here. Nothing
 * of a computer added over SSH is written to this device (ADR-142).
 */
function isOwnerOf(owner: WorkOwner, key: MachineKey | null): boolean {
  if (sshIdOf(key) !== null) return false;
  const account = key?.startsWith("machine:") || owner.target?.startsWith("machine:");
  return !account || owner.target === key;
}

/** Whose work a view of the computer `key` keeps; null while no daemon was named. */
export function useWorkOwner(key: MachineKey | null): WorkOwner | null {
  const read = () => (live && isOwnerOf(live, key) ? live : null);
  return useSyncExternalStore(subscribeOwner, read, read);
}

/**
 * Tells `listener` when work is forgotten: `gone` says whose may not be
 * written any more, `left` which of those computers this device left, so that
 * a page drops what it holds of them too.
 */
export function onWorkForgotten(listener: ForgetListener): () => void {
  forgetListeners.add(listener);
  return () => {
    forgetListeners.delete(listener);
  };
}

function forget(
  gone: (owner: WorkOwner) => boolean,
  left: (owner: WorkOwner) => boolean = gone,
): void {
  for (const owner of [...current]) if (gone(owner)) current.delete(owner);
  if (live && gone(live)) setLive(null);
  const storage = browserStorage();
  for (const key of rowKeys("")) {
    const row = parseRow(read(key));
    const hostKey = hostKeyOf(key);
    // A row nobody can read back is not kept either.
    if (row && hostKey !== null && !gone({ hostKey, target: row.target })) continue;
    try {
      storage?.removeItem(key);
    } catch {
      // Storage that refuses the delete refused the writes too.
    }
  }
  for (const listener of [...forgetListeners]) listener(gone, left);
}

/**
 * Leaving the account forgets all of it. A page keeps what it holds of its own
 * daemon or a direct pairing, which it can still reach.
 */
export function forgetAllWork(): void {
  forget(
    () => true,
    (owner) => owner.target?.startsWith("machine:") === true,
  );
}

/** Forgets the work of one target, and of the daemon last reached through it. */
export function forgetWorkOf(target: string | null, hostKey: string | null): void {
  forget(
    (owner) =>
      (target !== null && owner.target === target) ||
      (hostKey !== null && owner.hostKey === hostKey),
  );
}

/** Forgets the work of rein-connect machines not in `keep` (ids). */
export function forgetWorkOfRemoved(keep: ReadonlySet<string>): void {
  forget(
    ({ target }) =>
      target?.startsWith("machine:") === true && !keep.has(target.slice("machine:".length)),
  );
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

/** One stored row: three header lines, then the value as JSON. */
type Row = { revision: string; target: string | null; updatedAt: number; json: string };

const encode = (part: string) => encodeURIComponent(part).replace(/\./g, "%2E");

function decode(part: string): string | null {
  try {
    return decodeURIComponent(part);
  } catch {
    return null;
  }
}

function hostKeyOf(key: string): string | null {
  const part = key.slice(KEPT_WORK_PREFIX.length).split(".")[1];
  return part === undefined ? null : decode(part);
}

function read(key: string): string | null {
  try {
    return browserStorage()?.getItem(key) ?? null;
  } catch {
    return null;
  }
}

const revisionOf = (raw: string): string => raw.slice(0, raw.indexOf("\n"));

function parseRow(raw: string | null): Row | null {
  const parts = raw === null ? null : /^([^\n]+)\n([^\n]*)\n(\d+)\n([\s\S]+)$/.exec(raw);
  if (!parts) return null;
  const [, revision = "", target = "", updatedAt = "", json = ""] = parts;
  return { revision, target: target || null, updatedAt: Number(updatedAt), json };
}

function rowKeys(rest: string): string[] {
  const storage = browserStorage();
  const keys: string[] = [];
  try {
    for (let index = 0; index < (storage?.length ?? 0); index += 1) {
      const key = storage?.key(index);
      if (key?.startsWith(KEPT_WORK_PREFIX + rest)) keys.push(key);
    }
  } catch {
    // Unreadable storage keeps nothing.
  }
  return keys;
}

let expired = false;
/** Work nobody touched for a month goes, as an unsent draft does. */
function dropExpired(): void {
  if (expired) return;
  expired = true;
  for (const key of rowKeys("")) {
    const row = parseRow(read(key));
    if (row && Date.now() - row.updatedAt <= DRAFT_MAX_AGE_MS) continue;
    try {
      browserStorage()?.removeItem(key);
    } catch {
      // The next start tries again.
    }
  }
}

/** Tells this page's rows from another window's. */
const page = Math.random().toString(36).slice(2);
let written = 0;

export type KeptEntry<T> = {
  /** The rest of its key, after the parts asked for. */
  rest: string[];
  value: T;
  updatedAt: number;
  /** This page shows it from now on, and may change or remove the row. */
  take: () => void;
};

export type KeptWork<T> = {
  /** The stored entries whose key starts with `parts`, oldest first. */
  list: (owner: WorkOwner, parts: readonly string[]) => KeptEntry<T>[];
  /** Keeps a value: written soon, and at once when the page is hidden or closed. */
  write: (owner: WorkOwner, parts: readonly string[], value: T) => void;
  /** Removes an entry now, unless another window wrote it since. */
  remove: (owner: WorkOwner, parts: readonly string[]) => void;
  /** Whether the last value written is stored, so that a reload finds it. */
  holds: (owner: WorkOwner, parts: readonly string[]) => boolean;
  /**
   * Another window stored or removed (null) an entry. Answering true takes it,
   * as {@link KeptEntry.take} does.
   */
  onElsewhere: (listener: (hostKey: string, parts: string[], value: T | null) => boolean) => void;
  /** Writes what waits. */
  flush: () => void;
};

/**
 * A store of one `kind` of work. `parse` refuses a value it cannot use. All of
 * the kind's rows together stay under `maxChars`: past it a value is not kept,
 * rather than that another one is dropped for it.
 */
export function createKeptWork<T>(
  kind: string,
  { maxChars, parse }: { maxChars: number; parse: (value: unknown) => T | null },
): KeptWork<T> {
  /** Values not stored yet. */
  const pending = new Map<string, { owner: WorkOwner; value: T }>();
  /** The revision of the row this page read or wrote, by key. */
  const seen = new Map<string, string>();
  let timer: ReturnType<typeof setTimeout> | null = null;
  /** When the oldest value that waits was written, until the next flush. */
  let waitingSince: number | null = null;

  const keyOf = ({ hostKey }: WorkOwner, parts: readonly string[]) =>
    `${KEPT_WORK_PREFIX}${[kind, hostKey, ...parts].map(encode).join(".")}`;

  const valueIn = (row: Row): T | null => {
    try {
      return parse(JSON.parse(row.json));
    } catch {
      return null;
    }
  };

  /** Stores one value; false when it could not be. */
  function store(key: string, { owner, value }: { owner: WorkOwner; value: T }): boolean {
    const storage = browserStorage();
    if (!storage) return false;
    const json = JSON.stringify(value);
    const there = read(key);
    if (there !== null && revisionOf(there) !== seen.get(key)) {
      // Another window's. The same work is as good as kept; other work stays.
      const row = parseRow(there);
      if (row?.json !== json) return false;
      seen.set(key, row.revision);
      return true;
    }
    written += 1;
    const revision = `${page}-${written}`;
    const raw = `${revision}\n${owner.target ?? ""}\n${Date.now()}\n${json}`;
    const others = rowKeys(`${encode(kind)}.`)
      .filter((other) => other !== key)
      .reduce((sum, other) => sum + (read(other)?.length ?? 0), 0);
    if (others + raw.length > maxChars) return false;
    try {
      setFreeingSpares(storage, key, raw);
    } catch {
      return false;
    }
    seen.set(key, revision);
    return true;
  }

  function flush(): void {
    if (timer !== null) clearTimeout(timer);
    timer = null;
    waitingSince = null;
    for (const [key, entry] of [...pending]) {
      if (!current.has(entry.owner) || store(key, entry)) pending.delete(key);
    }
    // Full or blocked: there may be room later.
    if (pending.size > 0) timer = setTimeout(flush, KEPT_WORK_RETRY_MS);
  }

  if (typeof window !== "undefined") {
    installDraftFlushHandlers(
      window,
      () => typeof document !== "undefined" && document.visibilityState === "hidden",
      flush,
    );
  }

  return {
    list(owner, parts) {
      if (!current.has(owner)) return [];
      dropExpired();
      const start = `${keyOf(owner, parts)}.`;
      return rowKeys(start.slice(KEPT_WORK_PREFIX.length))
        .flatMap((key) => {
          const row = parseRow(read(key));
          const value = row && valueIn(row);
          const rest = key.slice(start.length).split(".").map(decode);
          if (!row || value === null || rest.includes(null)) return [];
          return {
            rest: rest as string[],
            value,
            updatedAt: row.updatedAt,
            take: () => void seen.set(key, row.revision),
          };
        })
        .sort((a, b) => a.updatedAt - b.updatedAt);
    },
    write(owner, parts, value) {
      if (!current.has(owner)) return;
      pending.set(keyOf(owner, parts), { owner, value });
      const now = Date.now();
      waitingSince ??= now;
      const left = waitingSince + KEPT_WORK_MAX_DELAY_MS - now;
      if (timer !== null) clearTimeout(timer);
      timer = setTimeout(flush, Math.max(0, Math.min(DRAFT_WRITE_DELAY_MS, left)));
    },
    remove(owner, parts) {
      const key = keyOf(owner, parts);
      pending.delete(key);
      const there = read(key);
      if (there === null || revisionOf(there) !== seen.get(key)) return;
      try {
        browserStorage()?.removeItem(key);
        seen.delete(key);
      } catch {
        // It is offered again after a reload, which loses nothing.
      }
    },
    holds(owner, parts) {
      const key = keyOf(owner, parts);
      const there = current.has(owner) && !pending.has(key) ? read(key) : null;
      return there !== null && revisionOf(there) === seen.get(key);
    },
    onElsewhere(listener) {
      if (typeof window === "undefined") return;
      const start = `${KEPT_WORK_PREFIX}${encode(kind)}.`;
      window.addEventListener("storage", (event) => {
        const { key } = event;
        if (!key?.startsWith(start) || pending.has(key)) return;
        const row = parseRow(event.newValue);
        const [hostKey, ...parts] = key.slice(start.length).split(".").map(decode);
        if (!hostKey || parts.includes(null)) return;
        if (!listener(hostKey, parts as string[], row && valueIn(row))) return;
        if (row) seen.set(key, row.revision);
        else seen.delete(key);
      });
    },
    flush,
  };
}

/** Back to a fresh page, for tests; what is stored stays, as after a reload. */
export function resetKeptWorkForTests(): void {
  current.clear();
  setLive(null);
  expired = false;
}
