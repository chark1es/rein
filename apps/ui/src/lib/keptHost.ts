/**
 * Whose a person's unsent words are (ADR-323).
 *
 * Drafts, their files and chips, stashed prompts, answers, forms and starts were
 * kept under the host's name, which two computers can share. The host part of
 * their keys now also names the computer (`store/keptComputers.ts`):
 * `host_studio@@machine:<id>`. An older build reads such a key as a host nobody
 * has. It leaves it alone, and drops it by age as it would any other.
 *
 * What an older build left under the bare name stays there and is offered to the
 * person (`lib/oldHosts.ts`), until a box opens that it was kept for.
 *
 * This module knows names and storage keys, no store: `setKeptHosts` says who
 * is who.
 */
import { setBounded } from "./boundedMap";
import { freeSpareBytes } from "./spareBytes";
import { textPrint } from "./textPrint";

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

/**
 * The host of an entry that is offered as it is stored. An old one is under the
 * bare name, which else means its computer's.
 */
export function storedHost(host: string): string {
  return host.includes(SEPARATOR) ? host : `${host}${SEPARATOR}`;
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
  /** The same entry of another host. */
  under: (host: string) => string;
};

/**
 * One part of a key. Dots stand between the parts, so those in a part are escaped:
 * a host can have some, such as `host_wsl_ubuntu-22.04`, and a folder.
 */
export const keyPart = (part: string): string => encodeURIComponent(part).replace(/\./g, "%2E");
const TRAY_PREFIX = "rein.attachments.v1.";
const TRAY_SEPARATOR = "\u001f";
/** Where the host stands in the key of each form about a thread, or about the next issue; that comes next. */
const FORM_HOSTS: Readonly<Record<string, number>> = {
  "new-branch": 1,
  "link-pr": 1,
  "side-question": 1,
  "side-reply": 1,
  "pull-request": 1,
  "open-pr": 2,
  "new-issue": 1,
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
  /** An older build did not escape the dots in its parts. */
  isLoose?: true;
};

const byScope = (parts: readonly string[]): KeptKey["scope"] =>
  parts[0] === "thread" ? "thread" : "new-thread";

const SHAPES: readonly Shape[] = [
  { prefix: "rein.draft.v2.", hostAt: () => 1, scope: byScope },
  { prefix: "rein.composer-refs.v1.", hostAt: () => 1, scope: byScope, isLoose: true },
  { prefix: "rein.prompt-stash.v1.", hostAt: () => 1, scope: byScope, isLoose: true },
  { prefix: "rein.approval-draft.v1.", hostAt: () => 0, scope: () => "thread" },
  { prefix: "rein.queued-edit.v1.", hostAt: () => 0, scope: () => "thread" },
  { prefix: "rein.form-draft.v1.", hostAt: formHostAt, scope: () => "thread" },
  {
    prefix: "rein.pendingStart.v1.",
    hostAt: () => 0,
    scope: () => "new-thread",
    isLoose: true,
  },
  { prefix: "rein.newThread.workspace.", hostAt: () => 0, scope: () => "host" },
];

/** How a folder begins, or a chat's slot; what follows a dot in a host's name does not. */
const FOLDER = /^(~|\/|\\|[A-Za-z]:|::)/;

/** The parts of a key as they were given. */
function partsOf(key: string, { prefix, scope, hostAt, isLoose }: Shape): string[] {
  const all = key.slice(prefix.length).split(".").map(decodeURIComponent);
  const at = hostAt(all);
  if (!isLoose || at === null || all.length <= at + 2) return all;
  // The last two are the host and what it is about, with dots of their own. A
  // thread's id has none, and a folder is told by its beginning.
  const from = (index: number) => all.slice(index).join(".");
  let target = scope(all) === "thread" ? all.length - 1 : at + 1;
  if (scope(all) === "new-thread") {
    const found = all.findIndex((_, index) => index > at && FOLDER.test(from(index)));
    if (found > 0) target = found;
  }
  return [...all.slice(0, at), all.slice(at, target).join("."), from(target)];
}

/** What a storage key is about, or null when it is not kept by host. */
export function parseKeptKey(key: string): KeptKey | null {
  try {
    if (key.startsWith(TRAY_PREFIX)) return parseTray(key);
    const shape = SHAPES.find(({ prefix }) => key.startsWith(prefix));
    if (!shape) return null;
    const parts = partsOf(key, shape);
    const at = shape.hostAt(parts);
    const host = at === null ? undefined : parts[at];
    if (at === null || host === undefined) return null;
    const scope = shape.scope(parts);
    const target = scope === "host" ? "" : parts[at + 1];
    if (target === undefined) return null;
    return {
      scope,
      host,
      target,
      under: (next) =>
        shape.prefix + parts.map((part, index) => keyPart(index === at ? next : part)).join("."),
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
    under: (next) =>
      TRAY_PREFIX + encodeURIComponent(`${scope}:${next}${TRAY_SEPARATOR}${tray.slice(end + 1)}`),
  };
}

// ---------------------------------------------------------------------------
// What an older build kept
//
// Nothing of it moves by itself. It is offered where it is, and a box that opens
// with nothing in it takes over what was kept for it, in one step.
// ---------------------------------------------------------------------------

type KeptStorage = Pick<Storage, "getItem" | "setItem" | "removeItem" | "key" | "length">;

function storage(): KeptStorage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

type KeptEntry = KeptKey & { key: string };
/** What an entry is about: a thread, or the next thread in a folder. */
export type KeptSlot = Pick<KeptKey, "scope" | "host" | "target">;

const keysOf = (store: KeptStorage): string[] =>
  Array.from({ length: store.length }, (_, index) => store.key(index)).filter(
    (key) => key !== null,
  );

/** Every entry kept by host, with its key. */
export function keptEntries(): KeptEntry[] {
  const store = storage();
  if (!store) return [];
  try {
    return keysOf(store).flatMap((key) => {
      const entry = parseKeptKey(key);
      return entry === null ? [] : [{ ...entry, key }];
    });
  } catch {
    return [];
  }
}

/**
 * Picks kept words by what they are about and when they were written. Asked without a
 * time, only whether that place counts at all.
 */
export type IsAsked = (slot: KeptSlot, at?: number | null) => boolean;

/** Entries under a bare name, looked up once: an older build adds none while this one runs. */
let old: KeptEntry[] | null = null;

/** The entries still kept under a bare host name. */
export function oldEntries(): readonly KeptEntry[] {
  if (old) return old;
  const over = finishRemovals();
  old = keptEntries().filter(({ host, key }) => splitHost(host).owner === null && !over.has(key));
  return old;
}

/**
 * Names old entries whose copies are all in use, with a print of each: they are over
 * with, whether or not they could be removed yet. One record for each takeover.
 */
const OVER_PREFIX = "rein.kept.over.";

/**
 * Removes what is over with, also what a run of the app that has ended did not get
 * to. Returns the keys that storage would not remove. One that holds something else
 * by now is an older build's own again, and stays.
 */
function finishRemovals(): Set<string> {
  const left = new Set<string>();
  const store = storage();
  if (!store) return left;
  try {
    for (const name of keysOf(store).filter((key) => key.startsWith(OVER_PREFIX))) {
      const prints = JSON.parse(store.getItem(name) ?? "{}") as Record<string, unknown>;
      let isDone = true;
      for (const [key, print] of Object.entries(prints)) {
        const value = store.getItem(key);
        if (value === null || textPrint(value) !== print || discard(store, key)) continue;
        left.add(key);
        isDone = false;
      }
      if (isDone) discard(store, name);
    }
  } catch {
    // Unreadable: the next look tries again.
  }
  return left;
}

/** When a stored entry was written: once for each stashed prompt, and never for chips, which do not say. */
function timesIn(key: string): (number | null)[] {
  const time = (value: unknown) => (typeof value === "number" ? value : null);
  try {
    const value = JSON.parse(storage()?.getItem(key) ?? "null") as Record<string, unknown> | null;
    if (Array.isArray(value?.entries)) {
      return (value.entries as { at?: unknown }[]).map((each) => time(each?.at));
    }
    return [time(value?.updatedAt ?? value?.at)];
  } catch {
    return [null];
  }
}

/**
 * When the last of it was written, as each entry says; 0 without any. An older build adds
 * none while this one runs, so at a sign-out all of it is from before, whatever this
 * device's clock said when it was written.
 */
export const newestOld = (): number =>
  Math.max(0, ...oldEntries().flatMap(({ key }) => timesIn(key).map((at) => at ?? 0)));

/** A time that has not come yet is from a clock that was ahead, and says nothing. */
const isPossible = (at: number | null): at is number => at !== null && at <= Date.now();

/**
 * When the oldest part of a slot was written; null where one of its parts does not
 * say, or cannot be right. A slot is taken over whole, so what one person wrote into it
 * last says nothing of a prompt that another one stashed there before.
 */
export function writtenSince(slot: KeptSlot): number | null {
  const times = oldOf(slot).flatMap(({ key }) => timesIn(key));
  const known = times.filter(isPossible);
  return known.length === 0 || known.length < times.length ? null : Math.min(...known);
}

/** Whether something written at `at` came after `since`; all of it does without one. */
export const isAfter = (at: number | null, since: number): boolean =>
  since === 0 || (isPossible(at) && at > since);

/** Whether any part of an old entry came after `since`. */
export const hasAnyAfter = ({ key }: { key: string }, since: number): boolean =>
  timesIn(key).some((at) => isAfter(at, since));

/** Reads them anew, after some were taken over or thrown away. */
export function rereadOldEntries(): void {
  old = null;
}

const oldOf = ({ scope, host, target }: KeptSlot): KeptEntry[] =>
  oldEntries().filter(
    (entry) => entry.scope === scope && entry.host === host && entry.target === target,
  );

const takenListeners = new Set<(from: string, to: string) => void>();

/** Told of each key that was taken over, for a store that has its entries in memory. */
export function onKeptTaken(listener: (from: string, to: string) => void): () => void {
  takenListeners.add(listener);
  return () => takenListeners.delete(listener);
}

/**
 * Takes over everything an older build kept for a slot, for a box that opens on it
 * now, and says whether there was anything. Not where the slot has something of its
 * own: the old entries stay then, and are offered.
 *
 * Every copy is written before it is noted that the old entries are over with, and
 * only then they go. After a crash before the note the slot has nothing but copies,
 * and the next box that opens does it again. After it, the next start removes them.
 */
function takeOver(from: KeptSlot, host: string): boolean {
  const entries = oldOf(from);
  const store = storage();
  if (entries.length === 0 || !store) return false;
  const copy = (): KeptEntry[] | null => {
    const written: string[] = [];
    try {
      const values = new Map<string, string>();
      for (const { key, under } of entries) {
        const value = store.getItem(key);
        if (value !== null) values.set(under(host), value);
      }
      const isFree = keptEntries()
        .filter((entry) => entry.scope === from.scope && entry.host === host)
        .filter(({ target }) => target === from.target)
        .every(({ key }) => values.get(key) === store.getItem(key));
      if (!isFree || values.size === 0) return [];
      for (const [key, value] of values) {
        if (store.getItem(key) === value) continue;
        written.push(key);
        store.setItem(key, value);
      }
      const prints = Object.fromEntries(
        entries.map(({ key, under }) => [key, textPrint(values.get(under(host)) ?? "")]),
      );
      const note = `${OVER_PREFIX}${Math.random().toString(36).slice(2)}`;
      written.push(note);
      store.setItem(note, JSON.stringify(prints));
      return entries;
    } catch {
      for (const key of written) discard(store, key);
      return null;
    }
  };
  // Without room, the spare copies of files go first; they may be part of it.
  const taken = copy() ?? (freeSpareBytes(store) ? copy() : null) ?? [];
  if (taken.length === 0) return false;
  finishRemovals();
  rereadOldEntries();
  for (const { key, under } of taken) {
    for (const listener of [...takenListeners]) listener(key, under(host));
  }
  return true;
}

function discard(store: KeptStorage, key: string): boolean {
  try {
    store.removeItem(key);
    return true;
  } catch {
    return false;
  }
}

/** Throws away what is left of an old next thread's draft whose words the person discarded. */
export function dropOldDraft(slot: KeptSlot): void {
  const store = storage();
  for (const { key } of oldOf(slot)) {
    if (
      ["rein.draft.v2.", TRAY_PREFIX, "rein.composer-refs.v1."].some((part) => key.startsWith(part))
    )
      if (store) discard(store, key);
  }
  rereadOldEntries();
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
  /** The owner of the computer a connection is with. */
  ofClient: (client: object) => string | null;
  /** The way in to the computer in front, which a thread's plain id is on. There always is one. */
  front: () => string;
  /** How many connected computers have a thread of that id: a restored copy has the same ones. */
  countOf: (host: string, threadId: string) => number;
  /** Whether words written at `at` can be for `owner`, by the last sign-out here (`mayBeFor`). */
  mayTake: (owner: string, at: number | null) => boolean;
  /** Whether that computer listed the thread since it last answered. */
  hasThread: (client: object, threadId: string) => boolean;
  /** Notes which computer `owner` is, before anything is kept under that name. */
  remember: (owner: string) => void;
};

let hosts: KeptHosts | null = null;
/**
 * Whether what an older build kept under a host's name, last written then, was certainly
 * for `owner`; null while nobody can say.
 */
type IsOwn = (host: string, owner: string, at: number | null) => boolean | null;
let isOwn: IsOwn = () => null;
/**
 * Where the words about each thread are, for as long as this page is open: a box
 * goes on where it began, and a thread is still that computer's once its row is
 * gone. By the way in and whose that is as well, and null for a thread nobody knew then.
 */
const places = new Map<string, string | null>();
/** Whose a place is that a box got before anybody knew: the first computer that answered. */
const answered = new Map<string, string>();
const PLACES_MAX = 5_000;
const remembered = new Set<string>();

export function setKeptHosts(next: KeptHosts | null): void {
  hosts = next;
}

/** `lib/oldHosts.ts` says, which is loaded only while there is something old. */
export function setOldOwner(answer: IsOwn): void {
  isOwn = answer;
}

const placeOf = (way: string | null, owner: string | null, host: string, threadId: string) =>
  JSON.stringify([way, owner, host, threadId]);

/** A thread is about to be on a computer, before its row is there: a start that got its id. */
export function meetThread(way: string, host: string, threadId: string, owner: string): void {
  setBounded(places, placeOf(way, owner, host, threadId), given(host, owner), PLACES_MAX);
}

/** A host with its computer, which is known by that name from now on. */
function given(host: string, owner: string): string {
  if (!remembered.has(owner)) hosts?.remember(owner);
  remembered.add(owner);
  return ownedHost(host, owner);
}

const isMachineKey = (owner: string): boolean => /^(local$|machine:|ssh:|wsl:)/.test(owner);

function ownerIn(host: string): { name: string; owner: string | null; machine: string | null } {
  const { host: name, owner } = splitHost(host);
  if (owner === null) return { name, owner: null, machine: null };
  // The key of a way in can be the owner's name as well. The store knows which
  // owner is reached that way.
  return isMachineKey(owner)
    ? { name, owner: null, machine: owner }
    : { name, owner, machine: null };
}

/**
 * The host and the id that the words about a thread are kept under. A thread
 * tells its computer by its id, so whichever is in front does not matter. Asked
 * for the first time, before any box shows it, it takes over what an older build
 * kept for it. As they are where nothing says who the computer is, and for a thread
 * that is only starting, whose words never reach storage.
 */
export function threadPlace(host: string, threadId: string): [host: string, threadId: string] {
  const { name, owner, machine } = ownerIn(host);
  if (owner === "") return [name, threadId];
  if (owner !== null || threadId.startsWith(LOCAL_THREAD_PREFIX)) return [host, threadId];
  const { host: id, owner: on } = splitHost(threadId);
  const named = machine ?? on;
  const way = named ?? hosts?.front() ?? null;
  // Another pairing takes over the way in, and can have a thread of that id. A box that
  // opened before anybody knew whose it is keeps the place it got then.
  const whose = hosts?.ofComputer(way) ?? null;
  const own = placeOf(way, whose, name, id);
  // The first computer to answer there is the one it was opened on, and no later one.
  const nobodys = placeOf(way, null, name, id);
  if (whose !== null && !places.has(own) && places.has(nobodys) && !answered.has(nobodys)) {
    setBounded(answered, nobodys, whose, PLACES_MAX);
  }
  const isFirst = whose !== null && answered.get(nobodys) === whose;
  const had = places.has(own) || !isFirst ? places.get(own) : places.get(nobodys);
  if (had !== undefined) return had === null ? [host, threadId] : [had, id];
  const known = hosts?.ofThread(name, id, named) ?? null;
  const place = known === null ? null : given(name, known);
  if (hosts !== null) setBounded(places, own, place, PLACES_MAX);
  if (hosts === null || place === null) return [host, threadId];
  const slot: KeptSlot = { scope: "thread", host: name, target: id };
  // Two computers have it: which of them an older build kept words for, nobody can say.
  // Nor from before a sign-out: a restored computer of the next account has the same ids.
  // What a box of this page keeps under the bare name is no older build's.
  const isOld = !places.has(nobodys) && hosts.countOf(name, id) < 2;
  if (known !== null && isOld && hosts.mayTake(known, writtenSince(slot))) {
    takeOver(slot, place);
  }
  return [place, id];
}

/**
 * {@link threadPlace} for words that are read or written after a wait. Asked for at
 * the press, it names that same place from then on, whichever computer is in front.
 */
export function fixedThreadPlace(host: string, threadId: string): [host: string, id: string] {
  const [place, id] = threadPlace(host, threadId);
  return [storedHost(place), id];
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
  return known === null ? name : given(name, known);
}

/** The name alone, where what an older build kept under it at that time was certainly this computer's. */
export function oldHostOf(host: string, at: number | null = null): string | null {
  const { host: name, owner } = splitHost(host);
  return owner && isOwn(name, owner, at) === true ? name : null;
}

const oldSlot = (host: string, target: string): KeptSlot => ({
  scope: "new-thread",
  host: splitHost(host).host,
  target,
});

/** Whether an older build left something for this folder's next thread that is certainly its own. */
export function hasOldSlot(host: string, target: string): boolean {
  const slot = oldSlot(host, target);
  return oldOf(slot).length > 0 && oldHostOf(host, writtenSince(slot)) !== null;
}

/** Takes that over ({@link takeOver}); the box has seen that nothing is in it. */
export function takeOldSlot(host: string, target: string): boolean {
  return hasOldSlot(host, target) && takeOver(oldSlot(host, target), host);
}

/** Where a next thread's words are kept on `machine`, for a list that only looks. */
export function placeOnComputer(host: string, machine: string): string {
  const known = hosts?.ofComputer(machine) ?? null;
  return known === null ? host : ownedHost(host, known);
}

/**
 * Whether what is kept under `host` may go to the computer `client` is connected to.
 * Two computers can share the name, and for a moment another one is in front than
 * the box on screen is for.
 */
export function mayGoTo(host: string, client: object): boolean {
  const { owner } = splitHost(host);
  if (!owner || !hosts) return true;
  return owner === hosts.ofClient(client);
}

/** The same for what is a thread's. */
export function mayThreadGoTo(host: string, threadId: string, client: object): boolean {
  if (mayGoTo(host, client)) return true;
  // A daemon that says nothing of itself gets a new name with each hello. A thread
  // that it listed since is its own all the same.
  return host.includes("@@once:") && hasThread(client, threadId);
}

/** The owner of the computer `machine` leads to now; null where nothing says. */
export function computerOwner(machine: string): string | null {
  return hosts?.ofComputer(machine) ?? null;
}

/** The way in to the computer in front; null where nothing says. */
export function frontWay(): string | null {
  return hosts?.front() ?? null;
}

/** The owner of the computer a connection is with now; null where nothing says. */
export function clientOwner(client: object): string | null {
  return hosts?.ofClient(client) ?? null;
}

/** Whether the computer `client` is connected to has the thread, by its own list. */
export function hasThread(client: object, threadId: string): boolean {
  return hosts?.hasThread(client, threadId) === true;
}

/** Forgets what this page knows; for tests. */
export function resetKeptHostsForTests(): void {
  hosts = null;
  isOwn = () => null;
  old = null;
  places.clear();
  answered.clear();
  remembered.clear();
}
