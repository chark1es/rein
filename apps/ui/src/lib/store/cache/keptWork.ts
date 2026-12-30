/**
 * What a person made in the IDE and has not saved or sent yet, kept on this
 * device: file edits and review comments (ADR-309).
 *
 * These are the person's words. A computer that refuses this device only hides
 * them (`keptDataAccess`): they are offered for copying or discarding
 * (`HiddenComputers.tsx`), and go only when the person signs out, removes that
 * computer here, or discards them, or after a month. What came from the computer
 * with them, the text an edit is based on and the lines a comment quotes, is
 * kept apart as their {@link Stored.origin} and goes when the saved threads go.
 *
 * Work is bound to the daemon a `hello` named, never to a host name or an address
 * (ADR-094). Every write asks inside its own transaction whether any tab signed
 * out or forgot that computer since this one reached it (`fence.ts`, ADR-297).
 *
 * Two windows can work on one file. Each knows the revision of the row it read
 * or wrote, and never writes over or removes another one. Its own work is then
 * not kept, which {@link KeptWork.holds} says, so the person is asked before
 * leaving.
 *
 * It has a database of its own, for the reason the images have one.
 */

import { useCallback, useEffect, useState, useSyncExternalStore } from "react";
import { DRAFT_MAX_AGE_MS, DRAFT_WRITE_DELAY_MS, installDraftFlushHandlers } from "@/lib/drafts";
import { textPrint } from "@/lib/textPrint";
import { storedReplyIds } from "../heldReplies";
import { LOCAL_MACHINE, type MachineKey, sshIdOf } from "../machines";
import { keptDataAccess, onRefusalsChange, targetExpired } from "../refusals";
import {
  areDatabasesClosed,
  type CacheBackend,
  type CacheRow,
  guarded,
  indexedDbBackend,
  WORK,
} from "./backend";
import {
  allows,
  type Began,
  Fence,
  type Generations,
  isGeneration,
  isSince,
  type Pass,
  passOf,
} from "./fence";

/** The daemon work belongs to, and until when it may be kept. */
export type WorkOwner = {
  readonly hostKey: string;
  /** What its data is kept under, as a refusal names it: `machine:<id>`, `paired:<key>`, `local`. */
  readonly target: string;
  /** The computer's name at its hello, to name it by once it is gone. */
  readonly name?: string;
  /** Leave to write for it, from its hello: a forget since then, in any tab, ends it. */
  readonly pass: Pass;
  /** The same, as far as this tab knows without looking: for what a view shows. */
  readonly stillWanted: () => boolean;
};
type Whose = Pick<WorkOwner, "hostKey" | "target">;

/** The longest a value waits to be written while the person types on. */
const MAX_DELAY_MS = 2_000;
/** How long after a refused write it is tried again. */
export const KEPT_WORK_RETRY_MS = 15_000;
/** How often what is too old is looked for, also while the app stays open. */
export const KEPT_WORK_EXPIRY_MS = 60 * 60 * 1000;
/**
 * How long a claim holds unless its window goes on saying that it has it. One that is
 * gone by then never handed on what it claimed.
 */
export const CLAIM_MS = 10_000;
/** How long storage may take to answer a claim. */
export const CLAIM_WAIT_MS = 5_000;
/** Waits before each new try at a first read the store refused. */
const READ_RETRY_MS = [1_000, 4_000, 15_000] as const;

type IndexRow = CacheRow & {
  kind: string;
  hostKey: string;
  target: string;
  name?: string;
  revision: string;
  size: number;
  /** Of what it says, to know the same words by; missing on a long one. */
  print?: string;
  /** What came from the computer was dropped. */
  stripped?: boolean;
  updatedAt: number;
};
/** One piece of work, the person's words apart from what came from the computer. */
export type Stored = {
  /** The file it is about, for a person to know it by. */
  about: string;
  text: string;
  /** What else it takes to bring it back. */
  more: unknown;
  /** What came from the computer; null once that was dropped. */
  origin: unknown;
};
type WorkRow = CacheRow & Stored;

/**
 * Beside the work: a computer whose hello was accepted, before anything is kept
 * for it. `dropped`: what came from it was dropped since, and nothing of the kind
 * is stored again until its next hello. A write finds that in its own transaction,
 * and one that finds no row at all keeps the words alone, so a row may expire.
 */
const REACHED = "reached\n";
type Reached = CacheRow & { target: string; dropped: boolean; updatedAt: number };
const reachedKey = (target: string): string => `${REACHED}${target}`;
const reachedRow = (target: string, dropped: boolean, updatedAt = Date.now()): Reached => ({
  key: reachedKey(target),
  target,
  dropped,
  updatedAt,
});
const reachedIn = (rows: readonly CacheRow[]) =>
  rows.filter((row) => row.key.startsWith(REACHED)) as Reached[];

/**
 * Beside the work too: which window sends a waiting reply by itself, or that the
 * reply is `over`: discarded, or answered ({@link mayReplyGo}). It says no more
 * than the reply's id, so it stays through a sign-out, as the reply does.
 */
const CLAIMED = "reply claimed\n";
type ReplyClaim = CacheRow & {
  takenBy: string;
  updatedAt: number;
  over?: true;
  /** Over since a daemon has it, and not because the person discarded it. */
  accepted?: true;
  /** Its window stopped trying, and the reply's stored copy could not say so ({@link stopReply}). */
  stopped?: true;
};
const claimKey = (id: string): string => `${CLAIMED}${id}`;

/**
 * Beside the work: what every window has to know of one entry, whether or not it has a
 * row. Only a print of its key: that is enough to know it by, and names no computer,
 * folder or file.
 *
 * - With `takenBy`, that window is handing the entry on, from `updatedAt` for
 *   {@link CLAIM_MS} ({@link KeptWork.claim}).
 * - Without, the entry is out: no window stores or hands it on any more. It may hold a
 *   secret ({@link KeptWork.purge}), or it came to its end ({@link KeptWork.end}), and
 *   `words` is a print of what it said then.
 */
const MARKED = "kept out\n";
type Mark = CacheRow & { updatedAt: number; takenBy?: string; words?: string };
const markKey = (key: string): string => `${MARKED}${textPrint(key)}`;
const marks = (rows: readonly CacheRow[]) =>
  rows.filter((row) => row.key.startsWith(MARKED)) as Mark[];
const isOut = (mark: Mark | undefined): mark is Mark => !!mark && mark.takenBy === undefined;
/** How long another window's claim still holds, in ms; 0 for none. */
const takenFor = (mark: Mark | undefined): number =>
  mark?.takenBy === undefined || mark.takenBy === page
    ? 0
    : Math.max(0, mark.updatedAt + CLAIM_MS - Date.now());

const work = (rows: readonly CacheRow[]) =>
  rows.filter(
    (row) =>
      !isGeneration(row) && ![REACHED, CLAIMED, MARKED].some((kind) => row.key.startsWith(kind)),
  ) as IndexRow[];
const claims = (rows: readonly CacheRow[]) =>
  rows.filter((row) => row.key.startsWith(CLAIMED)) as ReplyClaim[];

/** Longer words are not compared: they are read whole for it, with every write. */
const MAX_PRINTED_CHARS = 100_000;
const printOf = ({ text, more, origin }: Stored): string | undefined =>
  text.length > MAX_PRINTED_CHARS ? undefined : textPrint(JSON.stringify([text, more, origin]));

const bothRows = ({ key }: CacheRow) => [
  { store: "work" as const, key },
  { store: "workIndex" as const, key },
];

const isExpired = (row: { updatedAt: number }) => Date.now() - row.updatedAt > DRAFT_MAX_AGE_MS;

// ---------------------------------------------------------------------------
// The database, and the other windows
// ---------------------------------------------------------------------------

type Database = {
  backend: CacheBackend;
  /**
   * For {@link ReplyClaim}s alone, also in a window left over from a session that ended:
   * the reply stays on the device, and what became of it here keeps others from sending it.
   */
  forClaims: CacheBackend;
  fence: Fence;
};

let database: Database | null | undefined;
let queue: Promise<unknown> = Promise.resolve();

/** Every kind of work this page keeps, told when rows change under it. */
const stores = new Set<{
  forgotten: (gone: (owner: Whose) => boolean) => void;
  discarded: (key: string) => void;
  /** `isRemoved`: a window saved, closed or deleted them, so no row is there any more. */
  changed: (keys: readonly string[], isRemoved?: boolean) => void;
  /** Forgets what the page holds, as when it is closed; for tests. */
  reset: () => void;
}>();
/** Told when any row changed, in this window or another. */
const rowListeners = new Set<() => void>();

function rowsChanged(): void {
  for (const listener of [...rowListeners]) listener();
}

function openDatabase(): Database | null {
  if (database !== undefined) return database;
  const forClaims = indexedDbBackend(undefined, WORK);
  const backend = forClaims && guarded(forClaims);
  database = backend && { backend, forClaims, fence: new Fence(backend, "workIndex") };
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

/**
 * Deletes what is too old at the app's start and every hour from then on,
 * whether or not a computer answers or the IDE is opened.
 */
export function startKeptWork(): void {
  void inTurn(async () => undefined).catch(() => undefined);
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
    channel.onmessage = ({ data }: MessageEvent<{ keys?: unknown; isRemoved?: unknown }>) => {
      if (!Array.isArray(data?.keys)) return;
      const keys = data.keys.filter((key) => typeof key === "string");
      for (const store of stores) store.changed(keys, data.isRemoved === true);
      rowsChanged();
    };
  }
  return channel;
}

function tellWindows(keys: readonly string[], isRemoved = false): void {
  if (keys.length === 0) return;
  windows()?.postMessage({ keys, isRemoved });
  rowsChanged();
}

/** Work nobody changed for a month goes, as an unsent draft does. */
async function dropExpired(): Promise<void> {
  let old: string[] = [];
  await inTurn(({ backend }) =>
    backend.change("workIndex", (rows) => {
      // A claim stays as long as its reply, which a refusal keeps for longer. One
      // without a stored copy is a month past going by itself in any window. Asked
      // with the claims in hand: a reply can have been stored since this was due.
      const replies = storedReplyIds();
      const isOver = ({ key }: ReplyClaim) => replies?.has(key.slice(CLAIMED.length)) === false;
      const expired = work(rows).filter(isExpired);
      old = expired.map((row) => row.key);
      // A computer this page is still on has not been away, however long ago its
      // hello was.
      const here = new Set([...owners.values()].map(({ target }) => target));
      const stays = reachedIn(rows).filter(
        (row) => isExpired(row) && !row.dropped && here.has(row.target),
      );
      const over = [
        ...claims(rows).filter(isOver),
        ...marks(rows),
        ...reachedIn(rows).filter((row) => !stays.includes(row)),
      ].filter(isExpired);
      const drop = [...expired, ...over].flatMap(bothRows);
      const put = stays.map(({ target }) => ({
        store: "workIndex" as const,
        row: reachedRow(target, false),
      }));
      return drop.length > 0 || put.length > 0 ? { drop, put } : null;
    }),
  ).catch(() => undefined);
  if (old.length === 0) return;
  for (const store of stores) store.changed(old);
  tellWindows(old);
}

// ---------------------------------------------------------------------------
// Whose work it is
// ---------------------------------------------------------------------------

/**
 * Stores that the computer accepts this device, before anything is kept for it.
 * Rejects, and with it every write that waits for it, where that cannot be stored.
 * What was dropped since that hello stays dropped: a try made again is no new one.
 */
async function storeReached(
  { backend }: Database,
  target: string,
  generations: Generations,
  hello: Began,
): Promise<void> {
  await backend.change("workIndex", (rows) => {
    const there = reachedIn(rows).find((row) => row.target === target);
    const isGone = there
      ? there.dropped && isSince(hello, there.updatedAt)
      : // Never noted, so no mark could be left on it: the list of computers says.
        hello.isRepeat && targetExpired(target);
    return allows(rows, generations) && !isGone
      ? { put: [{ store: "workIndex", row: reachedRow(target, false) }] }
      : null;
  });
}

/** The daemon each connected computer's last hello named. */
const owners = new Map<MachineKey, WorkOwner>();
/** Owners forgotten in this tab: nothing more is written for them. */
const retired = new WeakSet<WorkOwner>();
const ownerListeners = new Set<() => void>();

function ownersChanged(): void {
  for (const listener of [...ownerListeners]) listener();
}

/**
 * Notes the daemon a computer's hello named; null for one too old to name
 * itself. Nothing of a computer added over SSH is written here (ADR-142).
 * `signedOut` says whether another tab signed this device out.
 */
export function noteWorkOwner(
  key: MachineKey | null,
  daemon: (Whose & { name?: string }) | null,
  signedOut: () => boolean,
): WorkOwner | null {
  const at = key ?? LOCAL_MACHINE;
  const before = owners.get(at);
  if (daemon === null || sshIdOf(at) !== null) {
    if (owners.delete(at)) ownersChanged();
    return null;
  }
  // The same daemon again: whatever is bound to it stays bound.
  const isSame = before?.hostKey === daemon.hostKey && before.target === daemon.target;
  if (isSame && before?.stillWanted()) {
    // Accepted again: it may have refused this device since, for as long as it likes.
    const hello: Began = { at: Date.now(), isRepeat: false };
    void before
      .pass()
      .then((generations) => inTurn((db) => storeReached(db, before.target, generations, hello)))
      .catch(() => undefined);
    return before;
  }
  const { hostKey, target, name = "" } = daemon;
  const owner: WorkOwner = {
    hostKey,
    target,
    name,
    // Read now: a computer forgotten from here on must stop what comes later.
    pass: passOf((hello) =>
      inTurn(async (db) => {
        const generations = await db.fence.take([hostKey, target], hello);
        await storeReached(db, target, generations, hello);
        return generations;
      }),
    ),
    stillWanted: () => !retired.has(owner) && !signedOut(),
  };
  owners.set(at, owner);
  for (const listener of [...helloListeners]) listener(owner);
  ownersChanged();
  return owner;
}

const helloListeners = new Set<(owner: WorkOwner) => void>();

/**
 * Told of each new owner. A sign-out ends the one before, and a page goes on holding what
 * is unsaved for its own computer: from here on that can be kept again.
 */
export function onWorkOwner(listener: (owner: WorkOwner) => void): () => void {
  helloListeners.add(listener);
  return () => {
    helloListeners.delete(listener);
  };
}

/** Whether `owner` is the computer of `before`, whose leave to write has ended. */
export const takesOver = (owner: WorkOwner, before: WorkOwner): boolean =>
  owner !== before &&
  owner.hostKey === before.hostKey &&
  owner.target === before.target &&
  !before.stillWanted();

function subscribeOwners(listener: () => void): () => void {
  ownerListeners.add(listener);
  const offRefusals = onRefusalsChange(listener);
  return () => {
    ownerListeners.delete(listener);
    offRefusals();
  };
}

/**
 * Whose work a view of the computer `key` shows and keeps. Null while no daemon
 * was named, and for a computer that refuses this device: what is kept for it
 * is not shown, and stays as it is.
 */
export function useWorkOwner(key: MachineKey | null): WorkOwner | null {
  const at = key ?? LOCAL_MACHINE;
  const read = () => (keptDataAccess(at) === "use" ? (owners.get(at) ?? null) : null);
  return useSyncExternalStore(subscribeOwners, read, read);
}

/**
 * - `left`: this device left the computer. A page drops its work too.
 * - `stripped`: what came from the computer goes. A page drops that from its
 *   memory as well, and reads the words back if the computer is used again.
 */
type ForgetListener = (how: "left" | "stripped", which: (owner: Whose) => boolean) => void;
const forgetListeners = new Set<ForgetListener>();

export function onWorkForgotten(listener: ForgetListener): () => void {
  forgetListeners.add(listener);
  return () => {
    forgetListeners.delete(listener);
  };
}

function tellForgotten(gone: (owner: Whose) => boolean, left: (owner: Whose) => boolean): void {
  for (const store of stores) store.forgotten(gone);
  for (const [key, owner] of [...owners]) {
    if (gone(owner)) retired.add(owner);
    if (left(owner)) owners.delete(key);
  }
  for (const listener of [...forgetListeners]) listener("left", left);
  ownersChanged();
}

/**
 * The account as it is now, for what is asked of it and answered later. Beside
 * the queue, since a step in it waits for this.
 */
export function workAccount(): Pass {
  return passOf(async (began) => {
    const db = openDatabase();
    // i18n-ignore-next-line: an internal failure; never shown
    if (!db) throw new Error("kept work: no database");
    return db.fence.take([], began);
  });
}

/** The part of {@link forgetAllWork} that is this page's own: what it holds in memory. */
export function leaveAllWork(): void {
  tellForgotten(
    () => true,
    (owner) => owner.target.startsWith("machine:"),
  );
}

/**
 * Leaving the account forgets all of it, and refuses what other tabs still
 * write. A page keeps in memory what it holds of its own daemon or a direct
 * pairing, which it can still reach. A reply that waits stays on the device, and
 * so does the claim that says it may have been sent.
 */
export async function forgetAllWork(): Promise<void> {
  const at = Date.now();
  leaveAllWork();
  await inTurn(({ fence }) => fence.reset(at, ({ key }) => key.startsWith(CLAIMED))).catch(
    () => undefined,
  );
}

/**
 * Forgets the work of one target and of one daemon: the person removed that
 * computer here. Deletes it, and refuses what other tabs still write for it. The
 * daemon of a target goes with it, whichever way it was reached, all in one
 * transaction: a computer added again after that is a new one. `isHereOnly` leaves what
 * is stored alone.
 */
export async function forgetWorkOf(
  target: string | null,
  hostKey: string | null,
  isHereOnly = false,
): Promise<void> {
  const hostKeys = new Set(hostKey === null ? [] : [hostKey]);
  for (const owner of owners.values()) if (owner.target === target) hostKeys.add(owner.hostKey);
  const gone = (owner: Whose) => owner.target === target || hostKeys.has(owner.hostKey);
  tellForgotten(gone, gone);
  if (isHereOnly) return;
  const at = Date.now();
  let deleted: string[] = [];
  await inTurn(({ fence }) =>
    fence.forget(
      (rows) => {
        for (const row of work(rows)) if (row.target === target) hostKeys.add(row.hostKey);
        const going = work(rows).filter(gone);
        deleted = going.map((row) => row.key);
        const names = [target, ...hostKeys].filter((name) => name !== null);
        const reached = reachedIn(rows).filter((row) => row.target === target);
        return { names, drop: [...going, ...reached].flatMap(bothRows) };
      },
      { at },
    ),
  ).catch(() => undefined);
  tellWindows(deleted);
}

/**
 * Deletes what is left of one daemon from before `at`, when a computer with it was
 * removed: it was reached another way, and only the saved threads knew that it is
 * the same one. They say so late, so what was kept since stays, as do its passes.
 */
export async function dropWorkFromBefore(hostKey: string, at: number): Promise<void> {
  let deleted: string[] = [];
  await inTurn(({ backend }) =>
    backend.change("workIndex", (rows) => {
      const going = work(rows).filter((row) => row.hostKey === hostKey && row.updatedAt < at);
      deleted = going.map((row) => row.key);
      return going.length > 0 ? { drop: going.flatMap(bothRows) } : null;
    }),
  ).catch(() => undefined);
  for (const store of stores) store.changed(deleted);
  tellWindows(deleted);
}

/**
 * Drops what came from the computers `gone` picks by target, and keeps the
 * person's words. For whenever their saved threads go without the person having
 * asked for it (`keptDataAccess`, and a computer that left the account). Returns
 * the computers it kept words of. `asked` is the {@link workAccount} an answer
 * about computers was asked of: one that comes after a sign-out changes nothing.
 */
export async function dropWorkOrigins(
  gone: (target: string) => boolean,
  asked?: Pass,
): Promise<{ target: string; name: string; host: null }[]> {
  const left = new Map<string, string>();
  const at = Date.now();
  // In its place in the queue at once, before whatever is stored after it.
  await inTurn(async ({ backend }) => {
    const account = await asked?.();
    const found: { rows?: IndexRow[] } = {};
    // The rows as they are when the computer is marked: what is stored after that
    // finds the mark and comes without its origin.
    await backend.change("workIndex", (now) => {
      if (account && !allows(now, account)) return null;
      found.rows = work(now).filter((row) => gone(row.target));
      // Also of one with nothing kept yet: a tab that reached it may be about to.
      const put = reachedIn(now)
        .filter((row) => !row.dropped && gone(row.target))
        .map(({ target }) => ({ store: "workIndex" as const, row: reachedRow(target, true, at) }));
      return put.length > 0 ? { put } : null;
    });
    if (!found.rows) return;
    for (const listener of [...forgetListeners]) listener("stripped", ({ target }) => gone(target));
    const { rows } = found;
    for (const { target, name = "" } of rows) left.set(target, name || (left.get(target) ?? ""));
    for (const { key, revision } of rows.filter((row) => !row.stripped)) {
      const stored = await backend.get<WorkRow>("work", key);
      if (!stored) continue;
      await backend.change("workIndex", (all) => {
        if (account && !allows(all, account)) return null;
        // Written meanwhile, or the computer just accepted this device again.
        const row = work(all).find((other) => other.key === key);
        if (row?.revision !== revision || !gone(row.target)) return null;
        const size = stored.text.length;
        const index: IndexRow = { ...row, size, stripped: true };
        const words: WorkRow = { ...stored, origin: null };
        return {
          put: [
            { store: "workIndex", row: index },
            { store: "work", row: words },
          ],
        };
      });
    }
  }).catch(() => undefined);
  return [...left].map(([target, name]) => ({ target, name, host: null }));
}

/**
 * A piece of work for a computer that refuses this device, as a person is offered
 * it. `revision` is the row it was read from: only that is thrown away.
 */
export type UnsentWork = {
  id: string;
  kind: string;
  about: string;
  text: string;
  revision: string;
};

/** Every piece kept under `target`, for copying or discarding. */
export function useUnsentWork(target: string): {
  unsent: UnsentWork[];
  discard: (work: UnsentWork) => void;
} {
  const [unsent, setUnsent] = useState<UnsentWork[]>([]);
  useEffect(() => {
    let live = true;
    const load = () => {
      void inTurn(async ({ backend }) => {
        const rows = work(await backend.getAll("workIndex")).filter(
          (row) => row.target === target && !isExpired(row),
        );
        return Promise.all(
          rows.map(async ({ key, kind, revision }) => {
            const stored = await backend.get<WorkRow>("work", key);
            const { about = "", text = "" } = stored ?? {};
            return { id: key, kind, about, text, revision };
          }),
        );
      }).then(
        (found) => {
          if (live) setUnsent(found.filter(({ text }) => text.trim() !== ""));
        },
        () => {
          if (live && areDatabasesClosed()) setUnsent([]);
        },
      );
    };
    windows();
    load();
    rowListeners.add(load);
    return () => {
      live = false;
      rowListeners.delete(load);
    };
  }, [target]);
  const discard = useCallback(({ id, revision }: UnsentWork) => {
    if (areDatabasesClosed()) return;
    for (const store of stores) store.discarded(id);
    void inTurn(({ backend }) =>
      backend.change("workIndex", (rows) => {
        // Other words that another window put there since stay, and are offered.
        const row = work(rows).find((other) => other.key === id && other.revision === revision);
        return row ? { drop: bothRows(row) } : null;
      }),
    ).then(
      () => tellWindows([id]),
      () => undefined,
    );
  }, []);
  return { unsent, discard };
}

// ---------------------------------------------------------------------------
// The work
// ---------------------------------------------------------------------------

/** Tells this page's rows from another window's. */
let page = Math.random().toString(36).slice(2);
let written = 0;

/**
 * - `mine`: this window may send the reply now.
 * - `taken`: another window claimed it, or a run of the app that has ended: it may
 *   have been sent.
 * - `over`: it was discarded, or it has its answer.
 * - `stopped`: a window gave up on it, and only a press on Retry sends it.
 */
export type ReplyLeave = "mine" | "taken" | "over" | "stopped";

/**
 * Whether a waiting reply may go by itself, asked right before each send. That it
 * is over is written in the same database ({@link endReply}), so one of the two
 * comes first, whichever window asks. A daemon that takes a repeat as a second
 * message (`isOnce`) gets a reply only from the window that claims it here
 * (ADR-321). One that knows repeats needs no claim of its own, but an earlier
 * one counts for it as well: it cannot tell what the daemon took before its
 * update. Rejects where storage does not say, or cannot keep a claim.
 */
export async function mayReplyGo(id: string, isOnce: boolean): Promise<ReplyLeave> {
  const answer: { leave?: ReplyLeave } = {};
  await inTurn(async ({ forClaims, fence }) => {
    const account = await fence.take([]);
    return forClaims.change("workIndex", (rows) => {
      const claim = claims(rows).find((row) => row.key === claimKey(id));
      if (claim?.over) answer.leave = "over";
      else if (claim?.stopped) answer.leave = "stopped";
      else if (claim) answer.leave = claim.takenBy === page ? "mine" : "taken";
      else if (!isOnce) answer.leave = "mine";
      if (claim || !isOnce || !allows(rows, account)) return null;
      answer.leave = "mine";
      const row: ReplyClaim = { key: claimKey(id), takenBy: page, updatedAt: Date.now() };
      return { put: [{ store: "workIndex", row }] };
    });
  });
  // i18n-ignore-next-line: the reply is kept as Not sent; never shown
  if (answer.leave === undefined) throw new Error("kept work: signed out");
  return answer.leave;
}

/** Whether there can be claims at all: without a database nothing was ever claimed. */
export function keepsReplyClaims(): boolean {
  return openDatabase() !== null;
}

/**
 * The reply was discarded, or a daemon has it: no window sends or shows it from here on.
 * False where that could not be noted.
 */
export async function endReply(id: string, how: "discarded" | "accepted"): Promise<boolean> {
  const row: ReplyClaim = {
    key: claimKey(id),
    takenBy: page,
    updatedAt: Date.now(),
    over: true,
    ...(how === "accepted" ? { accepted: true } : {}),
  };
  return inTurn(({ forClaims }) =>
    forClaims.change("workIndex", (rows) => {
      // A window that did not hear of the answer discards its row: a daemon has it still.
      const there = claims(rows).find(({ key }) => key === row.key);
      if (there?.accepted && !row.accepted) return null;
      return { put: [{ store: "workIndex", row }] };
    }),
  ).then(
    () => true,
    () => false,
  );
}

/**
 * A reply is Not sent from here on, and its stored copy still says that it waits, since the
 * browser refused to write it: noted here, or the next start would send it by itself.
 */
export async function stopReply(id: string): Promise<void> {
  await inTurn(({ forClaims }) =>
    forClaims.change("workIndex", (rows) => {
      const there = claims(rows).find((row) => row.key === claimKey(id));
      if (there?.over) return null;
      const claim = there ?? { key: claimKey(id), takenBy: page };
      const row: ReplyClaim = { ...claim, updatedAt: Date.now(), stopped: true };
      return { put: [{ store: "workIndex", row }] };
    }),
  ).catch(() => undefined);
}

/** Whether {@link endReply} was called for it. False where storage does not say. */
export function isReplyOver(id: string): Promise<boolean> {
  return inTurn(({ forClaims }) => forClaims.get<ReplyClaim>("workIndex", claimKey(id))).then(
    (claim) => claim?.over === true,
    () => false,
  );
}

/** The person sends a discarded or stopped one again after all, under the same id. */
export async function reviveReply(id: string): Promise<void> {
  await dropClaim(
    id,
    ({ over, accepted, stopped }) => (over === true && accepted !== true) || stopped === true,
  );
}

/** Gives a claim back: the reply never left this window. */
export async function unclaimReply(id: string): Promise<void> {
  await dropClaim(id, ({ over, takenBy }) => !over && takenBy === page);
}

async function dropClaim(id: string, isIt: (claim: ReplyClaim) => boolean): Promise<void> {
  await inTurn(({ forClaims }) =>
    forClaims.change("workIndex", (rows) => {
      const claim = claims(rows).find((row) => row.key === claimKey(id));
      return claim && isIt(claim) ? { drop: [{ store: "workIndex", key: claim.key }] } : null;
    }),
  ).catch(() => undefined);
}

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

/**
 * - `mine`: this window may hand it on. Where another window has other words for the
 *   entry, its row stays: only a revision this window saw is claimed.
 * - `taken`: another window is handing it on right now.
 * - `gone`: it came to its end in another window ({@link KeptWork.end}), which was told
 *   to `onElsewhere`.
 * - `changed`: another window changed it or a part of it, and nothing was changed here.
 *   This one shows those words in a moment.
 * - `unsure`: storage did not answer, or refused the claim, and another window can
 *   have the entry. It must not be handed on without asking the person.
 */
export type Claimed = "mine" | "taken" | "gone" | "changed" | "unsure";

export type KeptWork<T> = {
  /** The stored entries whose key starts with `parts`, oldest first. */
  list: (owner: WorkOwner, parts: readonly string[]) => Promise<KeptEntry<T>[]>;
  /** Keeps a value: written soon, and at once when the page is hidden. */
  write: (owner: WorkOwner, parts: readonly string[], value: T) => void;
  /**
   * Removes an entry, unless another window wrote it since. It wins over every
   * write asked for before it, also one that is under way: an entry has one
   * latest word (`pending`), and the database hears them in order.
   */
  remove: (owner: WorkOwner, parts: readonly string[]) => void;
  /**
   * Removes an entry whichever window wrote it, and keeps it out for a month from
   * now: it may hold what must not be stored at all, and another window may be
   * about to write it again.
   */
  purge: (owner: WorkOwner, parts: readonly string[]) => void;
  /**
   * The entry came to its end: it was handed on, or deleted by the person, and said
   * `words`. It goes with the entries about it ({@link Options.partOf}), and no window
   * stores or hands it on again. Where another window has other words of it stored, all
   * of it stays as it is instead.
   */
  end: (owner: WorkOwner, parts: readonly string[], words: string) => void;
  /** Whether the last value written is stored, so that a reload finds it. */
  holds: (owner: WorkOwner, parts: readonly string[]) => boolean;
  /**
   * Claims entries for this window, to hand them on: whether each is still its to
   * give. Never rejects, and answers within {@link CLAIM_WAIT_MS}. Without an answer
   * only an entry whose row was never read or written here is `mine`. A claim holds
   * until {@link end}, or until this window is gone.
   */
  claim: (owner: WorkOwner, entries: readonly (readonly string[])[]) => Promise<Claimed[]>;
  /** Writes what waits; settles once each write landed or was refused. */
  flush: () => Promise<void>;
};

type Options<T> = {
  /** All of the kind's rows stay under this many characters together. */
  maxChars: number;
  sizeOf: (value: T) => number;
  /** False for a value that must not be written here; what was kept of it goes. */
  mayKeep?: (value: T, parts: readonly string[], hostKey: string) => boolean;
  /** The person's words apart from what came from the computer, and back. */
  split: (value: T, parts: readonly string[]) => Stored;
  /** Refuses what it cannot use. Must do with an `origin` that is null. */
  join: (stored: Stored) => T | null;
  /**
   * Another window stored an entry, or there is none any more (null). Answering true
   * takes it, as {@link KeptEntry.take} does.
   */
  onElsewhere?: (hostKey: string, parts: string[], value: T | null, how: Elsewhere) => boolean;
  /**
   * The entry another one is a part of. Writing the part starts the month of the whole
   * anew; the part is out of reach while the whole is claimed, and ends with it.
   */
  partOf?: (parts: readonly string[]) => readonly string[] | null;
  /**
   * Whether an entry has words of this window that are not stored, which a claim then
   * hands on beside another window's. Else it gives way to those. Unless given, whatever
   * waits to be stored has.
   */
  hasOwnWords?: (parts: readonly string[]) => boolean;
  /**
   * A value of this window could not be stored beside `theirs`, which another one put
   * there unseen. Answering true takes that row: what is written then goes in its place.
   */
  onConflict?: (hostKey: string, parts: string[], theirs: T) => boolean;
  /** A value of this window is stored, or another one had stored the same. */
  onStored?: (hostKey: string, parts: string[], value: T) => void;
  /** The claim of another window on an entry ran out, and it is still there. */
  onReleased?: (hostKey: string, parts: string[]) => void;
  /** The person threw an entry away from the list of what was not sent. */
  onDiscard?: (hostKey: string, parts: string[]) => void;
};

/** Why an entry is not there: `over`, a print of its words, when it came to its end. */
export type Elsewhere = { over?: string; isRemoved?: boolean };

/**
 * A store of one `kind` of work. Past `maxChars` a value is not kept, rather
 * than that another one is dropped for it.
 */
export function createKeptWork<T>(
  kind: string,
  {
    maxChars,
    sizeOf,
    mayKeep = () => true,
    split,
    join,
    onElsewhere,
    partOf,
    hasOwnWords,
    onConflict,
    onStored,
    onReleased,
    onDiscard,
  }: Options<T>,
): KeptWork<T> {
  type Pending = { owner: WorkOwner; value: T | null; whoever?: boolean; ended?: string };
  /** Values not stored yet, and entries not removed yet (null). */
  const pending = new Map<string, Pending>();
  const saving = new Map<string, { entry: Pending; done: Promise<void> }>();
  /** The revision of the row this page read or wrote, by key, and whose it is. */
  const seen = new Map<string, { revision: string; owner: Whose }>();
  /**
   * The entries another window can have: a row of theirs was read, or a write of one
   * was tried, whatever became of it. Only for one that is not here it is certain
   * that no other window knows it.
   */
  const shared = new Set<string>();
  /** When this page last changed an entry, in its own order of events. */
  const touched = new Map<string, number>();
  let clock = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;
  /** When the oldest value that waits was written, until the next flush. */
  let waitingSince: number | null = null;

  /** The entries this page is handing on, and what says so to the other windows. */
  const holding = new Set<string>();
  let beat: ReturnType<typeof setInterval> | null = null;
  /** The entries another window is handing on, each until its claim is looked at again. */
  const hidden = new Map<string, ReturnType<typeof setTimeout>>();

  /** Whether another window is handing an entry on; it is looked at again once that is over. */
  function isTaken(key: string, mark: Mark | undefined): boolean {
    const left = takenFor(mark);
    if (left === 0) return false;
    clearTimeout(hidden.get(key));
    const look = () => {
      hidden.delete(key);
      const at = partsOf(key);
      if (at) onReleased?.(at.hostKey, at.parts);
    };
    hidden.set(key, setTimeout(look, left));
    return true;
  }

  /** Says again that this page has what it claimed: handing it on can take longer. */
  async function renewClaims(): Promise<void> {
    await inTurn(({ backend }) =>
      backend.change("workIndex", (rows) => {
        const all = marks(rows);
        const put = [...holding].flatMap((key) => {
          const mark = all.find((each) => each.key === markKey(key));
          if (mark?.takenBy === page) return [{ ...mark, updatedAt: Date.now() }];
          holding.delete(key);
          return [];
        });
        return { put: put.map((row) => ({ store: "workIndex" as const, row })) };
      }),
    ).catch(() => undefined);
    if (holding.size > 0 || beat === null) return;
    clearInterval(beat);
    beat = null;
  }

  const keyOf = ({ hostKey }: WorkOwner, parts: readonly string[]) =>
    JSON.stringify([hostKey, kind, ...parts]);
  /**
   * Whether a row is as this page read or wrote it. Also one it wrote and never
   * heard of: the answer to a write can be lost.
   */
  const isSeen = ({ key, revision }: IndexRow) =>
    revision === seen.get(key)?.revision || revision.startsWith(`${page}-`);
  const partsOf = (key: string) => {
    const [hostKey = "", ofKind, ...parts] = JSON.parse(key) as string[];
    return ofKind === kind ? { hostKey, parts } : null;
  };

  /** The key of the entry that the one with `key` is a part of, if it is one. */
  const wholeOf = (key: string): string | null => {
    const at = partsOf(key);
    const whole = at && partOf?.(at.parts);
    return whole ? JSON.stringify([at.hostKey, kind, ...whole]) : null;
  };

  /** The parts of an entry that this page read or wrote ({@link Options.partOf}). */
  const partsHere = (key: string) => [...seen.keys()].filter((part) => wholeOf(part) === key);

  const isOwn = (key: string) => hasOwnWords?.(partsOf(key)?.parts ?? []) ?? pending.has(key);

  /** The entry came to its end elsewhere; what this page has of it is told so. */
  function ended(key: string, mark: Mark): void {
    const at = partsOf(key);
    seen.delete(key);
    clearTimeout(hidden.get(key));
    hidden.delete(key);
    if (at) onElsewhere?.(at.hostKey, at.parts, null, { over: mark.words ?? "" });
  }

  /** Whether the entry needs no further try: stored, removed, or not to be kept any more. */
  async function settle(
    key: string,
    { owner, value: given, whoever = false, ended: words }: Pending,
  ): Promise<boolean> {
    const generations = await owner.pass();
    // Asked here and not for every letter typed: it reads the whole text.
    const isAllowed = given !== null && mayKeep(given, partsOf(key)?.parts ?? [], owner.hostKey);
    const value = isAllowed ? given : null;
    return inTurn(async ({ backend }) => {
      let settled = false;
      const out: { key?: string; mark?: Mark; conflict?: IndexRow } = {};
      const parts = partsOf(key)?.parts ?? [];
      const said = value === null ? null : split(value, parts);
      const print = said === null ? undefined : printOf(said);
      let sameAs: string | null = null;
      written += 1;
      const revision = `${page}-${written}`;
      const wrote = await backend.change("workIndex", (rows) => {
        settled = !allows(rows, generations);
        if (settled) return null;
        const all = work(rows);
        const there = all.find((row) => row.key === key);
        const isOurs = !there || isSeen(there);
        const drop = there ? bothRows(there) : [];
        if (whoever) {
          settled = true;
          const row: Mark = { key: markKey(key), updatedAt: Date.now() };
          return { drop, put: [{ store: "workIndex", row }] };
        }
        const markOf = (of: string) => marks(rows).find((mark) => mark.key === markKey(of));
        if (words !== undefined) {
          settled = true;
          holding.delete(key);
          const own = { store: "workIndex" as const, key: markKey(key) };
          const parts = all.filter((row) => wholeOf(row.key) === key);
          // Words that another window stored since are not what came to its end.
          if (!isOurs || !parts.every(isSeen)) {
            return markOf(key)?.takenBy === page ? { drop: [own] } : null;
          }
          const row: Mark = { key: own.key, updatedAt: Date.now(), words };
          const put = shared.has(key) ? [{ store: "workIndex" as const, row }] : [];
          return { drop: [...drop, ...parts.flatMap(bothRows)], put };
        }
        if (value === null) {
          settled = true;
          return there && isOurs ? { drop } : null;
        }
        // It stays in the page, which asks before it is left.
        const whole = wholeOf(key);
        for (const each of whole === null ? [key] : [whole, key]) {
          const mark = markOf(each);
          if (!isOut(mark)) continue;
          settled = true;
          Object.assign(out, { key: each, mark });
          return drop.length > 0 ? { drop } : null;
        }
        // While it is handed on nobody changes it. It is tried again.
        if (takenFor(markOf(whole ?? key)) > 0) return null;
        if (there && !isOurs) {
          if (print === undefined || there.print !== print) {
            out.conflict = there;
            return null;
          }
          // Another window stored the very same: that row is this one's as well.
          settled = true;
          sameAs = there.revision;
          return null;
        }
        const size = sizeOf(value);
        const others = all.filter((row) => row.kind === kind && row.key !== key);
        if (others.reduce((sum, row) => sum + row.size, size) > maxChars) return null;
        settled = true;
        const { hostKey, target, name } = owner;
        // Dropped, or away for so long that nobody knows.
        const isStripped = reachedIn(rows).find((row) => row.target === target)?.dropped !== false;
        const row = {
          key,
          kind,
          hostKey,
          target,
          name,
          revision,
          size,
          updatedAt: Date.now(),
          ...(print === undefined ? {} : { print }),
          ...(isStripped ? { stripped: true } : {}),
        };
        const renewed = all.find((other) => other.key === whole);
        shared.add(key);
        const stored: WorkRow = {
          key,
          ...(said as Stored),
          ...(isStripped ? { origin: null } : {}),
        };
        return {
          put: [
            { store: "workIndex", row },
            { store: "work", row: stored },
            ...(renewed
              ? [{ store: "workIndex" as const, row: { ...renewed, updatedAt: Date.now() } }]
              : []),
          ],
        };
      });
      if (wrote) {
        if (value === null || out.mark) seen.delete(key);
        else seen.set(key, { revision, owner });
        tellWindows([key], value === null);
      } else if (sameAs !== null) {
        shared.add(key);
        seen.set(key, { revision: sameAs, owner });
      } else if (settled && words === undefined) {
        // Removed here, it is not shown here any more, also where there was no row left, or
        // another window's: it says nothing then of whether its whole is as this page has it.
        seen.delete(key);
      }
      if (value !== null && (sameAs !== null || (wrote && !out.mark))) {
        onStored?.(owner.hostKey, parts, value);
      }
      if (out.key && out.mark) ended(out.key, out.mark);
      if (out.conflict && onConflict) {
        const { revision: unseen } = out.conflict;
        const row = await backend.get<WorkRow>("work", key);
        const theirs = row ? join(row) : null;
        if (theirs !== null && onConflict(owner.hostKey, parts, theirs)) {
          seen.set(key, { revision: unseen, owner });
        }
      }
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

  function put(
    owner: WorkOwner,
    parts: readonly string[],
    value: T | null,
    { whoever = false, ended: words }: Pick<Pending, "whoever" | "ended"> = {},
  ): void {
    const key = keyOf(owner, parts);
    clock += 1;
    touched.set(key, clock);
    // What is typed after a purge does not take its place: it stays out.
    pending.set(key, {
      owner,
      value,
      whoever: whoever || pending.get(key)?.whoever === true,
      ...(words === undefined ? {} : { ended: words }),
    });
  }

  async function readAll(owner: WorkOwner, parts: readonly string[]): Promise<KeptEntry<T>[]> {
    const asOf = clock;
    const generations = await owner.pass();
    const rows = await inTurn(async ({ backend }) => {
      const all = await backend.getAll("workIndex");
      const index = allows(all, generations) ? work(all) : [];
      const marked = new Map(marks(all).map((mark) => [mark.key, mark]));
      const found = index.flatMap((row) => {
        const at = row.hostKey === owner.hostKey && !isExpired(row) ? partsOf(row.key) : null;
        if (!at || !parts.every((part, place) => at.parts[place] === part)) return [];
        // A part comes and goes with its whole.
        const whole = wholeOf(row.key) ?? row.key;
        const mark = marked.get(markKey(whole));
        if (isOut(mark) || isTaken(whole, mark)) return [];
        return [{ row, rest: at.parts.slice(parts.length) }];
      });
      return Promise.all(
        found.map(async ({ row, rest }) => {
          const stored = await backend.get<WorkRow>("work", row.key);
          return { row, rest, value: stored ? join(stored) : null };
        }),
      );
    });
    // Forgotten while it was read.
    if (!owner.stillWanted()) return [];
    return rows
      .sort((a, b) => a.row.updatedAt - b.row.updatedAt)
      .flatMap(({ row, rest, value }) => {
        if (value === null) return [];
        shared.add(row.key);
        const take = () => {
          if ((touched.get(row.key) ?? 0) > asOf) return false;
          seen.set(row.key, { revision: row.revision, owner });
          return true;
        };
        return [{ rest, value, take }];
      });
  }

  /** Another window changed a row: what this page knew of it is not so any more. */
  async function changedElsewhere(key: string, isRemoved = false): Promise<void> {
    const at = partsOf(key);
    if (!at || pending.has(key)) return;
    const [row, stored, mark] = await inTurn(async ({ backend }) => [
      await backend.get<IndexRow>("workIndex", key),
      await backend.get<WorkRow>("work", key),
      await backend.get<Mark>("workIndex", markKey(key)),
    ]);
    if (pending.has(key)) return;
    if (isOut(mark)) {
      ended(key, mark);
      return;
    }
    if (isTaken(key, mark)) {
      onElsewhere?.(at.hostKey, at.parts, null, {});
      return;
    }
    if (row && row.revision === seen.get(key)?.revision) return;
    seen.delete(key);
    const value = stored ? join(stored) : null;
    if (row) shared.add(key);
    if (onElsewhere?.(at.hostKey, at.parts, value, { isRemoved }) && row) {
      seen.set(key, { revision: row.revision, owner: row });
    }
  }

  stores.add({
    reset() {
      if (timer !== null) clearTimeout(timer);
      timer = null;
      waitingSince = null;
      if (beat !== null) clearInterval(beat);
      beat = null;
      for (const each of hidden.values()) clearTimeout(each);
      for (const map of [pending, saving, seen, touched, shared, holding, hidden]) map.clear();
    },
    forgotten(gone) {
      for (const [key, { owner }] of [...pending]) if (gone(owner)) pending.delete(key);
      for (const [key, { owner }] of [...seen]) if (gone(owner)) seen.delete(key);
    },
    discarded(key) {
      const at = partsOf(key);
      if (!at) return;
      clock += 1;
      touched.set(key, clock);
      pending.delete(key);
      seen.delete(key);
      onDiscard?.(at.hostKey, at.parts);
    },
    changed(keys, isRemoved) {
      for (const key of keys) void changedElsewhere(key, isRemoved).catch(() => undefined);
    },
  });

  if (typeof document !== "undefined") {
    installDraftFlushHandlers(
      window,
      () => document.visibilityState === "hidden",
      () => void flush(),
    );
    // A page that is closed cannot finish a write. What comes before a reload or
    // a close starts it: the pointer leaves for the browser's own buttons, a
    // shortcut's first key goes down, the window loses the focus.
    const soon = () => {
      if (pending.size > 0) void flush();
    };
    window.addEventListener("blur", soon);
    document.documentElement.addEventListener("mouseleave", soon);
    window.addEventListener(
      "keydown",
      ({ ctrlKey, metaKey, key }) => {
        if (ctrlKey || metaKey || key === "F5") soon();
      },
      true,
    );
  }

  return {
    async list(owner, parts) {
      windows();
      for (const wait of READ_RETRY_MS) {
        try {
          return await readAll(owner, parts);
        } catch {
          if (openDatabase() === null || areDatabasesClosed()) return [];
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
      // Once the code that asked is done: work that is only being moved about is
      // put back by then, and its row was never gone.
      queueMicrotask(() => void flush());
    },
    purge(owner, parts) {
      put(owner, parts, null, { whoever: true });
      queueMicrotask(() => void flush());
    },
    end(owner, parts, words) {
      put(owner, parts, null, { ended: textPrint(words) });
      queueMicrotask(() => void flush());
    },
    holds(owner, parts) {
      const key = keyOf(owner, parts);
      return !pending.has(key) && seen.has(key) && owner.stillWanted();
    },
    async claim(owner, entries) {
      const keys = entries.map((parts) => keyOf(owner, parts));
      const given: { answers?: Claimed[]; ends: [string, Mark][]; put: string[] } = {
        ends: [],
        put: [],
      };
      const ask = async () => {
        await flush();
        const generations = await owner.pass();
        return inTurn(({ backend }) =>
          backend.change("workIndex", (rows) => {
            // Asked a second time when the connection was closed under it.
            given.ends = [];
            given.put = [];
            if (!allows(rows, generations)) return null;
            const all = work(rows);
            given.answers = keys.map((key): Claimed => {
              const mark = marks(rows).find((each) => each.key === markKey(key));
              if (isOut(mark)) {
                given.ends.push([key, mark]);
                return "gone";
              }
              if (takenFor(mark) > 0) return "taken";
              const row = all.find((each) => each.key === key);
              // Words of its own that could not be stored beside the other window's: those
              // stay that window's to claim.
              if (row && !isSeen(row)) return isOwn(key) ? "mine" : "changed";
              // Nor is it as this window shows it where a part of it is another one by now.
              const isStale = (part: string) => {
                const there = all.find((each) => each.key === part);
                return !pending.has(part) && !(there && isSeen(there));
              };
              if (row && partsHere(key).some(isStale)) return "changed";
              if (row) seen.set(key, { revision: row.revision, owner });
              // Without a row it ran out, or was never stored. Then nobody knows of it.
              if (row || shared.has(key)) given.put.push(key);
              return "mine";
            });
            const taken = given.put.map((key): { store: "workIndex"; row: Mark } => ({
              store: "workIndex",
              row: { key: markKey(key), takenBy: page, updatedAt: Date.now() },
            }));
            return { put: taken };
          }),
        );
      };
      // Refused, or without an answer: then nothing says that the claim is there.
      const isClaimed = await Promise.race([
        ask().catch(() => null),
        new Promise<null>((resolve) => setTimeout(() => resolve(null), CLAIM_WAIT_MS)),
      ]);
      const { answers, ends, put: taken } = given;
      if (isClaimed === null || !answers) {
        return keys.map((key) => (shared.has(key) ? "unsure" : "mine"));
      }
      for (const key of taken) holding.add(key);
      if (taken.length > 0) beat ??= setInterval(() => void renewClaims(), CLAIM_MS / 3);
      tellWindows(taken);
      for (const [key, mark] of ends) ended(key, mark);
      // This window may not have been told: it shows what is there now, for the next press.
      for (const [place, key] of keys.entries()) {
        if (answers[place] !== "changed") continue;
        // The parts first: one that is gone would else go in place of the new words.
        for (const part of partsHere(key)) {
          void changedElsewhere(part, true).catch(() => undefined);
        }
        // What waits here was made on the older words.
        if (!isOwn(key)) pending.delete(key);
        void changedElsewhere(key).catch(() => undefined);
      }
      return answers;
    },
    flush,
  };
}

/**
 * The page is closed and opened again, for tests: what is stored stays, and what
 * waited in the old one is gone. Await it before the next test's database is put
 * in place, or the last steps of the old page land there.
 */
export async function resetKeptWorkForTests(): Promise<void> {
  for (const store of stores) store.reset();
  // A step under way may still ask for another one.
  for (let last: unknown = null; last !== queue; ) {
    last = queue;
    await last;
    for (let turn = 0; turn < 5; turn += 1) await Promise.resolve();
  }
  for (const store of stores) store.reset();
  owners.clear();
  database = undefined;
  page = Math.random().toString(36).slice(2);
  for (const listener of [...ownerListeners]) listener();
}
