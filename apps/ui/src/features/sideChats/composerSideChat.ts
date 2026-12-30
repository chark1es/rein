/**
 * `/btw <question>` and `/side <question>` typed in a thread's composer ask
 * the question in a side chat instead of the thread (T3, ADR-112).
 */

import { startSideChat } from "@/features/threads/extras";
import type { ThreadSummary } from "@/gen";
import { i18n } from "@/lib/i18n";
import { getState, openWhereStarted, screenMark, threadTarget } from "@/lib/store/appStore";
import { stableThreadId } from "@/lib/store/machines";
import { pushToast } from "@/lib/toast";
import { showSideChat } from "./navigation";
import { openSideChatAsk } from "./sideChatStore";
import { parseSideChatCommand, sideChatStart } from "./sideChats";

/**
 * What a send did with a side-chat command: `"none"` when the text is not one
 * (send it as usual), `"asked"` when the side chat started or the ask dialog
 * opened (clear the box), `"kept"` when it could not start (keep the text):
 * inside a side chat, on a daemon without side chats, or when the start failed.
 */
export type SideChatSend = "none" | "asked" | "kept";

export async function sendAsSideChat(
  thread: ThreadSummary,
  text: string,
  supported: boolean,
): Promise<SideChatSend> {
  const question = parseSideChatCommand(text);
  if (question === null) return "none";
  // Sent as is, the agent would read the command as part of a message. Keep
  // the text and say why nothing was asked.
  if (thread.side_chat_of != null) {
    pushToast({ variant: "error", title: i18n.t("thread:sideChat.notInSideChat") });
    return "kept";
  }
  if (!supported) {
    pushToast({ variant: "error", title: i18n.t("thread:sideChat.unsupported") });
    return "kept";
  }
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
  // A person who opened something else while it started stays there.
  const mark = screenMark();
  // The thread's computer, named before the wait: a person who brings another
  // computer to the front meanwhile opens it from the toast on its own one.
  const { key } = threadTarget(thread.thread_id);
  const id = await startSideChat(thread.thread_id, start, question);
  if (!id) return "kept";
  openWhereStarted(
    mark,
    id,
    { title: i18n.t("thread:sideChat.ready"), openLabel: i18n.t("thread:sideChat.open") },
    () => showSideChat(stableThreadId(thread.thread_id, key), stableThreadId(id, key)),
  );
  return "asked";
}
