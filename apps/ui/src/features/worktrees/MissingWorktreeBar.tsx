import { FolderGit2Icon } from "lucide-react";
import { useEffect, useMemo } from "react";
import { useTranslation } from "react-i18next";

import { describeError } from "@/features/git-actions/chain";
import { type GitActionsApi, gitActionsApi } from "@/features/git-actions/store";
import { openMoveThread, useThreadExtras } from "@/features/threads/extras";
import type { MissingWorktree, ThreadSummary } from "@/gen";
import { useApp } from "@/lib/store/appStore";
import {
  noteMissingWorktree,
  noteRestore,
  restoreAttempt,
  useMissingWorktree,
  useRestoreAttempt,
} from "./missingWorktree";

/**
 * The strip above the composer of a thread whose worktree was removed
 * (ADR-264): that the next message brings it back, or what is in the way and
 * the ways on. Nothing is lost by sending first, so the composer stays.
 *
 * `readStatus` is for the phone, which has no git button to read it.
 */
export function MissingWorktreeBar({
  summary,
  readStatus,
  git: gitOverride,
}: {
  summary: ThreadSummary;
  readStatus: boolean;
  git?: GitActionsApi;
}) {
  const { t } = useTranslation("thread");
  const machine = useApp((state) => state.focus);
  const git = useMemo(() => gitOverride ?? gitActionsApi(machine), [gitOverride, machine]);
  const threadId = summary.thread_id;
  const missing = useMissingWorktree(threadId);
  const extras = useThreadExtras(threadId);
  const attempt = useRestoreAttempt(threadId);
  const restoring = attempt?.restoring ?? false;
  const error = attempt?.error ?? null;

  // A refused message says why in the thread; reading again when the thread
  // stops brings the strip up to date with it.
  const read = readStatus && !summary.chat;
  // biome-ignore lint/correctness/useExhaustiveDependencies: `agent_state` is the trigger
  useEffect(() => {
    if (!read) return;
    let current = true;
    git
      .status(threadId)
      .then((status) => {
        if (current) noteMissingWorktree(threadId, status.missing_worktree ?? null);
      })
      .catch(() => {
        // Offline, or not a repository: there is nothing to say about it here.
      });
    return () => {
      current = false;
    };
  }, [read, git, threadId, summary.agent_state]);

  // A running turn is already bringing it back.
  if (!missing || summary.active_turn_id) return null;

  const { restore } = missing;
  const commit = restore.state === "branch_gone" ? (restore.commit ?? null) : null;
  const comesBack = restore.state === "ready" || commit !== null;
  const movable = extras && summary.side_chat_of == null && summary.parent_thread_id == null;

  async function bringBack() {
    if (restoreAttempt(threadId)?.restoring) return;
    noteRestore(threadId, { restoring: true, error: null });
    let failure: string | null = null;
    try {
      const status = await git.restoreWorktree(threadId, commit);
      noteMissingWorktree(threadId, status.missing_worktree ?? null);
    } catch (cause) {
      failure = describeError(cause);
      noteRestore(threadId, { restoring: true, error: failure });
      // What stopped it may have changed what the strip offers.
      const status = await git.status(threadId).catch(() => null);
      if (status) noteMissingWorktree(threadId, status.missing_worktree ?? null);
    } finally {
      noteRestore(threadId, failure === null ? null : { restoring: false, error: failure });
    }
  }

  return (
    <div className="q-resume-bar q-restart-bar q-move-bar" role="status">
      <FolderGit2Icon className="q-icon s14 q-restart-ic" strokeWidth={1.75} aria-hidden />
      <div className="q-resume-text">
        <span className="q-resume-ttl">{t("missingWorktree.title")}</span>
        <span className="q-restart-note">
          <MissingWorktreeNote missing={missing} />
        </span>
        {error ? (
          <span className="q-resume-err q-danger" role="alert">
            {error}
          </span>
        ) : null}
      </div>
      <div className="q-resume-acts">
        {movable && !comesBack ? (
          <button type="button" className="q-resume-act" onClick={() => openMoveThread(threadId)}>
            {t("missingWorktree.move")}
          </button>
        ) : null}
        {comesBack ? (
          <button
            type="button"
            className="q-resume-act primary"
            disabled={restoring}
            onClick={() => void bringBack()}
          >
            {restoring
              ? t("missingWorktree.restoring")
              : commit
                ? t("missingWorktree.recreate")
                : t("missingWorktree.restore")}
          </button>
        ) : null}
      </div>
    </div>
  );
}

function MissingWorktreeNote({ missing }: { missing: MissingWorktree }) {
  const { t } = useTranslation("thread");
  const { restore } = missing;
  const branch = missing.branch ?? "";
  switch (restore.state) {
    case "ready":
      return t("missingWorktree.ready", { branch });
    case "branch_gone":
      return restore.commit
        ? t("missingWorktree.branchGone", { branch, commit: restore.commit.slice(0, 8) })
        : t("missingWorktree.branchLost", { branch });
    case "branch_in_use":
      return t("missingWorktree.branchInUse", { branch, path: restore.path });
    case "blocked":
      return t("missingWorktree.blocked", { reason: restore.reason });
  }
}
