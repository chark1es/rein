/**
 * A thread that ended its turn into a wait (ADR-072).
 *
 * The daemon keeps such a thread Working and lists what it waits on in
 * `waits`: a watched pull request, subagents, a background task, a wake-up.
 * The client only words it: a waiting thread is not Done, so the list, the
 * header and notifications say Waiting until the wait wakes it, is cleared,
 * or expires. An older daemon sends no `waits`; its threads never wait here.
 */
import type { ThreadSummary, ThreadWait } from "@/gen";
import { absoluteDateTime, absoluteTime } from "@/lib/format";
import { formatList, i18n } from "@/lib/i18n";
import { isSettled, isWorking } from "@/lib/inbox";

type WaitFields = Pick<
  ThreadSummary,
  "waits" | "active_turn_id" | "section" | "tab" | "working" | "settled_override"
>;

/** The thread's waits; empty from a daemon that does not report them. */
export function threadWaits(summary: Pick<ThreadSummary, "waits">): ThreadWait[] {
  return Array.isArray(summary.waits) ? summary.waits : [];
}

/**
 * Whether the thread's turn ended and it waits on something rather than
 * being finished: no turn runs, the daemon still holds it Working, and it
 * names a wait.
 */
export function isWaiting(summary: WaitFields): boolean {
  return (
    !summary.active_turn_id &&
    isWorking(summary) &&
    !isSettled(summary) &&
    threadWaits(summary).length > 0
  );
}

function sameDay(iso: string, now: number): boolean {
  const date = new Date(iso);
  const today = new Date(now);
  return (
    date.getFullYear() === today.getFullYear() &&
    date.getMonth() === today.getMonth() &&
    date.getDate() === today.getDate()
  );
}

/** One wait in a few words: "#42", "2 subagents", "npm test", "wakes 14:05". */
export function waitLabel(wait: ThreadWait, now: number = Date.now()): string {
  switch (wait.kind) {
    case "pull_request":
      return i18n.t("thread:wait.pullRequest", { number: wait.number });
    case "subagents":
      return i18n.t("thread:wait.subagents", { count: wait.count });
    case "task":
      return wait.label?.trim() ? wait.label.trim() : i18n.t(`thread:wait.task.${wait.task}`);
    case "wakeup":
      return i18n.t("thread:wait.wakeup", {
        time: sameDay(wait.at, now) ? absoluteTime(wait.at) : absoluteDateTime(wait.at),
      });
  }
}

/**
 * What the thread waits on, short enough for a list row: the first wait, and
 * how many more there are.
 */
export function waitsPhrase(waits: ThreadWait[], now: number = Date.now()): string {
  const [first, ...rest] = waits;
  if (!first) return "";
  const label = waitLabel(first, now);
  return rest.length === 0
    ? label
    : i18n.t("thread:wait.more", { what: label, count: rest.length });
}

/** Every wait, for a tooltip or an accessible label. */
export function waitsDetail(waits: ThreadWait[], now: number = Date.now()): string {
  return formatList(
    waits.map((wait) => waitLabel(wait, now)),
    "unit",
    "short",
  );
}
