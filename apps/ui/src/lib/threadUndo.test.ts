import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  beginUndoClaim,
  currentUndoNotice,
  executeThreadUndo,
  invalidateUndo,
  planThreadUndo,
  releaseUndoShortcut,
  resetThreadUndo,
  setUndoNoticeView,
  showUndoNotice,
  showUndoNotices,
  type ThreadUndoStep,
  UNDO_WINDOW_MS,
  type UndoNotice,
  undoClaimsShortcut,
  undoLatestThreadAction,
} from "./threadUndo";

describe("planThreadUndo", () => {
  it("wakes a snoozed thread", () => {
    expect(planThreadUndo("snooze")).toEqual([{ action: "unsnooze" }]);
    expect(planThreadUndo("snooze", { snoozedUntil: null })).toEqual([{ action: "unsnooze" }]);
  });

  it("restores the snooze a second snooze replaced", () => {
    expect(planThreadUndo("snooze", { snoozedUntil: "2026-01-02T09:00:00.000Z" })).toEqual([
      { action: "snooze", snoozedUntil: "2026-01-02T09:00:00.000Z" },
    ]);
  });

  it("re-pins an unpinned thread with its key, then restores its snooze", () => {
    expect(
      planThreadUndo("unpin", {
        pinnedAt: "2026-01-01T09:00:00.000Z",
        pinOrderKey: "n",
        snoozedUntil: "2026-01-02T09:00:00.000Z",
      }),
    ).toEqual([
      { action: "pin", orderKey: "n" },
      { action: "snooze", snoozedUntil: "2026-01-02T09:00:00.000Z" },
    ]);
  });

  it("un-settles with the old unsettled_at, then restores the pin and the snooze", () => {
    expect(
      planThreadUndo("settle", {
        pinnedAt: "2026-01-01T09:00:00.000Z",
        pinOrderKey: "c",
        activeOrderKey: "m",
        unsettledAt: "2026-01-01T08:00:00.000Z",
        snoozedUntil: "2026-01-02T09:00:00.000Z",
      }),
    ).toEqual([
      { action: "unsettle", restoreUnsettledAt: "2026-01-01T08:00:00.000Z" },
      { action: "pin", orderKey: "c" },
      { action: "snooze", snoozedUntil: "2026-01-02T09:00:00.000Z" },
    ]);
  });

  it("restores the Active order key of an unpinned thread", () => {
    expect(planThreadUndo("settle", { activeOrderKey: "m", unsettledAt: null })).toEqual([
      { action: "unsettle", restoreUnsettledAt: null },
      { action: "reorderActive", orderKey: "m" },
    ]);
  });

  it("un-settles plainly when the thread is unknown", () => {
    expect(planThreadUndo("settle", null)).toEqual([{ action: "unsettle" }]);
  });

  it("moves a thread on an older daemon back to its old tab and pin", () => {
    expect(planThreadUndo("settle", { legacyTab: "working", pinnedAt: null })).toEqual([
      { action: "legacyMove", tab: "working", pinned: false },
    ]);
    expect(planThreadUndo("settle", { legacyTab: "done", pinnedAt: null })).toEqual([
      { action: "legacyMove", tab: "done", pinned: false },
    ]);
    expect(planThreadUndo("settle", { legacyTab: "working", pinnedAt: "" })).toEqual([
      { action: "legacyMove", tab: "working", pinned: true },
    ]);
  });
});

describe("executeThreadUndo", () => {
  it("runs the steps in order and stops at the first failure", async () => {
    const ran: string[] = [];
    const ok = await executeThreadUndo(
      [{ action: "unsettle" }, { action: "pin" }, { action: "snooze", snoozedUntil: "2999-01-01" }],
      async (step) => {
        ran.push(step.action);
        return step.action !== "pin";
      },
    );
    expect(ok).toBe(false);
    expect(ran).toEqual(["unsettle", "pin"]);
  });

  it("skips a snooze that has already run out", async () => {
    const ran: ThreadUndoStep[] = [];
    await executeThreadUndo(
      [{ action: "pin" }, { action: "snooze", snoozedUntil: "2026-01-01T09:00:00.000Z" }],
      async (step) => {
        ran.push(step);
        return true;
      },
      () => Date.parse("2026-01-01T10:00:00.000Z"),
    );
    expect(ran).toEqual([{ action: "pin" }]);
  });

  it("wakes the thread when the snooze to restore has run out", async () => {
    const plan = planThreadUndo("snooze", { snoozedUntil: "2026-01-01T09:00:00.000Z" });
    const runAt = async (time: string) => {
      const ran: ThreadUndoStep[] = [];
      await executeThreadUndo(
        plan,
        async (step) => {
          ran.push(step);
          return true;
        },
        () => Date.parse(time),
      );
      return ran;
    };
    expect(await runAt("2026-01-01T08:59:59.000Z")).toEqual(plan);
    expect(await runAt("2026-01-01T09:00:00.000Z")).toEqual([{ action: "unsnooze" }]);
  });
});

describe("claims", () => {
  afterEach(() => resetThreadUndo());

  it("does not revive the first Undo after a later pin and unpin", () => {
    const first = beginUndoClaim("pin", "thread");
    invalidateUndo("pin", "thread");
    const second = beginUndoClaim("pin", "thread");
    expect(first.isCurrent()).toBe(false);
    expect(second.isCurrent()).toBe(true);
    first.finish();
    expect(second.isCurrent()).toBe(true);
  });

  it("expires one Undo without touching another thread's", () => {
    const first = beginUndoClaim("pin", "one");
    const other = beginUndoClaim("pin", "two");
    first.finish();
    expect(first.isCurrent()).toBe(false);
    expect(other.isCurrent()).toBe(true);
  });
});

describe("the notice", () => {
  let shown: Array<UndoNotice | null>;
  let undone: Array<[string, number]>;

  beforeEach(() => {
    vi.useFakeTimers();
    resetThreadUndo();
    shown = [];
    undone = [];
    setUndoNoticeView({
      show: (notice) => shown.push(notice),
      undone: (action, count) => undone.push([action, count]),
    });
  });

  afterEach(() => {
    resetThreadUndo();
    vi.useRealTimers();
  });

  it("groups consecutive actions of one kind and undoes them together", async () => {
    const undoA = vi.fn(async () => true);
    const undoB = vi.fn(async () => true);
    showUndoNotice({ action: "settled", claim: beginUndoClaim("settle", "a"), undo: undoA });
    showUndoNotice({ action: "settled", claim: beginUndoClaim("settle", "b"), undo: undoB });
    expect(currentUndoNotice()).toEqual({ action: "settled", count: 2 });

    expect(undoLatestThreadAction()).toBe(true);
    expect(currentUndoNotice()).toBeNull();
    await vi.runAllTimersAsync();
    expect(undoA).toHaveBeenCalledTimes(1);
    expect(undoB).toHaveBeenCalledTimes(1);
    expect(undone).toEqual([["settled", 2]]);
    // A second press has nothing left to undo.
    expect(undoLatestThreadAction()).toBe(false);
  });

  it("shows actions taken together once, already counting all of them", async () => {
    const undos = ["a", "b", "c"].map(() => vi.fn(async () => true));
    showUndoNotices(
      ["a", "b", "c"].map((id, index) => ({
        action: "settled" as const,
        claim: beginUndoClaim("settle", id),
        undo: undos[index] as () => Promise<boolean>,
      })),
    );
    expect(shown).toEqual([{ action: "settled", count: 3 }]);
    expect(undoLatestThreadAction()).toBe(true);
    await vi.runAllTimersAsync();
    for (const undo of undos) expect(undo).toHaveBeenCalledTimes(1);
    expect(undone).toEqual([["settled", 3]]);
  });

  it("only offers the latest kind of action", () => {
    showUndoNotice({ action: "settled", claim: beginUndoClaim("settle", "a"), undo: vi.fn() });
    showUndoNotice({ action: "snoozed", claim: beginUndoClaim("snooze", "b"), undo: vi.fn() });
    expect(currentUndoNotice()).toEqual({ action: "snoozed", count: 1 });
  });

  it("drops an Undo that a newer action on the same thread cancelled", () => {
    showUndoNotice({ action: "unpinned", claim: beginUndoClaim("pin", "a"), undo: vi.fn() });
    expect(currentUndoNotice()).toEqual({ action: "unpinned", count: 1 });
    // Settling the thread supersedes its unpin Undo (it would re-pin and un-settle).
    invalidateUndo("pin", "a");
    expect(currentUndoNotice()).toBeNull();
    expect(shown.at(-1)).toBeNull();
    expect(undoLatestThreadAction()).toBe(false);
  });

  it("expires after five seconds", () => {
    showUndoNotice({ action: "snoozed", claim: beginUndoClaim("snooze", "a"), undo: vi.fn() });
    vi.advanceTimersByTime(UNDO_WINDOW_MS - 1);
    expect(currentUndoNotice()).not.toBeNull();
    vi.advanceTimersByTime(1);
    expect(currentUndoNotice()).toBeNull();
  });

  it("claims mod+z until another key is pressed", () => {
    showUndoNotice({ action: "snoozed", claim: beginUndoClaim("snooze", "a"), undo: vi.fn() });
    expect(undoClaimsShortcut()).toBe(true);
    releaseUndoShortcut();
    expect(undoClaimsShortcut()).toBe(false);
  });

  it("leaves mod+z to the field typed in while the action waited for its answer", () => {
    const claims = [beginUndoClaim("settle", "late_a"), beginUndoClaim("settle", "late_b")];
    releaseUndoShortcut();
    showUndoNotices(claims.map((claim) => ({ action: "settled", claim, undo: vi.fn() })));
    // The notice still offers it.
    expect(currentUndoNotice()).toEqual({ action: "settled", count: 2 });
    expect(undoClaimsShortcut()).toBe(false);
    showUndoNotice({ action: "settled", claim: beginUndoClaim("settle", "late_c"), undo: vi.fn() });
    expect(undoClaimsShortcut()).toBe(true);
  });

  it("undoes the action pressed last, also when a slower one ends after it", async () => {
    const settled = vi.fn(async () => true);
    const woken = vi.fn(async () => true);
    const slow = [beginUndoClaim("settle", "slow_a"), beginUndoClaim("settle", "slow_b")];
    showUndoNotice({
      action: "snoozed",
      claim: beginUndoClaim("snooze", "quick"),
      undo: woken,
    });
    showUndoNotices(slow.map((claim) => ({ action: "settled", claim, undo: settled })));
    expect(currentUndoNotice()).toEqual({ action: "snoozed", count: 1 });
    expect(undoLatestThreadAction()).toBe(true);
    expect(woken).toHaveBeenCalledTimes(1);
    expect(settled).not.toHaveBeenCalled();
    // The slower one is next.
    expect(currentUndoNotice()).toEqual({ action: "settled", count: 2 });
    expect(undoLatestThreadAction()).toBe(true);
    expect(settled).toHaveBeenCalledTimes(2);
  });

  it("offers the slower action once the later one's notice has gone, and nothing twice", () => {
    const slow = beginUndoClaim("settle", "behind");
    showUndoNotice({ action: "snoozed", claim: beginUndoClaim("snooze", "first"), undo: vi.fn() });
    vi.advanceTimersByTime(UNDO_WINDOW_MS - 1_000);
    showUndoNotice({ action: "settled", claim: slow, undo: vi.fn() });
    // The one on screen is not prolonged.
    vi.advanceTimersByTime(1_000);
    expect(currentUndoNotice()).toEqual({ action: "settled", count: 1 });
    vi.advanceTimersByTime(UNDO_WINDOW_MS);
    expect(currentUndoNotice()).toBeNull();
    expect(shown).toEqual([{ action: "snoozed", count: 1 }, { action: "settled", count: 1 }, null]);
  });

  it("reports only what was actually restored", async () => {
    showUndoNotice({
      action: "settled",
      claim: beginUndoClaim("settle", "a"),
      undo: async () => true,
    });
    showUndoNotice({
      action: "settled",
      claim: beginUndoClaim("settle", "b"),
      undo: async () => false,
    });
    undoLatestThreadAction();
    await vi.runAllTimersAsync();
    expect(undone).toEqual([["settled", 1]]);
  });
});
