import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { Event } from "@/gen";
import { longThreadEvents } from "@/test/longThread";
import {
  createThreadLog,
  foldEvent,
  foldEvents,
  prependEarlier,
  type ThreadLog,
} from "./projection";

type Entry = { seq: number; event: Event };

/** The seq of `turn`'s `turn_completed`: a quiet point the daemon may cut at. */
function completionOf(entries: Entry[], turn: string): number {
  const found = entries.find(
    ({ event }) => event.type === "turn_completed" && event.turn_id === turn,
  );
  if (!found) throw new Error(`no completion for ${turn}`);
  return found.seq;
}

function fold(entries: Entry[]): ThreadLog {
  return foldEvents(createThreadLog(), entries);
}

describe("prependEarlier (ADR-229)", () => {
  // A fold stamps rows it creates with the clock; both sides read one time.
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-02-01T00:00:00Z"));
  });
  afterEach(() => vi.useRealTimers());

  it("joins the folds on either side of a cut into the fold of the whole thread", () => {
    const entries = longThreadEvents("th", { turns: 12, deltasPerTurn: 6, toolsPerTurn: 2 });
    const cut = completionOf(entries, "turn_7");
    const whole = fold(entries);
    const tail = { ...fold(entries.filter(({ seq }) => seq > cut)), earlier: cut + 1 };
    const joined = prependEarlier(fold(entries.filter(({ seq }) => seq <= cut)), tail, undefined);
    expect(joined.turns).toEqual(whole.turns);
    expect(joined.nextSeq).toBe(whole.nextSeq);
    expect(joined.earlier).toBeUndefined();
  });

  it("keeps a turn read on both sides in its place, settled, with every item", () => {
    const entries = longThreadEvents("th", { turns: 3, deltasPerTurn: 2, toolsPerTurn: 0 });
    const cut = completionOf(entries, "turn_1");
    const late: Entry = {
      seq: (entries.at(-1)?.seq ?? 0) + 1,
      event: {
        type: "item_completed",
        thread_id: "th",
        turn_id: "turn_1",
        item: {
          kind: "message",
          item_id: "steer_late",
          role: "assistant",
          text: "a late row",
          attachments: [],
        },
      },
    };
    const tail = fold([...entries.filter(({ seq }) => seq > cut), late]);
    const joined = prependEarlier(fold(entries.filter(({ seq }) => seq <= cut)), tail, 5);
    const ids = joined.turns.map((turn) => turn.id);
    expect(ids.filter((id) => id === "turn_1")).toHaveLength(1);
    expect(ids.indexOf("turn_1")).toBeLessThan(ids.indexOf("turn_2"));
    const turn = joined.turns.find((candidate) => candidate.id === "turn_1");
    expect(turn?.status).toBe("completed");
    expect(turn?.items.at(-1)?.itemId).toBe("steer_late");
    expect(joined.earlier).toBe(5);
  });

  it("replaces a row both sides hold where the older side has it, and appends the rest", () => {
    const say = (seq: number, id: string, text: string): Entry => ({
      seq,
      event: {
        type: "item_completed",
        thread_id: "th",
        turn_id: "turn_x",
        item: { kind: "message", item_id: id, role: "assistant", text, attachments: [] },
      },
    });
    const older = fold([say(1, "a", "old a"), say(2, "b", "old b")]);
    const tail = fold([say(3, "c", "new c"), say(4, "a", "new a"), say(5, "d", "new d")]);
    const joined = prependEarlier(older, tail, undefined);
    expect(joined.turns).toHaveLength(1);
    expect(
      joined.turns[0]?.items.map((item) => (item.kind === "message" ? item.text : item.kind)),
    ).toEqual(["new a", "old b", "new c", "new d"]);
    // Neither side is edited.
    expect(older.turns[0]?.items).toHaveLength(2);
    expect(older.turns[0]?.items[0]).toMatchObject({ text: "old a" });
  });

  it("names the harness a later switch says the older turns ran on", () => {
    const entries = longThreadEvents("th", { turns: 2, deltasPerTurn: 1, toolsPerTurn: 0 });
    const cut = completionOf(entries, "turn_0");
    const switched: Entry = {
      seq: (entries.at(-1)?.seq ?? 0) + 1,
      event: { type: "harness_switched", thread_id: "th", from: "codex", to: "claude_code" },
    };
    const tail = fold([...entries.filter(({ seq }) => seq > cut), switched]);
    const joined = prependEarlier(fold(entries.filter(({ seq }) => seq <= cut)), tail, undefined);
    expect(joined.turns.find((turn) => turn.id === "turn_0")?.harness).toBe("codex");
  });

  it("drops the in-flight marks and keeps the log's own sends and approvals", () => {
    const log: ThreadLog = {
      ...createThreadLog(),
      loaded: true,
      earlier: 9,
      loadingEarlier: true,
      earlierFailed: true,
      approvals: { a2: { status: "pending" } },
    };
    const older: ThreadLog = { ...createThreadLog(), approvals: { a1: { status: "resolved" } } };
    const joined = prependEarlier(older, log, undefined);
    expect(joined.loadingEarlier).toBeUndefined();
    expect(joined.earlierFailed).toBeUndefined();
    expect(joined.earlier).toBeUndefined();
    expect(joined.approvals).toEqual({ a1: { status: "resolved" }, a2: { status: "pending" } });
    expect(joined.loaded).toBe(true);
  });
});

/** `entries` with `events` put in after the row at `afterSeq`, renumbered 1, 2, … */
function insertAfter(entries: Entry[], afterSeq: number, events: Event[]): Entry[] {
  const at = entries.findIndex(({ seq }) => seq === afterSeq);
  const rows = [
    ...entries.slice(0, at + 1).map(({ event }) => event),
    ...events,
    ...entries.slice(at + 1).map(({ event }) => event),
  ];
  return rows.map((event, index) => ({ seq: index + 1, event }));
}

function startOf(entries: Entry[], turn: string): number {
  const found = entries.find(
    ({ event }) => event.type === "turn_started" && event.turn_id === turn,
  );
  if (!found) throw new Error(`no start for ${turn}`);
  return found.seq;
}

/** A tail read as the store folds it: a partial log from its first event. */
function foldTail(entries: Entry[], cut: number): ThreadLog {
  return foldEvents(
    { ...createThreadLog(), earlier: cut + 1 },
    entries.filter(({ seq }) => seq > cut),
  );
}

function nativeTask(status: "running" | "completed", turnId: string): Event {
  return {
    type: "native_subagent_updated",
    thread_id: "th",
    turn_id: turnId,
    subagent: {
      task_id: "task_1",
      tool_call_id: null,
      title: "Search the codebase",
      prompt: null,
      agent_type: null,
      model: null,
      status,
      background: true,
      depth: 0,
      parent_task_id: null,
      started_at: "2026-01-01T00:00:01Z",
      finished_at: status === "completed" ? "2026-01-01T00:00:05Z" : null,
      activity: null,
      tool_uses: status === "completed" ? 4 : 0,
      tokens: 0,
      summary: status === "completed" ? "Found it." : null,
    },
  };
}

describe("a partial log meets what it cannot place (ADR-229)", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-02-01T00:00:00Z"));
  });
  afterEach(() => vi.useRealTimers());

  const rewound = (itemId: string): Event => ({
    type: "thread_rewound",
    thread_id: "th",
    before_item_id: itemId,
    files_restored: false,
    at: "2026-02-01T00:00:00Z",
  });

  it("asks to be read again for a rewind to a message it has not read", () => {
    const entries = longThreadEvents("th", { turns: 6, deltasPerTurn: 1, toolsPerTurn: 0 });
    const tail = foldTail(entries, completionOf(entries, "turn_3"));
    const after = foldEvent(tail, rewound("item_user_1"));
    expect(after.needsTail).toBe(true);
    // What it shows is left for the reload to replace.
    expect(after.turns).toEqual(tail.turns);
    // A log read whole has nothing older to read: a rewind it cannot place
    // is a no-op there, as before.
    expect(foldEvent(fold(entries), rewound("missing")).needsTail).toBeUndefined();
  });

  it("asks to be read again when a rewind removes every turn it read", () => {
    const entries = longThreadEvents("th", { turns: 6, deltasPerTurn: 1, toolsPerTurn: 0 });
    const tail = foldTail(entries, completionOf(entries, "turn_3"));
    const emptied = foldEvent(tail, rewound("item_user_4"));
    expect(emptied.turns).toEqual([]);
    expect(emptied.needsTail).toBe(true);
    const kept = foldEvent(tail, rewound("item_user_5"));
    expect(kept.turns.map((turn) => turn.id)).toEqual(["cue:user:item_user_4", "turn_4"]);
    expect(kept.needsTail).toBeUndefined();
  });

  it("applies a secret card's answer that arrived turns later when its turn joins", () => {
    const base = longThreadEvents("th", { turns: 6, deltasPerTurn: 1, toolsPerTurn: 0 });
    const asked: Event = {
      type: "secret_requested",
      thread_id: "th",
      turn_id: "turn_1",
      request: {
        request_id: "sr_child",
        label: "Token",
        reason: "The child needs it.",
        fields: [],
        delivery: "file",
        created_at: "2026-01-01T00:00:01Z",
        expires_at: "2026-01-01T00:10:01Z",
        asked_in: "th_child",
      },
    };
    let entries = insertAfter(base, startOf(base, "turn_1"), [asked]);
    entries = insertAfter(entries, completionOf(entries, "turn_4"), [
      {
        type: "secret_request_resolved",
        thread_id: "th",
        request_id: "sr_child",
        status: "declined",
      },
    ]);
    const whole = fold(entries);
    const cut = completionOf(entries, "turn_2");
    const joined = prependEarlier(
      fold(entries.filter(({ seq }) => seq <= cut)),
      foldTail(entries, cut),
      undefined,
    );
    expect(joined.turns).toEqual(whole.turns);
    const card = joined.turns
      .flatMap((turn) => turn.items)
      .find((item) => item.itemId === "secret:sr_child");
    expect(card).toMatchObject({ status: "declined" });
    expect(joined.unplaced).toBeUndefined();
  });

  it("shows a task that finished many turns after it started once, finished", () => {
    const base = longThreadEvents("th", { turns: 6, deltasPerTurn: 1, toolsPerTurn: 0 });
    let entries = insertAfter(base, startOf(base, "turn_1"), [nativeTask("running", "turn_1")]);
    entries = insertAfter(entries, startOf(entries, "turn_4"), [nativeTask("completed", "turn_1")]);
    const whole = fold(entries);
    const cut = completionOf(entries, "turn_2");
    const tail = foldTail(entries, cut);
    // Not shown in the tail's own turns: its row is older.
    expect(
      tail.turns.flatMap((turn) => turn.items).some((item) => item.itemId === "native:task_1"),
    ).toBe(false);
    const joined = prependEarlier(fold(entries.filter(({ seq }) => seq <= cut)), tail, undefined);
    expect(joined.turns).toEqual(whole.turns);
    const rows = joined.turns
      .flatMap((turn) => turn.items)
      .filter((item) => item.itemId === "native:task_1");
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ subagent: { status: "completed" } });
  });

  it("keeps an update its first older page cannot place for the page after", () => {
    const base = longThreadEvents("th", { turns: 6, deltasPerTurn: 1, toolsPerTurn: 0 });
    let entries = insertAfter(base, startOf(base, "turn_0"), [nativeTask("running", "turn_0")]);
    entries = insertAfter(entries, startOf(entries, "turn_4"), [nativeTask("completed", "turn_0")]);
    const whole = fold(entries);
    const upper = completionOf(entries, "turn_3");
    const lower = completionOf(entries, "turn_0");
    const middle = foldEvents(
      { ...createThreadLog(), earlier: lower + 1 },
      entries.filter(({ seq }) => seq > lower && seq <= upper),
    );
    const once = prependEarlier(middle, foldTail(entries, upper), lower + 1);
    expect(once.earlier).toBe(lower + 1);
    expect(Object.keys(once.unplaced ?? {})).toEqual(["native:task_1"]);
    const joined = prependEarlier(fold(entries.filter(({ seq }) => seq <= lower)), once, undefined);
    expect(joined.turns).toEqual(whole.turns);
    expect(joined.unplaced).toBeUndefined();
  });

  it("keeps only the newest unplaced update of a row", () => {
    const entries = longThreadEvents("th", { turns: 4, deltasPerTurn: 1, toolsPerTurn: 0 });
    const tail = foldTail(entries, completionOf(entries, "turn_1"));
    let log = foldEvent(tail, nativeTask("running", "turn_0"), { seq: 100 });
    log = foldEvent(log, nativeTask("completed", "turn_0"), { seq: 101 });
    expect(log.unplaced).toEqual({
      "native:task_1": { seq: 101, event: nativeTask("completed", "turn_0") },
    });
  });
});
