/**
 * What a person made in the IDE and has not saved or sent yet, kept on this
 * device: file edits and review comments (ADR-309).
 *
 * It holds a computer's code, so it follows the rules of saved threads
 * (ADR-094, ADR-297): bound to the daemon a `hello` named, never to a host name
 * or an address, and forgotten with them (`instance.ts`). A write is asked for
 * twice: here, whether the threads of that daemon would still be saved
 * ({@link WorkOwner.stillWanted}), and inside its own transaction, whether any
 * tab signed out or forgot that computer since this one reached it
 * (`fence.ts`).
 *
 * Two windows can work on one file. Each knows the revision of the row it read
 * or wrote, and never writes over or removes another one. Its own work is then
 * not kept, which {@link KeptWork.holds} says, so the person is asked before
 * leaving.
 *
 * It has a database of its own, for the reason the images have one.
 */

import { useSyncExternalStore } from "react";
import { DRAFT_MAX_AGE_MS, DRAFT_WRITE_DELAY_MS, installDraftFlushHandlers } from "@/lib/drafts";
import { LOCAL_MACHINE, type MachineKey, sshIdOf } from "../machines";
import { type CacheBackend, type CacheRow, indexedDbBackend, WORK } from "./backend";
import { Fence, isGeneration } from "./fence";

/** The daemon work belongs to, the target it was reached through, and until when it may be kept. */
export type WorkOwner = {
  readonly hostKey: string;
  readonly target: string | null;
  /** False once this tab forgot that computer, or any tab signed out. */
  readonly stillWanted: () => boolean;
};
type Whose = Pick<WorkOwner, "hostKey" | "target">;

/** The longest a value waits to be written while the person types on. */
const MAX_DELAY_MS = 2_000;
/** How long after a refused write it is tried again. */
export const KEPT_WORK_RETRY_MS = 15_000;
/** How often what is too old is looked for, also while the app stays open. */
export const KEPT_WORK_EXPIRY_MS = 60 * 60 * 1000;
/** How long a claim holds. A window that is gone by then never sent what it claimed. */
export const CLAIM_MS = 10_000;
/** Waits before each new try at a first read the store refused. */
const READ_RETRY_MS = [1_000, 4_000, 15_000] as const;

type IndexRow = CacheRow & {
  kind: string;
  hostKey: string;
  target: string | null;
  revision: string;
  size: number;
  updatedAt: number;
  /** The window sending it, and since when ({@link KeptWork.claim}). */
  takenBy?: string;
  takenAt?: number;
};
type WorkRow = CacheRow & { value: unknown };

const work = (rows: readonly CacheRow[]) => rows.filter((row) => !isGeneration(row)) as IndexRow[];

const bothRows = ({ key }: CacheRow) => [
  { store: "work" as const, key },
  { store: "workIndex" as const, key },
];

/** Every name of a computer whose generation stops a write for it. */
const namesOf = ({ hostKey, target }: Whose) => (target === null ? [hostKey] : [hostKey, target]);

const isExpired = (row: IndexRow) => Date.now() - row.updatedAt > DRAFT_MAX_AGE_MS;

// ---------------------------------------------------------------------------
// The database, and the other windows
// ---------------------------------------------------------------------------

type Database = { backend: CacheBackend; fence: Fence };

let database: Database | null | undefined;
let queue: Promise<unknown> = Promise.resolve();

/** Every kind of work this page keeps, told when rows change under it. */
const stores = new Set<{
  forgotten: (gone: (owner: Whose) => boolean) => void;
  changed: (keys: readonly string[]) => void;
}>();

function openDatabase(): Database | null {
  if (database !== undefined) return database;
  const backend = indexedDbBackend(undefined, WORK);
  database = backend && { backend, fence: new Fence(backend, "workIndex") };
  if (database && typeof window !== "undefined") {
    void dropExpired();
    setInterval(() => void dropExpired(), KEPT_WORK_EXPIRY_MS);
  }
  return database;
}

/** Runs `step` after everything asked for before it. Rejects where nothing can be stored. */
function inTurn<T>(step: (db: Database) => Promise<T>): Promise<T> {
  const run = async () => {
    const db = openDatabase();
    // i18n-ignore-next-line: an internal failure, answered as "not kept"; never shown
    if (!db) throw new Error("kept work: no database");
    await db.fence.open();
    return step(db);
  };
  const next = queue.then(run, run);
  queue = next.catch(() => undefined);
  return next;
}

let channel: BroadcastChannel | null | undefined;

/** The windows of this app on this device; each only hears the others. */
function windows(): BroadcastChannel | null {
  if (channel !== undefined) return channel;
  channel =
    typeof window === "undefined" || typeof BroadcastChannel === "undefined"
      ? null
      : new BroadcastChannel("rein.kept-work");
  if (channel) {
    channel.onmessage = ({ data }: MessageEvent<{ keys?: unknown }>) => {
      if (!Array.isArray(data?.keys)) return;
      const keys = data.keys.filter((key) => typeof key === "string");
      for (const store of stores) store.changed(keys);
    };
  }
  return channel;
}

function tellWindows(keys: readonly string[]): void {
  if (keys.length > 0) windows()?.postMessage({ keys });
}

/** Work nobody changed for a month goes, as an unsent draft does. */
async function dropExpired(): Promise<void> {
  let old: string[] = [];
  await inTurn(({ backend }) =>
    backend.change("workIndex", (rows) => {
      const expired = work(rows).filter(isExpired);
      old = expired.map((row) => row.key);
      return expired.length > 0 ? { drop: expired.flatMap(bothRows) } : null;
    }),
  ).catch(() => undefined);
  if (old.length === 0) return;
  for (const store of stores) store.changed(old);
  tellWindows(old);
}

// ---------------------------------------------------------------------------
// Whose work it is
// ---------------------------------------------------------------------------

/** The daemon each connected computer's last hello named. */
const owners = new Map<MachineKey, WorkOwner>();
const ownerListeners = new Set<() => void>();
type ForgetListener = (left: (owner: Whose) => boolean) => void;
const forgetListeners = new Set<ForgetListener>();

/**
 * Notes the daemon a computer's hello named; null for one too old to name
 * itself. Nothing of a computer added over SSH is written here (ADR-142).
 */
export function noteWorkOwner(key: MachineKey | null, owner: WorkOwner | null): void {
  const at = key ?? LOCAL_MACHINE;
  const before = owners.get(at);
  if (owner === null || sshIdOf(at) !== null) {
    if (!owners.delete(at)) return;
  } else {
    // The same daemon again: whatever is bound to it stays bound.
    const isSame = before?.hostKey === owner.hostKey && before.target === owner.target;
    if (isSame && before?.stillWanted()) return;
    owners.set(at, owner);
    // Read now: a computer forgotten from here on must stop what comes later.
    void inTurn(({ fence }) => fence.openScopes(namesOf(owner))).catch(() => undefined);
  }
  for (const listener of [...ownerListeners]) listener();
}

function subscribeOwners(listener: () => void): () => void {
  ownerListeners.add(listener);
  return () => {
    ownerListeners.delete(listener);
  };
}

/** Whose work a view of the computer `key` keeps; null while no daemon was named. */
export function useWorkOwner(key: MachineKey | null): WorkOwner | null {
  const read = () => owners.get(key ?? LOCAL_MACHINE) ?? null;
  return useSyncExternalStore(subscribeOwners, read, read);
}

/** Tells `listener` which computers this device left, so that a page drops their work too. */
export function onWorkForgotten(listener: ForgetListener): () => void {
  forgetListeners.add(listener);
  return () => {
    forgetListeners.delete(listener);
  };
}

function tellForgotten(gone: (owner: Whose) => boolean, left: (owner: Whose) => boolean): void {
  for (const store of stores) store.forgotten(gone);
  for (const [key, owner] of [...owners]) if (left(owner)) owners.delete(key);
  for (const listener of [...forgetListeners]) listener(left);
  for (const listener of [...ownerListeners]) listener();
}

/**
 * Leaving the account forgets all of it, and refuses what other tabs still
 * write. A page keeps in memory what it holds of its own daemon or a direct
 * pairing, which it can still reach.
 */
export async function forgetAllWork(): Promise<void> {
  tellForgotten(
    () => true,
    (owner) => owner.target?.startsWith("machine:") === true,
  );
  await inTurn(({ fence }) => fence.reset()).catch(() => undefined);
}

/** Deletes what `gone` names, and refuses what other tabs still write for `names`. */
async function forgetIn(
  gone: (owner: Whose) => boolean,
  names: (rows: readonly IndexRow[]) => readonly string[],
): Promise<void> {
  let deleted: string[] = [];
  await inTurn(({ fence }) =>
    fence.forget((rows) => {
      const all = work(rows);
      const going = all.filter(gone);
      deleted = going.map((row) => row.key);
      return { names: names(all), drop: going.flatMap(bothRows) };
    }),
  ).catch(() => undefined);
  tellWindows(deleted);
}

/** Forgets the work of one target, and of the daemon last reached through it. */
export async function forgetWorkOf(target: string | null, hostKey: string | null): Promise<void> {
  const gone = (owner: Whose) =>
    (target !== null && owner.target === target) || (hostKey !== null && owner.hostKey === hostKey);
  tellForgotten(gone, gone);
  await forgetIn(gone, () => [target, hostKey].filter((name) => name !== null));
}

/** Forgets the work of rein-connect machines not in `keep` (ids). */
export async function forgetWorkOfRemoved(keep: ReadonlySet<string>): Promise<void> {
  const gone = ({ target }: Whose) =>
    target?.startsWith("machine:") === true && !keep.has(target.slice("machine:".length));
  const reached = [...owners.values()].filter(gone).map(({ target }) => target);
  if (reached.length > 0) tellForgotten(gone, gone);
  await forgetIn(gone, (rows) => {
    const kept = rows.filter(gone).map(({ target }) => target);
    return [...new Set([...reached, ...kept])].filter((name) => name !== null);
  });
}

// ---------------------------------------------------------------------------
// The work
// ---------------------------------------------------------------------------

/** Tells this page's rows from another window's. */
const page = Math.random().toString(36).slice(2);
let written = 0;

export type KeptEntry<T> = {
  /** The rest of its key, after the parts asked for. */
  rest: string[];
  value: T;
  /**
   * This page shows it from now on, and may change or remove the row. False
   * when it changed that very entry since it was read: what it read is older.
   */
  take: () => boolean;
};

export type KeptWork<T> = {
  /** The stored entries whose key starts with `parts`, oldest first. */
  list: (owner: WorkOwner, parts: readonly string[]) => Promise<KeptEntry<T>[]>;
  /** Keeps a value: written soon, and at once when the page is hidden. */
  write: (owner: WorkOwner, parts: readonly string[], value: T) => void;
  /** Removes an entry, unless another window wrote it since. */
  remove: (owner: WorkOwner, parts: readonly string[]) => void;
  /** Whether the last value written is stored, so that a reload finds it. */
  holds: (owner: WorkOwner, parts: readonly string[]) => boolean;
  /**
   * Claims entries for this window, to hand them on: whether each is still its
   * to give. Not when another window claimed or removed it first.
   */
  claim: (owner: WorkOwner, entries: readonly (readonly string[])[]) => Promise<boolean[]>;
  /** Writes what waits; settles once each write landed or was refused. */
  flush: () => Promise<void>;
};

type Options<T> = {
  /** All of the kind's rows stay under this many characters together. */
  maxChars: number;
  sizeOf: (value: T) => number;
  /** False for a value that must not be written here; what was kept of it goes. */
  mayKeep?: (value: T, parts: readonly string[]) => boolean;
  /** Refuses a stored value it cannot use. */
  parse: (value: unknown) => T | null;
  /**
   * Another window stored or removed (null) an entry. Answering true takes it,
   * as {@link KeptEntry.take} does.
   */
  onElsewhere?: (hostKey: string, parts: string[], value: T | null) => boolean;
};

/**
 * A store of one `kind` of work. Past `maxChars` a value is not kept, rather
 * than that another one is dropped for it.
 */
export function createKeptWork<T>(
  kind: string,
  { maxChars, sizeOf, mayKeep = () => true, parse, onElsewhere }: Options<T>,
): KeptWork<T> {
  type Pending = { owner: WorkOwner; value: T | null };
  /** Values not stored yet, and entries not removed yet (null). */
  const pending = new Map<string, Pending>();
  const saving = new Map<string, { entry: Pending; done: Promise<void> }>();
  /** The revision of the row this page read or wrote, by key, and whose it is. */
  const seen = new Map<string, { revision: string; owner: Whose }>();
  /** When this page last changed an entry, in its own order of events. */
  const touched = new Map<string, number>();
  let clock = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;
  /** When the oldest value that waits was written, until the next flush. */
  let waitingSince: number | null = null;

  /** Whether another window is handing a row on; it is looked at again once the claim is over. */
  function isTaken(row: IndexRow): boolean {
    const left = (row.takenAt ?? 0) + CLAIM_MS - Date.now();
    if (!row.takenBy || row.takenBy === page || left <= 0) return false;
    setTimeout(() => void changedElsewhere(row.key).catch(() => undefined), left);
    return true;
  }

  const keyOf = ({ hostKey }: WorkOwner, parts: readonly string[]) =>
    JSON.stringify([hostKey, kind, ...parts]);
  const partsOf = (key: string) => {
    const [hostKey = "", ofKind, ...parts] = JSON.parse(key) as string[];
    return ofKind === kind ? { hostKey, parts } : null;
  };

  /** Whether the entry needs no further try: stored, removed, or not to be kept any more. */
  function settle(key: string, { owner, value: given }: Pending): Promise<boolean> {
    // Asked here and not for every letter typed: it reads the whole text.
    const isAllowed = given !== null && mayKeep(given, partsOf(key)?.parts ?? []);
    const value = isAllowed ? given : null;
    return inTurn(async ({ backend, fence }) => {
      const names = namesOf(owner);
      await fence.openScopes(names);
      let settled = false;
      written += 1;
      const revision = `${page}-${written}`;
      const wrote = await backend.change("workIndex", (rows) => {
        settled = !owner.stillWanted() || !fence.allows(rows, names);
        if (settled) return null;
        const all = work(rows);
        const there = all.find((row) => row.key === key);
        const isOurs = !there || there.revision === seen.get(key)?.revision;
        if (value === null) {
          settled = true;
          return there && isOurs ? { drop: bothRows(there) } : null;
        }
        if (!isOurs) return null;
        const size = sizeOf(value);
        const others = all.filter((row) => row.kind === kind && row.key !== key);
        if (others.reduce((sum, row) => sum + row.size, size) > maxChars) return null;
        settled = true;
        const { hostKey, target } = owner;
        const row = { key, kind, hostKey, target, revision, size, updatedAt: Date.now() };
        const stored: WorkRow = { key, value };
        return {
          put: [
            { store: "workIndex", row },
            { store: "work", row: stored },
          ],
        };
      });
      if (wrote) {
        if (value === null) seen.delete(key);
        else seen.set(key, { revision, owner });
        tellWindows([key]);
      } else if (settled && value !== null) seen.delete(key);
      return settled;
    });
  }

  async function save(key: string, entry: Pending): Promise<void> {
    const settled = await settle(key, entry).catch(() => false);
    if (saving.get(key)?.entry === entry) saving.delete(key);
    if (settled && pending.get(key) === entry) pending.delete(key);
  }

  async function flush(): Promise<void> {
    if (timer !== null) clearTimeout(timer);
    timer = null;
    waitingSince = null;
    for (const [key, entry] of pending) {
      if (saving.get(key)?.entry !== entry) saving.set(key, { entry, done: save(key, entry) });
    }
    await Promise.all([...saving.values()].map(({ done }) => done));
    // Full or blocked: there may be room later.
    if (pending.size > 0) timer ??= setTimeout(flush, KEPT_WORK_RETRY_MS);
  }

  function put(owner: WorkOwner, parts: readonly string[], value: T | null): void {
    const key = keyOf(owner, parts);
    clock += 1;
    touched.set(key, clock);
    pending.set(key, { owner, value });
  }

  async function readAll(owner: WorkOwner, parts: readonly string[]): Promise<KeptEntry<T>[]> {
    const asOf = clock;
    const rows = await inTurn(async ({ backend, fence }) => {
      await fence.openScopes(namesOf(owner));
      const index = work(await backend.getAll("workIndex"));
      const found = index.flatMap((row) => {
        const at = row.hostKey === owner.hostKey && !isExpired(row) ? partsOf(row.key) : null;
        return at && parts.every((part, place) => at.parts[place] === part) && !isTaken(row)
          ? [{ row, rest: at.parts.slice(parts.length) }]
          : [];
      });
      return Promise.all(
        found.map(async ({ row, rest }) => {
          const stored = await backend.get<WorkRow>("work", row.key);
          return { row, rest, value: stored ? parse(stored.value) : null };
        }),
      );
    });
    // Forgotten while it was read.
    if (!owner.stillWanted()) return [];
    return rows
      .sort((a, b) => a.row.updatedAt - b.row.updatedAt)
      .flatMap(({ row, rest, value }) => {
        if (value === null) return [];
        const take = () => {
          if ((touched.get(row.key) ?? 0) > asOf) return false;
          seen.set(row.key, { revision: row.revision, owner });
          return true;
        };
        return [{ rest, value, take }];
      });
  }

  /** Another window changed a row: what this page knew of it is not so any more. */
  async function changedElsewhere(key: string): Promise<void> {
    const at = partsOf(key);
    if (!at || pending.has(key)) return;
    const [row, stored] = await inTurn(async ({ backend }) => [
      await backend.get<IndexRow>("workIndex", key),
      await backend.get<WorkRow>("work", key),
    ]);
    if (pending.has(key)) return;
    if (row && isTaken(row)) {
      seen.delete(key);
      onElsewhere?.(at.hostKey, at.parts, null);
      return;
    }
    if (row?.revision === seen.get(key)?.revision) return;
    seen.delete(key);
    const value = stored ? parse(stored.value) : null;
    if (onElsewhere?.(at.hostKey, at.parts, value) && row) {
      seen.set(key, { revision: row.revision, owner: row });
    }
  }

  stores.add({
    forgotten(gone) {
      for (const [key, { owner }] of [...pending]) if (gone(owner)) pending.delete(key);
      for (const [key, { owner }] of [...seen]) if (gone(owner)) seen.delete(key);
    },
    changed(keys) {
      for (const key of keys) void changedElsewhere(key).catch(() => undefined);
    },
  });

  if (typeof window !== "undefined") {
    installDraftFlushHandlers(
      window,
      () => typeof document !== "undefined" && document.visibilityState === "hidden",
      () => void flush(),
    );
  }

  return {
    async list(owner, parts) {
      windows();
      for (const wait of READ_RETRY_MS) {
        try {
          return await readAll(owner, parts);
        } catch {
          if (openDatabase() === null) return [];
          await new Promise((resolve) => setTimeout(resolve, wait));
        }
      }
      return readAll(owner, parts).catch(() => []);
    },
    write(owner, parts, value) {
      if (!owner.stillWanted()) return;
      put(owner, parts, value);
      const now = Date.now();
      waitingSince ??= now;
      const left = waitingSince + MAX_DELAY_MS - now;
      if (timer !== null) clearTimeout(timer);
      timer = setTimeout(flush, Math.max(0, Math.min(DRAFT_WRITE_DELAY_MS, left)));
    },
    remove(owner, parts) {
      put(owner, parts, null);
      void flush();
    },
    holds(owner, parts) {
      const key = keyOf(owner, parts);
      return !pending.has(key) && seen.has(key) && owner.stillWanted();
    },
    async claim(owner, entries) {
      await flush();
      const keys = entries.map((parts) => keyOf(owner, parts));
      let mine = keys.map(() => true);
      const claimed = await inTurn(async ({ backend, fence }) => {
        const names = namesOf(owner);
        await fence.openScopes(names);
        return backend.change("workIndex", (rows) => {
          if (!owner.stillWanted() || !fence.allows(rows, names)) return null;
          const all = work(rows);
          const found = keys.map((key) => all.find((row) => row.key === key));
          mine = found.map((row, place) => {
            // Never stored: no other window knows of it.
            if (!row) return !seen.has(keys[place] ?? "");
            const isFree = !row.takenBy || row.takenBy === page;
            return isFree || Date.now() - (row.takenAt ?? 0) >= CLAIM_MS;
          });
          const put = found.flatMap((row, place) => {
            if (!row || !mine[place]) return [];
            seen.set(row.key, { revision: row.revision, owner });
            const taken = { ...row, takenBy: page, takenAt: Date.now() };
            return [{ store: "workIndex" as const, row: taken }];
          });
          return { put };
        });
      });
      if (claimed) tellWindows(keys.filter((_, place) => mine[place]));
      return mine;
    },
    flush,
  };
}

/** Back to a page just opened, for tests; what is stored stays, as after a reload. */
export function resetKeptWorkForTests(): void {
  owners.clear();
  database = undefined;
  for (const listener of [...ownerListeners]) listener();
}
