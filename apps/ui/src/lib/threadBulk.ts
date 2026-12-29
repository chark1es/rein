/**
 * Acting on many threads at once (ADR-146), after T3 Code's
 * `threadSelectionStore` (desktop), `thread-selection` (mobile) and
 * `resolveBulkThreadActions`.
 *
 * Pure rules only: what a click does to the selection, which of the
 * selected threads each bulk action applies to, and how the requests are
 * sent, one queue per computer. The store (`features/threads/selection`) and
 * the request senders (`runBulkThreadAction`) build on these.
 */
import type { ThreadSummary } from "@/gen";
import { isSettled, isSnoozed } from "@/lib/inbox";
import { canSnooze } from "@/lib/snooze";
import { moveClosed, settleRefused } from "@/lib/threadMenu";

/**
 * The threads picked in the list, by merged-list id (ADR-115), so a
 * selection can hold several computers' threads.
 *
 * `anchor` is where a Shift-click range starts. `mode` is the phone's Select
 * mode, where a tap picks a row instead of opening it; on the desktop a
 * selection lives without it, through Cmd/Ctrl-click and Shift-click.
 */
export type ThreadSelection = {
  readonly keys: ReadonlySet<string>;
  readonly anchor: string | null;
  readonly mode: boolean;
  /**
   * The rows the last Shift-click from this anchor added, so the next one can
   * take back those outside its own range.
   */
  readonly range?: ReadonlySet<string>;
};

export const NO_SELECTION: ThreadSelection = { keys: new Set(), anchor: null, mode: false };

/** Whether nothing is picked and Select mode is off. */
export function isEmptySelection(selection: ThreadSelection): boolean {
  return selection.keys.size === 0 && !selection.mode;
}

/**
 * Cmd/Ctrl-click: adds or removes one row. The open thread looks selected,
 * so the first Cmd/Ctrl-click on another row starts a selection of both
 * (T3's `toggleThread`).
 */
export function toggleSelection(
  selection: ThreadSelection,
  key: string,
  openKey: string | null = null,
): ThreadSelection {
  const next = new Set(selection.keys);
  if (next.size === 0 && !selection.mode && openKey !== null && openKey !== key) {
    next.add(openKey);
    next.add(key);
  } else if (next.has(key)) {
    next.delete(key);
  } else {
    next.add(key);
  }
  const { mode, range } = selection;
  if (next.has(key)) return { keys: next, anchor: key, mode };
  if (selection.anchor === key) return { keys: next, anchor: null, mode };
  return { keys: next, anchor: selection.anchor, mode, ...(range ? { range } : {}) };
}

/**
 * Shift-click: adds every row from the anchor to `key`, in the order the
 * list shows them. A second one from the same anchor replaces the first, so
 * clicking one row too far is put right by clicking the right one; rows picked
 * on their own stay. With nothing picked the open thread is the anchor; with
 * no anchor at all, or one the list no longer shows, only `key` is added and
 * becomes the anchor (T3's `rangeSelectTo`).
 */
export function rangeSelection(
  selection: ThreadSelection,
  key: string,
  order: readonly string[],
  openKey: string | null = null,
): ThreadSelection {
  const anchor = selection.keys.size === 0 ? (openKey ?? selection.anchor) : selection.anchor;
  const next = new Set(selection.keys);
  const from = anchor === null ? -1 : order.indexOf(anchor);
  const to = order.indexOf(key);
  if (from === -1 || to === -1) {
    next.add(key);
    return { keys: next, anchor: key, mode: selection.mode };
  }
  for (const row of selection.range ?? []) next.delete(row);
  const range = new Set<string>();
  for (const row of order.slice(Math.min(from, to), Math.max(from, to) + 1)) {
    if (next.has(row)) continue;
    next.add(row);
    range.add(row);
  }
  return { keys: next, anchor, mode: selection.mode, range };
}

/** The phone's Select mode, started from one row's menu with that row picked. */
export function startSelectMode(key?: string): ThreadSelection {
  return { keys: new Set(key === undefined ? [] : [key]), anchor: key ?? null, mode: true };
}

/**
 * Drops picked rows the list no longer has (settled on another device and
 * folded away, deleted, a computer that went away). Returns the same object
 * when nothing changed, so a store can skip a render.
 */
export function pruneSelection(
  selection: ThreadSelection,
  available: ReadonlySet<string>,
): ThreadSelection {
  let changed = false;
  const next = new Set<string>();
  for (const key of selection.keys) {
    if (available.has(key)) next.add(key);
    else changed = true;
  }
  if (!changed) return selection;
  const { mode, range } = selection;
  if (selection.anchor === null || !next.has(selection.anchor)) {
    return { keys: next, anchor: null, mode };
  }
  return { keys: next, anchor: selection.anchor, mode, ...(range ? { range } : {}) };
}

/** The ids picked, in the order the list shows them; picked rows it does not show come last. */
export function selectedInOrder(selection: ThreadSelection, order: readonly string[]): string[] {
  const shown = order.filter((key) => selection.keys.has(key));
  const rest = [...selection.keys].filter((key) => !shown.includes(key));
  return [...shown, ...rest];
}

export type BulkThreadAction = "settle" | "unsettle" | "snooze" | "wake" | "pin" | "unpin";

/** Which picked threads each bulk action applies to, in the given order. */
export type BulkPlan = Readonly<Record<BulkThreadAction, readonly string[]>>;

/**
 * One picked thread as a bulk action plans it: the id requests go to, fixed
 * to its computer (`fixedThreadId`, ADR-115) so the plan keeps naming that
 * thread whichever computer is in front, its summary, and whether its own
 * computer's daemon takes the lifecycle requests (`thread_lifecycle` 2+).
 */
export type BulkTarget = {
  readonly id: string;
  readonly thread: ThreadSummary;
  readonly lifecycle: boolean;
  /**
   * The plan's `now` on the clock of the thread's own daemon
   * (`threadDaemonNow`), for the windows that daemon measures. The plan's
   * `now` when it is not given.
   */
  readonly daemonNow?: number;
};

/**
 * What each bulk action would act on (T3's `resolveBulkThreadActions`, in
 * rein's terms), by each target's own id. A thread the daemon would refuse to
 * settle right now (a running turn, an approval, a queued message) is left
 * out of Settle rather than sent and refused, as its row offers no Settle
 * either; one that cannot be snoozed now (a guest message, a turn about to
 * start) is left out of Snooze. A snoozed thread offers Wake, as its own menu
 * does.
 */
export function planBulk(targets: readonly BulkTarget[], options: { now: number }): BulkPlan {
  const plan: Record<BulkThreadAction, string[]> = {
    settle: [],
    unsettle: [],
    snooze: [],
    wake: [],
    pin: [],
    unpin: [],
  };
  for (const { id, thread, lifecycle, daemonNow } of targets) {
    if (isSettled(thread)) plan.unsettle.push(id);
    else if (!(lifecycle && settleRefused(thread))) plan.settle.push(id);
    // Still on this device's clock, though the daemon enforces the wake on its
    // own (it refuses a past `until` and drops `snoozed_until` once its clock
    // passes it): with skew, Wake shows that much early or late. A follow-up.
    if (isSnoozed(thread, options.now)) plan.wake.push(id);
    else if (canSnooze(thread, daemonNow ?? options.now)) plan.snooze.push(id);
    if (moveClosed(thread)) continue;
    if (thread.pinned) plan.unpin.push(id);
    else plan.pin.push(id);
  }
  return plan;
}

/** One thread a bulk action did not reach, and the computer's reason. */
export type BulkFailure = { id: string; machine: string | null; message: string };

export type BulkOutcome = {
  /** The threads the daemons accepted, in the order they were asked for. */
  done: string[];
  failed: BulkFailure[];
  /**
   * The threads whose request was written but got no answer: each may have
   * changed, and shows it if it did (ADR-210). Never counted as failed.
   */
  unclear: BulkFailure[];
};

/**
 * How many requests of one bulk action wait on a computer at once, where the
 * order they land in does not matter: enough that a slow link costs a few
 * round trips instead of one per thread.
 */
export const BULK_AT_ONCE = 4;

/**
 * Sends one request per thread, a queue per computer: each computer gets its
 * own threads in the order given, `atOnce` at a time, and the computers run
 * side by side, so a slow or offline computer never holds up another. A
 * failure stops nothing; every thread is tried and its answer kept.
 */
export async function runPerComputer(
  ids: readonly string[],
  machineOf: (id: string) => string | null,
  run: (id: string) => Promise<{ ok: boolean; message?: string; unclear?: boolean }>,
  atOnce = 1,
): Promise<BulkOutcome> {
  const queues = new Map<string | null, string[]>();
  for (const id of ids) {
    const machine = machineOf(id);
    const queue = queues.get(machine);
    if (queue) queue.push(id);
    else queues.set(machine, [id]);
  }
  const accepted = new Set<string>();
  const failed: BulkFailure[] = [];
  const unclear: BulkFailure[] = [];
  await Promise.all(
    [...queues].flatMap(([machine, queue]) => {
      const work = async () => {
        const id = queue.shift();
        if (id === undefined) return;
        let answer: { ok: boolean; message?: string; unclear?: boolean };
        try {
          answer = await run(id);
        } catch (error) {
          answer = { ok: false, message: error instanceof Error ? error.message : String(error) };
        }
        if (answer.ok) accepted.add(id);
        else
          (answer.unclear ? unclear : failed).push({ id, machine, message: answer.message ?? "" });
        await work();
      };
      return Array.from({ length: Math.min(atOnce, queue.length) }, work);
    }),
  );
  const order = new Map(ids.map((id, index) => [id, index]));
  const byOrder = (a: BulkFailure, b: BulkFailure) =>
    (order.get(a.id) ?? 0) - (order.get(b.id) ?? 0);
  failed.sort(byOrder);
  unclear.sort(byOrder);
  return { done: ids.filter((id) => accepted.has(id)), failed, unclear };
}

/**
 * The failures grouped by computer, for one plain notice: how many threads
 * each computer refused and its first reason (the rest are usually the
 * same one). In the order the computers first failed.
 */
export function failuresByComputer(
  failed: readonly BulkFailure[],
): Array<{ machine: string | null; count: number; message: string }> {
  const out = new Map<string | null, { machine: string | null; count: number; message: string }>();
  for (const failure of failed) {
    const entry = out.get(failure.machine);
    if (entry) {
      entry.count += 1;
      if (!entry.message) entry.message = failure.message;
    } else {
      out.set(failure.machine, { machine: failure.machine, count: 1, message: failure.message });
    }
  }
  return [...out.values()];
}
