import { useCallback, useEffect, useRef, useState } from "react";

import { accountsForRepo, type ForgeApi } from "@/features/forge/store";
import type { ForgePrSummary, ForgeRepoRef, GitThreadStatus } from "@/gen";

import { describeError } from "./chain";
import type { ForgeContext } from "./logic";
import type { GitActionsApi } from "./store";

/** The open (or draft) pull request whose head is `branch`. */
export async function findOpenPullRequest(
  forge: ForgeApi,
  repo: ForgeRepoRef,
  branch: string,
): Promise<ForgePrSummary | null> {
  const { prs } = await forge.listPrs(repo, { type: "by_branch", branch });
  return (
    prs.find((pr) => pr.head_branch === branch && (pr.state === "open" || pr.state === "draft")) ??
    null
  );
}

/**
 * Asks the forge what the button needs: the repository on the branch's push
 * remote, whether an account can open a request on it, and the open request
 * for `branch`, if any.
 *
 * The repository is the one on `pushRemote`, the remote the daemon says a push
 * goes to, so the push and the pull request always name the same repository.
 * `undefined` (a daemon older than the field) falls back to the first forge
 * remote, as the daemon's own open does. Nothing is cached across calls.
 */
export async function loadForgeContext(
  forge: ForgeApi,
  workspace: string,
  branch: string | null,
  pushRemote: string | null | undefined,
): Promise<ForgeContext> {
  let repo: ForgeRepoRef | null = null;
  try {
    const remotes = await forge.detectRepo(workspace);
    const remote =
      pushRemote === undefined
        ? remotes[0]
        : remotes.find((candidate) => candidate.remote === pushRemote);
    repo = remote?.repo ?? null;
    if (!repo) {
      return remotes.length > 0 && pushRemote ? { kind: "none", pushRemote } : { kind: "none" };
    }
    const { accounts } = await forge.accounts();
    if (accountsForRepo(accounts, repo).length === 0) return { kind: "no_account", repo };
    if (!branch) return { kind: "ready", repo, openPr: null };
    return { kind: "ready", repo, openPr: await findOpenPullRequest(forge, repo, branch) };
  } catch (cause) {
    return { kind: "error", repo, message: describeError(cause) };
  }
}

export type GitRepoState = {
  status: GitThreadStatus | null;
  statusError: string | null;
  /**
   * The forge's answer for the branch now checked out. An answer read for
   * another branch, or not read yet, is `loading`, never shown as current.
   */
  forge: ForgeContext;
  /** Re-reads git status; `withForge` also re-asks the forge. */
  refresh: (withForge?: boolean) => Promise<GitThreadStatus | null>;
};

/** Waits this long after the thread's last activity before re-reading status. */
const ACTIVITY_SETTLE_MS = 600;

/** Which branch and push remote a forge answer was read for. */
type ForgeKey = { branch: string | null; pushRemote: string | null | undefined };

function sameKey(a: ForgeKey | null, status: GitThreadStatus | null): boolean {
  return (
    a !== null &&
    status !== null &&
    a.branch === status.branch &&
    a.pushRemote === status.push_remote
  );
}

/**
 * The live git and forge state of one thread's workspace.
 *
 * Status is re-read when the thread's activity changes (an agent turn wrote
 * files or committed), when the window regains focus, and on demand. The
 * forge is asked again when the branch or push remote changes, when the
 * window regains focus (a request opened or merged in the browser shows when
 * the person comes back), when the menu opens and after every chain; never on
 * a timer.
 */
export function useGitRepoState({
  threadId,
  workspace,
  activity,
  enabled,
  git,
  forge,
}: {
  threadId: string;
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
  const forgeSeq = useRef(0);
  /** The key of the forge read in flight or last finished. */
  const forgeKey = useRef<ForgeKey | null>(null);

  const loadForge = useCallback(
    async (key: ForgeKey) => {
      const seq = ++forgeSeq.current;
      forgeKey.current = key;
      const context = await loadForgeContext(forge(), workspace, key.branch, key.pushRemote);
      if (seq === forgeSeq.current) setForgeAnswer({ key, context });
    },
    [forge, workspace],
  );

  const refresh = useCallback(
    async (withForge = false): Promise<GitThreadStatus | null> => {
      const seq = ++statusSeq.current;
      try {
        const next = await git.status(threadId);
        if (seq !== statusSeq.current) return next;
        setStatus(next);
        setStatusError(null);
        if (withForge || !sameKey(forgeKey.current, next)) {
          void loadForge({ branch: next.branch, pushRemote: next.push_remote });
        }
        return next;
      } catch (cause) {
        if (seq === statusSeq.current) setStatusError(describeError(cause));
        return null;
      }
    },
    [git, threadId, loadForge],
  );

  // A new thread starts from nothing, so a status from the last one is never shown.
  // biome-ignore lint/correctness/useExhaustiveDependencies: reset on thread change only
  useEffect(() => {
    setStatus(null);
    setStatusError(null);
    setForgeAnswer(null);
    forgeKey.current = null;
  }, [threadId]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: `activity` is the trigger
  useEffect(() => {
    if (!enabled) return;
    const timer = setTimeout(() => void refresh(), status === null ? 0 : ACTIVITY_SETTLE_MS);
    return () => clearTimeout(timer);
  }, [enabled, refresh, activity]);

  useEffect(() => {
    if (!enabled || typeof window === "undefined") return;
    const onFocus = () => void refresh(true);
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [enabled, refresh]);

  const current: ForgeContext =
    forgeAnswer && sameKey(forgeAnswer.key, status) ? forgeAnswer.context : { kind: "loading" };
  return { status, statusError, forge: current, refresh };
}
