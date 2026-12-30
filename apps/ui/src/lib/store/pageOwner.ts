/**
 * Whose the things are that a page keeps in memory only: folders, diffs, menus,
 * lists (ADR-321).
 *
 * A machine key says how a computer is reached, not which one it is. `local` is
 * also the key of the computer paired directly, so another pairing takes the key
 * over without a reload, often with the same host name and the same paths. What is
 * kept here is therefore keyed by an owner: one name for each computer, by what
 * this device pinned of it, for as long as nothing of it was forgotten.
 *
 * When the account or a computer goes, its owner is retired: what was kept under it
 * is dropped, and an answer that comes later finds its key retired and is not kept.
 * The same computer reached again has a new owner.
 */
import { computerOwner, frontWay } from "@/lib/keptHost";
import { onThreadsForgotten } from "./cache/forgotten";
import { LOCAL_MACHINE, type MachineKey, splitThreadId } from "./machines";
import { keptDataTarget } from "./refusals";

/** The owners in use, by what they stand for. */
const owners = new Map<string, { id: string; target: string }>();
/** The last answer for each way in: asked again with every change of the app's state. */
const last = new Map<MachineKey, { computer: string; id: string }>();
/** The owner of what was kept before a computer said who it is, by its own from then on. */
const unknownBefore = new Map<string, string>();
const retired = new Set<string>();
const listeners = new Set<() => void>();
let made = 0;

/** Whose what is kept of the computer `machine` leads to now is. */
export function pageOwner(machine: MachineKey): string {
  const computer = computerOwner(machine);
  const before = last.get(machine);
  if (computer !== null && before?.computer === computer && !retired.has(before.id)) {
    return before.id;
  }
  const target = keptDataTarget(machine);
  const name = JSON.stringify([target, computer]);
  let owner = owners.get(name);
  if (!owner) {
    made += 1;
    owner = { id: `owner-${made}`, target };
    owners.set(name, owner);
    const unknown = computer === null ? undefined : owners.get(JSON.stringify([target, null]))?.id;
    // Only the first one to answer: the next is another computer.
    if (unknown && ![...unknownBefore.values()].includes(unknown)) {
      unknownBefore.set(owner.id, unknown);
    }
  }
  if (computer !== null) last.set(machine, { computer, id: owner.id });
  return owner.id;
}

/** Whose what is kept of the computer in front is. */
export function frontOwner(): string {
  return pageOwner(frontWay() ?? LOCAL_MACHINE);
}

/**
 * The React key of what shows the computer in front: another one for another computer,
 * so nothing typed or recorded there goes along. A daemon at a plain address says who it
 * is only as it answers, and a box that somebody types in by then stays.
 */
export function frontPane(): string {
  const owner = frontOwner();
  return unknownBefore.get(owner) ?? owner;
}

/** The key of something kept for `owner`. */
export function ownedKey(owner: string, ...parts: readonly unknown[]): string {
  return `${owner}\n${JSON.stringify(parts)}`;
}

/**
 * The key of something kept in memory about a thread, by any id that names it. A
 * thread's own id does not say which computer it is on: a restored copy has the same
 * ones. Made at the press or before a wait, it names that thread from then on.
 */
export function threadKey(threadId: string, ...parts: readonly unknown[]): string {
  const { machine, threadId: own } = splitThreadId(threadId);
  return ownedKey(machine === null ? frontOwner() : pageOwner(machine), own, ...parts);
}

/** Something opened by a plain id, such as a dialog, with the computer that was in front. */
export type OfFront<T> = { readonly owner: string; readonly value: T };
export const ofFront = <T>(value: T): OfFront<T> => ({ owner: frontOwner(), value });
/** It, while that computer is the one in front: a plain id names a thread of another one else. */
export const whileFront = <T>(held: OfFront<T> | null): T | null =>
  held !== null && held.owner === frontOwner() ? held.value : null;

/** Whether what an owner, or a key made with {@link ownedKey}, stands for has gone. */
export function isRetired(key: string): boolean {
  return retired.has(key.split("\n", 1)[0] ?? "");
}

/** Told once an owner was retired; {@link isRetired} says which. */
export function onOwnerRetired(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Drops the entries of `map`, whose keys {@link ownedKey} made, with their owner. */
export function dropWithOwner(map: Map<string, unknown>): void {
  onOwnerRetired(() => {
    for (const key of [...map.keys()]) if (isRetired(key)) map.delete(key);
  });
}

onThreadsForgotten((isGone) => {
  const gone = [...owners].filter(([, { target }]) => isGone(target));
  if (gone.length === 0) return;
  for (const [name, { id }] of gone) {
    owners.delete(name);
    retired.add(id);
  }
  for (const listener of [...listeners]) listener();
});
