/**
 * The computers that a person's unsent words are kept for (ADR-323), by the name
 * their words go under: the owner that `keptHost.ts` puts into every key.
 *
 * An owner is the journal a computer's daemon names. That is random, and the same
 * whichever way the computer is reached, directly or through the account. Beside
 * it stand the pinned keys it was reached with. They say which refusal is about
 * it, and that a computer which names another journal now is still the same one.
 */
import { keptEntries, splitHost } from "../keptHost";

const KEY = "rein.kept.computers";
/** One without any words is forgotten when it was not heard from for this long. */
const KEEP_MS = 30 * 24 * 60 * 60 * 1000;

export type KeptComputer = {
  /** What its data was kept under where a key vouches for it (`keptDataTarget`). */
  pinned: string[];
  /** The way in it was last reached by (a machine key). */
  way: string;
  name: string;
  /** The host names it reported. */
  hosts: string[];
  at: number;
  /**
   * Another owner took its place: at an address, where no key says whether it is
   * the same computer, or with words of its own where this one's would have gone.
   */
  replaced?: true;
};
type Computers = Record<string, KeptComputer>;

const texts = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every((each) => typeof each === "string");

function read(): Computers {
  try {
    const parsed = JSON.parse(window.localStorage.getItem(KEY) ?? "null") as Computers | null;
    return Object.fromEntries(
      Object.entries(parsed ?? {}).filter(
        ([, each]) =>
          texts(each?.pinned) &&
          texts(each.hosts) &&
          typeof each.way === "string" &&
          typeof each.name === "string" &&
          typeof each.at === "number",
      ),
    );
  } catch {
    return {};
  }
}

function write(next: Computers): void {
  try {
    window.localStorage.setItem(KEY, JSON.stringify(next));
  } catch {
    // Noted at the next hello. Until then only a refusal of it is not matched.
  }
}

/** Every computer known by its words, by owner. */
export function keptComputers(): Readonly<Computers> {
  return read();
}

/**
 * A computer answered as `owner`. Returns the owners it went by before, as its
 * pinned key says: their words are this one's. Each is remembered until it is told
 * how that went ({@link settleKeptComputer}), so a move that failed is made again
 * at the next hello.
 */
export function noteKeptComputer(
  owner: string,
  {
    pinned,
    way,
    name,
    hosts,
  }: Pick<KeptComputer, "way" | "name" | "hosts"> & { pinned: string | null },
  now = Date.now(),
): string[] {
  const all = read();
  const before = all[owner];
  const same = Object.keys(all).filter(
    (other) => other !== owner && pinned !== null && all[other]?.pinned.includes(pinned),
  );
  const merged = [before, ...same.map((other) => all[other])];
  const next: Computers = {};
  let words: Set<string | null> | null = null;
  for (const [other, computer] of Object.entries(all)) {
    if (other === owner) continue;
    if (same.includes(other)) {
      next[other] = computer;
      continue;
    }
    if (now - computer.at >= KEEP_MS) {
      words ??= new Set(keptEntries().map(({ host }) => splitHost(host).owner));
      if (!words.has(other)) continue;
    }
    const gaveWay = pinned === null && computer.pinned.length === 0 && computer.way === way;
    next[other] = gaveWay ? { ...computer, replaced: true } : computer;
  }
  next[owner] = {
    pinned: [
      ...new Set([...merged.flatMap((each) => each?.pinned ?? []), ...(pinned ? [pinned] : [])]),
    ],
    way,
    name: name || (before?.name ?? ""),
    hosts: [...new Set([...merged.flatMap((each) => each?.hosts ?? []), ...hosts])],
    at: now,
  };
  write(next);
  return same;
}

/** The words of a former owner moved, or some had to stay: those are offered then. */
export function settleKeptComputer(owner: string, isMoved: boolean): void {
  const { [owner]: former, ...others } = read();
  if (former) write(isMoved ? others : { ...others, [owner]: { ...former, replaced: true } });
}

/** The owners of the words kept for what a refusal names: a target, or an owner itself. */
export function ownersOf(target: string): string[] {
  const all = read();
  return Object.keys(all).filter(
    (owner) => owner === target || all[owner]?.pinned.includes(target) === true,
  );
}
