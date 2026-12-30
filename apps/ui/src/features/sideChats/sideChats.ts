/**
 * Side chats (ADR-112): a quick question about a thread, asked in a fork that
 * stays nested under it. These helpers are pure so the rules are tested
 * without rendering a panel.
 */
import type { ThreadSummary } from "@/gen";
import { forkableTurn } from "@/lib/fork";
import { trimMessage } from "@/lib/messageText";
import type { StreamTurn } from "@/lib/store/projection";

/** The commands that start a side chat from a thread's composer (T3's `/side`, `/btw`). */
export const SIDE_CHAT_COMMANDS = ["btw", "side"] as const;

/**
 * The question in `/btw <question>` or `/side <question>`, or `null` when the
 * text is not one of those commands. A bare command (no question) is `""`.
 */
export function parseSideChatCommand(text: string): string | null {
  const match = /^\/(btw|side)(?:(?=\s)[^\S\n]*([\s\S]*))?$/i.exec(text.trimStart());
  if (!match) return null;
  // Pasted under the command, the first line keeps its indentation.
  return trimMessage(match[2] ?? "");
}

/** A thread's side chats, newest first. */
export function sideChatsOf(
  threads: Readonly<Record<string, ThreadSummary>>,
  parentId: string,
): ThreadSummary[] {
  return Object.values(threads)
    .filter((thread) => thread.side_chat_of === parentId)
    .sort((a, b) => createdAt(b) - createdAt(a));
}

function createdAt(thread: ThreadSummary): number {
  return Date.parse(thread.created_at ?? thread.last_activity) || 0;
}

/**
 * The side chat the panel shows for `parentId`: the one the person picked
 * (`null` picked the ask form), or until they pick, one waiting for an
 * answer from them, else the newest. `null` shows the ask form.
 */
export function shownSideChat(
  threads: Readonly<Record<string, ThreadSummary>>,
  parentId: string,
  chosen: string | null | undefined,
): ThreadSummary | null {
  if (chosen === null) return null;
  if (chosen !== undefined) return threads[chosen] ?? null;
  const sideChats = sideChatsOf(threads, parentId);
  return sideChats.find((side) => side.agent_state === "awaiting_approval") ?? sideChats[0] ?? null;
}

/** Whether a thread is a side chat (never a top-level row). */
export function isSideChat(thread: Pick<ThreadSummary, "side_chat_of">): boolean {
  return thread.side_chat_of != null;
}

/**
 * The newest finished turn of a thread, which a side chat can start from
 * while a later turn is still running. `null` when nothing has finished yet.
 */
export function latestFinishedTurn(turns: StreamTurn[]): string | null {
  const ordered = turns
    .map((turn, index) => {
      const cueIndex = turn.forkTurnId
        ? index
        : turns.findIndex((candidate) => candidate.forkTurnId === turn.id);
      return { turn, position: cueIndex >= 0 ? cueIndex : index };
    })
    .sort(
      (a, b) =>
        b.position - a.position ||
        Number(b.turn.id.startsWith("cue:")) - Number(a.turn.id.startsWith("cue:")),
    );
  for (const { turn } of ordered) {
    const id = forkableTurn(turn, turns);
    if (id) return id;
  }
  return null;
}

/**
 * Where a side chat starts from, given what this device has of the thread:
 * the newest finished turn when one is loaded; `null` to let the daemon pick
 * it (the transcript is not loaded here); `"none"` when the loaded transcript
 * shows nothing has finished yet.
 */
export function sideChatStart(turns: StreamTurn[] | undefined): string | null | "none" {
  if (!turns || turns.length === 0) return null;
  return latestFinishedTurn(turns) ?? "none";
}

/**
 * The side chat's own turns: everything after the parent history it copied.
 * The copy keeps the parent's turn ids, so the turn it was forked at marks
 * the end of the copy.
 */
export function sideChatTurns(turns: StreamTurn[], forkTurnId: string | null): StreamTurn[] {
  if (!forkTurnId) return turns;
  let end = -1;
  turns.forEach((turn, index) => {
    if (turn.id === forkTurnId || turn.forkTurnId === forkTurnId) end = index;
  });
  return turns.slice(end + 1);
}

/** The text a side-chat reply brings back to the parent's composer. */
export function lastReplyText(turn: StreamTurn): string | null {
  for (let index = turn.items.length - 1; index >= 0; index -= 1) {
    const item = turn.items[index];
    if (item?.kind === "message" && item.role === "assistant" && item.text.trim()) {
      return item.text;
    }
  }
  return null;
}

/** Where a side question about a thread is kept until it is asked, here or in the dialog. */
export function sideQuestion(thread: Pick<ThreadSummary, "host" | "thread_id">): string[] {
  return ["side-question", thread.host, thread.thread_id];
}
