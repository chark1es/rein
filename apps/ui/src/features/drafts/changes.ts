/**
 * What names a draft's slot and tells when its draft is another one. Apart
 * from `slot.ts`, which also loads the uploads, so a list of drafts needs none
 * of that.
 */
import { stashKey } from "@/lib/draftContents";
import { type DraftChoices, type DraftTarget, normalizeWorkspace } from "@/lib/drafts";
import { hostNow, onKeptArrived } from "@/lib/keptHost";

/** Where a draft is: a thread's composer, or a project's next thread. */
export type DraftSlot = DraftTarget;

export function newThreadSlot(host: string, workspace: string): DraftSlot {
  return { scope: "new-thread", host, target: normalizeWorkspace(workspace) };
}

/** The same for a slot under an older build's name and under its computer's (ADR-323). */
export function slotStashKey(slot: DraftSlot): string {
  return stashKey(slot.scope, hostNow(slot), slot.target);
}

/** `arrive`: an older build's draft came from its host's name to its computer's. */
type SlotListener = (slot: DraftSlot, change: "put" | "take" | "add" | "arrive") => void;
const listeners = new Set<SlotListener>();
const moves = new Map<string, number>();

/** Told when this tab put a whole draft into a slot, took one out, or added words. */
export function subscribeSlots(listener: SlotListener): () => void {
  listeners.add(listener);
  return () => void listeners.delete(listener);
}

/** Another number once the slot's draft is another one; editing it changes nothing. */
export function slotMoves(slot: DraftSlot): number {
  return moves.get(slotStashKey(slot)) ?? 0;
}

/** For `slot.ts`, which makes the changes. */
export function tellSlots(...[slot, change]: Parameters<SlotListener>): void {
  if (change !== "add") moves.set(slotStashKey(slot), slotMoves(slot) + 1);
  for (const listener of [...listeners]) listener(slot, change);
}

onKeptArrived((slot) => tellSlots({ scope: "new-thread", ...slot }, "arrive"));

/** What to call a draft: its first line, else what it is about. */
export function draftTitle({
  text,
  pull,
  attachments,
  references,
}: DraftChoices & {
  text: string;
  attachments: readonly { name: string }[];
  references: readonly { title: string }[];
}): string {
  const line = text.trim().split("\n")[0]?.slice(0, 56);
  return line || pull?.title || attachments[0]?.name || references[0]?.title || "";
}
