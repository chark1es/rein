import { useEffect, useMemo, useReducer } from "react";
import type { ForgeRepoRef } from "@/gen";
import { createSideDrafts } from "@/lib/sideDrafts";
import { forgetReviews } from "./discussion/draftReview";
import { forgetKeptText } from "./discussion/keptText";
import { onAccountRemovedElsewhere, removedAccounts } from "./removedAccounts";

/** Asked when words are stored: the event of the removal may still be on its way here. */
function isOfRemoved([accountId = ""]: readonly string[]): boolean {
  return removedAccounts().includes(accountId);
}

/**
 * Comments and replies on pull requests and issues that were not posted yet.
 *
 * They outlive the page, so looking at something else loses nothing. Each is
 * keyed by the account it would be posted with and what it would be posted on.
 */
const drafts = createSideDrafts<string>(
  "rein.forge-comment.v1.",
  (value) => (typeof value === "string" && value !== "" ? value : null),
  Date.now,
  () => null,
  isOfRemoved,
);

/**
 * Words on their way to a forge: out of the box, and not known to be posted.
 * An app that is closed meanwhile never hears how it went, so they are kept
 * here until the answer.
 */
type Sent = { text: string; at: number };
const sent = createSideDrafts<Sent>(
  "rein.forge-sent.v1.",
  (value) => {
    const entry = value as Partial<Sent> | null;
    return typeof entry?.text === "string" && typeof entry.at === "number"
      ? { text: entry.text, at: entry.at }
      : null;
  },
  Date.now,
  () => null,
  isOfRemoved,
);
/** The ones this window waits for itself, by their key. */
const waiting = new Set<string>();
/** Longer than any request here may take: what is older has no window waiting for it. */
export const SENT_WAIT_MS = 100_000;

/** `text` was not posted after all: it comes back before what was typed since. */
function putBack(parts: readonly string[], text: string): void {
  const now = drafts.read(parts) ?? "";
  drafts.write(parts, now.trim() === "" ? text : `${text}\n\n${now}`);
  // Stored here before it is dropped there.
  drafts.flush();
}

/** Brings back an account's words whose window closed before the answer came. */
function bringBackSent(accountId: string): void {
  let next = Number.POSITIVE_INFINITY;
  for (const { rest, value } of sent.list([accountId])) {
    const parts = [accountId, ...rest];
    if (waiting.has(JSON.stringify(parts))) continue;
    const left = value.at + SENT_WAIT_MS - Date.now();
    if (left > 0) {
      // Another window may still be waiting for it.
      next = Math.min(next, left);
      continue;
    }
    putBack(parts, value.text);
    sent.write(parts, null);
  }
  if (Number.isFinite(next)) setTimeout(() => bringBackSent(accountId), next);
}

/** What a draft is posted on: a pull request, an issue or a Linear issue. */
export function draftPlace(
  accountId: string,
  kind: "pull" | "issue",
  repo: ForgeRepoRef,
  number: number,
): string[] {
  return [accountId, kind, repo.base_url, `${repo.owner}/${repo.repo}`, String(number)];
}

/** Every unsent comment and reply of an account in a repository, or on one pull request of it. */
export function commentDraftsIn(
  accountId: string | null,
  repo: ForgeRepoRef,
  number: number | null,
): { parts: string[]; thread: string; text: string }[] {
  const all = draftPlace(accountId ?? "", "pull", repo, number ?? 0);
  const at = number === null ? all.slice(0, -1) : all;
  return drafts.list(at).map(({ rest, value }) => ({
    parts: [...at, ...rest],
    thread: rest.at(-1) ?? "",
    text: value,
  }));
}
export const onCommentDrafts = drafts.subscribe;
export const dropCommentDraft = (parts: readonly string[]) => drafts.write(parts, null);

/** Drops an account's drafts: without the account nothing can post them. */
export function forgetAccountDrafts(
  accountId: string,
  /** Its forge, when no other account there is known on this device (`forgetReviews`). */
  only: Pick<ForgeRepoRef, "forge" | "base_url"> | null = null,
): void {
  for (const store of [drafts, sent]) {
    for (const { rest } of store.list([accountId])) store.write([accountId, ...rest], null);
  }
  forgetKeptText(accountId);
  forgetReviews(accountId, only);
}

// What this window could not store yet would else come back for that account.
onAccountRemovedElsewhere((accountId) => forgetAccountDrafts(accountId));

/**
 * The drafts at one place: the comment itself, and one per review thread.
 * `place` must keep its parts between renders, not its identity.
 */
export function useCommentDrafts(place: readonly string[]) {
  const [, changed] = useReducer((count: number) => count + 1, 0);
  useEffect(() => drafts.subscribe(changed), []);
  const accountId = place[0] ?? "";
  useEffect(() => bringBackSent(accountId), [accountId]);
  const key = JSON.stringify(place);
  return useMemo(() => {
    const parts = JSON.parse(key) as string[];
    const read = (reviewThread = "") => drafts.read([...parts, reviewThread]) ?? "";
    const write = (text: string, reviewThread = "") =>
      drafts.write([...parts, reviewThread], text === "" ? null : text);
    return {
      read,
      write,
      /**
       * Takes `text` out of the box to post it, and answers how it went:
       * unless it was posted, it comes back before what was typed since. The
       * box is emptied now, not when it is posted: by then nobody can tell its
       * words from a new comment's.
       */
      send: (text: string, reviewThread = ""): ((posted: boolean) => void) => {
        const at = [...parts, reviewThread];
        const own = JSON.stringify(at);
        waiting.add(own);
        const mine: Sent = { text, at: Date.now() };
        sent.write(at, mine);
        // Written now: closing the app may be the next thing that happens.
        sent.flush();
        write("", reviewThread);
        return (posted) => {
          waiting.delete(own);
          const now = sent.read(at);
          // Taken away meanwhile: the account was removed, or another window
          // already brought the words back.
          if (now === null) return;
          if (!posted) putBack(at, text);
          // Another window's words on their way are not these.
          if (now.text === mine.text && now.at === mine.at) sent.write(at, null);
        };
      },
    };
  }, [key]);
}
