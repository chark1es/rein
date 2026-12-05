import type {
  ForgePullRequest,
  ForgeRepoRef,
  GitCommitResult,
  GitPushResult,
  GitThreadStatus,
} from "@/gen";

import { CHAIN_STEPS, type GitChainAction, type GitStep } from "./logic";

/**
 * Runs one git chain end to end: commit with a generated message, push with
 * an upstream, open a pull request with a generated title and body.
 *
 * The daemon owns every step; this only orders them, says which one is
 * running, and stops at the first failure. Steps that finished stay finished
 * (a commit is not undone because the push after it failed), and the outcome
 * names them, so nothing is left half-done without saying so.
 */

/** What the button shows while a chain runs. */
export type ChainPhase =
  | "generating_message"
  | "committing"
  | "pushing"
  | "generating_pr"
  | "opening_pr";

/** The daemon calls a chain makes. */
export type ChainDeps = {
  generateCommitMessage(threadId: string, includeUnstaged: boolean): Promise<string>;
  commit(threadId: string, message: string, includeUnstaged: boolean): Promise<GitCommitResult>;
  push(threadId: string, setUpstream: boolean): Promise<GitPushResult>;
  generatePullRequest(
    threadId: string,
    base: string | null,
  ): Promise<{ title: string; body: string }>;
  openPr(
    threadId: string,
    repo: ForgeRepoRef | null,
    title: string,
    body: string,
    base: string,
  ): Promise<ForgePullRequest>;
};

export type ChainInput = {
  threadId: string;
  action: GitChainAction;
  /** Status the chain was chosen from; its default branch is the PR base. */
  status: GitThreadStatus;
  /** The forge repository the button found, or `null` to let the daemon detect it. */
  repo: ForgeRepoRef | null;
  /** A message the person wrote; generated when absent. */
  message?: string;
  /** Stage tracked changes and new files first. The button always does. */
  includeUnstaged?: boolean;
};

/** Steps that finished before the chain ended. */
export type ChainDone = {
  commit?: GitCommitResult;
  push?: GitPushResult;
  pr?: ForgePullRequest;
};

export type ChainOutcome =
  /** Every step finished. */
  | { kind: "done"; done: ChainDone }
  /** `step` failed with `error`; `done` lists what finished before it. */
  | { kind: "failed"; step: GitStep; error: string; done: ChainDone }
  /** Generation is off or wrote nothing: the person writes the commit message. */
  | { kind: "needs_message"; done: ChainDone }
  /**
   * The pull request needs words or a base the chain could not supply:
   * generation is off, or the repository has no default branch.
   */
  | { kind: "needs_pr_details"; done: ChainDone; status: GitThreadStatus };

/**
 * Stands in for an error that carried no text of its own; the UI words it in
 * the active language.
 */
export const NO_MESSAGE = "\u0000git.failed";

export function describeError(cause: unknown): string {
  if (cause instanceof Error) return cause.message || NO_MESSAGE;
  if (typeof cause === "string") return cause || NO_MESSAGE;
  if (typeof cause === "object" && cause !== null && "message" in cause) {
    const message = String((cause as { message: unknown }).message);
    return message || NO_MESSAGE;
  }
  return NO_MESSAGE;
}

export async function runGitChain(
  deps: ChainDeps,
  input: ChainInput,
  onPhase: (phase: ChainPhase) => void = () => {},
): Promise<ChainOutcome> {
  const steps = CHAIN_STEPS[input.action];
  const includeUnstaged = input.includeUnstaged ?? true;
  const done: ChainDone = {};
  let status = input.status;

  if (steps.includes("commit")) {
    let message = input.message?.trim() ?? "";
    if (!message) {
      onPhase("generating_message");
      try {
        message = (await deps.generateCommitMessage(input.threadId, includeUnstaged)).trim();
      } catch (cause) {
        return { kind: "failed", step: "commit", error: describeError(cause), done };
      }
      if (!message) return { kind: "needs_message", done };
    }
    onPhase("committing");
    try {
      done.commit = await deps.commit(input.threadId, message, includeUnstaged);
      status = done.commit.status;
    } catch (cause) {
      return { kind: "failed", step: "commit", error: describeError(cause), done };
    }
  }

  if (steps.includes("push")) {
    onPhase("pushing");
    try {
      done.push = await deps.push(input.threadId, true);
      status = done.push.status;
    } catch (cause) {
      return { kind: "failed", step: "push", error: describeError(cause), done };
    }
  }

  if (steps.includes("pr")) {
    const base = status.default_branch ?? input.status.default_branch;
    // Without a default branch the target is the person's call, not a guess
    // at `main`: hand over to the pull request dialog.
    if (!base) return { kind: "needs_pr_details", done, status };
    onPhase("generating_pr");
    let text: { title: string; body: string };
    try {
      text = await deps.generatePullRequest(input.threadId, base);
    } catch (cause) {
      return { kind: "failed", step: "pr", error: describeError(cause), done };
    }
    if (!text.title.trim()) return { kind: "needs_pr_details", done, status };
    onPhase("opening_pr");
    try {
      done.pr = await deps.openPr(input.threadId, input.repo, text.title.trim(), text.body, base);
    } catch (cause) {
      return { kind: "failed", step: "pr", error: describeError(cause), done };
    }
  }

  return { kind: "done", done };
}
