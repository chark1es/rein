/**
 * Thread extras (ADR-112): Regenerate title, Move to project, Turn into
 * project and side chats. Each is one daemon request; the row that changes
 * arrives as an ordinary `thread_upserted`, and the reply only carries a
 * refusal or the new thread for the person who asked.
 */
import { useSyncExternalStore } from "react";

import { loadProjects } from "@/features/projects/store";
import type { ThreadId, ThreadSummary } from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { getClient, getState, store, useApp } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";

/**
 * Whether the daemon answers the thread extras. Re-read when the connection
 * changes, since a reconnect may reach a different daemon.
 */
export function useThreadExtras(): boolean {
  useApp((state) => state.connection.status);
  try {
    return getClient().threadExtras;
  } catch {
    return false;
  }
}

function folderName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

function failed(title: string, error: unknown): void {
  const proto = toProtoError(error);
  pushToast({
    variant: "error",
    title,
    description: joinSentences([proto.message, proto.hint]),
  });
}

function upsert(summary: ThreadSummary): void {
  const state = getState();
  store.setState({ ...state, threads: { ...state.threads, [summary.thread_id]: summary } });
}

/**
 * Asks the title model for a new title. The row shimmers while
 * `title_generating` is set; a rename made meanwhile wins on the daemon.
 */
export async function regenerateTitle(threadId: ThreadId): Promise<boolean> {
  try {
    const response = await getClient().request({
      type: "regenerate_thread_title",
      thread_id: threadId,
    });
    if (response.type === "thread_renamed") upsert(response.summary);
    return true;
  } catch (error) {
    failed(i18n.t("sidebar:extras.regenerateFailed"), error);
    return false;
  }
}

/**
 * Moves a thread to another project's folder. The undo moves it back when
 * the folder it left is a project too; a worktree or chat folder it left is
 * no longer the thread's, so there is nothing to go back to.
 */
export async function moveThreadToProject(
  threadId: ThreadId,
  projectPath: string,
  options: { undoTo?: string | null } = {},
): Promise<boolean> {
  try {
    const response = await getClient().request({
      type: "move_thread_to_project",
      thread_id: threadId,
      project_path: projectPath,
    });
    if (response.type === "thread_moved") upsert(response.summary);
    const undoTo = options.undoTo ?? null;
    pushToast({
      variant: "success",
      title: i18n.t("sidebar:extras.moved", { project: folderName(projectPath) }),
      description: i18n.t("sidebar:extras.movedNotice"),
      ...(undoTo
        ? {
            action: {
              label: i18n.t("sidebar:extras.undo"),
              onClick: () => void moveThreadToProject(threadId, undoTo),
            },
          }
        : {}),
    });
    return true;
  } catch (error) {
    failed(i18n.t("sidebar:extras.moveFailed"), error);
    return false;
  }
}

/**
 * Whether **Turn into project** applies: a chat of its own. A side chat or a
 * subagent shares its parent's folder and moves with it, so the daemon
 * refuses it there and the menus never offer it.
 */
export function canTurnIntoProject(
  thread: Pick<ThreadSummary, "chat" | "side_chat_of" | "parent_thread_id">,
): boolean {
  return thread.chat === true && thread.side_chat_of == null && thread.parent_thread_id == null;
}

/** Registers a chat's folder as a project; the thread becomes one of its threads. */
export async function turnChatIntoProject(threadId: ThreadId): Promise<boolean> {
  try {
    const response = await getClient().request({
      type: "turn_chat_into_project",
      thread_id: threadId,
    });
    if (response.type === "thread_moved") upsert(response.summary);
    // The daemon registered the folder as a project; list it at once instead
    // of waiting for the next time the projects are read.
    await loadProjects();
    pushToast({ variant: "success", title: i18n.t("sidebar:extras.turnedIntoProject") });
    return true;
  } catch (error) {
    failed(i18n.t("sidebar:extras.turnIntoProjectFailed"), error);
    return false;
  }
}

/**
 * Starts a side chat on `threadId` at `turnId` and returns the new side
 * chat's id, or `null` when the daemon refused. With no `turnId` (the
 * transcript is not loaded here) the daemon picks the latest finished turn.
 */
export async function startSideChat(
  threadId: ThreadId,
  turnId: string | null,
  question: string,
): Promise<ThreadId | null> {
  const trimmed = question.trim();
  if (!trimmed) return null;
  try {
    const response = await getClient().request({
      type: "start_side_chat",
      thread_id: threadId,
      ...(turnId ? { turn_id: turnId } : {}),
      question: trimmed,
    });
    if (response.type !== "thread_forked") return null;
    upsert(response.summary);
    return response.thread_id;
  } catch (error) {
    failed(i18n.t("sidebar:extras.sideChatFailed"), error);
    return null;
  }
}

// ---------------------------------------------------------------------------
// The Move to project picker, opened from menus and the palette.
// ---------------------------------------------------------------------------

let movingThread: ThreadId | null = null;
const moveListeners = new Set<() => void>();

export function openMoveThread(threadId: ThreadId): void {
  movingThread = threadId;
  for (const listener of moveListeners) listener();
}

export function closeMoveThread(): void {
  movingThread = null;
  for (const listener of moveListeners) listener();
}

export function useMovingThread(): ThreadId | null {
  return useSyncExternalStore(
    (listener) => {
      moveListeners.add(listener);
      return () => moveListeners.delete(listener);
    },
    () => movingThread,
    () => null,
  );
}
