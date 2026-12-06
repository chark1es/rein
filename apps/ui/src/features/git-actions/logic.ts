import type { ForgePrSummary, ForgeRepoRef, GitPushTarget, GitThreadStatus } from "@/gen";

/**
 * What the git button does, decided from the workspace's live state.
 *
 * Modelled on T3 Code's `resolveQuickAction`: one click runs the whole chain
 * the branch needs (commit, push, open a pull request), and a menu beside it
 * keeps each step on its own. Everything here is pure, so the choice for each
 * repository state is a table test, not a guess in a component.
 */

/** One step of a chain, in the order a chain runs them. */
export type GitStep = "commit" | "push" | "pr";

/** A chain the button can run. */
export type GitChainAction =
  | "commit"
  | "commit_push"
  | "commit_push_pr"
  | "push"
  | "push_pr"
  | "pr";

/** The steps each chain runs, in order. */
export const CHAIN_STEPS: Record<GitChainAction, readonly GitStep[]> = {
  commit: ["commit"],
  commit_push: ["commit", "push"],
  commit_push_pr: ["commit", "push", "pr"],
  push: ["push"],
  push_pr: ["push", "pr"],
  pr: ["pr"],
};

/** What rein knows about the workspace's forge. */
export type ForgeContext =
  /** Still asking the daemon. */
  | { kind: "loading" }
  /**
   * No supported forge remote where the branch pushes. `pushRemote` names the
   * push remote when the workspace has forge remotes, just not that one.
   */
  | { kind: "none"; pushRemote?: string }
  /** A forge remote, but no signed-in account can open a pull request on it. */
  | { kind: "no_account"; repo: ForgeRepoRef }
  /** The lookup failed; its message is shown where a PR action would be. */
  | { kind: "error"; repo: ForgeRepoRef | null; message: string }
  /** Ready: `openPr` is the open pull request for this branch, when one exists. */
  | { kind: "ready"; repo: ForgeRepoRef; openPr: ForgePrSummary | null };

/** Words for the button, as keys under `dialogs:gitButton.action`. */
export type QuickLabel =
  | "commit"
  | "commitPush"
  | "commitPushPr"
  | "push"
  | "pushPr"
  | "createPr"
  | "viewPr";

/** Why the button has nothing to run, as keys under `dialogs:gitButton.hint`. */
export type QuickHint =
  | "loading"
  | "unavailable"
  | "detached"
  | "operation"
  | "diverged"
  | "behind"
  | "noRemote"
  | "ambiguousRemote"
  | "forgeLoading"
  | "noCommits"
  | "upToDate";

/** The button's one action. */
export type QuickAction =
  | { kind: "run"; action: GitChainAction; label: QuickLabel }
  | { kind: "view_pr"; url: string; label: "viewPr" }
  | { kind: "hint"; label: QuickLabel; hint: QuickHint };

/** The label each chain is shown with. */
export const CHAIN_LABEL: Record<GitChainAction, QuickLabel> = {
  commit: "commit",
  commit_push: "commitPush",
  commit_push_pr: "commitPushPr",
  push: "push",
  push_pr: "pushPr",
  pr: "createPr",
};

function run(action: GitChainAction): QuickAction {
  return { kind: "run", action, label: CHAIN_LABEL[action] };
}

/** Nothing to run: the button names an action and says why it is off. */
function hint(label: QuickLabel, reason: QuickHint): QuickAction {
  return { kind: "hint", label, hint: reason };
}

/** The label key of the open pull request's action. */
const VIEW_PR = "viewPr" as const;

function viewPullRequest(url: string): QuickAction {
  return { kind: "view_pr", url, label: VIEW_PR };
}

/** Whether the workspace has anything to commit. */
export function hasChanges(status: GitThreadStatus): boolean {
  return status.staged.count > 0 || status.unstaged.count > 0 || status.untracked.count > 0;
}

/**
 * Where a push goes, as the daemon resolved it for this status. The button
 * decides only from this record: never the tracking upstream, never a
 * separately detected remote. `null` when there is nowhere to push (or the
 * daemon predates the record).
 */
export function pushTarget(status: GitThreadStatus): GitPushTarget | null {
  return status.push_target ?? null;
}

/**
 * Where a pull request from this branch opens, as the daemon resolved it:
 * the main project and its default branch when the push repository is a
 * fork of it (`push_target.pr_base`), else the push repository and the push
 * remote's default branch. `headOwner` is the fork's owner when the request
 * comes from another repository (its head is `owner:branch`), else `null`.
 */
export type PullRequestBase = {
  repo: ForgeRepoRef | null;
  branch: string | null;
  headOwner: string | null;
  /** Commits the base branch lacks, when known. */
  aheadOfDefault: number | null;
};

export function pullRequestBase(target: GitPushTarget): PullRequestBase {
  const base = target.pr_base ?? null;
  if (base) {
    return {
      repo: base.repo,
      branch: base.default_branch,
      headOwner: target.repo?.owner ?? null,
      // Without a local copy of the main project's branch, the fork's own
      // default branch is the closest count rein has.
      aheadOfDefault:
        typeof base.ahead_of_default === "number"
          ? base.ahead_of_default
          : (target.ahead_of_default ?? null),
    };
  }
  return {
    repo: target.repo ?? null,
    branch: target.default_branch,
    headOwner: null,
    aheadOfDefault: target.ahead_of_default ?? null,
  };
}

/**
 * The main project's `owner/repo` when a pull request from this branch opens
 * there rather than on the repository it is pushed to; the button, menu and
 * dialog name it ("Create PR into acme/parent"). `null` otherwise.
 */
export function forkBaseName(status: GitThreadStatus | null): string | null {
  const base = status?.push_target?.pr_base ?? null;
  return base ? `${base.repo.owner}/${base.repo.repo}` : null;
}

/**
 * Whether the checked-out branch is the push remote's default branch: in a
 * fork, the fork's own default branch, which is what a push would update.
 */
export function onDefaultBranch(status: GitThreadStatus): boolean {
  const target = pushTarget(status);
  return target !== null && target.default_branch === target.branch;
}

/**
 * Why there is nowhere to push: no remote at all, or several and none of them
 * chosen (no `origin`, no `branch.<name>.remote`), which a person fixes by
 * setting the branch's upstream rather than by adding a remote.
 */
function noRemoteReason(status: GitThreadStatus): "noRemote" | "ambiguousRemote" {
  return (status.remote_count ?? 0) > 1 ? "ambiguousRemote" : "noRemote";
}

/** The open pull request for this branch, when the forge reported one. */
export function openPullRequest(forge: ForgeContext): ForgePrSummary | null {
  return forge.kind === "ready" ? forge.openPr : null;
}

/**
 * Whether a chain may end by opening a pull request: a forge with an account,
 * no request already open for the branch, and a branch that is not the base.
 */
export function canOpenPullRequest(status: GitThreadStatus, forge: ForgeContext): boolean {
  return forge.kind === "ready" && forge.openPr === null && !onDefaultBranch(status);
}

/**
 * Commits a pull request from this branch would carry: those its base branch
 * lacks (the main project's for a fork, else the push remote's default),
 * else (no default known) those its own remote branch lacks, else unknown.
 */
function commitsForPullRequest(target: GitPushTarget): number | null {
  const ahead = pullRequestBase(target).aheadOfDefault;
  if (typeof ahead === "number") return ahead;
  return target.remote_branch_exists ? target.ahead : null;
}

/** The one action the button offers for this state. */
export function resolveQuickAction(
  status: GitThreadStatus | null,
  forge: ForgeContext,
  statusError: string | null = null,
): QuickAction {
  if (!status) {
    return hint("commit", statusError ? "unavailable" : "loading");
  }
  // A rebase or cherry-pick also detaches HEAD; the operation is the reason.
  if (status.operation !== null) return hint("commit", "operation");
  if (status.branch === null) return hint("commit", "detached");

  const target = pushTarget(status);
  const prPossible = target !== null && canOpenPullRequest(status, forge);
  const openPr = openPullRequest(forge);
  // A chain that could end in a pull request waits for the forge's answer
  // rather than offering a shorter chain that silently skips the request.
  const forgePending =
    target !== null && forge.kind === "loading" && !onDefaultBranch(status) && target.behind === 0;

  if (hasChanges(status)) {
    // Behind the remote branch the push lands on, a push would be rejected;
    // commit only and let the menu say why push is off.
    if (target === null || target.behind > 0) return run("commit");
    if (forgePending) return hint("commitPushPr", "forgeLoading");
    return run(prPossible ? "commit_push_pr" : "commit_push");
  }

  if (target === null) return hint("push", noRemoteReason(status));
  if (target.ahead > 0 && target.behind > 0) return hint("push", "diverged");
  if (target.behind > 0) return hint("push", "behind");

  // A pull request needs commits the default branch lacks; a push of commits
  // the base already has (a branch reset to main) is only a push.
  const commits = commitsForPullRequest(target);
  const prWorthIt = prPossible && (commits ?? 1) > 0;

  if (!target.remote_branch_exists) {
    if (commits === 0) {
      if (openPr) return viewPullRequest(openPr.web_url);
      return hint("push", "noCommits");
    }
    if (forgePending) return hint("pushPr", "forgeLoading");
    return run(prWorthIt ? "push_pr" : "push");
  }

  if (target.ahead > 0) {
    if (forgePending && (commits ?? 1) > 0) return hint("pushPr", "forgeLoading");
    return run(prWorthIt ? "push_pr" : "push");
  }
  if (openPr) return viewPullRequest(openPr.web_url);
  if (forgePending && (commits ?? 0) > 0) return hint("createPr", "forgeLoading");
  if (prPossible && (commits ?? 0) > 0) return run("pr");
  return hint("commit", "upToDate");
}

/** One row of the button's menu. */
export type GitMenuItem =
  | { id: "commit"; disabledReason: MenuReason | null }
  | { id: "push"; disabledReason: MenuReason | null }
  | { id: "pr"; action: GitChainAction; disabledReason: MenuReason | null }
  | { id: "view_pr"; url: string; disabledReason: null };

/** Why a menu row is off, as keys under `dialogs:gitButton.reason`. */
export type MenuReason =
  | "busy"
  | "loading"
  | "detached"
  | "operation"
  | "clean"
  | "behind"
  | "noRemote"
  | "ambiguousRemote"
  | "nothingToPush"
  | "noForge"
  | "forgeElsewhere"
  | "noAccount"
  | "forgeError"
  | "forgeLoading"
  | "onDefault"
  | "noCommits";

/** The menu: each step on its own, with the reason a step is off. */
export function buildMenuItems(
  status: GitThreadStatus | null,
  forge: ForgeContext,
  busy: boolean,
): GitMenuItem[] {
  const common = (): MenuReason | null => {
    if (busy) return "busy";
    if (!status) return "loading";
    if (status.operation !== null) return "operation";
    if (status.branch === null) return "detached";
    return null;
  };

  const commitReason = common() ?? (status && !hasChanges(status) ? "clean" : null);

  const target = status ? pushTarget(status) : null;
  const pushReason = (() => {
    const blocked = common();
    if (blocked || !status) return blocked ?? "loading";
    if (target === null) return noRemoteReason(status);
    if (target.behind > 0) return "behind";
    if (target.remote_branch_exists && target.ahead === 0) return "nothingToPush";
    if (!target.remote_branch_exists && commitsForPullRequest(target) === 0) {
      return "nothingToPush";
    }
    return null;
  })();

  const openPr = openPullRequest(forge);
  const items: GitMenuItem[] = [
    { id: "commit", disabledReason: commitReason },
    { id: "push", disabledReason: pushReason },
  ];
  if (openPr) {
    items.push({ id: "view_pr", url: openPr.web_url, disabledReason: null });
    return items;
  }

  const prReason = (() => {
    const blocked = common();
    if (blocked || !status) return blocked ?? "loading";
    if (target === null) return noRemoteReason(status);
    if (forge.kind === "loading") return "forgeLoading";
    if (forge.kind === "none") return forge.pushRemote ? "forgeElsewhere" : "noForge";
    if (forge.kind === "no_account") return "noAccount";
    if (forge.kind === "error") return "forgeError";
    if (onDefaultBranch(status)) return "onDefault";
    if (target.behind > 0) return "behind";
    if ((commitsForPullRequest(target) ?? 1) === 0) return "noCommits";
    return null;
  })();
  // Creating a request pushes first when the remote lacks the branch's
  // commits; the daemon checks again, so a stale count only adds a no-op push.
  const needsPush =
    target !== null && (!target.remote_branch_exists || target.ahead > 0) && pushReason === null;
  items.push({ id: "pr", action: needsPush ? "push_pr" : "pr", disabledReason: prReason });
  return items;
}

/**
 * Whether running `action` would push to the push remote's default branch,
 * which asks for a confirmation first, as T3 Code does.
 */
export function pushesToDefaultBranch(
  status: GitThreadStatus | null,
  action: GitChainAction,
): boolean {
  return status !== null && onDefaultBranch(status) && CHAIN_STEPS[action].includes("push");
}

/**
 * A status read that failed because the workspace is not a git repository at
 * all. There is nothing to commit or push there, so the header shows no git
 * button instead of a greyed one.
 */
export function isNotARepository(error: string | null): boolean {
  return error !== null && /not inside a git working tree|not a git repository/i.test(error);
}
