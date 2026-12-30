/**
 * Thread extras (ADR-112): Regenerate title, Move to project, Turn into
 * project and side chats. Each is one daemon request; the row that changes
 * arrives as an ordinary `thread_upserted`, and the reply only carries a
 * refusal or the new thread for the person who asked.
 *
 * A thread may be on a computer that is not in front (ADR-115): each request
 * goes through that computer's own connection, by its own id there, and a
 * summary the reply carries is written on that computer's list.
 */
import { useSyncExternalStore } from "react";

import { loadProjects } from "@/features/projects/store";
import type { ThreadId, ThreadSummary } from "@/gen";
import { outcomeUnknown } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { trimMessage } from "@/lib/messageText";
import {
  getClient,
  getState,
  inThreadTurn,
  newStartId,
  sliceFor,
  threadTarget,
  upsertThreadOn,
  useApp,
} from "@/lib/store/appStore";
import {
  type MachineKey,
  scopedThreadId,
  splitThreadId,
  stableThreadId,
} from "@/lib/store/machines";
import { type OfFront, ofFront, whileFront } from "@/lib/store/pageOwner";
import { pushToast } from "@/lib/toast";

/**
 * Whether the daemon answers the thread extras: the daemon of `threadId`'s
 * own computer, or the one in front. Re-read when that connection changes,
 * since a reconnect may reach a different daemon.
 */
export function useThreadExtras(threadId?: ThreadId): boolean {
  useApp((state) =>
    threadId === undefined
      ? state.connection.status
      : `${state.focus}|${sliceFor(threadTarget(threadId, state).key, state)?.connection.status}`,
  );
  try {
    // A thread named by a row may be on a computer that is not in front.
    const client = threadId === undefined ? getClient() : threadTarget(threadId).client;
    return client?.threadExtras ?? false;
  } catch {
    return false;
  }
}

/** A reply's new thread, named the way the caller named the thread it came from. */
function sameForm(id: string, key: MachineKey | null, threadId: ThreadId): ThreadId {
  // A plain id names the computer in front; a scoped one names its computer.
  return splitThreadId(id).machine !== null && key !== null
    ? scopedThreadId(key, threadId)
    : threadId;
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

function upsert(key: MachineKey | null, summary: ThreadSummary): void {
  upsertThreadOn(key, summary);
}

/** The thread's computer and client, or a refusal saying its computer is gone. */
function target(threadId: ThreadId) {
  const found = threadTarget(threadId);
  if (!found.client) throw new Error(i18n.t("shell:errors.notConnected.message"));
  return { ...found, client: found.client };
}

/**
 * Asks the title model for a new title. The row shimmers while
 * `title_generating` is set; a rename made meanwhile wins on the daemon.
 */
export async function regenerateTitle(threadId: ThreadId): Promise<boolean> {
  try {
    const { key, threadId: own, client } = target(threadId);
    // After a rename still on its way, which would otherwise win over it.
    const response = await inThreadTurn([threadId], () =>
      client.request({ type: "regenerate_thread_title", thread_id: own }),
    );
    if (response.type === "thread_renamed") upsert(key, response.summary);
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
    const { key, threadId: own, client } = target(threadId);
    // The Undo names the thread on its own computer, whichever is in front
    // by the time it is pressed.
    const stable = stableThreadId(threadId, getState().focus);
    const response = await client.request({
      type: "move_thread_to_project",
      thread_id: own,
      project_path: projectPath,
    });
    if (response.type === "thread_moved") upsert(key, response.summary);
    const undoTo = options.undoTo ?? null;
    pushToast({
      variant: "success",
      title: i18n.t("sidebar:extras.moved", { project: folderName(projectPath) }),
      description: i18n.t("sidebar:extras.movedNotice"),
      ...(undoTo
        ? {
            action: {
              label: i18n.t("sidebar:extras.undo"),
              onClick: () => void moveThreadToProject(stable, undoTo),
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
    const { key, threadId: own, client } = target(threadId);
    const response = await client.request({
      type: "turn_chat_into_project",
      thread_id: own,
    });
    if (response.type === "thread_moved") upsert(key, response.summary);
    // The daemon registered the folder as a project; list it at once instead
    // of waiting for the next time the projects are read, on its own
    // computer's list (ADR-134).
    await loadProjects(key ?? undefined, { force: true });
    pushToast({ variant: "success", title: i18n.t("sidebar:extras.turnedIntoProject") });
    return true;
  } catch (error) {
    failed(i18n.t("sidebar:extras.turnIntoProjectFailed"), error);
    return false;
  }
}

/** A side question whose answer was lost: what was asked, to ask exactly that again. */
type AskedQuestion = { readonly startId: string; readonly turnId: string | null };
/** By computer, thread and question; what the daemon says takes it out (ADR-325). */
const unanswered = new Map<string, AskedQuestion>();
const UNANSWERED_MAX = 50;

/** Whether the daemon said no, and not only that it does not know: then nothing was started. */
function isRefusal(error: unknown): boolean {
  return !outcomeUnknown(error) && toProtoError(error).code !== "internal";
}

/**
 * Starts a side chat on `threadId` at `turnId` and returns the new side
 * chat's id, or `null` when the daemon refused. With no `turnId` (the
 * transcript is not loaded here) the daemon picks the latest finished turn.
 *
 * Each question has an id of its own where the daemon joins repeats. When the
 * answer is lost, the same question asked again is that one, with the turn it was
 * first asked at, and gets the side chat it may have started already.
 */
export async function startSideChat(
  threadId: ThreadId,
  turnId: string | null,
  question: string,
): Promise<ThreadId | null> {
  // The first line keeps its indentation, as a message's does (`trimMessage`).
  const trimmed = trimMessage(question);
  if (!trimmed) return null;
  let place: string | null = null;
  try {
    const { key, threadId: own, client } = target(threadId);
    let asked: AskedQuestion | undefined;
    if (client.sideChatStartIds) {
      place = JSON.stringify([key, own, trimmed]);
      asked = unanswered.get(place) ?? { startId: newStartId(), turnId };
      unanswered.set(place, asked);
      const oldest = unanswered.keys().next().value;
      if (unanswered.size > UNANSWERED_MAX && oldest !== undefined) unanswered.delete(oldest);
    }
    const from = asked ? asked.turnId : turnId;
    const response = await client.request({
      type: "start_side_chat",
      ...(asked ? { start_id: asked.startId } : {}),
      thread_id: own,
      ...(from ? { turn_id: from } : {}),
      question: trimmed,
    });
    if (place !== null) unanswered.delete(place);
    if (response.type !== "thread_forked") return null;
    // One that is in the list by now came by itself, and is newer than this answer.
    if (!sliceFor(key)?.threads[response.thread_id]) upsert(key, response.summary);
    return sameForm(threadId, key, response.thread_id);
  } catch (error) {
    if (place !== null && isRefusal(error)) unanswered.delete(place);
    failed(i18n.t("sidebar:extras.sideChatFailed"), error);
    return null;
  }
}

// ---------------------------------------------------------------------------
// The Move to project picker, opened from menus and the palette.
// ---------------------------------------------------------------------------

let movingThread: OfFront<ThreadId> | null = null;
const moveListeners = new Set<() => void>();

export function openMoveThread(threadId: ThreadId): void {
  movingThread = ofFront(threadId);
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
    () => whileFront(movingThread),
    () => null,
  );
}
