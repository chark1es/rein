/**
 * What this device may do with what it keeps of a computer that refuses it
 * (ADR-297).
 *
 * A refusal is sent before the connection is encrypted, so anyone on the way
 * can fake one, and a daemon also sends it for a loss of access that passes.
 * It therefore hides and never deletes. The account's own answer, the person
 * (sign out, Remove) or {@link REFUSED_KEEP_MS} without one authenticated
 * connection deletes. {@link keptDataAccess} is the one place that decides;
 * everything kept per computer asks it.
 *
 * A computer that left the account by somebody else's hand is kept in the same
 * list ({@link noteLeft}): nothing that came from it stays, and for as long as a
 * person's words are kept, they are offered in the same place.
 *
 * Words the person wrote and that were not delivered are never deleted here,
 * whatever it answers: they are hidden with the rest, and offered for copying
 * or discarding (`HiddenComputers.tsx`).
 */
import { useSyncExternalStore } from "react";
import { splitHost } from "../keptHost";
import { ownersOf } from "./keptComputers";
import type { MachineKey } from "./machines";

/** How long what is kept of a computer stays hidden before it is deleted. */
export const REFUSED_KEEP_MS = 7 * 24 * 60 * 60 * 1000;
/** How long a computer that left the account is named: no unsent words outlive this. */
export const LEFT_KEEP_MS = 30 * 24 * 60 * 60 * 1000;

/**
 * - `use`: show it, write to it.
 * - `hide`: neither show, use nor change it, and delete nothing.
 * - `delete`: hidden for {@link REFUSED_KEEP_MS}, or no longer in the account. What came from the computer
 *   goes; undelivered words stay hidden.
 */
export type KeptDataAccess = "use" | "hide" | "delete";

/** A computer that refuses this device, from its first refusal on, or that left the account. */
export type Refusal = {
  computer: MachineKey;
  /** When it first refused; a connection it accepts ends the record. */
  since: number;
  /** Its name when it refused; empty when none was known. */
  name: string;
  /** Its daemon's host id, which drafts are kept under, when it was known. */
  host: string | null;
  /** It does not refuse: it is no longer in the account, removed on another device. */
  left?: boolean;
  /** With `left`: it was never in an account, but another pairing took its place here. */
  replaced?: boolean;
};

type Refusals = Readonly<Record<string, Refusal>>;

const KEY = "rein.refused.computers";
const NONE: Refusals = {};
const listeners = new Set<() => void>();
/** The last text read and what it says, so an unchanged answer is one object. */
let known: { raw: string | null; refusals: Refusals } = { raw: null, refusals: NONE };
/** Where the text is kept when this browser refuses storage. */
let unstored: string | null | undefined;

/** What a computer's data is kept under; the app store says (a pairing's is its pinned key). */
let targetOf: (computer: MachineKey) => string = (computer) => computer;

export function setKeptDataTarget(resolve: (computer: MachineKey) => string): void {
  targetOf = resolve;
}

/** The target `computer`'s data is kept under, as the ways to forget it name it. */
export function keptDataTarget(computer: MachineKey): string {
  return targetOf(computer);
}

function parse(raw: string): Refusals {
  try {
    const parsed = JSON.parse(raw) as Record<string, Partial<Refusal> | null> | null;
    return Object.fromEntries(
      Object.entries(parsed ?? {}).flatMap(([target, value]) =>
        typeof value?.computer === "string" && typeof value.since === "number"
          ? [
              [
                target,
                {
                  computer: value.computer,
                  since: value.since,
                  name: typeof value.name === "string" ? value.name : "",
                  host: typeof value.host === "string" ? value.host : null,
                  ...(value.left === true ? { left: true } : {}),
                  ...(value.replaced === true ? { replaced: true } : {}),
                },
              ],
            ]
          : [],
      ),
    );
  } catch {
    return NONE;
  }
}

/** Read each time: another tab may have been refused, or accepted, meanwhile. */
function read(): Refusals {
  let raw = unstored;
  if (raw === undefined) {
    try {
      raw = typeof window === "undefined" ? null : window.localStorage.getItem(KEY);
    } catch {
      raw = null;
    }
  }
  if (raw !== known.raw) known = { raw, refusals: raw === null ? NONE : parse(raw) };
  return known.refusals;
}

function write(next: Refusals): void {
  const raw = Object.keys(next).length === 0 ? null : JSON.stringify(next);
  try {
    if (raw === null) window.localStorage.removeItem(KEY);
    else window.localStorage.setItem(KEY, raw);
    unstored = undefined;
  } catch {
    unstored = raw;
  }
  announce();
}

function announce(): void {
  for (const listener of [...listeners]) listener();
}

function accessOf(refusal: Refusal | undefined, now: number): KeptDataAccess {
  if (!refusal) return "use";
  if (refusal.left) return "delete";
  return now - refusal.since >= REFUSED_KEEP_MS ? "delete" : "hide";
}

/**
 * What may be done now with everything this device keeps of `computer`: its
 * threads, images and kept work. The only place that decides it. Ask again
 * whenever {@link onRefusalsChange} calls.
 */
export function keptDataAccess(computer: MachineKey, now = Date.now()): KeptDataAccess {
  const refusals = read();
  if (refusals === NONE) return "use";
  return accessOf(refusals[targetOf(computer)], now);
}

/** The record of a computer that refuses this device, or null. */
export function refusalOf(computer: MachineKey): Refusal | null {
  return read()[targetOf(computer)] ?? null;
}

/** The computer refused this device. The first time starts the clock. */
export function noteRefusal(
  computer: MachineKey,
  about: { name: string; host: string | null },
  now = Date.now(),
): void {
  const refusals = read();
  const target = targetOf(computer);
  const before = refusals[target];
  if (before && (before.host !== null || about.host === null)) return;
  write({
    ...refusals,
    [target]: { ...before, ...about, computer, since: before?.since ?? now },
  });
}

/** A computer this device knows, by what its data is kept under. */
type Known = { target: string; name: string; host: string | null };
let knownComputers: () => readonly Known[] = () => [];

/** The app store says which computers it knows. */
export function setKnownComputers(list: () => readonly Known[]): void {
  knownComputers = list;
}

/**
 * The account's own answer, which `isGone` reads: computers it does not name any
 * more left, and one that is back is used again. `others` are gone ones that
 * only unsent words are left of.
 */
export function noteLeft(
  isGone: (target: string) => boolean,
  others: readonly Known[] = [],
  now = Date.now(),
): void {
  const refusals = read();
  const next: Record<string, Refusal> = {};
  for (const [target, refusal] of Object.entries(refusals)) {
    if (!refusal.left)
      next[target] = isGone(target) ? { ...refusal, left: true, since: now } : refusal;
    else if ((refusal.replaced || isGone(target)) && now - refusal.since < LEFT_KEEP_MS)
      next[target] = refusal;
  }
  for (const { target, name, host } of [...knownComputers(), ...others]) {
    if (!isGone(target)) continue;
    next[target] ??= { computer: target, since: now, name, host, left: true };
  }
  const isSame =
    Object.keys(next).length === Object.keys(refusals).length &&
    Object.entries(next).every(([target, refusal]) => refusals[target] === refusal);
  if (!isSame) write(next);
}

/**
 * Another pairing took the place of `target`'s. The replies and drafts written
 * for its computer cannot go to the new one, so they are offered as those of a
 * computer that left are.
 */
export function noteReplaced(
  target: string,
  about: { name: string; host: string | null },
  now = Date.now(),
): void {
  const kept = Object.entries(read()).filter(
    ([, refusal]) => !refusal.replaced || now - refusal.since < LEFT_KEEP_MS,
  );
  write({
    ...Object.fromEntries(kept),
    [target]: { ...about, computer: target, since: now, left: true, replaced: true },
  });
}

/** An authenticated connection with the computer: what was hidden may be used again. */
export function noteAccepted(computer: MachineKey): void {
  endRefusals((target) => target === targetOf(computer));
}

/**
 * What was saved of `target` goes: so does its record, but not the one that
 * another pairing took its place. That one names the words left for it, and the
 * transport forgets a replaced pairing once more with every handshake.
 */
export function forgetRefusal(target: string): void {
  endRefusals((refused) => refused === target && read()[target]?.replaced !== true);
}

/** Ends the record of each target `gone` picks: its data went another way, or is back. */
export function endRefusals(gone: (target: string) => boolean): void {
  const refusals = read();
  const left = Object.entries(refusals).filter(([target]) => !gone(target));
  if (left.length !== Object.keys(refusals).length) write(Object.fromEntries(left));
}

/** Whether what `target` kept has been hidden long enough to delete. */
export function targetExpired(target: string, now = Date.now()): boolean {
  return accessOf(read()[target], now) === "delete";
}

/** The targets {@link targetExpired} says yes to. */
export function expiredTargets(now = Date.now()): string[] {
  return Object.keys(read()).filter((target) => targetExpired(target, now));
}

/** When the next hidden data is to be deleted; null when none waits. */
export function nextExpiry(now = Date.now()): number | null {
  const waiting = Object.values(read())
    .filter((refusal) => !refusal.left)
    .map((refusal) => refusal.since + REFUSED_KEEP_MS)
    .filter((at) => at > now);
  return waiting.length === 0 ? null : Math.min(...waiting);
}

/**
 * Whether drafts kept under `host` belong to a computer that refuses this device:
 * by its owner, and by its name alone for what an older build kept.
 */
export function hostRefused(host: string): boolean {
  const refusing = Object.entries(read()).filter(([, refusal]) => !refusal.left);
  if (refusing.length === 0) return false;
  const { owner } = splitHost(host);
  return refusing.some(([target, refusal]) =>
    owner === null ? refusal.host === host : ownersOf(target).includes(owner),
  );
}

/** Whether `computer` itself refuses this device, rather than having left the account. */
export function refuses(computer: MachineKey): boolean {
  const refusal = refusalOf(computer);
  return refusal !== null && !refusal.left;
}

/** Told when a computer is hidden, shown again, or its hidden data became due. */
export function onRefusalsChange(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Says that time alone changed an answer. */
export function announceExpiry(): void {
  announce();
}

/** Every computer that refuses this device, the first refusal first. */
export function useRefusals(): Refusals {
  return useSyncExternalStore(onRefusalsChange, read, read);
}

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("storage", (event) => {
    if (event.key === null || event.key === KEY) announce();
  });
}
