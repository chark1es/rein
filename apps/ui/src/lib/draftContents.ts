/** What a draft holds and where it belongs, shared by the list and the composer. */
import type { Attachment } from "@/gen";
import type { ComposerReference } from "./composerReferences";
import type { DraftChoices } from "./drafts";
import { threadPlace } from "./keptHost";
import { samePullStart } from "./pullStart";

/**
 * A whole draft, wherever it is (ADR-270). Its parts are about each other, so
 * whatever moves one moves all of them. Only new-thread drafts carry choices.
 */
export type Draft = DraftChoices & {
  text: string;
  attachments: Attachment[];
  references: ComposerReference[];
  /** Who waits for it, while it is under way: a share gives up its copy only then. */
  receipt?: DraftReceipt;
};

export type DraftReceipt = {
  /** Its words are safe. */
  words: () => void;
  /** Its files go in this tray, as the items they were: whoever waits for one still does. */
  unpack: (trayKey: string) => void;
  /** All of it is safe: storage or the daemon has it. */
  safe: () => void;
};

/**
 * Whether a draft is there, for every path that brings another one. `next` is
 * that other one: the pull request alone that it is about too is no draft
 * beside it, since `next` says all of it.
 */
export function isOccupied(
  draft: Omit<Draft, "attachments" | "references"> & {
    attachments: readonly unknown[];
    references: readonly unknown[];
  },
  next?: DraftChoices,
): boolean {
  return (
    draft.text.trim().length > 0 ||
    draft.attachments.length > 0 ||
    draft.references.length > 0 ||
    (draft.pull !== undefined && !samePullStart(draft.pull, next?.pull))
  );
}

export const STASH_KEY_PREFIX = "rein.prompt-stash.v1.";

export function stashKey(scope: "thread" | "new-thread", host: string, target: string): string {
  const place = scope === "thread" ? threadPlace(host, target) : [host, target];
  return `${STASH_KEY_PREFIX}${scope}.${place.map(encodeURIComponent).join(".")}`;
}
