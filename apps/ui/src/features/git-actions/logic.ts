import type { ForgePrSummary, ForgeRepoRef, GitThreadStatus } from "@/gen";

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

/** Whether the checked-out branch is the repository's default branch. */
export function onDefaultBranch(status: GitThreadStatus): boolean {
  return status.branch !== null && status.branch === status.default_branch;
}

/**
 * Whether a push has somewhere to go. A daemon older than `push_remote` sends
 * nothing (`undefined`), which is "unknown": the push itself still answers.
 */
function hasPushRemote(status: GitThreadStatus): boolean {
  return status.push_remote !== null;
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
 * Commits a pull request from this branch would carry. Falls back to `ahead`
 * when the daemon could not count against the default branch.
 */
function commitsForPullRequest(status: GitThreadStatus): number | null {
  if (typeof status.ahead_of_default === "number") return status.ahead_of_default;
  return status.upstream ? status.ahead : null;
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

  const pushable = hasPushRemote(status);
  const prPossible = pushable && canOpenPullRequest(status, forge);
  const openPr = openPullRequest(forge);
  // A chain that could end in a pull request waits for the forge's answer
  // rather than offering a shorter chain that silently skips the request.
  const forgePending =
    pushable && forge.kind === "loading" && !onDefaultBranch(status) && status.behind === 0;

  if (hasChanges(status)) {
    // A branch behind its upstream would have its push rejected; commit only
    // and let the menu say why push is off.
    if (status.behind > 0 || !pushable) return run("commit");
    if (forgePending) return hint("commitPushPr", "forgeLoading");
    return run(prPossible ? "commit_push_pr" : "commit_push");
  }

  if (status.ahead > 0 && status.behind > 0) {
    return hint("push", "diverged");
  }
  if (status.behind > 0) return hint("push", "behind");
  if (!pushable) return hint("push", noRemoteReason(status));

  // A pull request needs commits the default branch lacks; a push of commits
  // the base already has (a branch reset to main) is only a push.
  const commits = commitsForPullRequest(status);
  const prWorthIt = prPossible && (commits ?? 1) > 0;

  if (!status.upstream) {
    if (commits === 0) {
      if (openPr) return viewPullRequest(openPr.web_url);
      return hint("push", "noCommits");
    }
    if (forgePending) return hint("pushPr", "forgeLoading");
    return run(prWorthIt ? "push_pr" : "push");
  }

  if (status.ahead > 0) {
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

  const pushReason = (() => {
    const blocked = common();
    if (blocked || !status) return blocked ?? "loading";
    if (!hasPushRemote(status)) return noRemoteReason(status);
    if (status.behind > 0) return "behind";
    if (status.upstream && status.ahead === 0) return "nothingToPush";
    if (!status.upstream && commitsForPullRequest(status) === 0) return "nothingToPush";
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
    if (!hasPushRemote(status)) return noRemoteReason(status);
    if (forge.kind === "loading") return "forgeLoading";
    if (forge.kind === "none") return forge.pushRemote ? "forgeElsewhere" : "noForge";
    if (forge.kind === "no_account") return "noAccount";
    if (forge.kind === "error") return "forgeError";
    if (onDefaultBranch(status)) return "onDefault";
    if (status.behind > 0) return "behind";
    if ((commitsForPullRequest(status) ?? 1) === 0) return "noCommits";
    return null;
  })();
  // Creating a request pushes first when the remote lacks the branch's
  // commits; the daemon checks again, so a stale count only adds a no-op push.
  const needsPush =
    status !== null && (!status.upstream || status.ahead > 0) && pushReason === null;
  items.push({ id: "pr", action: needsPush ? "push_pr" : "pr", disabledReason: prReason });
  return items;
}

/**
 * Whether running `action` would push to the default branch, which asks for a
 * confirmation first, as T3 Code does.
 */
export function pushesToDefaultBranch(
  status: GitThreadStatus | null,
  action: GitChainAction,
): boolean {
  return status !== null && onDefaultBranch(status) && CHAIN_STEPS[action].includes("push");
}
