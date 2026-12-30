/**
 * A thread that ended its turn into a wait (ADR-078).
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

/**
 * Whether Stop can end any of the thread's waits. The daemon's Stop with no
 * turn running ends the agent's marks, the harness's own work and wake-up
 * holds, and pull request watches; a scheduled wake-up stays until it is
 * deleted and subagents until they are stopped, so a thread waiting only on
 * those offers no Stop that would do nothing.
 */
export function canStopWaiting(summary: WaitFields): boolean {
  return (
    isWaiting(summary) &&
    threadWaits(summary).some(
      (wait) =>
        wait.kind === "pull_request" ||
        wait.kind === "task" ||
        (wait.kind === "wakeup" && !wait.scheduled_task_id),
    )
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

/** The longest task label a row shows before it is cut. */
export const WAIT_LABEL_MAX = 40;

/** A label cut to `max` characters, ending in an ellipsis when it was cut. */
export function clipLabel(text: string, max: number = WAIT_LABEL_MAX): string {
  const chars = Array.from(text.trim());
  if (chars.length <= max) return chars.join("");
  return `${chars
    .slice(0, max - 1)
    .join("")
    .trimEnd()}\u2026`;
}

/** One wait in a few words: "#42", "2 subagents", "npm test", "wakes 14:05". */
export function waitLabel(wait: ThreadWait, now: number = Date.now()): string {
  switch (wait.kind) {
    case "pull_request":
      return i18n.t("threadShell:wait.pullRequest", { number: wait.number });
    case "subagents":
      return i18n.t("threadShell:wait.subagents", { count: wait.count });
    case "task":
      return wait.label?.trim()
        ? clipLabel(wait.label)
        : i18n.t(`threadShell:wait.task.${wait.task}`);
    case "wakeup":
      return i18n.t("threadShell:wait.wakeup", {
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
    : i18n.t("threadShell:wait.more", { what: label, count: rest.length });
}

/** Every wait, for a tooltip or an accessible label. */
export function waitsDetail(waits: ThreadWait[], now: number = Date.now()): string {
  return formatList(
    waits.map((wait) => waitLabel(wait, now)),
    "unit",
    "short",
  );
}
