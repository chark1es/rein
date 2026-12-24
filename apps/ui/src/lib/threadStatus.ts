import type { ThreadSummary } from "@/gen";
import { tokensPerSecond } from "@/lib/format";
import { formatNumber } from "@/lib/i18n";
import type enSidebar from "@/lib/i18n/locales/en/sidebar.json";
import { isSettled, isUnread, isWorking } from "@/lib/inbox";
import { isWaiting, threadWaits, waitsDetail, waitsPhrase } from "@/lib/waits";

type StatusKey = keyof typeof enSidebar.row.status;

/**
 * A thread's status as a catalogue key (`sidebar:row.status`) and tone; the
 * sidebar's row and the host map's panel word it. It is the
 * row's only word for its state, so a host that went away is said over work it
 * can no longer confirm, as the thread's glyph does (glyphForThread).
 */
export function statusFor(
  thread: ThreadSummary,
  hostOnline: boolean,
): {
  key: StatusKey;
  tone: string;
  rate?: string;
  what?: string;
  detail?: string;
} {
  const critical =
    thread.agent_state === "awaiting_approval" ||
    thread.agent_state === "error" ||
    thread.agent_state === "unreachable";
  if (!hostOnline && isWorking(thread) && thread.agent_state !== "done") {
    return { key: "unreachable", tone: "danger" };
  }
  if ((thread.pending_guest_requests ?? 0) > 0 && !critical) {
    return { key: "request", tone: "you" };
  }
  // A turn that ended into a wait says what it waits on, quietly (ADR-078).
  if (!critical && isWaiting(thread)) {
    if (!hostOnline) return { key: "unreachable", tone: "danger" };
    const waits = threadWaits(thread);
    return { key: "waiting", tone: "wait", what: waitsPhrase(waits), detail: waitsDetail(waits) };
  }
  switch (thread.agent_state) {
    case "awaiting_approval":
      return { key: "needsApproval", tone: "you" };
    case "error":
      return { key: "failed", tone: "danger" };
    case "unreachable":
      return { key: "unreachable", tone: "danger" };
    case "queued":
      return { key: "queued", tone: "" };
    case "scheduled":
      return { key: "scheduled", tone: "warn" };
    case "rate_limited":
      return thread.needs_attention
        ? { key: "limitedNeedsYou", tone: "warn" }
        : { key: "limited", tone: "warn" };
    case "done":
      if (isSettled(thread)) return { key: "settled", tone: "" };
      return isUnread(thread) ? { key: "unread", tone: "you" } : { key: "done", tone: "" };
    case "idle":
      return { key: isSettled(thread) ? "settled" : "idle", tone: "" };
    case "running_tool": {
      const rate = tokensPerSecond(thread.usage.tps);
      return rate === "—"
        ? { key: "running", tone: "" }
        : { key: "runningRate", tone: "", rate: formatNumber(Number(rate)) };
    }
    case "thinking":
      return { key: "thinking", tone: "" };
    case "searching":
      return { key: "searching", tone: "" };
    case "reading":
      return { key: "reading", tone: "" };
    case "editing":
      return { key: "editing", tone: "" };
  }
}
