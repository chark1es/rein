import { useCallback, useEffect, useRef, useState } from "react";

import { accountsForRepo, type ForgeApi } from "@/features/forge/store";
import type { GitThreadStatus } from "@/gen";

import { describeError } from "./chain";
import type { ForgeContext } from "./logic";
import type { GitActionsApi } from "./store";

/**
 * Asks the forge what the button needs: the repository, whether an account
 * can open a request on it, and the open request for `branch`, if any.
 *
 * Only the daemon answers; nothing is cached across mounts, so a request
 * opened or merged elsewhere shows on the next read.
 */
export async function loadForgeContext(
  forge: ForgeApi,
  workspace: string,
  branch: string | null,
): Promise<ForgeContext> {
  let repo = null;
  try {
    const remotes = await forge.detectRepo(workspace);
    repo = remotes[0]?.repo ?? null;
    if (!repo) return { kind: "none" };
    const { accounts } = await forge.accounts();
    if (accountsForRepo(accounts, repo).length === 0) return { kind: "no_account", repo };
    if (!branch) return { kind: "ready", repo, openPr: null };
    const { prs } = await forge.listPrs(repo, { type: "by_branch", branch });
    const openPr =
      prs.find(
        (pr) => pr.head_branch === branch && (pr.state === "open" || pr.state === "draft"),
      ) ?? null;
    return { kind: "ready", repo, openPr };
  } catch (cause) {
    return { kind: "error", repo, message: describeError(cause) };
  }
}

export type GitRepoState = {
  status: GitThreadStatus | null;
  statusError: string | null;
  forge: ForgeContext;
  /** Re-reads git status; `withForge` also re-asks the forge. */
  refresh: (withForge?: boolean) => Promise<GitThreadStatus | null>;
};

/** Waits this long after the thread's last activity before re-reading status. */
const ACTIVITY_SETTLE_MS = 600;

/**
 * The live git and forge state of one thread's workspace.
 *
 * Status is re-read when the thread's activity changes (an agent turn wrote
 * files or committed), when the window regains focus, and on demand. The forge
 * is asked again only when the branch changes or a caller says so, because
 * each answer is a network round trip to the forge.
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
  const [forgeContext, setForgeContext] = useState<ForgeContext>({ kind: "loading" });
  const statusSeq = useRef(0);
  const forgeSeq = useRef(0);
  /** The branch the current forge answer was read for. */
  const forgeBranch = useRef<string | null | undefined>(undefined);

  const loadForge = useCallback(
    async (branch: string | null) => {
      const seq = ++forgeSeq.current;
      forgeBranch.current = branch;
      const next = await loadForgeContext(forge(), workspace, branch);
      if (seq === forgeSeq.current) setForgeContext(next);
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
        if (withForge || forgeBranch.current !== next.branch) void loadForge(next.branch);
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
    setForgeContext({ kind: "loading" });
    forgeBranch.current = undefined;
  }, [threadId]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: `activity` is the trigger
  useEffect(() => {
    if (!enabled) return;
    const timer = setTimeout(() => void refresh(), status === null ? 0 : ACTIVITY_SETTLE_MS);
    return () => clearTimeout(timer);
  }, [enabled, refresh, activity]);

  useEffect(() => {
    if (!enabled || typeof window === "undefined") return;
    const onFocus = () => void refresh();
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [enabled, refresh]);

  return { status, statusError, forge: forgeContext, refresh };
}
