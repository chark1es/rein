import type {
  ForgePrSummary,
  ForgeRepoInfo,
  ForgeRepoRef,
  GitPushTarget,
  GitTarget,
  GitThreadStatus,
} from "@/gen";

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
  /**
   * The lookup failed; its message is shown where a PR action would be.
   * `pushDefault` survives when only the request lookup failed after the
   * forge named the push repository's default branch.
   */
  | { kind: "error"; repo: ForgeRepoRef | null; message: string; pushDefault?: string | null }
  /**
   * Ready: `repo` is where a pull request opens and `openPr` the open request
   * for this branch there, when one exists. `base` is the main project the
   * forge confirmed the push repository was forked from (the request then
   * opens there, from the fork's branch); `pushDefault` is the push
   * repository's own default branch as the forge reports it. Both are absent
   * when the forge was not asked (no candidate remote) or confirmed nothing.
   */
  | {
      kind: "ready";
      repo: ForgeRepoRef;
      openPr: ForgePrSummary | null;
      base?: ConfirmedBase | null;
      pushDefault?: string | null;
    };

/**
 * A fork's main project, confirmed by the forge: the push repository's
 * parent, fetched by one of the status's `pr_candidates`.
 */
export type ConfirmedBase = {
  /** The parent repository; the request opens here. */
  repo: ForgeRepoRef;
  /** The parent's default branch on the forge: the request's base. */
  branch: string | null;
  /** The remote that fetches the parent, for the base-side comparison. */
  remote: string;
  /** The fork's owner: the request's head is `headOwner:branch`. */
  headOwner: string;
};

/** Words for the button, as keys under `dialogs:gitButton.action`. */
export type QuickLabel =
  | "commit"
  | "commitPush"
  | "commitPushPr"
  | "push"
  | "pushPr"
  | "createPr"
  | "viewPr"
  | "pull";

/** Why the button has nothing to run, as keys under `dialogs:gitButton.hint`. */
export type QuickHint =
  | "loading"
  | "unavailable"
  | "detached"
  | "operation"
  | "indexLocked"
  | "diverged"
  | "behind"
  | "noRemote"
  | "ambiguousRemote"
  | "unconfirmedRemote"
  | "forgeLoading"
  | "noCommits"
  | "upToDate"
  | "unread";

/** The button's one action. */
export type QuickAction =
  | { kind: "run"; action: GitChainAction; label: QuickLabel }
  | { kind: "view_pr"; url: string; label: "viewPr" }
  | { kind: "pull"; label: "pull" }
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

/** Fast-forward to the remote branch, in place of a push it would reject. */
const PULL: QuickAction = { kind: "pull", label: "pull" };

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
 * Where a pull request from this branch opens: the forge-confirmed main
 * project and its default branch for a fork (`forge.base`), else the push
 * repository and the push remote's default branch. `headOwner` is the
 * fork's owner when the request comes from another repository (its head is
 * `owner:branch`), else `null`; `remote` is the remote whose copy of the
 * base the branch is compared with (`null`: the push remote).
 */
export type PullRequestBase = {
  repo: ForgeRepoRef | null;
  branch: string | null;
  headOwner: string | null;
  remote: string | null;
  /** Commits the base branch lacks, when known. */
  aheadOfDefault: number | null;
};

/**
 * Commits `HEAD` has that the confirmed main project's default branch lacks,
 * read from the CURRENT status (a commit made since the forge answered
 * counts): the candidate remote that fetches the parent, when its local
 * default is the forge's default branch. Unknown (`null`) otherwise; the
 * fork's own count is never borrowed.
 */
function baseAhead(target: GitPushTarget, base: ConfirmedBase): number | null {
  const candidate = (target.pr_candidates ?? []).find((known) => sameRepo(known.repo, base.repo));
  if (!candidate || candidate.default_branch === null) return null;
  return candidate.default_branch === base.branch ? candidate.ahead_of_default : null;
}

/** The forge-confirmed main project, when the forge confirmed one. */
export function confirmedBase(forge: ForgeContext): ConfirmedBase | null {
  return forge.kind === "ready" ? (forge.base ?? null) : null;
}

export function pullRequestBase(target: GitPushTarget, forge: ForgeContext): PullRequestBase {
  const base = confirmedBase(forge);
  if (base) {
    return {
      repo: base.repo,
      branch: base.branch,
      headOwner: base.headOwner,
      remote: base.remote,
      aheadOfDefault: baseAhead(target, base),
    };
  }
  return {
    repo: target.repo ?? null,
    branch: target.default_branch,
    headOwner: null,
    remote: null,
    // With split fetch and push URLs, the push remote's refs are the fetch
    // repository's: no count against the push repository's default.
    aheadOfDefault: target.counts_unknown ? null : (target.ahead_of_default ?? null),
  };
}

/** Whether two references name the same repository (owner and name without case). */
export function sameRepo(a: ForgeRepoRef, b: ForgeRepoRef): boolean {
  return (
    a.forge === b.forge &&
    a.base_url.replace(/\/+$/, "").toLowerCase() === b.base_url.replace(/\/+$/, "").toLowerCase() &&
    a.owner.toLowerCase() === b.owner.toLowerCase() &&
    a.repo.toLowerCase() === b.repo.toLowerCase()
  );
}

/**
 * The main project a fork's pull request opens on, when the forge confirms
 * it: the push repository's parent (from `ForgeRepoInfo`) that one of the
 * status's candidate remotes fetches. Local configuration alone never makes a
 * base: an `upstream` may be unrelated, and a branch's remote may be a
 * collaborator's fork.
 */
export function confirmBase(target: GitPushTarget, info: ForgeRepoInfo): ConfirmedBase | null {
  const parent = info.parent;
  const push = target.repo;
  if (!parent || !push) return null;
  const candidate = (target.pr_candidates ?? []).find((known) => sameRepo(known.repo, parent.repo));
  if (!candidate) return null;
  // Counts are not kept here: they are read from each new status.
  return {
    repo: parent.repo,
    branch: parent.default_branch,
    remote: candidate.remote,
    headOwner: push.owner,
  };
}

/**
 * The main project's `owner/repo` when a pull request from this branch opens
 * there rather than on the repository it is pushed to; the button, menu and
 * dialog name it ("Create PR into acme/parent"). `null` otherwise.
 */
export function forkBaseName(forge: ForgeContext): string | null {
  const base = confirmedBase(forge);
  return base ? `${base.repo.owner}/${base.repo.repo}` : null;
}

/**
 * The push repository's own default branch: what the forge reports, when it
 * was asked, else the push remote's `HEAD`. With `pushurl` the remote's
 * `HEAD` is the fetch repository's default, which is not the fork's.
 */
export function pushDefaultBranch(target: GitPushTarget, forge: ForgeContext): string | null {
  const reported =
    forge.kind === "ready" || forge.kind === "error" ? (forge.pushDefault ?? null) : null;
  if (reported) return reported;
  return target.counts_unknown ? null : target.default_branch;
}

/**
 * Whether the push repository's default branch is not known: the push
 * remote fetches another repository (its `HEAD` is that one's), and the
 * forge has not said (still loading, failed, or never asked). A push from
 * any branch might then land on the default branch, so it asks first.
 */
export function pushDefaultUnknown(target: GitPushTarget, forge: ForgeContext): boolean {
  return (
    target.counts_unknown === true &&
    target.repo !== null &&
    pushDefaultBranch(target, forge) === null
  );
}

/**
 * Whether the checked-out branch is the push repository's default branch,
 * which a push would update directly.
 */
export function onDefaultBranch(
  status: GitThreadStatus,
  forge: ForgeContext = { kind: "loading" },
): boolean {
  const target = pushTarget(status);
  return target !== null && pushDefaultBranch(target, forge) === target.branch;
}

/**
 * Whether the default branch rules out a pull request: on the push
 * repository's default branch, unless a confirmed main project lacks some of
 * its commits (`alice:main` into `acme/parent:main` is a real request).
 */
function blockedOnDefault(status: GitThreadStatus, forge: ForgeContext): boolean {
  if (!onDefaultBranch(status, forge)) return false;
  const target = pushTarget(status);
  if (!target || !confirmedBase(forge)) return true;
  return !((pullRequestBase(target, forge).aheadOfDefault ?? 0) > 0);
}

/**
 * Why there is nowhere to push: no remote at all, several and none of them
 * chosen (no `origin`, no `branch.<name>.remote`), which a person fixes by
 * setting the branch's upstream rather than by adding a remote, or one whose
 * single address could not be confirmed, such as a remote with two push URLs.
 */
export function destinationGap(status: GitThreadStatus): "none" | "several" | "unconfirmed" {
  const count = status.remote_count;
  if (count == null) return namesDestination(status) ? "unconfirmed" : "none";
  return count === 0 ? "none" : count === 1 ? "unconfirmed" : "several";
}

function noRemoteReason(
  status: GitThreadStatus,
): "noRemote" | "ambiguousRemote" | "unconfirmedRemote" {
  const gap = destinationGap(status);
  if (gap === "several") return "ambiguousRemote";
  return gap === "none" ? "noRemote" : "unconfirmedRemote";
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
  return forge.kind === "ready" && forge.openPr === null && !blockedOnDefault(status, forge);
}

/**
 * Commits a pull request from this branch would carry: those its base branch
 * lacks (the main project's for a fork, else the push remote's default),
 * else (no default known) those its own remote branch lacks, else unknown.
 */
function commitsForPullRequest(target: GitPushTarget, forge: ForgeContext): number | null {
  const ahead = pullRequestBase(target, forge).aheadOfDefault;
  if (typeof ahead === "number") return ahead;
  if (confirmedBase(forge) || target.counts_unknown) return null;
  return target.remote_branch_exists ? target.ahead : null;
}

/**
 * Commits on the remote branch the push lands on that `HEAD` lacks. With
 * split fetch and push URLs (`counts_unknown`) the local refs describe the
 * fetch repository, so this is unknown, and unknown is never "behind": the
 * daemon's push probe decides, and a real rejection is reported as one.
 */
function behindPush(target: GitPushTarget): number {
  return target.counts_unknown ? 0 : target.behind;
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
  if (status.index_lock) return hint("commit", "indexLocked");
  if (status.operation !== null) return hint("commit", "operation");
  if (status.branch === null) return hint("commit", "detached");

  const target = pushTarget(status);
  const prPossible = target !== null && canOpenPullRequest(status, forge);
  const openPr = openPullRequest(forge);
  // A chain that could end in a pull request waits for the forge's answer
  // rather than offering a shorter chain that silently skips the request.
  const forgePending =
    target !== null &&
    forge.kind === "loading" &&
    !onDefaultBranch(status, forge) &&
    behindPush(target) === 0;

  if (hasChanges(status)) {
    // Behind the remote branch the push lands on, a push would be rejected;
    // commit only and let the menu say why push is off.
    if (target === null || behindPush(target) > 0) return run("commit");
    if (forgePending) return hint("commitPushPr", "forgeLoading");
    return run(prPossible ? "commit_push_pr" : "commit_push");
  }

  if (target === null) return hint("push", noRemoteReason(status));

  // The push repository's branch is not visible locally: open the request
  // when one is due (the daemon pushes first when the probe says so), view
  // the open one, else offer the push and let git say if it was needed.
  if (target.counts_unknown) {
    // A request needs a known count: the confirmed parent's candidate gives
    // one; without it nothing says the request would carry any commit.
    const commits = commitsForPullRequest(target, forge) ?? 0;
    if (openPr) return viewPullRequest(openPr.web_url);
    if (forge.kind === "loading" && target.pr_candidates?.length) {
      return hint("createPr", "forgeLoading");
    }
    if (prPossible && commits > 0) return run("pr");
    return run("push");
  }

  if (target.ahead > 0 && target.behind > 0) return hint("push", "diverged");
  if (target.behind > 0) return status.can_pull ? PULL : hint("push", "behind");

  // A pull request needs commits the default branch lacks; a push of commits
  // the base already has (a branch reset to main) is only a push.
  const commits = commitsForPullRequest(target, forge);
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
  | { id: "pull"; disabledReason: MenuReason | null }
  | { id: "push"; disabledReason: MenuReason | null }
  | { id: "pr"; action: GitChainAction; disabledReason: MenuReason | null }
  | { id: "view_pr"; url: string; disabledReason: null };

/** Why a menu row is off, as keys under `dialogs:gitButton.reason`. */
export type MenuReason =
  | "busy"
  | "loading"
  | "detached"
  | "operation"
  | "indexLocked"
  | "clean"
  | "behind"
  | "noRemote"
  | "ambiguousRemote"
  | "unconfirmedRemote"
  | "nothingToPush"
  | "nothingToPull"
  | "diverged"
  | "noForge"
  | "forgeElsewhere"
  | "noAccount"
  | "forgeError"
  | "forgeLoading"
  | "onDefault"
  | "noCommits"
  | "unread";

/** The menu: each step on its own, with the reason a step is off. */
export function buildMenuItems(
  status: GitThreadStatus | null,
  forge: ForgeContext,
  busy: boolean,
): GitMenuItem[] {
  const common = (): MenuReason | null => {
    if (busy) return "busy";
    if (!status) return "loading";
    if (status.index_lock) return "indexLocked";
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
    // Unknown counts: the push is offered, and git answers for it.
    if (target.counts_unknown) return null;
    if (target.behind > 0) return "behind";
    if (target.remote_branch_exists && target.ahead === 0) return "nothingToPush";
    if (!target.remote_branch_exists && commitsForPullRequest(target, forge) === 0) {
      return "nothingToPush";
    }
    return null;
  })();

  const pullReason = (() => {
    const blocked = common();
    if (blocked || !status) return blocked ?? "loading";
    if (target === null) return noRemoteReason(status);
    if (target.counts_unknown || target.behind === 0) return "nothingToPull";
    return target.ahead > 0 ? "diverged" : null;
  })();

  const openPr = openPullRequest(forge);
  const items: GitMenuItem[] = [
    { id: "commit", disabledReason: commitReason },
    // A daemon that cannot pull offers no row that could never work.
    ...(status?.can_pull ? [{ id: "pull" as const, disabledReason: pullReason }] : []),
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
    if (blockedOnDefault(status, forge)) return "onDefault";
    if (behindPush(target) > 0) return "behind";
    if ((commitsForPullRequest(target, forge) ?? 1) === 0) return "noCommits";
    return null;
  })();
  // Creating a request pushes first when the remote lacks the branch's
  // commits; the daemon checks again, so a stale count only adds a no-op push.
  // With unknown counts the open alone runs: it pushes when the probe says so.
  const needsPush =
    target !== null &&
    !target.counts_unknown &&
    (!target.remote_branch_exists || target.ahead > 0) &&
    pushReason === null;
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
  forge: ForgeContext = { kind: "loading" },
): boolean {
  if (status === null || !CHAIN_STEPS[action].includes("push")) return false;
  const target = pushTarget(status);
  // Unknown is never safe: without the push repository's default, any
  // branch might be it.
  if (target && pushDefaultUnknown(target, forge)) return true;
  return onDefaultBranch(status, forge);
}

/**
 * The button after a push whose new status could not be read: it keeps its
 * words, and offers nothing decided from what may not be true any more. A push
 * that landed is never offered again as if it had not.
 */
export function unreadAction(action: QuickAction): QuickAction {
  return action.kind === "view_pr" ? action : hint(action.label, "unread");
}

/** The menu for the same: Commit… stays, since its panel reads for itself. */
export function unreadMenu(items: GitMenuItem[]): GitMenuItem[] {
  return items.map((item) =>
    item.id === "view_pr" || item.id === "commit" || item.disabledReason
      ? item
      : { ...item, disabledReason: "unread" as const },
  );
}

/** What a workspace no longer has as a person saw it, as keys under `dialogs:git.moved`. */
export type Moved = "branch" | "commit" | "remote";
export const MOVES = ["branch", "commit", "remote"] as const satisfies readonly Moved[];

/**
 * What is different now from what a write was pinned to, or null. Only what the
 * pin names is held against `now`, so a daemon that says no commit is compared
 * by branch and remote, as before.
 */
export function movedFrom(pin: GitTarget, now: GitThreadStatus): Moved | null {
  if (now.branch !== pin.branch) return "branch";
  if (
    pin.head_commit !== undefined &&
    now.head_commit !== undefined &&
    now.head_commit !== pin.head_commit
  ) {
    return "commit";
  }
  if (pin.push_remote === null) return null;
  const target = pushTarget(now);
  const same =
    target?.remote === pin.push_remote && (pin.push_url === null || target.url === pin.push_url);
  return same ? null : "remote";
}

/**
 * What a newer status changes about the one a person is deciding from, or null
 * when both are the same branch, commit and place to push to. Changed files are
 * no difference: a commit takes them as they are when it is made.
 */
export function movedSince(seen: GitThreadStatus, now: GitThreadStatus): Moved | null {
  if (now.branch !== seen.branch) return "branch";
  if (
    seen.head_commit !== undefined &&
    now.head_commit !== undefined &&
    now.head_commit !== seen.head_commit
  ) {
    return "commit";
  }
  return sameDestination(seen, now) ? null : "remote";
}

/**
 * Whether this daemon says where a push goes. One that does and names no
 * `push_target` could not decide it: several remotes, or none. An older one
 * says nothing either way.
 */
export function namesDestination(status: GitThreadStatus): boolean {
  return (
    status.push_target != null ||
    status.remote_count !== undefined ||
    status.head_commit !== undefined
  );
}

/** Whether a push is known to have nowhere to go, so none may be sent. */
export function lacksDestination(status: GitThreadStatus): boolean {
  return namesDestination(status) && pushTarget(status) === null;
}

/** The branch, commit and places to push to and pull from, as one string: what a press says yes to. */
export function placeKey(status: GitThreadStatus | null): string {
  const target = status && pushTarget(status);
  return JSON.stringify([
    status?.branch,
    status?.head_commit,
    target?.remote,
    target?.url,
    target?.repo,
    target?.fetch_url,
  ]);
}

/**
 * The changes a commit of everything would take, as one string. A file more
 * while a button is held down is one nobody pressed for.
 */
export function changesKey(status: GitThreadStatus | null): string {
  return JSON.stringify(status && [status.staged, status.unstaged, status.untracked]);
}

/** Whether both are on the same branch and push it to the same place. */
export function sameDestination(a: GitThreadStatus, b: GitThreadStatus): boolean {
  const [from, to] = [pushTarget(a), pushTarget(b)];
  return a.branch === b.branch && from?.remote === to?.remote && from?.url === to?.url;
}

/** Which files the panel's next commit takes. */
export type CommitSelection = {
  /**
   * Whether files can be chosen. Not with a list the daemon cut short (the
   * files it left out would silently stay behind), nor with a daemon that
   * does not say what a staged rename was called. New files are only in the way
   * when they are on offer.
   */
  selectable: boolean;
  /** `null` commits everything, as without a choice. */
  paths: string[] | null;
  /** Everything was taken out, so there is nothing to commit. */
  none: boolean;
  /**
   * Chosen files that are only partly staged. A commit of chosen files takes
   * each one whole.
   */
  whole: string[];
  /**
   * A file git would commit along with the chosen ones although it was not
   * chosen: a new file at the path of a chosen staged rename or deletion, or
   * one side of a file and a folder that took each other's place. Nothing is
   * described or committed until the choice changes. The daemon checks the
   * commit itself; this only says so early, for what the lists show.
   */
  unchosen: string | null;
};

/**
 * The file a commit of `paths` would take along unasked, as far as the lists
 * show (see `CommitSelection.unchosen`). `deleted` are the chosen paths that
 * stand for the old file only.
 */
function takenAlong(
  status: GitThreadStatus,
  paths: readonly string[],
  deleted: readonly string[],
): string | null {
  const chosen = new Set(paths);
  const untracked = new Set(status.untracked.paths);
  const replacement = deleted.find((path) => untracked.has(path));
  if (replacement !== undefined) return replacement;
  // A renamed file's old name is on no list, but its deletion is committed too.
  const others = [
    ...untracked,
    ...status.staged.paths,
    ...status.unstaged.paths,
    ...(status.staged_renames ?? []).map((rename) => rename.from),
  ].filter((path) => !chosen.has(path));
  // A nested repository is listed as `name/`: another file at `name`, but
  // nothing inside it.
  const inside = (path: string, folder: string) =>
    path.length > folder.length + 1 && path.startsWith(`${folder}/`);
  for (const path of paths) {
    // A folder's own chosen files stand for the file it replaced. Where the
    // lists do not say whether a file or a folder is there now, the daemon does.
    if (!untracked.has(path) && paths.some((other) => inside(other, path))) continue;
    const along = others.find((other) => other.startsWith(`${path}/`));
    if (along !== undefined) return along;
  }
  // A new file in a folder removes the file the folder replaced.
  return (
    others.find((other) => paths.some((path) => untracked.has(path) && inside(path, other))) ?? null
  );
}

/**
 * What a commit takes, from the files taken out of it (`excluded`). Without
 * unstaged changes only the staged files are on offer.
 */
export function commitSelection(
  status: GitThreadStatus,
  includeUnstaged: boolean,
  excluded: readonly string[],
): CommitSelection {
  const { staged, unstaged, untracked, staged_renames: renames } = status;
  const selectable =
    renames !== undefined &&
    !staged.truncated &&
    !unstaged.truncated &&
    !(includeUnstaged && untracked.truncated);
  const all = { selectable, paths: null, none: false, whole: [], unchosen: null };
  if (!selectable) return all;
  const offered = new Set([
    ...staged.paths,
    ...(includeUnstaged ? [...unstaged.paths, ...untracked.paths] : []),
  ]);
  const out = new Set(excluded);
  const chosen = [...offered].filter((path) => !out.has(path));
  const every = chosen.length === offered.size;
  if (every && out.size === 0) return all;
  // Nothing is there now, and what was taken out can be by the time of a commit.
  if (every && chosen.length === 0) {
    return includeUnstaged ? { ...all, paths: [], none: true } : all;
  }
  const chosenSet = new Set(chosen);
  const renamedFrom = renames
    .filter((rename) => chosenSet.has(rename.to))
    .map((rename) => rename.from);
  const paths = [...chosen, ...renamedFrom];
  if (every) {
    // What was taken out is not on offer now, and can be by the time git looks.
    // So the files are named, unless that would take more of one than is staged,
    // or something else along with it.
    const partly = !includeUnstaged && unstaged.paths.some((path) => chosenSet.has(path));
    return partly || takenAlong(status, paths, renamedFrom) !== null ? all : { ...all, paths };
  }
  return {
    selectable,
    paths,
    none: chosen.length === 0,
    whole: includeUnstaged
      ? []
      : unstaged.paths.filter((path) => staged.paths.includes(path) && chosenSet.has(path)),
    // A deletion that is on offer without unstaged changes is only the
    // deletion; with them, the one row stands for the new file too.
    unchosen: takenAlong(status, paths, [
      ...renamedFrom,
      ...(includeUnstaged ? [] : staged.paths.filter((path) => chosenSet.has(path))),
    ]),
  };
}

/**
 * The files taken out of the commit that {@link commitSelection} cannot keep out
 * of it, because nothing can be chosen from what the daemon sent, or the others
 * cannot be named. Its `paths: null` would then take them along with everything
 * else, those too that are not among the changes just now, so while there are any,
 * nothing may be committed or described.
 */
export function lostExclusions(
  status: GitThreadStatus,
  includeUnstaged: boolean,
  excluded: readonly string[],
): readonly string[] {
  if (excluded.length === 0) return [];
  const { selectable, paths } = commitSelection(status, includeUnstaged, excluded);
  // With everything on offer, git stages what is there when it looks.
  if (paths === null && includeUnstaged) return excluded;
  if (selectable) return [];
  const offered = [status.staged, ...(includeUnstaged ? [status.unstaged, status.untracked] : [])];
  if (offered.some((set) => set.truncated)) return excluded;
  return excluded.filter((path) => offered.some((set) => set.paths.includes(path)));
}

/** Which of `excluded` are among the changes now, or may be, where a list is cut short. */
export function stillChanged(
  status: GitThreadStatus,
  excluded: readonly string[],
): readonly string[] {
  const lists = [status.staged, status.unstaged, status.untracked];
  if (lists.some((set) => set.truncated)) return excluded;
  return excluded.filter((path) => lists.some((set) => set.paths.includes(path)));
}

/**
 * A status read that failed because the workspace is not a git repository at
 * all. There is nothing to commit or push there, so the header shows no git
 * button instead of a greyed one.
 */
export function isNotARepository(error: string | null): boolean {
  return error !== null && /not inside a git working tree|not a git repository/i.test(error);
}
