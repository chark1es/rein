import { useEffect, useMemo, useReducer } from "react";
import type { ForgeRepoRef } from "@/gen";
import { createSideDrafts } from "@/lib/sideDrafts";

/**
 * Comments and replies on pull requests and issues that were not posted yet.
 *
 * They outlive the page, so looking at something else loses nothing. Each is
 * keyed by the account it would be posted with and what it would be posted on.
 */
const drafts = createSideDrafts<string>("rein.forge-comment.v1.", (value) =>
  typeof value === "string" && value !== "" ? value : null,
);

/** What a draft is posted on: a pull request, an issue or a Linear issue. */
export function draftPlace(
  accountId: string,
  kind: "pull" | "issue",
  repo: ForgeRepoRef,
  number: number,
): string[] {
  return [accountId, kind, repo.base_url, `${repo.owner}/${repo.repo}`, String(number)];
}

/** Drops an account's drafts: without the account nothing can post them. */
export function forgetAccountDrafts(accountId: string): void {
  for (const { rest } of drafts.list([accountId])) drafts.write([accountId, ...rest], null);
}

/**
 * The drafts at one place: the comment itself, and one per review thread.
 * `place` must keep its parts between renders, not its identity.
 */
export function useCommentDrafts(place: readonly string[]) {
  const [, changed] = useReducer((count: number) => count + 1, 0);
  useEffect(() => drafts.subscribe(changed), []);
  const key = JSON.stringify(place);
  return useMemo(() => {
    const parts = JSON.parse(key) as string[];
    return {
      read: (reviewThread = "") => drafts.read([...parts, reviewThread]) ?? "",
      write: (text: string, reviewThread = "") =>
        drafts.write([...parts, reviewThread], text === "" ? null : text),
    };
  }, [key]);
}
