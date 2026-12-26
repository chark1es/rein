import type { ForgeKind, ForgeRepoRef } from "@/gen";

/** The pull request a new thread starts on, at the commit the person saw (ADR-266). */
export type PullRequestStart = {
  repo: ForgeRepoRef;
  /** Account on the computer where the draft was opened. */
  accountId?: string;
  number: number;
  headSha: string;
  title: string;
};

/** Whether two drafts are about the same pull request at the same commit. */
export function samePullStart(a?: PullRequestStart, b?: PullRequestStart): boolean {
  if (!a || !b) return a === b;
  return (
    a.accountId === b.accountId &&
    a.number === b.number &&
    a.headSha === b.headSha &&
    a.repo.forge === b.repo.forge &&
    a.repo.base_url === b.repo.base_url &&
    a.repo.owner === b.repo.owner &&
    a.repo.repo === b.repo.repo
  );
}

const text = (value: unknown): value is string => typeof value === "string" && value !== "";

/** A stored one, or undefined when it does not name a pull request. */
export function parsePullStart(value: unknown): PullRequestStart | undefined {
  const pull = value as Partial<PullRequestStart> | null | undefined;
  const repo = pull?.repo as Partial<ForgeRepoRef> | null | undefined;
  if (!pull || !repo) return undefined;
  if (!text(repo.forge) || !text(repo.base_url) || !text(repo.owner) || !text(repo.repo)) {
    return undefined;
  }
  if (!Number.isInteger(pull.number) || !text(pull.headSha)) return undefined;
  return {
    repo: {
      forge: repo.forge as ForgeKind,
      base_url: repo.base_url,
      owner: repo.owner,
      repo: repo.repo,
    },
    ...(text(pull.accountId) ? { accountId: pull.accountId } : {}),
    number: pull.number as number,
    headSha: pull.headSha,
    title: typeof pull.title === "string" ? pull.title : "",
  };
}
