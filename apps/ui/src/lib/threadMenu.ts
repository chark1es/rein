/**
 * Which lifecycle actions a thread's menu offers, as T3 Code's
 * `threadActionMenu.logic.ts` decides them: Pin or Unpin, Settle or
 * Un-settle, Snooze or Wake, and Auto-settle behavior with the current choice
 * checked. The row menu, its hover action, the thread header and the command
 * palette all read this, so they never disagree.
 */
import type { ThreadSummary } from "@/gen";
import { isArchived, isSettled, isSnoozed, isWorking } from "@/lib/inbox";
import { canSnooze } from "@/lib/snooze";

/** A move has already taken its copy of the pin and group. */
export function moveClosed(thread: ThreadSummary): boolean {
  const state = thread.computer_move?.phase.state;
  return state === "departing" || state === "departed";
}

export type ThreadMenuModel = {
  pin: "pin" | "unpin";
  settle: "settle" | "unsettle";
  /**
   * Archive, or Restore in place of the settle action; `null` for a subagent
   * or side chat, which lists under its thread.
   */
  archive: "archive" | "unarchive" | null;
  /** Wake replaces Snooze while the thread is snoozed. */
  snooze: "snooze" | "wake";
  /** Snoozing would be refused right now (a guest message, a queued turn, the archive). */
  snoozeDisabled: boolean;
  /**
   * The per-thread auto-settle choice, or `null` when the daemon is older
   * than ADR-056 and cannot store one.
   */
  autoSettle: "follow" | "never" | null;
  /** Guest sharing is offered on threads that are not settled. */
  share: boolean;
  /**
   * The one action the row offers on hover, by section (T3's row action), or
   * `null` while the daemon would refuse it (`settleRefused`). The menu still
   * offers Settle, so the person learns why from the daemon.
   */
  rowAction: "settle" | "unsettle" | "wake" | null;
};

export function threadMenuModel(
  thread: ThreadSummary,
  options: {
    now: number;
    lifecycle: boolean;
    /**
     * `now` on the clock of the daemon that holds the thread
     * (`threadDaemonNow`), which the queued-turn window is measured on. `now`
     * when it is not given.
     */
    daemonNow?: number;
  },
): ThreadMenuModel {
  const settled = isSettled(thread);
  // Still on this device's clock, though the daemon enforces the wake on its
  // own (it refuses a past `until` and drops `snoozed_until` once its clock
  // passes it): with skew, Wake shows that much early or late. A follow-up.
  const snoozed = isSnoozed(thread, options.now);
  const archived = isArchived(thread);
  const listed = thread.parent_thread_id == null && thread.side_chat_of == null;
  return {
    pin: thread.pinned ? "unpin" : "pin",
    settle: settled ? "unsettle" : "settle",
    archive: archived ? "unarchive" : listed ? "archive" : null,
    snooze: snoozed ? "wake" : "snooze",
    snoozeDisabled: !snoozed && (archived || !canSnooze(thread, options.daemonNow ?? options.now)),
    autoSettle: options.lifecycle ? (thread.auto_settle_disabled_at ? "never" : "follow") : null,
    share: !settled,
    rowAction: threadRowAction(thread, { snoozed, lifecycle: options.lifecycle }),
  };
}

/** {@link ThreadMenuModel.rowAction}, for a row, which is told whether its thread is snoozed. */
export function threadRowAction(
  thread: ThreadSummary,
  options: { snoozed: boolean; lifecycle: boolean },
): ThreadMenuModel["rowAction"] {
  if (options.snoozed) return "wake";
  if (isSettled(thread)) return "unsettle";
  return options.lifecycle && settleRefused(thread) ? null : "settle";
}

/**
 * Whether the daemon would refuse a manual settle now (`settle_thread_with`):
 * a turn is working or queued, an approval or a question waits, a message the
 * person typed waits in the queue, or a usage-limit pause still holds a
 * parked prompt. A pause whose turn already ended may settle; the daemon
 * cancels its auto-resume. An older daemon moves tabs instead and refuses
 * none of these.
 *
 * The summary counts queued rows without saying which were typed, so any
 * queued row counts; the menu still offers Settle, and the daemon cancels an
 * automatic row when it settles. A parked prompt keeps its turn active
 * through the pause, so a paused thread with an active turn is holding one.
 */
export function settleRefused(thread: ThreadSummary): boolean {
  return (
    isWorking(thread) ||
    thread.active_turn_id != null ||
    thread.queued_count > 0 ||
    thread.agent_state === "queued" ||
    thread.agent_state === "awaiting_approval"
  );
}
