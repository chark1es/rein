import { useEffect, useSyncExternalStore } from "react";
import type { ForgeCommentPage, ForgePullRequest, ForgeRepoRef } from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import { draftPlace } from "./commentDrafts";
import type { ReadSource } from "./reads";

/**
 * What is being sent about each pull request (ADR-266): an action, a comment,
 * a reply, a re-run, a hand-over. Kept outside the page, since a merge can take
 * the forge a minute: leaving the page neither forgets it nor allows a second
 * one beside it, and the page that is open when the answer comes shows it.
 *
 * A place is one pull request of one account on one computer (`prPlace`). Each
 * of its slots holds one write at a time.
 */
export type PrSlot = "act" | "comment" | "rerun" | "hand" | `reply:${string}`;

type Slots = ReadonlyMap<PrSlot, string>;

/** Names one pull request as one account on one computer sees it. */
export function prPlace(
  machine: string | null,
  accountId: string | null,
  repo: ForgeRepoRef,
  number: number,
): string {
  return JSON.stringify([machine, ...draftPlace(accountId ?? "", "pull", repo, number)]);
}

/** How a write left the pull request. */
export type PrOutcome = {
  /**
   * What the write was sent with. A page that reads through another client by
   * now, or was refused since, takes nothing of the answer but that it has to
   * read again.
   */
  from?: ReadSource;
  /** The pull request after it, as the forge has it. */
  pr?: ForgePullRequest;
  /** What it did to the conversation. */
  comments?: (page: ForgeCommentPage) => ForgeCommentPage;
  /** What the answer did not say, or cannot be sure of: read again. */
  read?: readonly ("pr" | "comments")[];
  /** It may be merged or closed now: the page says neither until it was read. */
  doubt?: true;
};

const NONE: Slots = new Map();
const running = new Map<string, Slots>();
type Hear = (outcome: PrOutcome, slot: PrSlot) => void;
const outcomes = new Map<string, Set<Hear>>();
const listeners = new Set<() => void>();

function set(place: string, slots: Slots): void {
  if (slots.size > 0) running.set(place, slots);
  else running.delete(place);
  for (const listener of [...listeners]) listener();
}

/** Claims a slot for one write, named `name`; false while it has another. */
export function beginPrWrite(place: string, slot: PrSlot, name: string = slot): boolean {
  const slots = running.get(place) ?? NONE;
  if (slots.has(slot)) return false;
  set(place, new Map(slots).set(slot, name));
  return true;
}

/** Frees the slot, and tells the page that shows the pull request how it went. */
export function endPrWrite(place: string, slot: PrSlot, outcome: PrOutcome = {}): void {
  const slots = new Map(running.get(place) ?? NONE);
  slots.delete(slot);
  set(place, slots);
  for (const apply of [...(outcomes.get(place) ?? [])]) apply(outcome, slot);
}

/** The writes on their way for `place`, by slot. */
export function usePrWrites(place: string): Slots {
  const read = () => running.get(place) ?? NONE;
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    read,
    read,
  );
}

/** Hears of every write at `place` that ends, whoever sent it. */
export function usePrOutcomes(place: string, apply: Hear): void {
  const latest = useLatest(apply);
  useEffect(() => {
    const hear: Hear = (outcome, slot) => latest.current(outcome, slot);
    const here = outcomes.get(place) ?? new Set<Hear>();
    outcomes.set(place, here.add(hear));
    return () => {
      here.delete(hear);
      if (here.size === 0) outcomes.delete(place);
    };
  }, [place]);
}

/** Test hook. */
export function resetPrWrites(): void {
  running.clear();
}
