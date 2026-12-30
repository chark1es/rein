import { FolderGit2Icon } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { SwapLabel } from "@/components/common/SwapLabel";
import { describeError } from "@/features/git-actions/chain";
import { type GitActionsApi, gitActionsApi } from "@/features/git-actions/store";
import { openMoveThread, useThreadExtras } from "@/features/threads/extras";
import type { GitThreadStatus, MissingWorktree, ThreadSummary } from "@/gen";
import { joinSentences } from "@/lib/i18n/sentences";
import { useApp } from "@/lib/store/appStore";
import { threadKey } from "@/lib/store/pageOwner";
import {
  noteRestore,
  noteWorktreeStatus,
  restoreAttempt,
  useMissingWorktree,
  useRestoreAttempt,
} from "./missingWorktree";
import { UNSEEN_REASON } from "./unseenReason";

/**
 * The strip above the composer of a thread whose worktree was removed
 * (ADR-264): that the next message brings it back, or what is in the way and
 * the ways on. Nothing is lost by sending first, so the composer stays.
 *
 * A checkout that was cut short may hold somebody's files. The person uses it as
 * it is, removes it anyway, or moves on; rein does none of that by itself.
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
  // What the person is asked to give up, as it was shown.
  const [removing, setRemoving] = useState<Removing | null>(null);

  // A refused message says why in the thread; reading again when the thread
  // stops brings the strip up to date with it.
  const read = readStatus && !summary.chat;
  // biome-ignore lint/correctness/useExhaustiveDependencies: `agent_state` is the trigger
  useEffect(() => {
    if (!read) return;
    let current = true;
    const key = threadKey(threadId);
    git
      .status(threadId)
      .then((status) => {
        if (current) noteWorktreeStatus(threadId, status, key);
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
  const interrupted = missing.interrupted ?? null;
  const commit = restore.state === "branch_gone" ? (restore.commit ?? null) : null;
  const comesBack = restore.state === "ready" || commit !== null;
  const movable = extras && summary.side_chat_of == null && summary.parent_thread_id == null;

  /** Runs one way on, and brings the strip up to date with what it left. */
  async function attemptTo(run: () => Promise<GitThreadStatus>) {
    if (restoreAttempt(threadId)?.restoring) return;
    const key = threadKey(threadId);
    noteRestore(threadId, { restoring: true, error: null }, key);
    let failure: string | null = null;
    try {
      const status = await run();
      noteWorktreeStatus(threadId, status, key);
    } catch (cause) {
      failure = describeError(cause);
      noteRestore(threadId, { restoring: true, error: failure }, key);
      // What stopped it may have changed what the strip offers.
      const status = await git.status(threadId).catch(() => null);
      if (status) noteWorktreeStatus(threadId, status, key);
    } finally {
      noteRestore(threadId, failure === null ? null : { restoring: false, error: failure }, key);
    }
  }

  const removeAnyway = ({ path, identity }: Removing) =>
    attemptTo(async () => {
      const kept = await git.removeWorktreeAnyway(path, identity);
      if (kept?.reason === UNSEEN_REASON && kept.identity) {
        // Only who read this may give that up: asked again, in its own words.
        setRemoving({ threadId, path, identity: kept.identity, unseen: true });
      } else if (kept) {
        throw new Error(kept.reason);
      }
      return git.status(threadId);
    });

  return (
    <div className="q-resume-bar q-restart-bar q-move-bar" role="status">
      <FolderGit2Icon className="q-icon s14 q-restart-ic" strokeWidth={1.75} aria-hidden />
      <div className="q-resume-text">
        <span className="q-resume-ttl">
          {t(interrupted ? "missingWorktree.interruptedTitle" : "missingWorktree.title")}
        </span>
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
            onClick={() => void attemptTo(() => git.restoreWorktree(threadId, commit))}
          >
            <SwapLabel
              labels={[
                t("missingWorktree.restore"),
                t("missingWorktree.restoring"),
                t("missingWorktree.recreate"),
              ]}
              on={restoring ? 1 : commit ? 2 : 0}
            />
          </button>
        ) : null}
        {interrupted ? (
          <>
            <button
              type="button"
              className="q-resume-act"
              disabled={restoring}
              onClick={() =>
                setRemoving({
                  threadId,
                  path: missing.path,
                  identity: interrupted.identity,
                  unseen: false,
                })
              }
            >
              {t("missingWorktree.removeAnyway")}
            </button>
            <button
              type="button"
              className="q-resume-act"
              disabled={restoring}
              onClick={() =>
                void attemptTo(() => git.restoreWorktree(threadId, null, interrupted.identity))
              }
            >
              {t("missingWorktree.useAsItIs")}
            </button>
          </>
        ) : null}
      </div>
      <ConfirmDialog
        open={removing?.threadId === threadId}
        title={t("missingWorktree.removeTitle")}
        description={joinSentences([
          removing?.unseen ? t("missingWorktree.unseen") : "",
          t("missingWorktree.removeDescription", {
            path: removing?.path ?? missing.path,
            branch: missing.branch ?? "",
          }),
        ])}
        confirmLabel={t("missingWorktree.removeAnyway")}
        onOpenChange={(open) => {
          if (!open) setRemoving(null);
        }}
        onConfirm={() => {
          if (removing) void removeAnyway(removing);
        }}
      />
    </div>
  );
}

/** A removal to confirm. `unseen` adds that rein could not look through all of it. */
type Removing = { threadId: string; path: string; identity: string; unseen: boolean };

function MissingWorktreeNote({ missing }: { missing: MissingWorktree }) {
  const { t } = useTranslation("thread");
  const { restore } = missing;
  const branch = missing.branch ?? "";
  if (missing.interrupted) {
    return t("missingWorktree.interrupted", { reason: missing.interrupted.reason });
  }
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
