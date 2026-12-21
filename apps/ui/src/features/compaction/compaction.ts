/**
 * Compact now (ADR-245): `/compact [focus]` typed in a thread's composer, or
 * the `/` menu's Compact now, asks the thread's computer to compact the
 * conversation. A harness that compacts in place gets its own compaction
 * (queued like a message); any other gets a rein compaction, and its next
 * message starts a fresh session with the checkpoint.
 *
 * The machine's Labs switch lives in `settingsStore.ts`: Settings never
 * loads the composer's strings, and the thread never loads Settings'.
 */

import type { CompactionOwner, ThreadId } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { pushToast, threadTarget } from "@/lib/store/appStore";

/**
 * The focus of a `/compact` command: `""` for a bare `/compact`, the text
 * after it otherwise, and `null` for anything else.
 */
export function parseCompactCommand(text: string): string | null {
  const trimmed = text.trim();
  if (!trimmed.startsWith("/compact")) return null;
  const rest = trimmed.slice("/compact".length);
  if (rest !== "" && !/^\s/.test(rest)) return null;
  return rest.trim();
}

/**
 * Asks the thread's computer to compact it. Returns who compacts, or `null`
 * when it was refused (a toast says why).
 */
export async function compactThread(
  threadId: ThreadId,
  focus: string | null,
): Promise<CompactionOwner | null> {
  try {
    const { client, threadId: own } = threadTarget(threadId);
    if (!client) throw new Error(i18n.t("shell:errors.notConnected.message"));
    const trimmed = focus?.trim();
    const response = await client.request({
      type: "compact_thread",
      thread_id: own,
      ...(trimmed ? { focus: trimmed } : {}),
    });
    if (response.type !== "compact_started") return null;
    pushToast({
      variant: "success",
      title:
        response.owner === "rein"
          ? i18n.t("composer:compact.startedFresh")
          : i18n.t("composer:compact.started"),
    });
    return response.owner;
  } catch (error) {
    pushToast({
      variant: "error",
      title: i18n.t("composer:compact.failed"),
      description: errorWords(toProtoError(error)).message,
    });
    return null;
  }
}
