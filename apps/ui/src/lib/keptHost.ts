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
};

const byScope = (parts: readonly string[]): KeptKey["scope"] =>
  parts[0] === "thread" ? "thread" : "new-thread";

const SHAPES: readonly Shape[] = [
  { prefix: "rein.draft.v2.", hostAt: () => 1, scope: byScope, encode: dotted },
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
type Slot = Pick<KeptKey, "scope" | "host" | "target">;

/** Every entry kept by host, with its key. */
export function keptEntries(): KeptEntry[] {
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

/** Entries under a bare name, looked up once: an older build adds none while this one runs. */
let old: KeptEntry[] | null = null;

/** The entries still kept under a bare host name. */
export function oldEntries(): readonly KeptEntry[] {
  old ??= keptEntries().filter(({ host }) => splitHost(host).owner === null);
  return old;
}

/** Reads them anew, after some were taken over or thrown away. */
export function rereadOldEntries(): void {
  old = null;
}

const oldOf = ({ scope, host, target }: Slot): KeptEntry[] =>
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
 * Every copy is written before the first old entry goes. After a crash in between
 * the slot has nothing but copies, and the next box that opens does it again.
 */
function takeOver(from: Slot, host: string): boolean {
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
      return entries;
    } catch {
      for (const key of written) discard(store, key);
      return null;
    }
  };
  // Without room, the spare copies of files go first; they may be part of it.
  const taken = copy() ?? (freeSpareBytes(store) ? copy() : null) ?? [];
  for (const { key, under } of taken) {
    discard(store, key);
    for (const listener of [...takenListeners]) listener(key, under(host));
  }
  if (taken.length > 0) rereadOldEntries();
  return taken.length > 0;
}

function discard(store: KeptStorage, key: string): void {
  try {
    store.removeItem(key);
  } catch {
    // It is there twice, and the next box that opens looks again.
  }
}

/** Throws away what is left of an old next thread's draft whose words the person discarded. */
export function dropOldDraft(slot: Slot): void {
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
  /** Notes which computer `owner` is, before anything is kept under that name. */
  remember: (owner: string) => void;
};

let hosts: KeptHosts | null = null;
/** Whether `owner` is the only known computer of a host name; null while nobody can say. */
let isOnlyOne: (host: string, owner: string) => boolean | null = () => null;
/**
 * Where the words about each thread are, for as long as this page is open: a box
 * goes on where it began, and a thread is still that computer's once its row is gone.
 */
const places = new Map<string, string>();
const PLACES_MAX = 5_000;
const remembered = new Set<string>();

export function setKeptHosts(next: KeptHosts | null): void {
  hosts = next;
}

/** `lib/oldHosts.ts` says, which is loaded only while there is something old. */
export function setOnlyOne(answer: (host: string, owner: string) => boolean | null): void {
  isOnlyOne = answer;
}

const placeOf = (host: string, threadId: string) => `${host}\u0000${threadId}`;

/** A thread is about to be on a computer, before its row is there: a start that got its id. */
export function meetThread(host: string, threadId: string, owner: string): void {
  setBounded(places, placeOf(host, threadId), given(host, owner), PLACES_MAX);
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
  const had = places.get(placeOf(host, threadId)) ?? places.get(placeOf(name, id));
  if (had !== undefined) return [had, had === host ? threadId : id];
  const known = hosts?.ofThread(name, id, machine ?? on) ?? null;
  const place = known === null ? host : given(name, known);
  if (hosts !== null) setBounded(places, placeOf(host, threadId), place, PLACES_MAX);
  if (known === null) return [host, threadId];
  takeOver({ scope: "thread", host: name, target: id }, place);
  return [place, id];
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

/** The name alone, where that was certainly this very computer's in an older build. */
export function oldHostOf(host: string): string | null {
  const { host: name, owner } = splitHost(host);
  return owner && isOnlyOne(name, owner) === true ? name : null;
}

/** Whether an older build left something for this folder's next thread that is certainly its own. */
export function hasOldSlot(host: string, target: string): boolean {
  if (oldEntries().length === 0) return false;
  const name = oldHostOf(host);
  return name !== null && oldOf({ scope: "new-thread", host: name, target }).length > 0;
}

/** Takes that over ({@link takeOver}); the box has seen that nothing is in it. */
export function takeOldSlot(host: string, target: string): boolean {
  const name = oldHostOf(host);
  return name !== null && takeOver({ scope: "new-thread", host: name, target }, host);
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

/** Forgets what this page knows; for tests. */
export function resetKeptHostsForTests(): void {
  hosts = null;
  isOnlyOne = () => null;
  old = null;
  places.clear();
  remembered.clear();
}
