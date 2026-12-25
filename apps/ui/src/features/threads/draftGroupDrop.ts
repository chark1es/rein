/**
 * What a new-thread target no longer brings along: the group the person took
 * the draft out of (ADR-145), and the draft it brought, once the slot has
 * taken it over (ADR-266). A leaf module so the store can keep both when
 * it copies a target (one it parks under a dialog) without importing
 * groups.ts, which imports the store.
 */
import type { ThreadGroup } from "@/gen";
import type { ComposerReference } from "@/lib/composerReferences";
import type { DraftChoices } from "@/lib/drafts";

/** A draft as it goes to another slot. Files stay: an upload is one computer's. */
export type CarriedDraft = DraftChoices & {
  text: string;
  references?: ComposerReference[];
  /** How many files stay with the draft it was moved from. */
  filesLeft?: number;
};

/**
 * What a target puts in its slot's saved draft, once. A draft that is there
 * already stays; with `aside` it goes to the stash first.
 */
export type DraftSeed = { carry?: CarriedDraft; aside?: true };

type GroupedDraft = DraftSeed & { group?: ThreadGroup; groupSkipped?: ThreadGroup };

const dropped = new WeakSet<object>();

/** The person chose to start this draft outside its group. */
export function dropDraftGroup(preset: object): void {
  dropped.add(preset);
}

/** Whether the person took this draft out of its group. */
export function draftGroupDropped(preset: object): boolean {
  return dropped.has(preset);
}

const taken = new WeakSet<object>();

/**
 * What `preset` puts in the draft, the first time it is asked. From then on
 * the saved draft is what counts: the person may have emptied the box, taken
 * the pull request out or started the thread, and a view that is mounted
 * again (a phone turned to landscape) or a target that is reopened must not
 * undo that.
 */
export function takeDraftSeed(preset: DraftSeed): DraftSeed {
  if (taken.has(preset)) return {};
  taken.add(preset);
  return {
    ...(preset.carry ? { carry: preset.carry } : {}),
    ...(preset.aside ? { aside: true } : {}),
  };
}

/**
 * A copy of `preset` with `patch`, out of the group when the person took
 * `preset` out of it, and without what the draft already took: a copy is a new
 * object, so it has nothing left to bring back.
 */
export function copyDraft<T extends GroupedDraft>(preset: T, patch: Partial<T> = {}): T {
  const copy = { ...preset, ...patch };
  if (taken.has(preset)) {
    delete copy.carry;
    delete copy.aside;
  }
  if (!dropped.has(preset)) return copy;
  delete copy.group;
  delete copy.groupSkipped;
  return copy;
}
