import { sameCommit } from "@/features/forge/reads";
import { WriteUnconfirmedError } from "@/features/forge/writeOnce";
import type {
  ForgePrSummary,
  ForgePullRequest,
  ForgeRepoRef,
  GitCommitResult,
  GitPushResult,
  GitTarget,
  GitThreadStatus,
} from "@/gen";
import { neverDispatched } from "@/lib/client/client";
import { clientSource, ReinRequestError } from "@/lib/client/errors";

import {
  CHAIN_STEPS,
  type ForgeContext,
  type GitChainAction,
  type GitStep,
  lacksDestination,
  pullRequestBase,
} from "./logic";

/**
 * Runs one git chain end to end: commit with a generated message, push with
 * an upstream, open a pull request with a generated title and body.
 *
 * The daemon owns every step; this only orders them, says which one is
 * running, and stops at the first failure. Steps that finished stay finished
 * (a commit is not undone because the push after it failed), and the outcome
 * names them, so nothing is left half-done without saying so.
 *
 * Every write carries the chain's pinned target: the branch, its latest commit
 * and the push remote the chain was decided from; once the chain has committed,
 * the commit it made. The daemon refuses a write once the workspace no longer
 * matches (a branch switched while the message was being written, someone
 * else's commit, an upstream moved to another remote), so a chain decided for `feature`
 * never commits or pushes `main`, and its pull request opens on the
 * repository it pushed to, or, from a fork, on the main project the forge
 * confirmed when it was decided.
 */

/** What the button shows while a chain runs. */
export type ChainPhase =
  | "generating_message"
  | "committing"
  | "pushing"
  | "checking_pr"
  | "generating_pr"
  | "opening_pr";

/** The daemon calls a chain makes. */
export type ChainDeps = {
  /** With `fallback`, a plain message from the change when no model can write one. */
  generateCommitMessage(
    threadId: string,
    includeUnstaged: boolean,
    expect: GitTarget,
    paths?: string[],
    whole?: string[],
  ): Promise<{ message: string; fallback: boolean }>;
  commit(
    threadId: string,
    message: string,
    includeUnstaged: boolean,
    expect: GitTarget,
    /** The files to commit; absent commits them all. */
    paths?: string[],
    whole?: string[],
  ): Promise<GitCommitResult>;
  push(threadId: string, setUpstream: boolean, expect: GitTarget): Promise<GitPushResult>;
  /** `baseRemote` is the remote whose copy of `base` is compared (a fork's main project). */
  generatePullRequest(
    threadId: string,
    base: string,
    baseRemote: string | null,
    expect: GitTarget,
  ): Promise<{ title: string; body: string; fallback?: boolean }>;
  /**
   * The pull request already open on `repo` for `branch`, asked right before
   * creating one; `headOwner` is the fork's owner for a request from a fork.
   */
  findOpenPr(
    repo: ForgeRepoRef,
    branch: string,
    headOwner: string | null,
    base?: string,
  ): Promise<ForgePrSummary | null>;
  openPr(
    threadId: string,
    repo: ForgeRepoRef,
    title: string,
    body: string,
    base: string,
    expect: GitTarget,
  ): Promise<ForgePullRequest>;
};

export type ChainInput = {
  threadId: string;
  action: GitChainAction;
  /**
   * Status the chain was chosen from. Its push target is the chain's only
   * source for where it pushes, the pull request's repository and base, and
   * the pin on every write.
   */
  status: GitThreadStatus;
  /**
   * The forge's answer the chain was chosen with: a fork's confirmed main
   * project, if any, is where the request opens. Absent: the push
   * repository, as for any branch.
   */
  forge?: ForgeContext;
  /** A message the person wrote; generated when absent. */
  message?: string;
  /** Stage tracked changes and new files first. The button always does. */
  includeUnstaged?: boolean;
  /** The files the person chose for `message`; absent commits them all. */
  paths?: string[];
  /** Chosen files the panel said would be taken whole. */
  whole?: string[];
};

/** Steps that finished before the chain ended. */
export type ChainDone = {
  commit?: GitCommitResult;
  push?: GitPushResult;
  pr?: ForgePullRequest;
  /** The request was already open, so none was created. */
  existingPr?: ForgePrSummary;
  /** Which texts were written from the change because no model could. */
  plainText?: { message?: boolean; pr?: boolean };
};

export type ChainOutcome =
  /** Every step finished. */
  | { kind: "done"; done: ChainDone }
  /** `step` failed with `error`; `done` lists what finished before it. */
  | {
      kind: "failed";
      step: GitStep;
      error: string;
      done: ChainDone;
      /** The pin the daemon refused the step for; absent for any other failure. */
      refused?: GitTarget;
      uncertain?: boolean;
    }
  /** No commit message came back (an older daemon with generation off). */
  | { kind: "needs_message"; done: ChainDone }
  /**
   * The pull request needs words, a repository or a base the chain could
   * not supply: the push remote names no forge repository or no default
   * branch, or an older daemon wrote no text. `status` is the chain's own,
   * at the commit the chain made, so the dialog keeps its pin.
   */
  | { kind: "needs_pr_details"; done: ChainDone; status: GitThreadStatus };

/**
 * Stands in for an error that carried no text of its own; the UI words it in
 * the active language.
 */
export const NO_MESSAGE = "\u0000git.failed";

/** A write left and no answer says what became of it. One that never left changed nothing. */
export function unconfirmedWrite(cause: unknown): boolean {
  if (cause instanceof WriteUnconfirmedError) return true;
  if (!(cause instanceof ReinRequestError) || neverDispatched(cause)) return false;
  if (cause.proto.code === "unsupported") return false;
  return cause.proto.code === "delivery_unclear" || clientSource(cause.proto) !== null;
}

/** The same of a push, which can also have reached the remote without the daemon knowing. */
export function unconfirmedPush(cause: unknown): boolean {
  if (neverDispatched(cause)) return false;
  if (unconfirmedWrite(cause)) return true;
  // Older daemons described an interrupted push only in the message.
  return /may have landed|may or may not have reached|timed out|connection (?:lost|closed)/i.test(
    describeError(cause),
  );
}

export function describeError(cause: unknown): string {
  if (cause instanceof Error) return cause.message || NO_MESSAGE;
  if (typeof cause === "string") return cause || NO_MESSAGE;
  if (typeof cause === "object" && cause !== null && "message" in cause) {
    const message = String((cause as { message: unknown }).message);
    return message || NO_MESSAGE;
  }
  return NO_MESSAGE;
}

/** Whether the daemon refused because the workspace is not as it was. */
export function isConflict(cause: unknown): boolean {
  return cause instanceof ReinRequestError && cause.proto.code === "conflict";
}

/**
 * The pin for a chain, from the status it was chosen from: the branch, its
 * latest commit, and, only when the chain pushes, the push remote and its push
 * URL. A commit-only chain is not refused over a remote it never uses. An older
 * daemon names no commit, and then neither does the pin; "" is a branch with no
 * commit yet, which is something to hold on to like any other.
 *
 * Null when there is nothing to pin: no branch, or a push whose place the daemon
 * could not decide. It would refuse or choose by itself, so nothing is sent.
 */
export function chainTarget(status: GitThreadStatus, action: GitChainAction): GitTarget | null {
  if (status.index_lock) return null;
  const pushes = CHAIN_STEPS[action].some((step) => step !== "commit");
  if (pushes && lacksDestination(status)) return null;
  return generationTarget(status, pushes);
}

/** Even when a write is unavailable, Generate must still name the branch on screen. */
export function generationTarget(
  status: GitThreadStatus | null,
  pushes: boolean,
): GitTarget | null {
  if (!status || status.branch === null) return null;
  const target = status.push_target ?? null;
  return {
    ...(status.head_commit === undefined ? {} : { head_commit: status.head_commit }),
    branch: status.branch,
    push_remote: pushes ? (target?.remote ?? null) : null,
    push_url: pushes ? (target?.url ?? null) : null,
  };
}

/**
 * The pin for a pull: that of a push, and the address it fetches from where that is
 * another one. Null where {@link chainTarget} is.
 */
export function pullTarget(status: GitThreadStatus): GitTarget | null {
  const target = chainTarget(status, "push");
  const from = status.push_target?.fetch_url;
  return target && from !== undefined ? { ...target, fetch_url: from } : target;
}

/**
 * The pin once `made` has landed: what comes next is about that commit, not
 * about whatever is the latest by then (a hook can add another one). A commit
 * whose id could not be read matches nothing, so the next step is refused.
 */
export function pinAfterCommit(target: GitTarget, made: GitCommitResult): GitTarget {
  return target.head_commit === undefined ? target : { ...target, head_commit: made.commit };
}

/** `status` at the commit `target` names: what a dialog that goes on from there decides from. */
export function atPin(status: GitThreadStatus, target: GitTarget): GitThreadStatus {
  return target.head_commit === undefined ? status : { ...status, head_commit: target.head_commit };
}

/**
 * The pin for the pull request step: the chain's pin plus the repository the
 * request opens on (the main project for a fork, else the push repository),
 * so a changed upstream refuses the open instead of moving it.
 */
export function pullRequestPin(target: GitTarget, repo: ForgeRepoRef): GitTarget {
  return { ...target, base_repo: repo };
}

export async function runGitChain(
  deps: ChainDeps,
  input: ChainInput,
  onPhase: (phase: ChainPhase) => void = () => {},
): Promise<ChainOutcome> {
  const steps = CHAIN_STEPS[input.action];
  const includeUnstaged = input.includeUnstaged ?? true;
  const done: ChainDone = {};
  let target = chainTarget(input.status, input.action);
  const pushTarget = input.status.push_target ?? null;
  if (!target) {
    // resolveQuickAction never offers a chain on a detached HEAD; a stale
    // caller still gets the reason instead of a write against no branch.
    return { kind: "failed", step: steps[0] ?? "commit", error: NO_MESSAGE, done };
  }
  const failed = (step: GitStep, cause: unknown, pin?: GitTarget): ChainOutcome => ({
    kind: "failed",
    step,
    error: describeError(cause),
    done,
    ...(pin && isConflict(cause) ? { refused: pin } : {}),
    ...(pin && (step === "commit" ? unconfirmedWrite : unconfirmedPush)(cause)
      ? { uncertain: true }
      : {}),
  });

  if (steps.includes("commit")) {
    // Describe and commit the same selection, including any whole-file warning.
    const files: [paths?: string[], whole?: string[]] = input.paths
      ? [input.paths, input.whole ?? []]
      : [];
    let message = input.message?.trim() ?? "";
    if (!message) {
      onPhase("generating_message");
      try {
        const written = await deps.generateCommitMessage(
          input.threadId,
          includeUnstaged,
          target,
          ...files,
        );
        message = written.message.trim();
        if (written.fallback) done.plainText = { ...done.plainText, message: true };
      } catch (cause) {
        return failed("commit", cause);
      }
      if (!message) return { kind: "needs_message", done };
    }
    onPhase("committing");
    try {
      done.commit = await deps.commit(input.threadId, message, includeUnstaged, target, ...files);
    } catch (cause) {
      return failed("commit", cause, target);
    }
    target = pinAfterCommit(target, done.commit);
  }

  if (steps.includes("push")) {
    onPhase("pushing");
    try {
      done.push = await deps.push(input.threadId, true, target);
    } catch (cause) {
      return failed("push", cause, target);
    }
  }

  if (steps.includes("pr")) {
    // The main project for a fork (head `owner:branch`), else the push
    // repository and its remote's default branch.
    const prBase = pushTarget
      ? pullRequestBase(pushTarget, input.forge ?? { kind: "loading" })
      : null;
    const repo = prBase?.repo ?? null;
    const base = prBase?.branch ?? null;
    const headOwner = prBase?.headOwner ?? null;
    // Without a repository or base branch the request's target is the
    // person's call, not a guess: hand over to the dialog, which keeps this
    // chain's pin.
    const status = atPin(input.status, target);
    if (!repo || !base) return { kind: "needs_pr_details", done, status };
    onPhase("generating_pr");
    let text: { title: string; body: string; fallback?: boolean };
    try {
      text = await deps.generatePullRequest(input.threadId, base, prBase?.remote ?? null, target);
    } catch (cause) {
      return failed("pr", cause);
    }
    if (!text.title.trim()) return { kind: "needs_pr_details", done, status };
    if (text.fallback) done.plainText = { ...done.plainText, pr: true };
    // Generating the text takes a while; a request opened meanwhile (in a
    // browser, by an agent) is viewed, not opened twice, whatever it merges into.
    // Asked right before the open, and again if the open fails, since a forge
    // refuses a second request for the same branch; then only one into the same
    // base can be what was asked for.
    onPhase("checking_pr");
    try {
      const existing = await deps.findOpenPr(repo, target.branch, headOwner);
      if (existing) {
        done.existingPr = existing;
        return { kind: "done", done };
      }
    } catch (cause) {
      return failed("pr", cause);
    }
    onPhase("opening_pr");
    try {
      done.pr = await deps.openPr(
        input.threadId,
        repo,
        text.title.trim(),
        text.body,
        base,
        pullRequestPin(target, repo),
      );
    } catch (cause) {
      const existing = await deps
        .findOpenPr(repo, target.branch, headOwner, base)
        .catch(() => null);
      // One of another commit is not what this was about: the failure is said.
      const seen = target.head_commit;
      const isOther = existing?.head_sha && seen && !sameCommit(existing.head_sha, seen);
      if (existing && !isOther) {
        done.existingPr = existing;
        return { kind: "done", done };
      }
      return failed("pr", cause, pullRequestPin(target, repo));
    }
  }

  return { kind: "done", done };
}
