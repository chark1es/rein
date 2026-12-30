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
import { joinOwner, keptEntries, rereadOldEntries, splitHost } from "../keptHost";
import { LOCAL_MACHINE } from "./machines";

const KEY = "rein.kept.computers";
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
  /**
   * Another owner took its place: at this device's own way in, or with words where
   * this one's would have gone.
   */
  replaced?: true;
};
type Computers = Record<string, KeptComputer>;
type About = Pick<KeptComputer, "way" | "name" | "hosts">;

const texts = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every((each) => typeof each === "string");

let known: { raw: string | null; computers: Computers } = { raw: null, computers: {} };

/** Read each time: another window may have written it. Parsed once for each text. */
function read(): Computers {
  try {
    const raw = window.localStorage.getItem(KEY);
    if (raw === known.raw) return known.computers;
    const parsed = JSON.parse(raw ?? "null") as Computers | null;
    const computers = Object.fromEntries(
      Object.entries(parsed ?? {}).filter(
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
  } catch {
    return {};
  }
}

function write(next: Computers): boolean {
  try {
    window.localStorage.setItem(KEY, JSON.stringify(next));
    return true;
  } catch {
    // Noted at the next hello. Until then only a refusal of it is not matched.
    return false;
  }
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

/** The records of the computer that `proofs` are of, the way's own first. */
function recordsOf(all: Computers, proofs: Proofs): string[] {
  const own = Object.keys(all).filter((owner) => all[owner]?.proofs.includes(proofs[0] ?? ""));
  const those = Object.keys(all).filter((owner) =>
    areOneComputer(all[owner]?.proofs ?? [], proofs),
  );
  const entries = new Set([
    ...those.map((owner) => entryOf(all[owner]?.proofs ?? [])),
    entryOf(proofs),
  ]);
  entries.delete(undefined);
  // One key and two entries of the list: it does not say which of the two this is.
  if (entries.size > 1) return own;
  return [...own, ...those.filter((owner) => !own.includes(owner))];
}

function ownerIn(all: Computers, proofs: Proofs): string {
  const [owner] = recordsOf(all, proofs);
  if (owner !== undefined) return owner;
  const [first = ""] = proofs;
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
  { way, name, hosts }: About,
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
  };
}

/** Notes a computer before words are moved to it. False when storage has no room for that. */
export function rememberComputer(proofs: Proofs, about: About, now = Date.now()): boolean {
  const all = read();
  const owner = ownerIn(all, proofs);
  const before = all[owner];
  if (before && proofs.every((proof) => before.proofs.includes(proof))) return true;
  return write({ ...all, [owner]: noted(before, proofs, about, now) });
}

/**
 * A computer answered. Returns the owner of its words. Records that prove to be of
 * the same computer become one, and their words go along; one whose words found
 * others in their place stays, and is offered.
 *
 * `named` is for one that nothing proves, at an address: its journal, or a name for
 * that one connection. It never joins another.
 */
export function noteKeptComputer(
  proofs: Proofs,
  about: About,
  { named, now = Date.now() }: { named?: string; now?: number } = {},
): string {
  const all = read();
  const owner = named ?? ownerIn(all, proofs);
  const next: Computers = { ...all };
  let own = noted(all[owner], proofs, about, now);
  // Its words may be under a name that has no record: storage had no room for one.
  const kept = new Set(keptEntries().map(({ host }) => splitHost(host).owner));
  const others = [...recordsOf(all, proofs), ...own.proofs.filter((proof) => kept.has(proof))];
  for (const other of named === undefined ? new Set(others) : []) {
    const record = all[other];
    if (other === owner || (record && !areOneComputer(record.proofs, proofs))) continue;
    const answer = joinOwner(other, owner);
    if (!record || answer === "refused") continue;
    own = {
      ...own,
      proofs: [...new Set([...own.proofs, ...record.proofs])],
      hosts: [...new Set([...own.hosts, ...record.hosts])],
    };
    if (answer === "kept") next[other] = { ...record, proofs: [], replaced: true };
    else delete next[other];
  }
  for (const [other, record] of Object.entries(next)) {
    // This device's own way in leads elsewhere now. A pairing that was there is
    // offered as one that was replaced.
    const isPaired = record.proofs.some((proof) => proof.startsWith("paired:"));
    const gaveWay = about.way === LOCAL_MACHINE && record.way === LOCAL_MACHINE && !isPaired;
    if (other !== owner && gaveWay) next[other] = { ...record, replaced: true };
  }
  next[owner] = own;
  write(next);
  return owner;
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
 * words, or by such a choice, is noted from now on, so its month begins.
 */
export function sweepKeptComputers(now = Date.now()): void {
  const all = read();
  const next: Computers = { ...all };
  const entries = keptEntries()
    .filter(({ key }) => !dropOldStart(key, now))
    .map((entry) => ({ ...entry, ...splitHost(entry.host) }));
  const words = new Set(entries.filter(({ scope }) => scope !== "host").map(({ owner }) => owner));
  for (const { host, owner } of entries) {
    if (owner === null || next[owner] || ownersOf(owner).length > 0) continue;
    const proofs = /^(machine:|paired:|ssh:|wsl:|own$)/.test(owner) ? [owner] : [];
    next[owner] = { proofs, way: "", name: "", hosts: [host], at: now };
  }
  const gone = new Set(
    Object.keys(next).filter(
      (owner) => now - (next[owner]?.at ?? now) >= KEEP_MS && !words.has(owner),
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
  rereadOldEntries();
}

/** Sweeps at the app's start and every hour from then on, whether or not a computer answers. */
export function startKeptComputers(): void {
  sweepKeptComputers();
  setInterval(() => sweepKeptComputers(), SWEEP_MS);
}
