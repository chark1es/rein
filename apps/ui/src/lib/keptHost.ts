/**
 * Whose a person's unsent words are (ADR-323).
 *
 * Drafts, their files and chips, stashed prompts, answers, forms and starts were
 * kept under the host's name, which two computers can share. The host part of
 * their keys now also names the computer: `host_studio@@journal:<id>`. An older
 * build reads such a key as a host nobody has. It leaves it alone, and drops it
 * by age as it would any other.
 *
 * What an older build left under the bare name is moved once it is certain whose
 * it is: its thread is on that computer, or only one known computer has the name.
 * The rest stays where it is, and is offered to the person (`lib/oldHosts.ts`).
 *
 * This module knows names and storage keys, no store: `setKeptHosts` says who
 * is who.
 */
import { freeSpareBytes } from "./spareBytes";

const SEPARATOR = "@@";
/**
 * Optimistic threads exist only while the daemon starts them. Their ids must
 * never reach storage: another session could reuse the same temporary id.
 */
export const LOCAL_THREAD_PREFIX = "local-thread-";

/** A host with the computer it is on, as its kept words name it. */
export function ownedHost(host: string, owner: string): string {
  return `${splitHost(host).host}${SEPARATOR}${owner}`;
}

/** What follows the name: the owner of a kept host, or the machine key of a merged list's. */
export function splitHost(host: string): { host: string; owner: string | null } {
  const at = host.indexOf(SEPARATOR);
  if (at < 0) return { host, owner: null };
  return { host: host.slice(0, at), owner: host.slice(at + SEPARATOR.length) };
}

// ---------------------------------------------------------------------------
// The keys of everything kept by host
// ---------------------------------------------------------------------------

/**
 * One stored entry: the host part of its key, and what it is about there.
 *
 * - `thread`: a thread, whose id is `target`.
 * - `new-thread`: the next thread in the folder `target`.
 * - `host`: a choice for the host itself.
 */
export type KeptKey = {
  scope: "thread" | "new-thread" | "host";
  host: string;
  target: string;
  /** The words of a draft: the files and chips beside them are about these. */
  isDraft: boolean;
  /** The same entry of another host. */
  under: (host: string) => string;
};

const dotted = (part: string): string => encodeURIComponent(part).replace(/\./g, "%2E");
const TRAY_PREFIX = "rein.attachments.v1.";
const TRAY_SEPARATOR = "\u001f";
/** Where the host stands in the key of each form about a thread; its thread comes next. */
const FORM_HOSTS: Readonly<Record<string, number>> = {
  "new-branch": 1,
  "link-pr": 1,
  "side-question": 1,
  "side-reply": 1,
  "pull-request": 1,
  "open-pr": 2,
};

/** The place of the host among the parts of a form draft's key; null for a form about no thread. */
export function formHostAt(parts: readonly string[]): number | null {
  return FORM_HOSTS[parts[0] ?? ""] ?? null;
}

type Shape = {
  prefix: string;
  /** Which part is the host; the parts are what dots separate. */
  hostAt: (parts: readonly string[]) => number | null;
  scope: (parts: readonly string[]) => KeptKey["scope"];
  encode: (part: string) => string;
  isDraft?: true;
};

const byScope = (parts: readonly string[]): KeptKey["scope"] =>
  parts[0] === "thread" ? "thread" : "new-thread";

const SHAPES: readonly Shape[] = [
  { prefix: "rein.draft.v2.", hostAt: () => 1, scope: byScope, encode: dotted, isDraft: true },
  {
    prefix: "rein.composer-refs.v1.",
    hostAt: () => 1,
    scope: byScope,
    encode: encodeURIComponent,
  },
  { prefix: "rein.prompt-stash.v1.", hostAt: () => 1, scope: byScope, encode: encodeURIComponent },
  { prefix: "rein.approval-draft.v1.", hostAt: () => 0, scope: () => "thread", encode: dotted },
  { prefix: "rein.queued-edit.v1.", hostAt: () => 0, scope: () => "thread", encode: dotted },
  { prefix: "rein.form-draft.v1.", hostAt: formHostAt, scope: () => "thread", encode: dotted },
  {
    prefix: "rein.pendingStart.v1.",
    hostAt: () => 0,
    scope: () => "new-thread",
    encode: encodeURIComponent,
  },
  { prefix: "rein.newThread.workspace.", hostAt: () => 0, scope: () => "host", encode: dotted },
];

/** Splits at the dots; the folder of a next thread, always last, may have its own. */
function partsOf(key: string, { prefix, scope, hostAt }: Shape): string[] {
  const all = key.slice(prefix.length).split(".");
  const folder = scope(all) === "new-thread" ? (hostAt(all) ?? 0) + 1 : all.length;
  return folder >= all.length ? all : [...all.slice(0, folder), all.slice(folder).join(".")];
}

/** What a storage key is about, or null when it is not kept by host. */
export function parseKeptKey(key: string): KeptKey | null {
  try {
    if (key.startsWith(TRAY_PREFIX)) return parseTray(key);
    const shape = SHAPES.find(({ prefix }) => key.startsWith(prefix));
    if (!shape) return null;
    const parts = partsOf(key, shape);
    const at = shape.hostAt(parts.map(decodeURIComponent));
    const host = at === null ? undefined : parts[at];
    if (at === null || host === undefined) return null;
    const scope = shape.scope(parts);
    const target = scope === "host" ? "" : parts[at + 1];
    if (target === undefined) return null;
    return {
      scope,
      host: decodeURIComponent(host),
      target: decodeURIComponent(target),
      isDraft: shape.isDraft === true,
      under: (next) =>
        shape.prefix +
        parts.map((part, index) => (index === at ? shape.encode(next) : part)).join("."),
    };
  } catch {
    return null;
  }
}

function parseTray(key: string): KeptKey | null {
  const tray = decodeURIComponent(key.slice(TRAY_PREFIX.length));
  const colon = tray.indexOf(":");
  const end = tray.indexOf(TRAY_SEPARATOR);
  const scope = tray.slice(0, colon);
  if ((scope !== "thread" && scope !== "new-thread") || end < colon) return null;
  return {
    scope,
    host: tray.slice(colon + 1, end),
    target: tray.slice(end + 1),
    isDraft: false,
    under: (next) =>
      TRAY_PREFIX + encodeURIComponent(`${scope}:${next}${TRAY_SEPARATOR}${tray.slice(end + 1)}`),
  };
}

// ---------------------------------------------------------------------------
// Moving
// ---------------------------------------------------------------------------

type KeptStorage = Pick<Storage, "getItem" | "setItem" | "removeItem" | "key" | "length">;

function storage(): KeptStorage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

/** Every entry kept by host, with its key. */
export function keptEntries(): (KeptKey & { key: string })[] {
  const store = storage();
  if (!store) return [];
  try {
    const keys = Array.from({ length: store.length }, (_, index) => store.key(index));
    return keys.flatMap((key) => {
      const entry = key === null ? null : parseKeptKey(key);
      return key === null || entry === null ? [] : [{ ...entry, key }];
    });
  } catch {
    return [];
  }
}

const moveListeners = new Set<(from: string, to: string) => void>();

/** Told of each key that moved, for a store that has its entries in memory. */
export function onKeptMoved(listener: (from: string, to: string) => void): () => void {
  moveListeners.add(listener);
  return () => moveListeners.delete(listener);
}

/**
 * - `moved`: all of it is under the new host, or there was nothing.
 * - `kept`: other words are there already. The old ones stay, to be offered.
 * - `refused`: storage did not take the copies. Nothing changed.
 */
export type Moved = "moved" | "kept" | "refused";

/**
 * Moves entries together, to `host`. Every copy is written before the first old
 * entry goes, so a crash leaves both, and doing it again, here or in another
 * window, finds the copy and removes the old one.
 */
export function moveEntries(entries: readonly (KeptKey & { key: string })[], host: string): Moved {
  const store = storage();
  if (!store || entries.length === 0) return "moved";
  const written: string[] = [];
  try {
    const moves = entries.flatMap(({ key, scope, target, under, isDraft }) => {
      const value = store.getItem(key);
      const to = under(host);
      const about = `${scope} ${target}`;
      return value === null ? [] : [{ key, to, value, about, isDraft, there: store.getItem(to) }];
    });
    const isTaken = ({ there, value }: (typeof moves)[number]) => there !== null && there !== value;
    // Files and chips are about the words beside them: they never join others.
    const taken = new Set(
      moves.filter((move) => move.isDraft && isTaken(move)).map((m) => m.about),
    );
    const free = moves.filter(
      (move) => !isTaken(move) && !(taken.has(move.about) && isPartOfDraft(move.key)),
    );
    for (const { to, value, there } of free) {
      if (there !== null) continue;
      put(store, to, value);
      written.push(to);
    }
    for (const { key, to } of free) {
      store.removeItem(key);
      for (const listener of [...moveListeners]) listener(key, to);
    }
    return free.length === moves.length ? "moved" : "kept";
  } catch {
    for (const key of written) {
      try {
        store.removeItem(key);
      } catch {
        // The same words are under both names; the next try removes one.
      }
    }
    return "refused";
  }
}

const isPartOfDraft = (key: string): boolean =>
  ["rein.draft.v2.", TRAY_PREFIX, "rein.composer-refs.v1.", "rein.pendingStart.v1."].some(
    (prefix) => key.startsWith(prefix),
  );

function put(store: KeptStorage, key: string, value: string): void {
  try {
    store.setItem(key, value);
  } catch (error) {
    if (!freeSpareBytes(store)) throw error;
    store.setItem(key, value);
  }
}

// ---------------------------------------------------------------------------
// Which computer
// ---------------------------------------------------------------------------

/** What the app knows of its computers. */
export type KeptHosts = {
  /**
   * The owner of the computer a thread is on, or null when no computer here has
   * it. `machine` is given when a merged list named one.
   */
  ofThread: (host: string, threadId: string, machine: string | null) => string | null;
  /** The owner of the computer in front, or of `machine`; null while that is not known. */
  ofComputer: (machine: string | null) => string | null;
};

let hosts: KeptHosts | null = null;
/** Whether only one known computer goes by a host name; null while nobody can say. */
let isOnlyOne: (host: string) => boolean | null = () => null;
/** The owner of each thread met here: it is still that one's once its row is gone. */
const met = new Map<string, string>();
const MET_MAX = 500;
/** What needs no further look for old entries, and what could not be moved in this run. */
const settled = new Set<string>();
const stuck = new Set<string>();
/** Entries under a bare name, looked up once: an older build adds none while this one runs. */
let old: (KeptKey & { key: string })[] | null = null;

export function setKeptHosts(next: KeptHosts | null): void {
  hosts = next;
}

/** `lib/oldHosts.ts` says, which is loaded only while there is something old. */
export function setOnlyOne(answer: (host: string) => boolean | null): void {
  isOnlyOne = answer;
}

/** The entries still kept under a bare host name. */
export function oldEntries(): readonly (KeptKey & { key: string })[] {
  old ??= keptEntries().filter(({ host }) => splitHost(host).owner === null);
  return old;
}

/** A thread is about to be on a computer, before its row is there: a start that got its id. */
export function meetThread(host: string, threadId: string, owner: string): void {
  if (met.size >= MET_MAX) met.clear();
  met.set(`${host}\u0000${threadId}`, owner);
}

/**
 * Moves everything left under a bare name to the one computer that has it.
 * Returns the host it is under from then on, or null when nothing went.
 */
export function moveOldTo(name: string, owner: string): string | null {
  const host = ownedHost(name, owner);
  const left = oldEntries().filter((entry) => entry.host === name);
  const isMoved = left.length > 0 && moveEntries(left, host) !== "refused";
  rereadOldEntries();
  return isMoved ? host : null;
}

/** Reads them anew, after some were moved or thrown away. */
export function rereadOldEntries(): void {
  old = null;
}

const isMachineKey = (owner: string): boolean => /^(local$|ssh:|wsl:)/.test(owner);

function ownerIn(host: string): { name: string; owner: string | null; machine: string | null } {
  const { host: name, owner } = splitHost(host);
  if (owner === null) return { name, owner: null, machine: null };
  // `machine:<id>` is a computer's key and, for a daemon too old to name its
  // journal, its owner as well: the store tells the two apart.
  return owner.startsWith("machine:") || isMachineKey(owner)
    ? { name, owner: null, machine: owner }
    : { name, owner, machine: null };
}

/** Moves what is left of `target` under the bare name; the host it is kept under from now on. */
function adopt(
  name: string,
  owner: string,
  target: string,
  isAbout: (entry: KeptKey) => boolean,
): string {
  const host = ownedHost(name, owner);
  const what = `${host}\u0000${target}`;
  if (stuck.has(what)) return name;
  if (settled.has(what)) return host;
  const left = keptEntries().filter((entry) => entry.host === name && isAbout(entry));
  if (left.length > 0) {
    if (moveEntries(left, host) === "refused") {
      // Read and written where it is for as long as this page is open.
      stuck.add(what);
      return name;
    }
    rereadOldEntries();
  }
  settled.add(what);
  return host;
}

/**
 * The host and the id that the words about a thread are kept under. A thread
 * tells its computer by its id, so whichever is in front does not matter. As they
 * are while nothing says who the computer is, and for a thread that is only
 * starting, whose words never reach storage.
 */
export function threadPlace(host: string, threadId: string): [host: string, threadId: string] {
  const { name, owner, machine } = ownerIn(host);
  if (owner !== null || threadId.startsWith(LOCAL_THREAD_PREFIX)) return [host, threadId];
  const { host: id, owner: on } = splitHost(threadId);
  const known = hosts?.ofThread(name, id, machine ?? on) ?? met.get(`${name}\u0000${id}`) ?? null;
  if (known === null) return [host, threadId];
  meetThread(name, id, known);
  const isAbout = (entry: KeptKey) => entry.scope === "thread" && entry.target === id;
  return [adopt(name, known, `thread ${id}`, isAbout), id];
}

/**
 * The host the next thread's words are kept under, on the computer in front. Asked
 * for once, when a box opens on it: from then on the answer is its place, and
 * another computer of the same name is another one.
 */
export function newThreadHost(host: string): string {
  const { name, owner, machine } = ownerIn(host);
  if (owner !== null || name === "") return host;
  const known = hosts?.ofComputer(machine) ?? null;
  if (known === null) return name;
  if (isOnlyOne(name) !== true) return ownedHost(name, known);
  return adopt(name, known, "new-thread", (entry) => entry.scope !== "thread");
}

/** Where a next thread's words are kept on `machine`, for a list that only looks. */
export function placeOnComputer(host: string, machine: string): string {
  const known = hosts?.ofComputer(machine) ?? null;
  return known === null ? host : ownedHost(host, known);
}

/**
 * A computer goes by another owner from now on: its daemon was updated and names
 * its journal, or began a new one. The pinned key says that it is the same one.
 * False when some words had to stay under the old one.
 */
export function renameOwner(from: string, to: string): boolean {
  let isAll = true;
  const entries = keptEntries().filter(({ host }) => splitHost(host).owner === from);
  for (const name of new Set(entries.map(({ host }) => splitHost(host).host))) {
    const own = entries.filter(({ host }) => splitHost(host).host === name);
    if (moveEntries(own, ownedHost(name, to)) !== "moved") isAll = false;
  }
  met.clear();
  settled.clear();
  return isAll;
}

/** Forgets what this page knows; for tests. */
export function resetKeptHostsForTests(): void {
  hosts = null;
  isOnlyOne = () => null;
  old = null;
  for (const known of [met, settled, stuck]) known.clear();
}
