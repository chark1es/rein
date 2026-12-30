/**
 * Whose a person's unsent words are (ADR-323).
 *
 * Drafts, their files and chips, stashed prompts, answers, forms and starts were
 * kept under the host's name, which two computers can share. The host part of
 * their keys now also names the computer (`store/keptComputers.ts`):
 * `host_studio@@machine:<id>`. An older build reads such a key as a host nobody
 * has. It leaves it alone, and drops it by age as it would any other.
 *
 * What an older build left under the bare name is moved once it is certain whose
 * it is: its thread is on that computer, or only one known computer has the name.
 * The rest stays where it is, and is offered to the person (`lib/oldHosts.ts`).
 *
 * This module knows names and storage keys, no store: `setKeptHosts` says who
 * is who.
 */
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
 * The host of an entry that is offered as it is stored. An old one that found
 * others in its place is under the bare name, which else means its computer's.
 */
export function storedHost(host: string): string {
  return host.includes(SEPARATOR) ? host : `${host}${SEPARATOR}`;
}

/** The parts of a slot's key: the host it is kept under, and what it is about there. */
export function slotPlace(
  scope: "thread" | "new-thread",
  host: string,
  target: string,
): [host: string, target: string] {
  if (scope === "thread") return threadPlace(host, target);
  const { host: name, owner } = splitHost(host);
  return [owner === "" ? name : host, target];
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
// Moving
//
// Three things must hold whatever happens in between: no words are lost, none
// that were sent come back, and a box that is open goes on with its own. So a
// move is written down before its first copy (`Move`). Until every copy is there
// it can be undone; from the first old entry that goes there is only forward.
// ---------------------------------------------------------------------------

type KeptStorage = Pick<Storage, "getItem" | "setItem" | "removeItem" | "key" | "length">;

function storage(): KeptStorage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

/** A store that has entries in memory, by their storage key, and so takes part in moves. */
export type KeptStore = {
  /** Whether it has something of `key` that storage has not. */
  isWaiting: (key: string) => boolean;
  /** Tries to store that now. */
  store: (key: string) => void;
  /**
   * What was under `from` is under `to` now, and storage has it there already.
   * What the store knows of `from` goes along; what it read of `to` before is old.
   * It is told before {@link keyNow} says so.
   */
  follow: (from: string, to: string) => void;
};
const keptStores = new Set<KeptStore>();
export function joinMoves(store: KeptStore): void {
  keptStores.add(store);
}
const isWaiting = (key: string) => [...keptStores].some((store) => store.isWaiting(key));
function storeWaiting(key: string): void {
  for (const store of keptStores) if (store.isWaiting(key)) store.store(key);
}

type Step = [from: string, to: string, print: string];
/** A move under way, for a crash in it and for the other windows. `isCopied`: all copies are there. */
type Move = { at: number; isCopied: boolean; steps: Step[] };
const MOVE_PREFIX = "rein.kept.move.";
/** A move is one step of its window. One this old, and not all copied, was cut off. */
const CUT_OFF_MS = 5_000;

function parseMove(raw: string | null): Move | null {
  try {
    const move = JSON.parse(raw ?? "null") as Partial<Move> | null;
    const isStep = (step: unknown) =>
      Array.isArray(step) && step.length === 3 && step.every((part) => typeof part === "string");
    return typeof move?.at === "number" && Array.isArray(move.steps) && move.steps.every(isStep)
      ? { at: move.at, isCopied: move.isCopied === true, steps: move.steps }
      : null;
  } catch {
    return null;
  }
}

/** Where each entry that moved while this page is open is now, by its old key. */
const movedKeys = new Map<string, string>();
/** The same for a whole slot, by {@link slotOf}: a part of it that is only written later goes there too. */
const movedSlots = new Map<string, string>();
/** Owners whose every word went to another one's, for what is written under them later. */
const joinedOwners = new Map<string, string>();
/** Entries that stayed when their slot moved, since others were in their place. */
const stayed = new Set<string>();
/** Old entries whose copy is in use, and that storage would not remove yet. */
const over = new Set<string>();

const slotOf = ({ scope, host, target }: Pick<KeptKey, "scope" | "host" | "target">) =>
  `${scope}\u0000${host}\u0000${target}`;

/**
 * Where an entry is kept now. Every store asks for the keys it is given, so
 * whoever still has the old one, such as an open box or a message on its way,
 * reads, writes and clears the same words.
 */
export function keyNow(key: string): string {
  if (movedKeys.size + movedSlots.size + joinedOwners.size === 0) return key;
  let now = key;
  for (let next = movedKeys.get(now); next !== undefined; next = movedKeys.get(now)) now = next;
  const entry = now === key && !stayed.has(key) ? parseKeptKey(key) : null;
  if (!entry) return now;
  const host = hostNow(entry);
  return host === entry.host ? key : entry.under(host);
}

/** The host a slot is kept under now, for telling whether two are the same one. */
export function hostNow(slot: Pick<KeptKey, "scope" | "host" | "target">): string {
  let { host } = slot;
  const next = () => {
    const to = joinedOwners.get(splitHost(host).owner ?? "");
    return movedSlots.get(slotOf({ ...slot, host })) ?? (to && ownedHost(host, to));
  };
  for (let to = next(); to !== undefined; to = next()) host = to;
  return host;
}

/** A map by storage key, or by what `now` makes of its keys, that finds an entry where it is now. */
export class KeptMap<V> extends Map<string, V> {
  constructor(private readonly now: (key: string) => string = keyNow) {
    super();
  }
  override get(key: string): V | undefined {
    return super.get(this.now(key));
  }
  override has(key: string): boolean {
    return super.has(this.now(key));
  }
  override set(key: string, value: V): this {
    return super.set(this.now(key), value);
  }
  override delete(key: string): boolean {
    return super.delete(this.now(key));
  }
}

type KeptEntry = KeptKey & { key: string };

function keysOf(store: KeptStorage): string[] {
  return Array.from({ length: store.length }, (_, index) => store.key(index)).filter(
    (key) => key !== null,
  );
}

/** Every entry kept by host, with its key. */
export function keptEntries(): KeptEntry[] {
  resumeOnce();
  const store = storage();
  if (!store) return [];
  try {
    return keysOf(store).flatMap((key) => {
      const entry = over.has(key) ? null : parseKeptKey(key);
      return entry === null ? [] : [{ ...entry, key }];
    });
  } catch {
    return [];
  }
}

/** A next thread's slot that got words, files or chips from elsewhere. */
type Arrival = { host: string; target: string };
const arrivalListeners = new Set<(slot: Arrival) => void>();

/** Told once a move is done, for a box that is open on the slot. */
export function onKeptArrived(listener: (slot: Arrival) => void): () => void {
  arrivalListeners.add(listener);
  return () => arrivalListeners.delete(listener);
}

/** This window's stores and keys follow a move, its own or another window's. */
function follow(steps: readonly Step[], whole: ReadonlySet<string>): void {
  const arrived = new Map<string, Arrival>();
  for (const [from, to] of steps) {
    for (const store of keptStores) store.follow(from, to);
    movedKeys.set(from, to);
    movedKeys.delete(to);
    stayed.delete(to);
    const [old, now] = [parseKeptKey(from), parseKeptKey(to)];
    if (!old || !now || !whole.has(slotOf(old))) continue;
    movedSlots.set(slotOf(old), now.host);
    movedSlots.delete(slotOf(now));
    if (now.scope === "new-thread") arrived.set(slotOf(now), now);
  }
  // After whatever asked for the move: that may be a box reading its slot, or a render.
  queueMicrotask(() => {
    for (const { host, target } of arrived.values()) {
      for (const listener of [...arrivalListeners]) listener({ host, target });
    }
  });
}

/**
 * - `moved`: all of it is under the new host, or there was nothing.
 * - `kept`: other words are there already. The old ones stay, to be offered.
 * - `refused`: storage did not take the copies. Nothing changed.
 */
export type Moved = "moved" | "kept" | "refused";

/** Moves entries, one slot after the other, so what storage has no room for holds up no other. */
export function moveEntries(
  entries: readonly KeptEntry[],
  hostFor: (entry: KeptEntry) => string,
): Moved {
  const slots = new Map<string, KeptEntry[]>();
  for (const entry of entries) {
    slots.set(slotOf(entry), [...(slots.get(slotOf(entry)) ?? []), entry]);
  }
  const answers = [...slots.values()].map((slot) => moveSlot(slot, hostFor));
  return answers.includes("refused") ? "refused" : answers.includes("kept") ? "kept" : "moved";
}

type Copied = { name: string; steps: Step[]; kept: string[]; isWhole: boolean };

function moveSlot(slot: readonly KeptEntry[], hostFor: (entry: KeptEntry) => string): Moved {
  const store = storage();
  if (!store) return "refused";
  const entries = slot.map((entry) => ({ ...entry, to: entry.under(hostFor(entry)) }));
  // What was just typed is not stored yet. It has to be, to be compared and moved.
  for (const { key, to } of entries) {
    storeWaiting(key);
    storeWaiting(to);
    if (isWaiting(to)) return "refused";
  }
  let copied = copy(store, entries);
  // The spare copies of files go first; they may be part of what is moved.
  if (copied === null && freeSpareBytes(store)) copied = copy(store, entries);
  if (copied === null) return "refused";
  const { name, steps, kept, isWhole } = copied;
  if (steps.length > 0) {
    if (!finish(store, name, steps)) resumeSoon();
    const [first] = slot;
    follow(steps, new Set(isWhole && first ? [slotOf(first)] : []));
  }
  for (const key of kept) stayed.add(key);
  return kept.length === 0 ? "moved" : "kept";
}

/** Writes every copy, or none. */
function copy(store: KeptStorage, entries: readonly (KeptEntry & { to: string })[]): Copied | null {
  const name = `${MOVE_PREFIX}${Math.random().toString(36).slice(2)}`;
  const written: string[] = [];
  try {
    const moves = entries.flatMap(({ key, to }) => {
      const value = store.getItem(key);
      return value === null ? [] : [{ key, to, value, there: store.getItem(to) }];
    });
    const isTaken = ({ there, value }: (typeof moves)[number]) => there !== null && there !== value;
    // Words, files and chips are about each other: they never join others, so any
    // that are there already keep all of the old ones out.
    const places = new Set(moves.map(({ to }) => slotOf(parseKeptKey(to) as KeptKey)));
    const isOther = (key: string) => {
      const entry = isPartOfDraft(key) ? parseKeptKey(key) : null;
      if (!entry || !places.has(slotOf(entry))) return false;
      return moves.find(({ to }) => to === key)?.value !== store.getItem(key);
    };
    const isWhole = !keysOf(store).some(isOther);
    const free = moves.filter((move) => !isTaken(move) && (isWhole || !isPartOfDraft(move.key)));
    const kept = moves.filter((move) => !free.includes(move)).map(({ key }) => key);
    const steps = free.map(({ key, to, value }): Step => [key, to, textPrint(value)]);
    const note = (isCopied: boolean) =>
      store.setItem(name, JSON.stringify({ at: Date.now(), isCopied, steps } satisfies Move));
    if (steps.length > 0) note(false);
    for (const { to, value, there } of free) {
      if (there !== null) continue;
      written.push(to);
      store.setItem(to, value);
    }
    if (steps.length > 0) note(true);
    return { name, steps, kept, isWhole };
  } catch {
    // Every old entry is still there.
    for (const key of [...written, name]) {
      try {
        store.removeItem(key);
      } catch {
        // `resumeMoves` undoes it.
      }
    }
    return null;
  }
}

/**
 * Removes the old entries of a move whose copies are all there. False when storage
 * refused one: it is over with all the same, and its removal is tried again. One
 * that holds something else by now is new, and stays.
 */
function finish(store: KeptStorage, name: string, steps: readonly Step[]): boolean {
  let isDone = true;
  for (const [from, , print] of steps) {
    try {
      const left = store.getItem(from);
      if (left !== null && textPrint(left) === print) store.removeItem(from);
      over.delete(from);
    } catch {
      over.add(from);
      isDone = false;
    }
  }
  try {
    if (isDone) store.removeItem(name);
  } catch {
    isDone = false;
  }
  return isDone;
}

let isResumed = false;
let resumeTimer: ReturnType<typeof setTimeout> | null = null;

/** Before anything here is read: a run of the app may have ended in a move. */
function resumeOnce(): void {
  if (!isResumed) resumeMoves();
}

function resumeSoon(): void {
  resumeTimer ??= setTimeout(() => {
    resumeTimer = null;
    resumeMoves();
  }, CUT_OFF_MS);
}

/** Finishes, or undoes, every move that was cut off. */
export function resumeMoves(): void {
  isResumed = true;
  const store = storage();
  if (!store) return;
  returnWords(store);
  let isLeft = false;
  try {
    for (const name of keysOf(store).filter((key) => key.startsWith(MOVE_PREFIX))) {
      const move = parseMove(store.getItem(name));
      if (move?.isCopied) {
        if (!finish(store, name, move.steps)) isLeft = true;
      } else if (move && Date.now() - move.at < CUT_OFF_MS) isLeft = true;
      else {
        for (const [from, to] of move?.steps ?? []) {
          const there = store.getItem(to);
          if (there !== null && there === store.getItem(from)) store.removeItem(to);
        }
        store.removeItem(name);
      }
    }
  } catch {
    isLeft = true;
  }
  if (isLeft) resumeSoon();
}

/** Words that another window moved to where something was just typed here, by the move. */
const inTheWay = new Map<string, { from: string; to: string; value: string }[]>();
/** The same, once that window is done with them. */
let toReturn: { from: string; to: string; value: string }[] = [];

/** Another window moved entries, and is about to remove the old ones. */
function followOther(name: string, { steps }: Move): void {
  const store = storage();
  // One that this window made as well has nothing new.
  const others = steps.filter(([from, to]) => movedKeys.get(from) !== to);
  const slot = (key: string) => {
    const entry = parseKeptKey(key);
    return entry ? slotOf(entry) : key;
  };
  const taken = new Set(others.filter(([, to]) => isWaiting(to)).map(([from]) => slot(from)));
  inTheWay.set(
    name,
    others.flatMap(([from, to]) => {
      const value = taken.has(slot(from)) ? (store?.getItem(to) ?? null) : null;
      return value === null ? [] : [{ from, to, value }];
    }),
  );
  const free = others.filter(([from]) => !taken.has(slot(from)));
  const isPart = new Set(free.filter(([from]) => isPartOfDraft(from)).map(([from]) => slot(from)));
  follow(free, isPart);
}

/** What was typed here stays in its place; what was moved there goes back, to be offered. */
function returnWords(store: KeptStorage): void {
  toReturn = toReturn.filter(({ from, to, value }) => {
    try {
      if (store.getItem(from) === null) store.setItem(from, value);
      if (!isWaiting(to) && store.getItem(to) === value) store.removeItem(to);
      return false;
    } catch {
      return true;
    }
  });
  if (toReturn.length > 0) resumeSoon();
  rereadOldEntries();
}

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  // Before the stores hear of the entries themselves: they load this module first.
  window.addEventListener("storage", ({ key, newValue }) => {
    if (key === null) return;
    if (key.startsWith(MOVE_PREFIX)) {
      const move = parseMove(newValue);
      const store = storage();
      if (move?.isCopied) followOther(key, move);
      else if (newValue === null && store) {
        toReturn.push(...(inTheWay.get(key) ?? []));
        inTheWay.delete(key);
        returnWords(store);
      }
      return;
    }
    if (newValue === null || (movedKeys.size === 0 && movedSlots.size === 0)) return;
    // Something is kept under an old key again, by a window that does not know better.
    const entry = parseKeptKey(key);
    movedKeys.delete(key);
    if (entry) movedSlots.delete(slotOf(entry));
  });
}

const isPartOfDraft = (key: string): boolean =>
  ["rein.draft.v2.", TRAY_PREFIX, "rein.composer-refs.v1.", "rein.pendingStart.v1."].some(
    (prefix) => key.startsWith(prefix),
  );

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
  /**
   * Notes which computer `owner` is, before words are moved to it. False when
   * that could not be stored: they would be under a name nobody knows.
   */
  remember: (owner: string) => boolean;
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
let old: KeptEntry[] | null = null;

export function setKeptHosts(next: KeptHosts | null): void {
  hosts = next;
}

/** `lib/oldHosts.ts` says, which is loaded only while there is something old. */
export function setOnlyOne(answer: (host: string) => boolean | null): void {
  isOnlyOne = answer;
}

/** The entries still kept under a bare host name. */
export function oldEntries(): readonly KeptEntry[] {
  old ??= keptEntries().filter(({ host }) => splitHost(host).owner === null);
  return old;
}

/** A thread is about to be on a computer, before its row is there: a start that got its id. */
export function meetThread(host: string, threadId: string, owner: string): void {
  if (met.size >= MET_MAX) met.clear();
  met.set(`${host}\u0000${threadId}`, owner);
}

/**
 * Moves everything left under a bare name to the one computer that has it. False
 * when storage refused some of it, which stays where it is.
 */
export function moveOldTo(name: string, owner: string): boolean {
  const isMoved = moveTo(
    oldEntries().filter((entry) => entry.host === name),
    name,
    owner,
  );
  rereadOldEntries();
  return isMoved;
}

function moveTo(entries: readonly KeptEntry[], name: string, owner: string): boolean {
  if (entries.length === 0) return true;
  if (hosts?.remember(owner) === false) return false;
  return moveEntries(entries, () => ownedHost(name, owner)) !== "refused";
}

/** Reads them anew, after some were moved or thrown away. */
export function rereadOldEntries(): void {
  old = null;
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
    const isMoved = moveTo(left, name, owner);
    rereadOldEntries();
    if (!isMoved) {
      // Read and written where it is for as long as this page is open. Once it
      // moves after all, whoever goes on under this name finds it (`keyNow`).
      stuck.add(what);
      return name;
    }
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
  if (owner === "") return [name, threadId];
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
  resumeOnce();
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
 * Two owners proved to be one computer: the words of `from` go to `to`. Some stay
 * where other words are in their place (`kept`), or storage has no room.
 */
export function joinOwner(from: string, to: string): Moved {
  const entries = keptEntries().filter(({ host }) => splitHost(host).owner === from);
  const answer = moveEntries(entries, ({ host }) => ownedHost(host, to));
  if (answer === "moved") {
    joinedOwners.set(from, to);
    joinedOwners.delete(to);
  }
  for (const [thread, owner] of met) if (owner === from) met.set(thread, to);
  settled.clear();
  return answer;
}

/** Forgets what this page knows; for tests. */
export function resetKeptHostsForTests(): void {
  hosts = null;
  isOnlyOne = () => null;
  old = null;
  isResumed = false;
  if (resumeTimer !== null) clearTimeout(resumeTimer);
  resumeTimer = null;
  toReturn = [];
  for (const known of [met, movedKeys, movedSlots, joinedOwners, inTheWay]) known.clear();
  for (const known of [settled, stuck, stayed, over]) known.clear();
}
