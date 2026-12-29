import { describe, expect, it } from "vitest";

import type { ThreadSummary } from "@/gen";
import { threadSummary } from "@/test/threadSummary";
import {
  failuresByComputer,
  NO_SELECTION,
  planBulk,
  pruneSelection,
  rangeSelection,
  runPerComputer,
  selectedInOrder,
  startSelectMode,
  type ThreadSelection,
  toggleSelection,
} from "./threadBulk";

const NOW = Date.parse("2026-01-01T12:00:00.000Z");
const keys = (selection: ThreadSelection) => [...selection.keys].sort();

describe("toggleSelection", () => {
  it("starts a selection of the open thread and the clicked row", () => {
    const next = toggleSelection(NO_SELECTION, "b", "a");
    expect(keys(next)).toEqual(["a", "b"]);
    expect(next.anchor).toBe("b");
  });

  it("picks only the clicked row when it is the open thread, or nothing is open", () => {
    expect(keys(toggleSelection(NO_SELECTION, "a", "a"))).toEqual(["a"]);
    expect(keys(toggleSelection(NO_SELECTION, "a", null))).toEqual(["a"]);
  });

  it("removes a picked row and lets go of it as the anchor", () => {
    const picked = toggleSelection(toggleSelection(NO_SELECTION, "a"), "b");
    const next = toggleSelection(picked, "b");
    expect(keys(next)).toEqual(["a"]);
    expect(next.anchor).toBe(null);
  });

  it("never adds the open thread in Select mode", () => {
    const next = toggleSelection(startSelectMode(), "b", "a");
    expect(keys(next)).toEqual(["b"]);
    expect(next.mode).toBe(true);
  });
});

describe("rangeSelection", () => {
  const order = ["a", "b", "c", "d", "e"];

  it("adds every row from the anchor to the clicked row, either way", () => {
    const anchored = toggleSelection(NO_SELECTION, "b");
    expect(keys(rangeSelection(anchored, "d", order))).toEqual(["b", "c", "d"]);
    const below = toggleSelection(NO_SELECTION, "d");
    expect(keys(rangeSelection(below, "a", order))).toEqual(["a", "b", "c", "d"]);
  });

  it("keeps the anchor, so a second Shift-click grows from the same row", () => {
    const anchored = toggleSelection(NO_SELECTION, "b");
    const once = rangeSelection(anchored, "c", order);
    const twice = rangeSelection(once, "e", order);
    expect(twice.anchor).toBe("b");
    expect(keys(twice)).toEqual(["b", "c", "d", "e"]);
  });

  it("takes back what a Shift-click too far added, and nothing else", () => {
    const picked = toggleSelection(toggleSelection(NO_SELECTION, "e"), "b");
    const tooFar = rangeSelection(picked, "d", order);
    expect(keys(tooFar)).toEqual(["b", "c", "d", "e"]);
    expect(keys(rangeSelection(tooFar, "c", order))).toEqual(["b", "c", "e"]);
    // To the other side of the anchor: none of the first range is left.
    expect(keys(rangeSelection(tooFar, "a", order))).toEqual(["a", "b", "e"]);
  });

  it("keeps an earlier range once another row became the anchor", () => {
    const first = rangeSelection(toggleSelection(NO_SELECTION, "a"), "b", order);
    const second = rangeSelection(toggleSelection(first, "d"), "e", order);
    expect(keys(second)).toEqual(["a", "b", "d", "e"]);
    expect(keys(rangeSelection(second, "d", order))).toEqual(["a", "b", "d"]);
  });

  it("starts from the open thread when nothing is picked", () => {
    expect(keys(rangeSelection(NO_SELECTION, "c", order, "a"))).toEqual(["a", "b", "c"]);
  });

  it("adds only the clicked row when the anchor is not listed", () => {
    const anchored = toggleSelection(NO_SELECTION, "gone");
    const next = rangeSelection(anchored, "c", order);
    expect(keys(next)).toEqual(["c", "gone"]);
    expect(next.anchor).toBe("c");
  });
});

describe("pruneSelection", () => {
  it("drops rows the list no longer has, and the anchor with them", () => {
    const picked = toggleSelection(toggleSelection(NO_SELECTION, "a"), "b");
    const next = pruneSelection(picked, new Set(["a"]));
    expect(keys(next)).toEqual(["a"]);
    expect(next.anchor).toBe(null);
  });

  it("returns the same selection when nothing left", () => {
    const picked = toggleSelection(NO_SELECTION, "a");
    expect(pruneSelection(picked, new Set(["a", "b"]))).toBe(picked);
  });
});

it("lists the picked rows in the list's order", () => {
  const picked = toggleSelection(toggleSelection(toggleSelection(NO_SELECTION, "c"), "a"), "x");
  expect(selectedInOrder(picked, ["a", "b", "c"])).toEqual(["a", "c", "x"]);
});

describe("planBulk", () => {
  // An idle thread that has run before: nothing holds it.
  const idle = (patch: Parameters<typeof threadSummary>[0]) =>
    threadSummary({ tab: "done", section: "active", working: false, ...patch });
  const plan = (threads: readonly ThreadSummary[], lifecycle = true) =>
    planBulk(
      threads.map((thread) => ({ id: thread.thread_id, thread, lifecycle })),
      { now: NOW },
    );

  it("leaves closed source copies out of pin and unpin", () => {
    const move = { id: "m", name: "Studio", computer: "studio", project_id: "repo" };
    const result = plan([
      idle({ thread_id: "a", computer_move: { ...move, phase: { state: "departing" } } }),
      idle({
        thread_id: "b",
        pinned: true,
        computer_move: { ...move, phase: { state: "departed", thread_id: "there" } },
      }),
    ]);
    expect(result.pin).toEqual([]);
    expect(result.unpin).toEqual([]);
  });

  it("splits a mixed selection by what each thread allows", () => {
    const result = plan([
      idle({ thread_id: "active" }),
      idle({ thread_id: "settled", settled_override: "settled", section: "settled" }),
      idle({ thread_id: "pinned", pinned: true, section: "pinned" }),
      idle({
        thread_id: "snoozed",
        snoozed_until: "2026-01-02T09:00:00.000Z",
        section: "snoozed",
      }),
    ]);
    expect(result.settle).toEqual(["active", "pinned", "snoozed"]);
    expect(result.unsettle).toEqual(["settled"]);
    expect(result.wake).toEqual(["snoozed"]);
    expect(result.snooze).toEqual(["active", "settled", "pinned"]);
    expect(result.pin).toEqual(["active", "settled", "snoozed"]);
    expect(result.unpin).toEqual(["pinned"]);
  });

  it("leaves out of Settle a thread the daemon would refuse, as its row does", () => {
    const running = idle({ thread_id: "running", agent_state: "thinking", working: true });
    const waiting = idle({ thread_id: "waiting", agent_state: "awaiting_approval" });
    expect(plan([running, waiting]).settle).toEqual([]);
    // An older daemon moves tabs and refuses none of these.
    expect(plan([running, waiting], false).settle).toEqual(["running", "waiting"]);
  });

  it("plans by each target's own id and its own computer's daemon", () => {
    // Two computers each have a `t_1`; the plan must keep them apart.
    const front = idle({ thread_id: "t_1", agent_state: "thinking", working: true });
    const laptop = idle({ thread_id: "t_1", agent_state: "thinking", working: true });
    const result = planBulk(
      [
        { id: "t_1@@machine:desk", thread: front, lifecycle: true },
        // An older daemon on the laptop moves tabs and refuses no settle.
        { id: "t_1@@machine:laptop", thread: laptop, lifecycle: false },
      ],
      { now: NOW },
    );
    expect(result.settle).toEqual(["t_1@@machine:laptop"]);
    expect(result.pin).toEqual(["t_1@@machine:desk", "t_1@@machine:laptop"]);
  });

  it("measures each thread's queued-turn window on its own daemon's clock", () => {
    // The laptop's clock runs 5 minutes behind this device's. A message it
    // stamped a minute ago (its clock) is still about to start its turn
    // there, so its daemon would refuse a snooze; this device's clock alone
    // would call it 6 minutes old and offer Snooze.
    const sent = idle({
      thread_id: "t_1",
      last_user_message_at: new Date(NOW - 6 * 60_000).toISOString(),
    });
    const target = { id: "t_1@@machine:laptop", thread: sent, lifecycle: true };
    expect(planBulk([target], { now: NOW }).snooze).toEqual(["t_1@@machine:laptop"]);
    expect(planBulk([{ ...target, daemonNow: NOW - 5 * 60_000 }], { now: NOW }).snooze).toEqual([]);
  });

  it("leaves out of Snooze a thread with a guest message waiting", () => {
    const guest = idle({ thread_id: "guest", pending_guest_requests: 1 });
    expect(plan([guest]).snooze).toEqual([]);
  });
});

describe("runPerComputer", () => {
  /** A request that answers when `release` is called, recording its start. */
  function gate() {
    const started: string[] = [];
    const waiting = new Map<string, (answer: { ok: boolean; message?: string }) => void>();
    const run = (id: string) =>
      new Promise<{ ok: boolean; message?: string }>((resolve) => {
        started.push(id);
        waiting.set(id, resolve);
      });
    const release = (id: string, answer: { ok: boolean; message?: string } = { ok: true }) => {
      waiting.get(id)?.(answer);
      waiting.delete(id);
    };
    return { started, run, release };
  }
  const machineOf = (id: string) => id.split(":")[0] ?? null;
  const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

  it("sends each computer its own threads in order, and the computers side by side", async () => {
    const { started, run, release } = gate();
    const done = runPerComputer(["a:1", "b:1", "a:2", "b:2"], machineOf, run);
    await flush();
    // One request in flight per computer: a's second waits for a's first.
    expect(started).toEqual(["a:1", "b:1"]);
    release("b:1");
    await flush();
    expect(started).toEqual(["a:1", "b:1", "b:2"]);
    release("b:2");
    release("a:1");
    await flush();
    expect(started).toEqual(["a:1", "b:1", "b:2", "a:2"]);
    release("a:2");
    expect((await done).done).toEqual(["a:1", "b:1", "a:2", "b:2"]);
  });

  it("keeps no more than the given number of requests waiting on one computer", async () => {
    const { started, run, release } = gate();
    const ids = ["a:1", "a:2", "a:3", "a:4", "a:5", "a:6", "b:1"];
    const done = runPerComputer(ids, machineOf, run, 4);
    await flush();
    expect(started).toEqual(["a:1", "a:2", "a:3", "a:4", "b:1"]);
    // Whichever answers first makes room for the next one, in order.
    release("a:3");
    await flush();
    expect(started.slice(5)).toEqual(["a:5"]);
    release("a:1", { ok: false, message: "refused" });
    await flush();
    expect(started.slice(6)).toEqual(["a:6"]);
    for (const id of ids) release(id);
    const outcome = await done;
    expect(outcome.done).toEqual(["a:2", "a:3", "a:4", "a:5", "a:6", "b:1"]);
    expect(outcome.failed.map((failure) => failure.id)).toEqual(["a:1"]);
  });

  it("keeps going after a failure and reports each one with its computer", async () => {
    const outcome = await runPerComputer(
      ["a:1", "b:1", "a:2", "b:2", "b:3"],
      machineOf,
      async (id) => {
        if (id === "b:1" || id === "b:3") return { ok: false, message: "atlas is offline" };
        if (id === "a:2") throw new Error("refused: a turn is running");
        return { ok: true };
      },
    );
    expect(outcome.done).toEqual(["a:1", "b:2"]);
    expect(outcome.failed).toEqual([
      { id: "b:1", machine: "b", message: "atlas is offline" },
      { id: "a:2", machine: "a", message: "refused: a turn is running" },
      { id: "b:3", machine: "b", message: "atlas is offline" },
    ]);
    expect(failuresByComputer(outcome.failed)).toEqual([
      { machine: "b", count: 2, message: "atlas is offline" },
      { machine: "a", count: 1, message: "refused: a turn is running" },
    ]);
  });
});
