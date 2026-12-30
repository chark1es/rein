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
import { LOCAL_MACHINE, type MachineKey } from "./machines";
import { keptDataTarget } from "./refusals";

/** The owners in use, by what they stand for. */
const owners = new Map<string, { id: string; target: string }>();
/** The last answer for each way in: asked again with every change of the app's state. */
const last = new Map<MachineKey, { computer: string; id: string }>();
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
  }
  if (computer !== null) last.set(machine, { computer, id: owner.id });
  return owner.id;
}

/** Whose what is kept of the computer in front is. */
export function frontOwner(): string {
  return pageOwner(frontWay() ?? LOCAL_MACHINE);
}

/** The key of something kept for `owner`. */
export function ownedKey(owner: string, ...parts: readonly unknown[]): string {
  return `${owner}\n${JSON.stringify(parts)}`;
}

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
