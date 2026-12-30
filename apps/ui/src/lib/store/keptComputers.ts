/**
 * The computers that a person's unsent words are kept for (ADR-323), by the name
 * their words go under: the owner that `keptHost.ts` puts into every key.
 *
 * What a computer says of itself decides nothing here. A restored backup or a
 * cloned disk says the same as the first one, and would be shown its words. What
 * counts is what this device pinned: the entry of the account's list
 * (`machine:<id>`), the pairing (`paired:<key>`), the way in that this computer
 * itself is or made (`own`, `ssh:<id>`, `wsl:<distro>`), and the daemon key each
 * connection is checked against (`key:<key>`). Those are its {@link Proofs}.
 */
import { keptEntries, splitHost } from "../keptHost";
import { changeKey, readKey, recordIn } from "../sharedKey";
import { LOCAL_MACHINE } from "./machines";

export const KEPT_COMPUTERS_KEY = "rein.kept.computers";
/** The project new threads were last started in, with its host. */
const HOME_KEY = "rein.newThread.homeTarget";
/** One without any words is forgotten when it was not heard from for this long. */
const KEEP_MS = 30 * 24 * 60 * 60 * 1000;
const SWEEP_MS = 60 * 60 * 1000;

/** What proves which computer a way in leads to. The first is that way's own. */
export type Proofs = readonly string[];

export type KeptComputer = {
  /** Empty for one that only its journal tells apart, at an address. */
  proofs: string[];
  /** The way in it was last reached by (a machine key). */
  way: string;
  name: string;
  /** The host names it reported. */
  hosts: string[];
  at: number;
  /** The sign-out it was last reached after (`accountMark`). */
  after?: string | null;
  /** Another one took its place at this device's own way in. */
  replaced?: true;
};
type Computers = Record<string, KeptComputer>;
type About = Pick<KeptComputer, "way" | "name" | "hosts" | "after">;

const texts = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every((each) => typeof each === "string");

let known: { raw: string | null; computers: Computers } = { raw: null, computers: {} };

/**
 * Read each time: another window may have written it. Parsed once for each text. Where
 * storage does not say, what it said last.
 */
function read(): Computers {
  const raw = readKey(KEPT_COMPUTERS_KEY);
  if (raw === undefined || raw === known.raw) return known.computers;
  const computers = Object.fromEntries(
    Object.entries(recordIn(raw) as Computers).filter(
      ([, each]) =>
        texts(each?.proofs) &&
        texts(each.hosts) &&
        typeof each.way === "string" &&
        typeof each.name === "string" &&
        typeof each.at === "number",
    ),
  );
  known = { raw, computers };
  return computers;
}

/**
 * Stores what was made of the computers just read, and nothing where those are not the
 * ones that are stored. Then it is noted at the next hello; until then only a refusal
 * of it is not matched.
 */
function write(next: Computers): void {
  changeKey(KEPT_COMPUTERS_KEY, (raw) => (raw === known.raw ? JSON.stringify(next) : raw));
}

/** Every computer known by its words, by owner. */
export function keptComputers(): Readonly<Computers> {
  return read();
}

const entryOf = (proofs: Proofs) => proofs.find((proof) => proof.startsWith("machine:"));

/**
 * Whether two sets of proofs are of one computer. Two entries of the account's list
 * are two computers, also with one key: a copied disk has that as well.
 */
export function areOneComputer(one: Proofs, other: Proofs): boolean {
  const [entry, otherEntry] = [entryOf(one), entryOf(other)];
  if (entry && otherEntry && entry !== otherEntry) return false;
  return one.some((proof) => other.includes(proof));
}

/** Whether it is this device's own, whoever is signed in: paired, added, or the daemon here. */
export const isOfDevice = (proofs: Proofs): boolean =>
  proofs.some((proof) => !/^(machine|key):/.test(proof));

/** The daemon key of every computer on the account, null for one that is not known; null without a list. */
type AccountKeys = ReadonlyMap<string, string | null>;
let accountKeys: () => AccountKeys | null = () => null;

/** The account's store says. */
export function setAccountKeys(read: () => AccountKeys | null): void {
  accountKeys = read;
}

/**
 * Whether a computer is the only one with its daemon key, by the account's whole
 * list and not only by what was reached from here. Not while that list, or a key in
 * it, is not known.
 */
function isOnlyWith(proofs: Proofs, record: Proofs): boolean {
  const keys = accountKeys();
  const key = proofs.find((proof) => proof.startsWith("key:"))?.slice("key:".length);
  if (!keys || key === undefined || !record.includes(`key:${key}`)) return false;
  const entries = new Set([entryOf(proofs), entryOf(record)]);
  for (const [entry, its] of keys) {
    if (its === null) return false;
    if (its === key) entries.add(entry);
  }
  entries.delete(undefined);
  return entries.size <= 1;
}

/**
 * The owner of a computer's words. The way that it is reached by has one of its own
 * once it was used. A new way in to a computer that is known shares that one's, by
 * the daemon key, where only one computer can have it: one record here, and no two
 * entries of the account's list ({@link isOnlyWith}).
 */
function ownerIn(all: Computers, proofs: Proofs): string {
  const [first = ""] = proofs;
  const owners = Object.entries(all);
  const own = owners.find(([, record]) => record.proofs.includes(first));
  if (own) return own[0];
  const sharing = owners.filter(([, record]) =>
    record.proofs.some((proof) => proofs.includes(proof)),
  );
  const [only] = sharing;
  if (only && sharing.length === 1 && isOnlyWith(proofs, only[1].proofs)) return only[0];
  // A pairing that turned out to be of another daemon than the entry it was with.
  for (let count = 1, name = first; ; count += 1, name = `${first}~${count}`) {
    if (!all[name]) return name;
  }
}

/** Whose words those of the computer behind `proofs` are; the same with or without a hello. */
export function ownerFor(proofs: Proofs): string {
  return ownerIn(read(), proofs);
}

/**
 * What is known of a computer, with `proofs` as they are now. A key that it does not
 * have any more goes, and with the account's word for it a pairing with that key.
 */
function noted(
  before: KeptComputer | undefined,
  proofs: Proofs,
  { way, name, hosts, after = null }: About,
  at: number,
): KeptComputer {
  const key = proofs.find((proof) => proof.startsWith("key:"))?.slice("key:".length);
  const isPast = (proof: string) => {
    if (key === undefined) return false;
    if (proof.startsWith("key:")) return proof !== `key:${key}`;
    if (!proof.startsWith("paired:") || entryOf(proofs) === undefined) return false;
    return proof.slice("paired:".length).toLowerCase() !== key;
  };
  const kept = (before?.proofs ?? []).filter((proof) => !isPast(proof));
  return {
    proofs: [...new Set([...kept, ...proofs])],
    way,
    name: name || (before?.name ?? ""),
    hosts: [...new Set([...(before?.hosts ?? []), ...hosts])],
    at,
    after,
  };
}

/** Notes a computer before anything is kept under its name. */
export function rememberComputer(proofs: Proofs, about: About, now = Date.now()): void {
  const all = read();
  const owner = ownerIn(all, proofs);
  const before = all[owner];
  const isSame = before && (before.after ?? null) === (about.after ?? null);
  if (isSame && proofs.every((proof) => before.proofs.includes(proof))) return;
  write({ ...all, [owner]: noted(before, proofs, about, now) });
}

/**
 * A computer answered. Returns the owner of its words. `named` is for one that
 * nothing proves, at an address: its journal, or a name for that one connection.
 */
export function noteKeptComputer(
  proofs: Proofs,
  about: About,
  { named, now = Date.now() }: { named?: string; now?: number } = {},
): string {
  const all = read();
  const owner = named ?? ownerIn(all, proofs);
  const next: Computers = { ...all };
  for (const [other, record] of Object.entries(all)) {
    // This device's own way in leads elsewhere now. A pairing that was there is
    // offered as one that was replaced.
    const isPaired = record.proofs.some((proof) => proof.startsWith("paired:"));
    const gaveWay = about.way === LOCAL_MACHINE && record.way === LOCAL_MACHINE && !isPaired;
    if (other !== owner && gaveWay) next[other] = { ...record, replaced: true };
  }
  next[owner] = noted(all[owner], proofs, about, now);
  write(next);
  return owner;
}

/**
 * Whether what an older build kept without an owner, last written at `at`, can be for
 * `owner`. From before the sign-out at `left` it can be another person's, except on a
 * computer that is this device's own.
 */
export function mayBeFor(owner: string, at: number | null, left: number | null): boolean {
  if (left === null || (at !== null && at > left)) return true;
  return isOfDevice([owner, ...(read()[owner]?.proofs ?? [])]);
}

/** The owners of the words kept for what a refusal names: a target, or an owner itself. */
export function ownersOf(target: string): string[] {
  const all = read();
  return Object.keys(all).filter(
    (owner) => owner === target || all[owner]?.proofs.includes(target) === true,
  );
}

/** A start without an answer is only dropped by its own box, which may never open again. */
function dropOldStart(key: string, now: number): boolean {
  if (!key.startsWith("rein.pendingStart.v1.")) return false;
  try {
    const { at } = JSON.parse(window.localStorage.getItem(key) ?? "{}") as { at?: unknown };
    if (typeof at === "number" && now - at < KEEP_MS) return false;
    window.localStorage.removeItem(key);
    return true;
  } catch {
    return false;
  }
}

/**
 * Forgets every computer that was not heard from for a month and has no words here,
 * with the choices kept for it: a folder is no words. One that is only known by its
 * words, or by such a choice, is noted from now on, so its month begins. One that has the
 * name an older build kept words under stays with them, as they can be its own.
 */
export function sweepKeptComputers(now = Date.now()): void {
  const all = read();
  const next: Computers = { ...all };
  const entries = keptEntries()
    .filter(({ key }) => !dropOldStart(key, now))
    .map((entry) => ({ ...entry, ...splitHost(entry.host) }));
  const words = new Set(entries.filter(({ scope }) => scope !== "host").map(({ owner }) => owner));
  const old = new Set(
    entries
      .filter(({ scope, owner }) => scope !== "host" && owner === null)
      .map(({ host }) => host),
  );
  for (const { host, owner } of entries) {
    if (owner === null || next[owner] || ownersOf(owner).length > 0) continue;
    const proofs = /^(machine:|paired:|ssh:|wsl:|own$)/.test(owner) ? [owner] : [];
    next[owner] = { proofs, way: "", name: "", hosts: [host], at: now };
  }
  const gone = new Set(
    Object.keys(next).filter(
      (owner) =>
        now - (next[owner]?.at ?? now) >= KEEP_MS &&
        !words.has(owner) &&
        next[owner]?.hosts.some((host) => old.has(host)) !== true,
    ),
  );
  for (const owner of gone) delete next[owner];
  try {
    for (const { key, owner } of entries) {
      if (owner !== null && gone.has(owner)) window.localStorage.removeItem(key);
    }
    const home = JSON.parse(window.localStorage.getItem(HOME_KEY) ?? "null") as unknown;
    const { host = "" } = (home ?? {}) as { host?: unknown };
    if (typeof host === "string" && gone.has(splitHost(host).owner ?? "")) {
      window.localStorage.removeItem(HOME_KEY);
    }
  } catch {
    // The next sweep tries again: their records stay until then.
    return;
  }
  if (JSON.stringify(next) !== JSON.stringify(all)) write(next);
}

/** Sweeps at the app's start and every hour from then on, whether or not a computer answers. */
export function startKeptComputers(): void {
  sweepKeptComputers();
  setInterval(() => sweepKeptComputers(), SWEEP_MS);
}
