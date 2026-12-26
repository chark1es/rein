import { describe, expect, it } from "vitest";

import type { ThreadSummary } from "@/gen";
import {
  inboxForState,
  inboxOrder,
  isSnoozed,
  isUnread,
  matchesFilter,
  matchesQuery,
  needsAttention,
  partitionThreads,
  settledTail,
  shelfRows,
  sortActiveByOrderKey,
  sortInboxByReturn,
  sortPinnedByOrderKey,
  sortSettled,
  sortWorkingBySend,
  threadSection,
  visibleInboxOrder,
} from "./inbox";
import { orderKeyBetween, topOfRunOrderKey } from "./orderKey";
import type { AppState, ThreadFilterState } from "./store/appStore";

const NOW = Date.parse("2026-01-01T12:00:00.000Z");

const FILTER: ThreadFilterState = {
  host: null,
  harness: null,
  needsAttention: false,
  unread: false,
};

function thread(overrides: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: "t1",
    parent_thread_id: null,
    host: "host_a",
    harness: "claude_code",
    title: "Refactor the daemon",
    workspace_path: "/work/rein",
    model: "opus",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "working",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T10:00:00.000Z",
    agent_state: "idle",
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
      generation_ms: 0,
      tps: 0,
    },
    needs_attention: false,
    pending_guest_requests: 0,
    unread: false,
    resume_at: null,
    rewind: "handoff",
    file_rewind: false,
    limit: null,
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    queued_count: 0,
    queue_revision: 0,
    steer: true,
    ...overrides,
  };
}

function state(threads: ThreadSummary[], overrides: Partial<AppState> = {}): AppState {
  return {
    threads: Object.fromEntries(threads.map((item) => [item.thread_id, item])),
    hosts: {
      host_a: {
        host_id: "host_a",
        name: "Build box",
        platform: "linux",
        online: true,
        harnesses: ["claude_code"],
      },
    },
    ui: { query: "", filter: FILTER },
    ...overrides,
  } as unknown as AppState;
}

describe("needsAttention", () => {
  it("never counts a side chat, which has no row to find (ADR-112)", () => {
    expect(
      needsAttention(thread({ agent_state: "awaiting_approval", side_chat_of: "parent" }), NOW),
    ).toBe(false);
  });

  it("treats approvals, errors and unpinned rate limits as attention", () => {
    expect(needsAttention(thread({ agent_state: "awaiting_approval" }), NOW)).toBe(true);
    expect(needsAttention(thread({ agent_state: "error" }), NOW)).toBe(true);
    expect(needsAttention(thread({ agent_state: "rate_limited" }), NOW)).toBe(true);
    expect(needsAttention(thread({ agent_state: "rate_limited", pinned: true }), NOW)).toBe(false);
  });

  it("ignores an older daemon's Done-unread attention but keeps its actionable fields", () => {
    const done = { tab: "done" as const, needs_attention: true, unread: true };
    expect(needsAttention(thread(done), NOW)).toBe(false);
    expect(needsAttention(thread({ ...done, pending_guest_requests: 1 }), NOW)).toBe(true);
    expect(needsAttention(thread({ ...done, agent_state: "awaiting_approval" }), NOW)).toBe(true);
    expect(needsAttention(thread({ ...done, agent_state: "error" }), NOW)).toBe(true);
  });

  it("trusts a current daemon's attention", () => {
    expect(
      needsAttention(thread({ section: "active", needs_attention: true, unread: true }), NOW),
    ).toBe(true);
    expect(needsAttention(thread({ section: "active", needs_attention: false }), NOW)).toBe(false);
  });

  it("does not raise attention for a snoozed thread", () => {
    expect(
      needsAttention(
        thread({ needs_attention: true, snoozed_until: "2026-01-01T13:00:00.000Z" }),
        NOW,
      ),
    ).toBe(false);
  });
});

describe("isSnoozed", () => {
  it("is true only while the wake time is in the future", () => {
    expect(isSnoozed(thread({ snoozed_until: "2026-01-01T13:00:00.000Z" }), NOW)).toBe(true);
    expect(isSnoozed(thread({ snoozed_until: "2026-01-01T11:00:00.000Z" }), NOW)).toBe(false);
    expect(isSnoozed(thread({ snoozed_until: "not a date" }), NOW)).toBe(false);
  });
});

describe("matchesFilter", () => {
  it("filters by host, harness, attention and unread", () => {
    expect(matchesFilter(thread(), { ...FILTER, host: "host_b" }, NOW, "Build box")).toBe(false);
    expect(matchesFilter(thread(), { ...FILTER, host: "host_a" }, NOW, "Build box")).toBe(true);
    expect(matchesFilter(thread(), { ...FILTER, harness: "codex" }, NOW, "Build box")).toBe(false);
    expect(
      matchesFilter(
        thread({ needs_attention: true, section: "active" }),
        { ...FILTER, needsAttention: true },
        NOW,
        "B",
      ),
    ).toBe(true);
    expect(
      matchesFilter(
        thread({ unread: true, section: "active" }),
        { ...FILTER, unread: true },
        NOW,
        "B",
      ),
    ).toBe(true);
  });

  it("claims no unread on an older daemon, whose unread a visit never clears", () => {
    // A daemon older than ADR-056 sends no section; its `unread` is "Done, not settled".
    const legacy = thread({ unread: true, tab: "done" });
    expect(isUnread(legacy)).toBe(false);
    expect(matchesFilter(legacy, { ...FILTER, unread: true }, NOW, "B")).toBe(false);
    expect(isUnread(thread({ unread: true, section: "active" }))).toBe(true);
  });
});

describe("matchesQuery", () => {
  it("matches harness labels as well as fields", () => {
    expect(matchesQuery(thread(), "claude")).toBe(true);
    expect(matchesQuery(thread(), "nothing")).toBe(false);
    expect(matchesQuery(thread(), "   ")).toBe(true);
  });
});

/** A summary from an ADR-056 daemon: it always names a section. */
function stored(overrides: Partial<ThreadSummary> = {}): ThreadSummary {
  return thread({ tab: "done", section: "active", working: false, ...overrides });
}

const ids = (list: ThreadSummary[]) => list.map((item) => item.thread_id);

describe("threadSection", () => {
  it("follows T3's precedence: snoozed, settled, pinned, working, active", () => {
    const later = "2026-01-01T13:00:00.000Z";
    expect(
      threadSection(
        stored({ snoozed_until: later, settled_override: "settled", pinned: true }),
        NOW,
      ),
    ).toBe("snoozed");
    expect(threadSection(stored({ settled_override: "settled", pinned: true }), NOW)).toBe(
      "settled",
    );
    expect(threadSection(stored({ pinned: true, working: true }), NOW)).toBe("pinned");
    expect(threadSection(stored({ working: true }), NOW)).toBe("working");
    expect(threadSection(stored(), NOW)).toBe("active");
  });

  it("folds Working into Active while the Working section is off", () => {
    expect(threadSection(stored({ working: true }), NOW, false)).toBe("active");
  });

  it("treats an explicit Active override as active, not settled", () => {
    expect(threadSection(stored({ settled_override: "active" }), NOW)).toBe("active");
  });

  it("derives the section from the legacy tab for an older daemon", () => {
    expect(threadSection(thread({ tab: "working" }), NOW)).toBe("working");
    expect(threadSection(thread({ tab: "done" }), NOW)).toBe("active");
    expect(threadSection(thread({ tab: "settled" }), NOW)).toBe("settled");
    expect(threadSection(thread({ tab: "working", pinned: true }), NOW)).toBe("pinned");
    expect(
      threadSection(thread({ tab: "done", snoozed_until: "2026-01-01T13:00:00.000Z" }), NOW),
    ).toBe("snoozed");
  });

  it("shows a snooze that has run out in its own section again", () => {
    expect(threadSection(stored({ snoozed_until: "2026-01-01T11:00:00.000Z" }), NOW)).toBe(
      "active",
    );
  });
});

describe("sortSettled", () => {
  it("prefers the stored settlement time over later activity", () => {
    const sorted = sortSettled([
      stored({
        thread_id: "settled-early",
        settled_at: "2026-01-01T08:00:00.000Z",
        last_user_message_at: "2026-01-01T11:00:00.000Z",
      }),
      stored({ thread_id: "settled-late", settled_at: "2026-01-01T09:00:00.000Z" }),
    ]);
    expect(ids(sorted)).toEqual(["settled-late", "settled-early"]);
  });

  it("counts a turn completion as activity when the stamp is missing", () => {
    const sorted = sortSettled([
      stored({ thread_id: "message-only", last_user_message_at: "2026-01-01T10:04:00.000Z" }),
      stored({
        thread_id: "completed-later",
        last_user_message_at: "2026-01-01T10:00:00.000Z",
        last_turn_completed_at: "2026-01-01T10:30:00.000Z",
      }),
    ]);
    expect(ids(sorted)).toEqual(["completed-later", "message-only"]);
  });

  it("falls back to the activity when the stamp is malformed", () => {
    const sorted = sortSettled([
      stored({ thread_id: "a", settled_at: "invalid", last_activity: "2026-01-01T09:00:00.000Z" }),
      stored({ thread_id: "b", settled_at: "2026-01-01T08:00:00.000Z" }),
    ]);
    expect(ids(sorted)).toEqual(["a", "b"]);
  });

  it("breaks timestamp ties by id so the order is stable", () => {
    const at = "2026-01-01T10:00:00.000Z";
    const sorted = sortSettled([
      stored({ thread_id: "b", settled_at: at }),
      stored({ thread_id: "a", settled_at: at }),
    ]);
    expect(ids(sorted)).toEqual(["a", "b"]);
  });
});

describe("sortActiveByOrderKey", () => {
  it("keeps new and un-settled threads ahead of the saved order", () => {
    const sorted = sortActiveByOrderKey([
      stored({
        thread_id: "arranged-first",
        created_at: "2026-01-01T09:00:00.000Z",
        active_order_key: "f",
      }),
      stored({ thread_id: "new", created_at: "2026-01-01T11:00:00.000Z" }),
      stored({
        thread_id: "arranged-last",
        created_at: "2026-01-01T10:00:00.000Z",
        unsettled_at: "2026-01-01T11:30:00.000Z",
        active_order_key: "t",
      }),
      stored({
        thread_id: "unsettled",
        created_at: "2025-12-01T09:00:00.000Z",
        unsettled_at: "2026-01-01T11:30:00.000Z",
      }),
    ]);
    expect(ids(sorted)).toEqual(["unsettled", "new", "arranged-first", "arranged-last"]);
  });

  it("breaks equal keys and timestamps by thread id", () => {
    for (const key of [undefined, "m"]) {
      const sorted = sortActiveByOrderKey(
        ["thread-b", "thread-a"].map((thread_id) =>
          stored({
            thread_id,
            created_at: "2026-01-01T10:00:00.000Z",
            ...(key ? { active_order_key: key } : {}),
          }),
        ),
      );
      expect(ids(sorted)).toEqual(["thread-a", "thread-b"]);
    }
  });
});

describe("sortPinnedByOrderKey", () => {
  it("puts keyed pins first by key, then keyless pins newest first", () => {
    const sorted = sortPinnedByOrderKey([
      stored({ thread_id: "old", pinned: true, created_at: "2026-01-01T08:00:00.000Z" }),
      stored({ thread_id: "second", pinned: true, pin_order_key: "n" }),
      stored({ thread_id: "new", pinned: true, created_at: "2026-01-01T11:00:00.000Z" }),
      stored({ thread_id: "first", pinned: true, pin_order_key: "c" }),
    ]);
    expect(ids(sorted)).toEqual(["first", "second", "new", "old"]);
  });

  it("breaks equal keys by thread id", () => {
    const sorted = sortPinnedByOrderKey(
      ["thread-b", "thread-a"].map((thread_id) =>
        stored({ thread_id, pinned: true, pin_order_key: "m" }),
      ),
    );
    expect(ids(sorted)).toEqual(["thread-a", "thread-b"]);
  });

  it("gives a new pin a key that sorts above every existing pin", () => {
    const key = topOfRunOrderKey(["c", "n", null]);
    expect(key).not.toBeNull();
    const sorted = sortPinnedByOrderKey([
      stored({ thread_id: "first", pinned: true, pin_order_key: "c" }),
      stored({ thread_id: "fresh", pinned: true, pin_order_key: key ?? "" }),
    ]);
    expect(ids(sorted)).toEqual(["fresh", "first"]);
  });
});

describe("orderKeyBetween", () => {
  it("returns keys the daemon accepts, strictly between their neighbours", () => {
    const pairs: Array<[string | null, string | null]> = [
      [null, null],
      [null, "b"],
      ["b", "c"],
      ["n", null],
      ["az", "b"],
    ];
    for (const [before, after] of pairs) {
      const key = orderKeyBetween(before, after);
      expect(key).toMatch(/^[a-z]*[b-z]$/);
      if (before !== null) expect((key ?? "") > before).toBe(true);
      if (after !== null) expect((key ?? "") < after).toBe(true);
    }
  });

  it("refuses corrupt or out-of-order neighbours", () => {
    expect(orderKeyBetween("ba", null)).toBeNull();
    expect(orderKeyBetween("c", "b")).toBeNull();
    expect(orderKeyBetween(null, "B")).toBeNull();
  });
});

describe("sortWorkingBySend", () => {
  it("orders by the last message sent, not by later runs", () => {
    const sentFirst = stored({
      thread_id: "sent-first",
      created_at: "2026-01-01T00:00:00.000Z",
      last_user_message_at: "2026-01-01T01:00:00.000Z",
      last_turn_requested_at: "2026-01-01T04:00:00.000Z",
    });
    const sentLast = stored({
      thread_id: "sent-last",
      created_at: "2026-01-01T00:00:00.000Z",
      last_user_message_at: "2026-01-01T02:00:00.000Z",
    });
    const launched = stored({ thread_id: "launched", created_at: "2026-01-01T00:00:00.000Z" });
    expect(ids(sortWorkingBySend([launched, sentFirst, sentLast]))).toEqual([
      "sent-last",
      "sent-first",
      "launched",
    ]);
  });
});

describe("sortInboxByReturn", () => {
  it("puts the thread that came back to the person most recently first", () => {
    const sorted = sortInboxByReturn([
      stored({ thread_id: "created", created_at: "2026-01-01T09:00:00.000Z" }),
      stored({
        thread_id: "returned",
        created_at: "2026-01-01T08:00:00.000Z",
        returned_at: "2026-01-01T11:00:00.000Z",
      }),
      stored({
        thread_id: "completed",
        created_at: "2026-01-01T08:00:00.000Z",
        last_turn_completed_at: "2026-01-01T10:00:00.000Z",
      }),
      stored({
        thread_id: "unsettled",
        created_at: "2025-12-01T08:00:00.000Z",
        unsettled_at: "2026-01-01T11:30:00.000Z",
      }),
    ]);
    expect(ids(sorted)).toEqual(["unsettled", "returned", "completed", "created"]);
  });
});

describe("partitionThreads", () => {
  const threads = [
    stored({ thread_id: "pin", pinned: true, section: "pinned" }),
    stored({
      thread_id: "busy",
      working: true,
      section: "working",
      created_at: "2026-01-01T09:00:00.000Z",
      last_user_message_at: "2026-01-01T09:30:00.000Z",
    }),
    stored({
      thread_id: "idle",
      created_at: "2026-01-01T10:00:00.000Z",
      active_order_key: "m",
    }),
    stored({
      thread_id: "fresh",
      created_at: "2026-01-01T08:00:00.000Z",
    }),
    stored({
      thread_id: "nap",
      snoozed_until: "2026-01-01T15:00:00.000Z",
      section: "snoozed",
    }),
    stored({
      thread_id: "doze",
      snoozed_until: "2026-01-01T13:00:00.000Z",
      section: "snoozed",
    }),
    stored({
      thread_id: "old",
      settled_override: "settled",
      settled_at: "2026-01-01T06:00:00.000Z",
      section: "settled",
    }),
    stored({
      thread_id: "older",
      settled_override: "settled",
      settled_at: "2026-01-01T05:00:00.000Z",
      section: "settled",
    }),
  ];

  it("with the Working section on, keeps Working apart and sorts Active by return", () => {
    const parts = partitionThreads(threads, { now: NOW, workingSection: true });
    expect(ids(parts.pinned)).toEqual(["pin"]);
    expect(ids(parts.working)).toEqual(["busy"]);
    // By return: "idle" was created later than "fresh"; order keys do not apply.
    expect(ids(parts.active)).toEqual(["idle", "fresh"]);
    expect(ids(parts.snoozed)).toEqual(["doze", "nap"]);
    expect(ids(parts.settled)).toEqual(["old", "older"]);
  });

  it("with the Working section off, folds Working into Active and honours order keys", () => {
    const parts = partitionThreads(threads, { now: NOW, workingSection: false });
    expect(parts.working).toEqual([]);
    // Keyless threads first (newest first), then keyed ones.
    expect(ids(parts.active)).toEqual(["busy", "fresh", "idle"]);
  });

  it("in project folders, sorts Active by the last send", () => {
    const parts = partitionThreads(threads, {
      now: NOW,
      workingSection: false,
      sortActiveBySend: true,
    });
    expect(parts.working).toEqual([]);
    expect(ids(parts.active)).toEqual(["idle", "busy", "fresh"]);
  });

  it("lists every thread once, in section order", () => {
    const parts = partitionThreads(threads, { now: NOW, workingSection: true });
    expect(ids(inboxOrder(parts))).toEqual([
      "pin",
      "idle",
      "fresh",
      "busy",
      "doze",
      "nap",
      "old",
      "older",
    ]);
  });

  it("partitions an older daemon's threads from their legacy tabs", () => {
    const parts = partitionThreads(
      [
        thread({ thread_id: "w", tab: "working" }),
        thread({ thread_id: "d", tab: "done" }),
        thread({ thread_id: "s", tab: "settled" }),
        thread({ thread_id: "p", tab: "working", pinned: true }),
      ],
      { now: NOW, workingSection: true },
    );
    expect(ids(parts.working)).toEqual(["w"]);
    expect(ids(parts.active)).toEqual(["d"]);
    expect(ids(parts.settled)).toEqual(["s"]);
    expect(ids(parts.pinned)).toEqual(["p"]);
  });
});

describe("inboxForState", () => {
  it("applies the search and the filter before partitioning", () => {
    const app = state([
      stored({ thread_id: "a", title: "Fix the parser" }),
      stored({ thread_id: "b", title: "Unrelated", model: "parser-v2", working: true }),
      stored({ thread_id: "c", title: "Nothing here" }),
    ]);
    app.ui.query = "parser";
    const parts = inboxForState(app, NOW, { workingSection: true, groupByProject: false });
    expect(ids(inboxOrder(parts))).toEqual(["a", "b"]);
    expect(ids(parts.working)).toEqual(["b"]);
  });

  it("turns the Working section off while grouping by project", () => {
    const app = state([stored({ thread_id: "b", working: true })]);
    const parts = inboxForState(app, NOW, { workingSection: true, groupByProject: true });
    expect(parts.working).toEqual([]);
    expect(ids(parts.active)).toEqual(["b"]);
  });
});

describe("shelfRows and settledTail", () => {
  const list = ["a", "b", "c"].map((thread_id) => stored({ thread_id }));

  it("hides a closed section's rows except the open thread", () => {
    expect(ids(shelfRows(list, false, null))).toEqual([]);
    expect(ids(shelfRows(list, false, "b"))).toEqual(["b"]);
    expect(ids(shelfRows(list, true, null))).toEqual(["a", "b", "c"]);
  });

  it("shows the first rows of Settled, plus the open thread further down", () => {
    expect(ids(settledTail(list, 1, null))).toEqual(["a"]);
    expect(ids(settledTail(list, 1, "c"))).toEqual(["a", "c"]);
  });
});

describe("visibleInboxOrder", () => {
  const parts = {
    pinned: [stored({ thread_id: "p" })],
    active: [stored({ thread_id: "a1" }), stored({ thread_id: "a2" })],
    working: [stored({ thread_id: "w" })],
    snoozed: [stored({ thread_id: "z" })],
    settled: ["s1", "s2", "s3", "s4"].map((thread_id) => stored({ thread_id })),
  };
  const allOpen = { working: true, snoozed: true, settled: true };

  it("leaves archived threads out of every section and count, but not settled ones", () => {
    const settled = stored({
      thread_id: "done",
      section: "settled",
      settled_override: "settled",
      agent_state: "error",
    });
    const archived = { ...settled, thread_id: "gone", archived_at: "2026-01-01T11:00:00.000Z" };
    const split = partitionThreads([settled, archived], { now: NOW, workingSection: true });
    expect(ids(inboxOrder(split))).toEqual(["done"]);
    expect(needsAttention(settled, NOW)).toBe(true);
    expect(needsAttention(archived, NOW)).toBe(false);
  });

  it("walks only the rows the list renders: closed sections show only the open thread", () => {
    const closed = { working: false, snoozed: false, settled: false };
    expect(
      ids(visibleInboxOrder(parts, { open: closed, selectedId: "z", settledCount: 2 })),
    ).toEqual(["p", "a1", "a2", "z"]);
  });

  it("stops Settled at its Show more tail, keeping the open thread further down", () => {
    expect(
      ids(visibleInboxOrder(parts, { open: allOpen, selectedId: null, settledCount: 2 })),
    ).toEqual(["p", "a1", "a2", "w", "z", "s1", "s2"]);
    expect(
      ids(visibleInboxOrder(parts, { open: allOpen, selectedId: "s4", settledCount: 2 })),
    ).toEqual(["p", "a1", "a2", "w", "z", "s1", "s2", "s4"]);
  });

  it("walks project folders in folder order in place of Active", () => {
    const folders = [[stored({ thread_id: "a2" })], [], [stored({ thread_id: "a1" })]];
    expect(
      ids(visibleInboxOrder(parts, { open: allOpen, selectedId: null, settledCount: 0, folders })),
    ).toEqual(["p", "a2", "a1", "w", "z"]);
  });
});
