/**
 * What a new-thread target no longer brings along: the group the person took
 * the draft out of (ADR-145), and the words and pull request the draft has
 * already taken over (ADR-266). A leaf module so the store can keep both when
 * it copies a target (one it parks under a dialog) without importing
 * groups.ts, which imports the store.
 */
import type { ThreadGroup } from "@/gen";
import type { PullRequestStart } from "@/lib/pullStart";

/**
 * What a target puts in its slot's saved draft, once. A draft that is there
 * already stays; with `aside` it goes to the stash first.
 */
export type DraftSeed = { carry?: string; pull?: PullRequestStart; aside?: true };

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
    ...(preset.pull ? { pull: preset.pull } : {}),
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
    delete copy.pull;
    delete copy.aside;
  }
  if (!dropped.has(preset)) return copy;
  delete copy.group;
  delete copy.groupSkipped;
  return copy;
}
