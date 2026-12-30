import { useCallback, useMemo, useSyncExternalStore } from "react";

import { leaveGuard } from "@/features/ide/leaveGuard";
import type { ForgeDraftReviewVerdict, ForgeFileDiff, ForgeLineComment, ForgeRepoRef } from "@/gen";
import { storedSetting } from "@/lib/storedSetting";
import { sameCommit } from "../reads";
import { removedAccounts } from "../removedAccounts";
import { prKey } from "../review/key";
import { type PatchRow, parsePatch } from "../store";

/**
 * Reviews somebody has started and not submitted, kept on this device. The
 * forge learns nothing of them before the review is submitted.
 */
export type DraftComment = {
  id: string;
  path: string;
  previousPath: string | null;
  oldLine: number | null;
  newLine: number | null;
  /** What the line said, to find out later whether it still does. */
  line: string;
  /** The head commit it was written on. */
  head: string;
  body: string;
};

export type DraftReview = {
  at: number;
  summary: string;
  comments: DraftComment[];
};

type DraftReviews = Record<string, DraftReview>;

/**
 * Names one account's review of a pull request (`prKey`). A review kept under
 * the pull request alone is from before this, and may be any account's.
 */
export const reviewKey = (account: string | null | undefined, pull: string): string =>
  JSON.stringify([account ?? "", pull]);
const isOwned = (key: string) => key.startsWith("[");
const ownerOf = (key: string): string | null =>
  isOwned(key) ? ((JSON.parse(key) as string[])[0] ?? null) : null;

/** Both texts, where two windows wrote one each: nothing is chosen between them. */
const both = (a: string, b: string): string =>
  [a, b].filter((text) => text.trim() !== "").join("\n\n");

/**
 * The summary of each review that {@link reworded} made last from another window's words,
 * `above`, and its `own`. Only by this are words known as its own: the other window can have
 * ended with the very same ones.
 */
const late = new Map<string, { text: string; above: string; own: string }>();

/**
 * What the summary of the review `key` becomes that was `was` on screen when it was changed
 * to `now`. The change can run late, on what storage turns out to hold: words another window
 * wrote by then stay, with these below them, where the next change finds them.
 */
function reworded(key: string, text: string, was: string, now: string): string {
  if (was === now) return text;
  if (text === was) return now;
  const made = late.get(key);
  const above = made?.text === text && made.own === was ? made.above : text;
  if (now === "") return above;
  const next = both(above, now);
  late.set(key, { text: next, above, own: now });
  return next;
}

/** Both reviews' words: nothing is chosen between them. */
function joined(a: DraftReview, b: DraftReview): DraftReview {
  const known = new Set(a.comments.map(({ id }) => id));
  return {
    at: Math.max(a.at, b.at),
    summary: both(a.summary, b.summary),
    comments: [...a.comments, ...b.comments.filter(({ id }) => !known.has(id))],
  };
}

export const REVIEWS_KEY = "rein.pr-reviews.v1";
/** Started reviews kept; the ones touched longest ago go first. */
export const MAX_REVIEWS = 50;

const EMPTY: DraftReview = { at: 0, summary: "", comments: [] };

/** `crypto.randomUUID` is missing on a page served over plain HTTP. */
const draftId = () => `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;

const isLine = (value: unknown) => value === null || Number.isInteger(value);

function isDraftComment(value: unknown): value is DraftComment {
  const draft = value as Partial<DraftComment> | null;
  return (
    typeof draft?.id === "string" &&
    typeof draft.path === "string" &&
    (draft.previousPath === null || typeof draft.previousPath === "string") &&
    isLine(draft.oldLine) &&
    isLine(draft.newLine) &&
    typeof draft.line === "string" &&
    typeof draft.head === "string" &&
    typeof draft.body === "string"
  );
}

export function parseReviews(raw: string | null): DraftReviews {
  const reviews: DraftReviews = {};
  try {
    const value: unknown = JSON.parse(raw ?? "null");
    if (!value || typeof value !== "object" || Array.isArray(value)) return reviews;
    for (const [key, entry] of Object.entries(value as Record<string, Partial<DraftReview>>)) {
      if (!entry || typeof entry.at !== "number" || !Array.isArray(entry.comments)) continue;
      reviews[key] = {
        at: entry.at,
        summary: typeof entry.summary === "string" ? entry.summary : "",
        comments: entry.comments.filter(isDraftComment),
      };
    }
  } catch {
    // Unreadable: the page starts without a draft.
  }
  return reviews;
}

const listeners = new Set<() => void>();
const setting = storedSetting<DraftReviews>({
  key: REVIEWS_KEY,
  parse: parseReviews,
  // A change that waited for storage can come after another window removed the account.
  validate: (reviews) => {
    const removed = removedAccounts();
    const isGone = (key: string) => removed.includes(ownerOf(key) ?? "");
    return removed.length > 0 && Object.keys(reviews).some(isGone)
      ? Object.fromEntries(Object.entries(reviews).filter(([key]) => !isGone(key)))
      : reviews;
  },
  onChange: () => {
    for (const listener of listeners) listener();
    askBeforeLeaving(!setting.isStored());
  },
});
/** What storage refused is only here: the browser asks before the page goes. */
const askBeforeLeaving = leaveGuard(() => !setting.save((reviews) => reviews));

/** Test hook: reads storage again, as a new page would. */
export const reloadReviews = () => setting.reload();

const changed =
  (key: string, next: (review: DraftReview) => DraftReview) =>
  ({ [key]: before, ...rest }: DraftReviews): DraftReviews => {
    const review = next(before ?? EMPTY);
    if (review.comments.length === 0 && review.summary === "") return rest;
    const kept = Object.entries(rest)
      .sort(([, a], [, b]) => b.at - a.at)
      .slice(0, MAX_REVIEWS - 1);
    return { ...Object.fromEntries(kept), [key]: { ...review, at: Date.now() } };
  };

function change(key: string, next: (review: DraftReview) => DraftReview): void {
  setting.update(changed(key, next));
}

/**
 * Writes a comment into the review. False, with nothing changed, when storage refuses
 * it or does not say which reviews it has: written then, it would replace them.
 */
function write(key: string, forNow: boolean, next: (review: DraftReview) => DraftReview): boolean {
  if (!forNow) return setting.save(changed(key, next));
  change(key, next);
  return true;
}

/** Parts the id of a comment from what tells a copy of it with other words apart. */
const COPY = "~";
/** Whether `item` is the comment `id`, or a copy of it, with the words that were `shown`. */
const isShown = (item: DraftComment, id: string, shown: DraftComment | undefined): boolean =>
  (item.id === id || item.id.startsWith(`${id}${COPY}`)) &&
  (shown === undefined || item.body === shown.body);

/**
 * Takes a comment out as it was `shown`. This can run late, on what storage turns out to
 * hold, and other words that another window gave the comment by then stay.
 */
const without = (id: string, shown: DraftComment | undefined) => (before: DraftReview) => ({
  ...before,
  comments: before.comments.filter((item) => !isShown(item, id, shown)),
});

/**
 * Gives a comment other words, the same way: where it was submitted or removed by then,
 * or has other words than were `shown`, these are a draft of their own, under `copy`.
 */
const withBody =
  (id: string, shown: DraftComment | undefined, body: string, copy: string) =>
  (before: DraftReview): DraftReview => {
    const at = before.comments.findIndex((item) => isShown(item, id, shown));
    if (at >= 0) {
      const comments = before.comments.map((item, index) =>
        index === at ? { ...item, body } : item,
      );
      return { ...before, comments };
    }
    if (!shown) return before;
    const isThere = before.comments.some((item) => item.id === id);
    const own = { ...shown, id: isThere ? copy : id, body };
    return { ...before, comments: [...before.comments, own] };
  };

/**
 * Drops the reviews an account started: without it nothing can submit them.
 * `only` names its forge when no other account there is known on this device:
 * then a review that does not say whose it is was this account's, too.
 */
export function forgetReviews(
  account: string,
  only: Pick<ForgeRepoRef, "forge" | "base_url"> | null = null,
): void {
  const there = only && prKey({ ...only, owner: "", repo: "" }, 0).slice(0, -"/#0".length);
  const gone = (key: string) =>
    isOwned(key) ? ownerOf(key) === account : there !== null && key.startsWith(there);
  // Decided on what is stored and never on what the page has read: it may not have been
  // able to when it opened. If it still cannot, they go as soon as storage says.
  setting.update((latest) =>
    Object.keys(latest).some(gone)
      ? Object.fromEntries(Object.entries(latest).filter(([key]) => !gone(key)))
      : latest,
  );
}

/** Whether `pull` is `number` of `repo`, or for no number any of its pull requests. */
function pullIn(repo: ForgeRepoRef, number: number | null): (pull: string) => boolean {
  if (number !== null) return (pull) => pull === prKey(repo, number);
  const start = prKey(repo, 0).slice(0, -1);
  return (pull) => pull.startsWith(start);
}

/** The reviews this account started in a repository, or on one pull request of it. */
export function reviewsIn(account: string | null, repo: ForgeRepoRef, number: number | null) {
  const inside = pullIn(repo, number);
  return Object.entries(setting.get())
    .filter(([key]) => {
      if (!isOwned(key)) return false;
      const [owner, pull = ""] = JSON.parse(key) as string[];
      return owner === (account ?? "") && inside(pull);
    })
    .map(([key, review]) => ({
      key,
      review,
      remove: (id: string) =>
        change(
          key,
          without(
            id,
            review.comments.find((item) => item.id === id),
          ),
        ),
      clearSummary: () =>
        change(key, (before) => ({
          ...before,
          summary: reworded(key, before.summary, review.summary, ""),
        })),
    }));
}

/**
 * Reviews from before they were kept by account. Nobody is shown their words
 * until the person says that they are this account's (`claim`).
 */
export function unclaimedReviews(repo: ForgeRepoRef, number: number | null) {
  const inside = pullIn(repo, number);
  return Object.keys(setting.get())
    .filter((key) => !isOwned(key) && inside(key))
    .map((key) => ({
      key,
      claim: (account: string) =>
        setting.update(({ [key]: found, ...rest }) => {
          if (!found) return rest;
          const own = reviewKey(account, key);
          const mine = rest[own];
          return { ...rest, [own]: mine ? joined(mine, found) : found };
        }),
    }));
}
export const onReviews = subscribe;

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/**
 * What a line of the diff does with the comments on it. `add` and `edit`
 * answer false when this device could not store the words: nothing is changed
 * then. With `forNow` they are taken all the same, until the page goes.
 */
export type DraftLines = {
  add: (comment: Omit<DraftComment, "id">, forNow?: boolean) => boolean;
  edit: (id: string, body: string, forNow?: boolean) => boolean;
  remove: (id: string) => void;
};

export type ReviewDraft = DraftLines & {
  review: DraftReview;
  /** The same functions as one object that stays while the pull request does. */
  lines: DraftLines;
  setSummary: (summary: string) => void;
  /** The forge has these words. Anything written or changed since is not among them. */
  submitted: (sent: DraftReview) => void;
};

/** The review `account` started on the pull request that `pull` names (see `prKey`). */
export function useDraftReview(pull: string, account?: string | null): ReviewDraft {
  const key = reviewKey(account, pull);
  const review = useSyncExternalStore(
    subscribe,
    useCallback(() => setting.get()[key] ?? EMPTY, [key]),
  );
  const lines = useMemo<DraftLines>(
    () => ({
      add: (comment, forNow = false) => {
        // Named once: the change can run again on what storage turns out to hold.
        const added = { ...comment, id: draftId() };
        return write(key, forNow, (before) => ({
          ...before,
          comments: [...before.comments, added],
        }));
      },
      edit: (id, body, forNow = false) => {
        const shown = setting.get()[key]?.comments.find((item) => item.id === id);
        return write(key, forNow, withBody(id, shown, body, `${id}${COPY}${draftId()}`));
      },
      remove: (id) => {
        const shown = setting.get()[key]?.comments.find((item) => item.id === id);
        change(key, without(id, shown));
      },
    }),
    [key],
  );
  return useMemo(
    () => ({
      review,
      ...lines,
      lines,
      setSummary: (summary) => {
        const was = setting.get()[key]?.summary ?? "";
        change(key, (before) => ({
          ...before,
          summary: reworded(key, before.summary, was, summary),
        }));
      },
      submitted: (sent) =>
        change(key, (before) => ({
          ...before,
          summary: reworded(key, before.summary, sent.summary, ""),
          comments: before.comments.filter(
            (item) => !sent.comments.some((each) => isShown(item, each.id, each)),
          ),
        })),
    }),
    [key, review, lines],
  );
}

const parsed = new WeakMap<ForgeFileDiff, PatchRow[]>();

/** A file's lines, read once: whether a comment still has its line is asked with every key typed. */
export function rowsOf(file: ForgeFileDiff): PatchRow[] {
  const known = parsed.get(file) ?? parsePatch(file.patch);
  parsed.set(file, known);
  return known;
}

/** Whether a drafted comment has this row's numbers, whatever the row says. */
export function isAt(draft: DraftComment, row: PatchRow): boolean {
  return row.kind !== "hunk" && row.oldLine === draft.oldLine && row.newLine === draft.newLine;
}

/** Whether it is about this row of `head`: the line it was written on, or one that says the same. */
export function sitsOn(draft: DraftComment, row: PatchRow, head: string | null): boolean {
  return isAt(draft, row) && (sameCommit(draft.head, head) || row.text === draft.line);
}

/**
 * Whether a drafted comment still sits on the line it was written for.
 *
 * A push can move other code under the same line number, and the comment would
 * then be about the wrong line. `unknown` when that file is not loaded yet.
 */
export function placeOf(
  draft: DraftComment,
  head: string,
  files: ForgeFileDiff[],
  more: boolean,
): "placed" | "moved" | "unknown" {
  if (draft.head === head) return "placed";
  const file = files.find((candidate) => candidate.path === draft.path);
  if (!file) return more ? "unknown" : "moved";
  return rowsOf(file).some((row) => isAt(draft, row) && row.text === draft.line)
    ? "placed"
    : "moved";
}

export function asLineComment(draft: DraftComment): ForgeLineComment {
  return {
    path: draft.path,
    previous_path: draft.previousPath,
    old_line: draft.oldLine,
    new_line: draft.newLine,
    // Spaces that start a line are Markdown: they can make it code.
    body: draft.body,
  };
}

/** What a review still needs before the forge takes it, or null. */
export function missingFrom(
  verdict: ForgeDraftReviewVerdict,
  summary: string,
  comments: number,
): "summary" | "anything" | null {
  if (summary.trim() !== "" || verdict === "approve") return null;
  if (verdict === "request_changes") return "summary";
  return comments === 0 ? "anything" : null;
}
