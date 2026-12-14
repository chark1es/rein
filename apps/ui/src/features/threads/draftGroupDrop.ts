/**
 * Drafts the person took out of their group (ADR-145). A leaf module so the
 * store can keep that choice when it copies a draft (one it parks under a
 * dialog) without importing groups.ts, which imports the store.
 */
import type { ThreadGroup } from "@/gen";

type GroupedDraft = { group?: ThreadGroup; groupSkipped?: ThreadGroup };

const dropped = new WeakSet<object>();

/** The person chose to start this draft outside its group. */
export function dropDraftGroup(preset: object): void {
  dropped.add(preset);
}

/** Whether the person took this draft out of its group. */
export function draftGroupDropped(preset: object): boolean {
  return dropped.has(preset);
}

/**
 * A copy of `preset` with `patch`, out of the group when the person took
 * `preset` out of it: a copy is a new draft object, so it carries no group
 * to bring back.
 */
export function copyDraft<T extends GroupedDraft>(preset: T, patch: Partial<T> = {}): T {
  const copy = { ...preset, ...patch };
  if (!dropped.has(preset)) return copy;
  delete copy.group;
  delete copy.groupSkipped;
  return copy;
}
