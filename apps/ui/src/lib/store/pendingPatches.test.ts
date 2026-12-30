import { describe, expect, it } from "vitest";
import type { ThreadSummary } from "@/gen";
import {
  changedFields,
  handOf,
  shownThread,
  shownThreads,
  stillPending,
  type ThreadPatch,
  valuesOf,
} from "./pendingPatches";

const row = (patch: Partial<ThreadSummary> = {}): ThreadSummary =>
  ({
    thread_id: "t",
    title: "Fix the widget",
    pinned: false,
    unread: true,
    agent_state: "idle",
    queued_count: 0,
    section: "active",
    snoozed_until: null,
    ...patch,
  }) as ThreadSummary;

let nextId = 1;
/** The patch that turns `live` (as it shows now) into `next`. */
function patch(live: ThreadSummary, next: ThreadSummary, shown: ThreadSummary = live): ThreadPatch {
  const fields = changedFields(shown, next);
  return { id: nextId++, fields, base: valuesOf(live, fields), hand: handOf(live), done: false };
}

const settled = (thread: ThreadSummary, at = "2026-01-01T10:00:00.000Z"): ThreadSummary => ({
  ...thread,
  settled_override: "settled",
  settled_at: at,
});

describe("a pending patch over the daemon's summary (ADR-296)", () => {
  it("goes once the summary shows the change, whatever time the daemon stamped", () => {
    const live = row();
    const own = [patch(live, settled(live))];
    expect(stillPending(live, own)).toBe(own);
    expect(stillPending(settled(live, "2026-01-01T10:00:03.412Z"), own)).toEqual([]);
  });

  it("stays over a summary that says something about other fields only", () => {
    const live = row();
    const own = [patch(live, { ...live, title: "Fix the gadget" })];
    expect(stillPending(row({ agent_state: "thinking", unread: false }), own)).toBe(own);
  });

  it("gives way to a newer summary that changed the same field another way", () => {
    const live = row();
    const own = [patch(live, { ...live, title: "Mine" })];
    expect(stillPending(row({ title: "Theirs" }), own)).toEqual([]);
  });

  it("lets a settle go when the agent starts to work", () => {
    const live = row();
    const own = [patch(live, settled(live))];
    expect(stillPending(row({ active_turn_id: "turn_2" }), own)).toEqual([]);
  });

  it.each([
    ["an approval or a question", { agent_state: "awaiting_approval" }],
    ["a failure", { agent_state: "error" }],
    ["a guest's message", { pending_guest_requests: 1 }],
    ["anything the daemon says needs the person", { needs_attention: true }],
  ] as const)("lets a snooze go at once for %s", (_label, news) => {
    const live = row({ agent_state: "thinking" });
    const own = [patch(live, { ...live, snoozed_until: "2999-01-01T00:00:00.000Z" })];
    expect(stillPending(row({ agent_state: "running_tool" }), own)).toBe(own);
    expect(stillPending({ ...live, ...news }, own)).toEqual([]);
  });

  it("keeps the snooze of a thread that asked for the person already", () => {
    const live = row({ agent_state: "error", needs_attention: true });
    const own = [patch(live, { ...live, snoozed_until: "2999-01-01T00:00:00.000Z" })];
    expect(stillPending({ ...live, title: "Renamed" }, own)).toBe(own);
  });

  it("keeps an Undo pressed before the settle it undoes was seen, until both landed", () => {
    const live = row();
    const away = settled(live);
    const settle = patch(live, away);
    const undo = patch(live, { ...live, settled_override: "active" }, away);
    // The list still reads as before the settle: the Undo looks done, but is not.
    const both = [settle, undo];
    expect(stillPending(live, both)).toBe(both);
    const rest = stillPending(away, both);
    expect(rest.map((entry) => entry.id)).toEqual([undo.id]);
    expect(shownThread({ threads: { t: away }, pendingPatches: { t: rest } }, "t")).toMatchObject({
      settled_override: "active",
    });
    expect(stillPending(row({ settled_override: "active" }), rest)).toEqual([]);
  });

  it("holds an Undo of several steps while its summaries arrive one by one", () => {
    const live = settled(row());
    const own = [
      patch(live, { ...row(), settled_override: "active", pinned: true, pin_order_key: "m" }),
    ];
    // Un-settled, not pinned yet: on its way, not overruled.
    const halfway = { ...row(), settled_override: "active" as const };
    expect(stillPending(halfway, own)).toBe(own);
    expect(stillPending({ ...halfway, pinned: true, pin_order_key: "m" }, own)).toEqual([]);
  });

  it("goes when a field it only watches changes", () => {
    const live = row();
    const visit: ThreadPatch = {
      id: 1,
      fields: { unread: false },
      base: { unread: true, last_turn_completed_at: undefined },
      done: false,
    };
    expect(stillPending(live, [visit])).toHaveLength(1);
    // Another turn ended after the visit: unread is true for a new reason.
    expect(
      stillPending(row({ last_turn_completed_at: "2026-01-01T10:00:00.000Z" }), [visit]),
    ).toEqual([]);
  });
});

describe("the threads as they show", () => {
  const live = row();
  const threads = { t: live, other: row({ thread_id: "other" }) };
  const pendingPatches = { t: [patch(live, { ...live, title: "Mine" })] };

  it("are the same objects while nothing about them changes, so no row redraws", () => {
    expect(shownThreads({ threads, pendingPatches: {} })).toBe(threads);
    const first = shownThreads({ threads, pendingPatches });
    expect(first.t?.title).toBe("Mine");
    expect(first.other).toBe(threads.other);
    expect(shownThreads({ threads, pendingPatches })).toBe(first);
    // Another thread's news keeps the patched row's identity too.
    const news = { ...threads, other: row({ thread_id: "other", title: "New" }) };
    expect(shownThreads({ threads: news, pendingPatches }).t).toBe(first.t);
  });

  it("claim nothing once the computer is out of reach", () => {
    const connection = { status: "offline" };
    expect(shownThreads({ threads, pendingPatches, connection })).toBe(threads);
    expect(shownThread({ threads, pendingPatches, connection }, "t")).toBe(live);
  });
});
