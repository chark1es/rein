import { useCallback, useEffect, useRef, useState } from "react";

import { accountsForRepo, type ForgeApi } from "@/features/forge/store";
import { noteWorktreeStatus } from "@/features/worktrees/missingWorktree";
import type { ForgePrSummary, ForgeRepoRef, GitPushTarget, GitThreadStatus } from "@/gen";
import { useWorkspaceUpdates } from "@/lib/client/useWorkspaceUpdates";
import type { MachineKey } from "@/lib/store/machines";
import { threadKey } from "@/lib/store/pageOwner";
import { describeError } from "./chain";
import { type ConfirmedBase, confirmBase, type ForgeContext } from "./logic";
import { type GitActionsApi, readAgain, unreadPush, useUnreadPush } from "./store";

/**
 * The open (or draft) pull request on `repo` whose head is `branch`; from a
 * fork, the branch in `headOwner`'s namespace (`alice:feature`), so a
 * same-named branch in the main project is never taken for it. With `base` only
 * one that merges into it: the same branch can have another one open elsewhere.
 */
export async function findOpenPullRequest(
  forge: ForgeApi,
  repo: ForgeRepoRef,
  branch: string,
  headOwner: string | null = null,
  base: string | null = null,
): Promise<ForgePrSummary | null> {
  const { prs } = await forge.listPrs(repo, {
    type: "by_branch",
    branch,
    ...(headOwner ? { owner: headOwner } : {}),
  });
  return (
    prs.find(
      (pr) =>
        pr.head_branch === branch &&
        (base === null || pr.base_branch === base) &&
        (pr.state === "open" || pr.state === "draft"),
    ) ?? null
  );
}

/**
 * Asks the forge what the button needs: whether an account can open a
 * request, where a request from this branch opens, and the open request for
 * the branch there, if any.
 *
 * The push repository is the daemon's (`push_target.repo`, named by the push
 * URL). When the status nominates candidate remotes for a fork's main
 * project, the forge is asked about the push repository (the daemon keeps the
 * answer for the session): a candidate that is its parent becomes the base,
 * looked up by the fork's head, and the forge's own default branch for the
 * push repository decides the "push to the default branch?" question. No
 * confirmation: the request opens on the push repository, as for any branch.
 * Nothing is cached here.
 */
export async function loadForgeContext(
  forge: ForgeApi,
  target: GitPushTarget | null,
): Promise<ForgeContext> {
  if (!target) return { kind: "none" };
  const push = target.repo;
  if (!push) return { kind: "none", pushRemote: target.remote };
  let accounts: Awaited<ReturnType<ForgeApi["accounts"]>>["accounts"];
  try {
    ({ accounts } = await forge.accounts());
  } catch (cause) {
    return { kind: "error", repo: push, message: describeError(cause) };
  }
  if (accountsForRepo(accounts, push).length === 0) return { kind: "no_account", repo: push };
  let base: ConfirmedBase | null = null;
  let pushDefault: string | null = null;
  if ((target.pr_candidates ?? []).length > 0) {
    // Asked on its own: the push repository's default decides the "push to
    // the default branch?" question even when the request lookup fails.
    try {
      const info = await forge.repoInfo(push);
      pushDefault = info.default_branch;
      base = confirmBase(target, info);
    } catch (cause) {
      return { kind: "error", repo: push, message: describeError(cause) };
    }
  }
  const repo = base?.repo ?? push;
  if (base && accountsForRepo(accounts, repo).length === 0) {
    return { kind: "no_account", repo };
  }
  try {
    const openPr = await findOpenPullRequest(forge, repo, target.branch, base?.headOwner ?? null);
    return { kind: "ready", repo, openPr, base, pushDefault };
  } catch (cause) {
    return { kind: "error", repo, message: describeError(cause), pushDefault };
  }
}

export type GitRepoState = {
  status: GitThreadStatus | null;
  statusError: string | null;
  /**
   * `status` is from before a push that landed: the status after it could not
   * be read, and is being asked for again. Nothing is decided from it.
   */
  unread: boolean;
  /** Counts the statuses read, to tell one read since from the one before. */
  reads: number;
  /**
   * The forge's answer for the branch now checked out. An answer read for
   * another branch, or not read yet, is `loading`, never shown as current.
   */
  forge: ForgeContext;
  /** Re-reads git status; `withForge` also re-asks the forge. */
  refresh: (withForge?: boolean) => Promise<GitThreadStatus | null>;
  /**
   * [`refresh`] for a person who is looking: the forge is asked, and the
   * remote is fetched behind the status, so "behind" is true.
   */
  look: () => Promise<void>;
};

/** How often one thread asks for a fetch; the daemon paces them too. */
const FETCH_INTERVAL_MS = 60_000;

/** Waits this long after the thread's last activity before re-reading status. */
const ACTIVITY_SETTLE_MS = 600;

/** Which push target a forge answer was read for. */
type ForgeKey = string;

function keyOf(status: GitThreadStatus): ForgeKey {
  const target = status.push_target ?? null;
  return JSON.stringify([
    status.branch,
    target?.remote ?? null,
    target?.url ?? null,
    target?.repo ?? null,
    (target?.pr_candidates ?? []).map((candidate) => [candidate.remote, candidate.repo]),
  ]);
}

function sameKey(key: ForgeKey | null, status: GitThreadStatus | null): boolean {
  return key !== null && status !== null && key === keyOf(status);
}

/**
 * The live git and forge state of one thread's workspace.
 *
 * Status is re-read when the thread's activity changes (an agent turn wrote
 * files or committed), when the window regains focus, and on demand. The
 * forge is asked again when the branch or push remote changes, when the
 * window regains focus (a request opened or merged in the browser shows when
 * the person comes back), when the menu opens and after every chain; never on
 * a timer. The remote is fetched on focus and when the menu opens, behind the
 * status and at most once a minute. When the daemon says that a git action
 * elsewhere changed this workspace, both are asked at once, and a read already
 * on its way is dropped.
 */
export function useGitRepoState({
  threadId,
  thread,
  machine,
  workspace,
  activity,
  enabled,
  git,
  forge,
}: {
  threadId: string;
  /** The thread across every computer (`gitThreadKey`). */
  thread: string;
  /** The computer it is on, null for the only one, and the folder it works in. */
  machine: MachineKey | null;
  workspace: string;
  /** Changes whenever the thread does something; a status re-read follows. */
  activity: string;
  enabled: boolean;
  git: GitActionsApi;
  forge: () => ForgeApi;
}): GitRepoState {
  const [status, setStatus] = useState<GitThreadStatus | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [forgeAnswer, setForgeAnswer] = useState<{ key: ForgeKey; context: ForgeContext } | null>(
    null,
  );
  const statusSeq = useRef(0);
  const [reads, setReads] = useState(0);
  const forgeSeq = useRef(0);
  /** The key of the forge read in flight or last finished. */
  const forgeKey = useRef<ForgeKey | null>(null);
  /** The forge was to be asked by a read that a newer one replaced. */
  const forgeDue = useRef(false);
  const pushes = useUnreadPush(thread);
  /** The unread pushes there were when the status shown was asked for. */
  const [readAfter, setReadAfter] = useState(() => unreadPush(thread));
  const readAfterRef = useRef(readAfter);
  const shown = useRef(false);

  const loadForge = useCallback(
    async (status: GitThreadStatus) => {
      const seq = ++forgeSeq.current;
      const key = keyOf(status);
      forgeKey.current = key;
      const context = await loadForgeContext(forge(), status.push_target ?? null);
      if (seq === forgeSeq.current) setForgeAnswer({ key, context });
    },
    [forge],
  );

  const refresh = useCallback(
    async (withForge = false): Promise<GitThreadStatus | null> => {
      const seq = ++statusSeq.current;
      if (withForge) forgeDue.current = true;
      const after = unreadPush(thread);
      const key = threadKey(threadId);
      try {
        const next = await git.status(threadId);
        if (seq !== statusSeq.current) return next;
        shown.current = true;
        setStatus(next);
        setStatusError(null);
        setReads((count) => count + 1);
        readAfterRef.current = after;
        setReadAfter(after);
        noteWorktreeStatus(threadId, next, key);
        if (forgeDue.current || !sameKey(forgeKey.current, next)) {
          forgeDue.current = false;
          void loadForge(next);
        }
        return next;
      } catch (cause) {
        // A failed read leaves nothing to act on: the last status may no
        // longer be true, so the button says the status is unavailable
        // instead of offering a chain decided from it. After a push that landed
        // the last one stays, marked as unknown: nothing about it failed.
        const landed = shown.current && unreadPush(thread) > readAfterRef.current;
        if (seq === statusSeq.current && !landed) {
          shown.current = false;
          setStatus(null);
          setStatusError(describeError(cause));
        }
        return null;
      }
    },
    [git, thread, threadId, loadForge],
  );

  const unread = pushes > readAfter;
  useEffect(() => {
    if (!enabled || !unread) return;
    // By what is shown, not by the answer: a newer read may have dropped it.
    return readAgain(async () => {
      await refresh(true);
      return unreadPush(thread) <= readAfterRef.current;
    });
  }, [enabled, unread, refresh, thread]);

  useWorkspaceUpdates(
    machine,
    workspace,
    enabled,
    (update) => {
      if (update.kind === "git_status_changed") void refresh(true);
    },
    () => void refresh(true),
  );

  const fetchedAt = useRef(0);
  const look = useCallback(async () => {
    const reading = refresh(true);
    // Numbered before the wait: a status asked for since, or another thread,
    // makes this one old, and an old one neither fetches nor is shown.
    const seq = statusSeq.current;
    const now = await reading;
    if (seq !== statusSeq.current) return;
    if (!now?.can_pull || Date.now() - fetchedAt.current < FETCH_INTERVAL_MS) return;
    fetchedAt.current = Date.now();
    try {
      const next = await git.fetch(threadId);
      // A status read since then may have missed the fetch: the next read
      // shows it. This one could undo what that read found.
      if (seq === statusSeq.current) setStatus(next);
    } catch {
      // Offline, or no credential: the status keeps what git last knew.
    }
  }, [git, refresh, threadId]);

  // A new thread starts from nothing, so a status from the last one is never shown.
  // biome-ignore lint/correctness/useExhaustiveDependencies: reset on thread change only
  useEffect(() => {
    shown.current = false;
    setStatus(null);
    setStatusError(null);
    setForgeAnswer(null);
    forgeKey.current = null;
    forgeDue.current = false;
    fetchedAt.current = 0;
    statusSeq.current++;
    return () => {
      statusSeq.current++;
    };
  }, [threadId]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: `activity` is the trigger
  useEffect(() => {
    if (!enabled) return;
    const timer = setTimeout(() => void refresh(), status === null ? 0 : ACTIVITY_SETTLE_MS);
    return () => clearTimeout(timer);
  }, [enabled, refresh, activity]);

  useEffect(() => {
    if (!enabled || typeof window === "undefined") return;
    const onFocus = () => void look();
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [enabled, look]);

  const current: ForgeContext =
    forgeAnswer && sameKey(forgeAnswer.key, status) ? forgeAnswer.context : { kind: "loading" };
  return {
    status,
    statusError,
    unread: unread && status !== null,
    reads,
    forge: current,
    refresh,
    look,
  };
}
