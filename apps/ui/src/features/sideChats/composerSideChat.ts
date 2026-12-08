/**
 * `/btw <question>` and `/side <question>` typed in a thread's composer ask
 * the question in a side chat instead of the thread (T3, ADR-112).
 */

import { startSideChat } from "@/features/threads/extras";
import type { ThreadSummary } from "@/gen";
import { i18n } from "@/lib/i18n";
import { getState } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";
import { openSideChatAsk, showSideChat } from "./sideChatStore";
import { parseSideChatCommand, sideChatStart } from "./sideChats";

/**
 * What a send did with a side-chat command: `"none"` when the text is not one
 * (send it as usual), `"asked"` when the side chat started or the ask dialog
 * opened (clear the box), `"kept"` when it could not start (keep the text).
 */
export type SideChatSend = "none" | "asked" | "kept";

export async function sendAsSideChat(
  thread: ThreadSummary,
  text: string,
  supported: boolean,
): Promise<SideChatSend> {
  const question = parseSideChatCommand(text);
  if (question === null || !supported || thread.side_chat_of != null) return "none";
  if (!question) {
    openSideChatAsk(thread.thread_id);
    return "asked";
  }
  // Before the transcript loads, the daemon picks the turn.
  const start = sideChatStart(getState().logs[thread.thread_id]?.turns);
  if (start === "none") {
    pushToast({ variant: "error", title: i18n.t("thread:sideChat.noFinishedTurn") });
    return "kept";
  }
  const id = await startSideChat(thread.thread_id, start, question);
  if (!id) return "kept";
  showSideChat(thread.thread_id, id);
  return "asked";
}
