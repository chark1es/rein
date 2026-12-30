import { useCallback, useMemo, useSyncExternalStore } from "react";

import type { ForgeDraftReviewVerdict, ForgeFileDiff, ForgeLineComment, ForgeRepoRef } from "@/gen";
import { storedSetting } from "@/lib/storedSetting";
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
  /** Whose review it is, so removing the account removes it. Older ones do not say. */
  account?: string;
  summary: string;
  comments: DraftComment[];
};

type DraftReviews = Record<string, DraftReview>;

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
        ...(typeof entry.account === "string" ? { account: entry.account } : {}),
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
  read: () => {
    try {
      return parseReviews(window.localStorage.getItem(REVIEWS_KEY));
    } catch {
      return {};
    }
  },
  write: (value) => window.localStorage.setItem(REVIEWS_KEY, JSON.stringify(value)),
  onChange: () => {
    for (const listener of listeners) listener();
  },
});

/** Test hook: reads storage again, as a new page would. */
export const reloadReviews = () => setting.reload();

function change(key: string, next: (review: DraftReview) => DraftReview): void {
  setting.update(({ [key]: before, ...rest }) => {
    const review = next(before ?? EMPTY);
    if (review.comments.length === 0 && review.summary === "") return rest;
    const kept = Object.entries(rest)
      .sort(([, a], [, b]) => b.at - a.at)
      .slice(0, MAX_REVIEWS - 1);
    return { ...Object.fromEntries(kept), [key]: { ...review, at: Date.now() } };
  });
}

/** Drops the reviews an account started: without it nothing can submit them. */
export function forgetReviews(account: string): void {
  if (!Object.values(setting.get()).some((review) => review.account === account)) return;
  setting.update((latest) =>
    Object.fromEntries(Object.entries(latest).filter(([, review]) => review.account !== account)),
  );
}

/** The reviews started in a repository, or on one pull request of it, that may be this account's. */
export function reviewsIn(account: string | null, repo: ForgeRepoRef, number: number | null) {
  const start = prKey(repo, number ?? 0).slice(0, number === null ? -1 : undefined);
  return Object.entries(setting.get())
    .filter(([key]) => (number === null ? key.startsWith(start) : key === start))
    .filter(([, review]) => review.account === undefined || review.account === (account ?? ""))
    .map(([key, review]) => ({
      key,
      review,
      remove: (id: string) =>
        change(key, (before) => ({
          ...before,
          comments: before.comments.filter((item) => item.id !== id),
        })),
      clearSummary: () => change(key, (before) => ({ ...before, summary: "" })),
    }));
}
export const onReviews = subscribe;

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** What a line of the diff does with the comments on it. */
export type DraftLines = {
  add: (comment: Omit<DraftComment, "id">) => void;
  edit: (id: string, body: string) => void;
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

/** The review `account` started on the pull request that `key` names (see `prKey`). */
export function useDraftReview(key: string, account?: string | null): ReviewDraft {
  const review = useSyncExternalStore(
    subscribe,
    useCallback(() => setting.get()[key] ?? EMPTY, [key]),
  );
  const lines = useMemo<DraftLines>(
    () => ({
      add: (comment) =>
        change(key, (before) => ({
          ...before,
          ...(account ? { account } : {}),
          comments: [...before.comments, { ...comment, id: draftId() }],
        })),
      edit: (id, body) =>
        change(key, (before) => ({
          ...before,
          comments: before.comments.map((item) => (item.id === id ? { ...item, body } : item)),
        })),
      remove: (id) =>
        change(key, (before) => ({
          ...before,
          comments: before.comments.filter((item) => item.id !== id),
        })),
    }),
    [key, account],
  );
  return useMemo(
    () => ({
      review,
      ...lines,
      lines,
      setSummary: (summary) =>
        change(key, (before) => ({ ...before, ...(account ? { account } : {}), summary })),
      submitted: (sent) =>
        change(key, (before) => ({
          ...before,
          summary: before.summary === sent.summary ? "" : before.summary,
          comments: before.comments.filter(
            (item) => !sent.comments.some(({ id, body }) => id === item.id && body === item.body),
          ),
        })),
    }),
    [key, account, review, lines],
  );
}

const parsed = new WeakMap<ForgeFileDiff, PatchRow[]>();

/** A file's lines, read once: whether a comment still has its line is asked with every key typed. */
export function rowsOf(file: ForgeFileDiff): PatchRow[] {
  const known = parsed.get(file) ?? parsePatch(file.patch);
  parsed.set(file, known);
  return known;
}

/** Whether a drafted comment is about this row. */
export function isAt(draft: DraftComment, row: PatchRow): boolean {
  return row.kind !== "hunk" && row.oldLine === draft.oldLine && row.newLine === draft.newLine;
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
    body: draft.body.trim(),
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
