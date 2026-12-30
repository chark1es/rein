import { useCallback, useEffect, useRef, useState } from "react";

import { chainTarget, describeError, pullRequestPin } from "@/features/git-actions/chain";
import {
  type Moved,
  movedSince,
  namesDestination,
  pullRequestBase,
  sameRepo,
} from "@/features/git-actions/logic";
import { GitActionsApi } from "@/features/git-actions/store";
import { loadForgeContext } from "@/features/git-actions/useGitRepoState";
import type { ForgeRepoRef, GitTarget, GitThreadStatus } from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import type { ReinClient } from "@/lib/client/client";
import { useWorkspaceUpdates } from "@/lib/client/useWorkspaceUpdates";
import { getClient } from "@/lib/store/appStore";
import { repoKey } from "./route/choice";
import { frontApi } from "./route/request";

/** What a pull request opened from a thread would take, and whether it can be opened here. */
export type OpenSource =
  | { kind: "reading" }
  /** Not even the branch could be read. */
  | { kind: "failed"; error: string }
  /** Git, or a crash of it, holds a lock on the checkout: it is only shown. */
  | { kind: "locked"; status: GitThreadStatus; path: string }
  /** It pushes to another repository, or the daemon cannot say to which. */
  | { kind: "elsewhere"; status: GitThreadStatus }
  | {
      kind: "ready";
      status: GitThreadStatus;
      /** Null from an older daemon, which names no place to hold it to. */
      pin: GitTarget | null;
      /** The client that read it: only this one may be asked to open it. */
      by: ReinClient;
    };

/**
 * Where a pull request from `status` opens: `repo` when that is the repository
 * the branch is pushed to, or the forge says it is the one that was forked.
 */
async function sourceOf(
  status: GitThreadStatus,
  repo: ForgeRepoRef,
  by: ReinClient,
): Promise<OpenSource> {
  if (status.index_lock) return { kind: "locked", status, path: status.index_lock };
  if (!namesDestination(status)) return { kind: "ready", status, pin: null, by };
  const target = status.push_target ?? null;
  const pin = chainTarget(status, "pr");
  if (!target || !pin) return { kind: "elsewhere", status };
  const ready = { kind: "ready", status, pin: pullRequestPin(pin, repo), by } as const;
  if (target.repo && sameRepo(target.repo, repo)) return ready;
  if (!(target.pr_candidates ?? []).some((known) => sameRepo(known.repo, repo))) {
    return { kind: "elsewhere", status };
  }
  const forge = await loadForgeContext(frontApi(), target);
  if (forge.kind === "error") return { kind: "failed", error: forge.message };
  const base = pullRequestBase(target, forge).repo;
  return forge.kind === "ready" && base && sameRepo(base, repo)
    ? ready
    : { kind: "elsewhere", status };
}

/**
 * Reads what a thread has checked out before a pull request is opened from it.
 * What is shown stays what is sent: when the daemon says that the workspace
 * changed, a different commit, branch or remote is only said, until the person
 * looks again.
 */
export function useOpenSource(
  from: { threadId: string; workspace: string } | null,
  repo: ForgeRepoRef,
) {
  /** With the thread it is about: another one's says nothing. */
  const [held, setHeld] = useState<{ of: string | null; source: OpenSource } | null>(null);
  const [moved, setMoved] = useState<Moved | null>(null);
  const shown = useRef<GitThreadStatus | null>(null);
  const seq = useRef(0);
  const threadId = from?.threadId ?? null;
  const to = useLatest(repo);
  const key = repoKey(repo);
  const setSource = useCallback(
    (source: OpenSource) => setHeld({ of: threadId, source }),
    [threadId],
  );

  /** `look`: the person asked, so what is there now is what they see. */
  const read = useCallback(
    async (look: boolean) => {
      void key;
      if (threadId === null) return;
      seq.current += 1;
      const mine = seq.current;
      if (look) {
        shown.current = null;
        setMoved(null);
        setSource({ kind: "reading" });
      }
      const by = getClient();
      try {
        const git = new GitActionsApi((request, options) => by.request(request, options));
        const status = await git.status(threadId);
        if (mine !== seq.current) return;
        const change = shown.current && movedSince(shown.current, status);
        setMoved(change);
        if (change) return;
        const next = await sourceOf(status, to.current, by);
        if (mine !== seq.current) return;
        shown.current = status;
        setSource(next);
      } catch (cause) {
        // What was read before still stands: the daemon holds it to its pin.
        if (mine !== seq.current || shown.current) return;
        setSource({ kind: "failed", error: describeError(cause) });
      }
    },
    [threadId, key, setSource],
  );
  useEffect(() => {
    void read(true);
    return () => {
      seq.current += 1;
      // Opened again, it is read again before anything can be sent.
      setHeld(null);
    };
  }, [read]);
  useWorkspaceUpdates(
    null,
    from?.workspace ?? "",
    from !== null,
    (update) => {
      if (update.kind === "git_status_changed") void read(false);
    },
    () => void read(false),
  );
  const source: OpenSource = held && held.of === threadId ? held.source : { kind: "reading" };
  return {
    source,
    moved,
    /** Whether it is still what is shown, after a refusal. */
    check: () => void read(false),
    lookAgain: () => void read(true),
  };
}
