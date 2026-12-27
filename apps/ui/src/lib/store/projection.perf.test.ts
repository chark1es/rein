import { describe, expect, test, vi } from "vitest";
import type { Event } from "@/gen";
import { longThreadEvents } from "@/test/longThread";
import { createThreadLog, foldEvent, foldEvents, type ThreadLog } from "./projection";

/**
 * Budgets for the thread projection (ADR-114). The identity checks are exact;
 * the time budget is loose enough for a slow CI box and still fails the old
 * fold, which copied every turn on every event (about 4 s for this fixture on
 * a desktop, against about 0.1 s now).
 */
describe("projection budgets", () => {
  function replayed(turns: number): ThreadLog {
    return foldEvents(createThreadLog(), longThreadEvents("t", { turns }));
  }

  test("a 800-turn journal (64,000 events) folds within 1.5 s, one event at a time", () => {
    const events = longThreadEvents("t", { turns: 800 });
    const start = performance.now();
    let log = createThreadLog();
    for (const { seq, event } of events) {
      log = foldEvent(log, event);
      log = { ...log, nextSeq: seq };
    }
    const elapsed = performance.now() - start;
    expect(log.turns).toHaveLength(1600);
    expect(elapsed).toBeLessThan(1500);
  });

  test("the batch fold gives the same log as folding one event at a time", () => {
    // A prompt row takes the fold's clock as its time; hold it still.
    vi.useFakeTimers({ now: new Date("2026-12-08T00:00:00.000Z") });
    try {
      const events = longThreadEvents("t", { turns: 20, deltasPerTurn: 5, toolsPerTurn: 2 });
      let single = createThreadLog();
      for (const { seq, event } of events) single = { ...foldEvent(single, event), nextSeq: seq };
      const batch = foldEvents(createThreadLog(), events);
      expect(batch.nextSeq).toBe(single.nextSeq);
      expect(JSON.stringify(batch.turns)).toBe(JSON.stringify(single.turns));
    } finally {
      vi.useRealTimers();
    }
  });

  test("a streamed token changes only its own turn and item", () => {
    const before = replayed(50);
    const last = before.turns.length - 1;
    const turnId = before.turns[last]?.id as string;
    const delta: Event = {
      type: "message_delta",
      thread_id: "t",
      turn_id: turnId,
      item_id: "item_reply_49",
      text: " more",
    };
    const after = foldEvent(before, delta);
    expect(after).not.toBe(before);
    expect(after.turns[last]).not.toBe(before.turns[last]);
    for (let index = 0; index < last; index += 1) {
      expect(after.turns[index]).toBe(before.turns[index]);
    }
    const items = before.turns[last]?.items ?? [];
    const changed = items.findIndex((item) => item.itemId === "item_reply_49");
    items.forEach((item, index) => {
      if (index === changed) expect(after.turns[last]?.items[index]).not.toBe(item);
      else expect(after.turns[last]?.items[index]).toBe(item);
    });
    // The input log is never edited.
    const original = items[changed];
    expect(original?.kind === "message" && original.text.endsWith(" more")).toBe(false);
    expect(after.approvals).toBe(before.approvals);
    expect(after.pending).toBe(before.pending);
  });

  test("an event that changes nothing returns the same log", () => {
    const before = replayed(3);
    const upsert = { type: "thread_upserted", thread_id: "t" } as Event;
    expect(foldEvent(before, upsert)).toBe(before);
    const fsChanged = { type: "fs_changed", thread_id: "t" } as unknown as Event;
    expect(foldEvent(before, fsChanged)).toBe(before);
    const repeatPrompt = longThreadEvents("t", { turns: 1 })[0]?.event as Event;
    expect(foldEvent(before, repeatPrompt)).toBe(before);
  });

  test("a delta into a long turn's newest reply reads only from the end", () => {
    let log = createThreadLog();
    const fold = (event: Event) => {
      log = foldEvent(log, event);
    };
    fold({
      type: "turn_started",
      thread_id: "t",
      turn_id: "live",
      started_at: "2026-01-01T00:00:00Z",
    });
    for (let index = 0; index < 500; index += 1) {
      fold({
        type: "item_completed",
        thread_id: "t",
        turn_id: "live",
        item: {
          kind: "message",
          item_id: `step_${index}`,
          role: "assistant",
          text: "x",
          attachments: [],
        },
      });
    }
    fold({ type: "message_delta", thread_id: "t", turn_id: "live", item_id: "reply", text: "a" });
    // Count reads of every earlier item's kind.
    let reads = 0;
    const items = log.turns.at(-1)?.items ?? [];
    for (let index = 0; index < items.length - 1; index += 1) {
      const item = items[index] as object;
      const kind = (item as { kind: string }).kind;
      items[index] = Object.defineProperty({ ...item }, "kind", {
        get: () => {
          reads += 1;
          return kind;
        },
        enumerable: true,
      }) as (typeof items)[number];
    }
    for (let index = 0; index < 20; index += 1) {
      fold({ type: "message_delta", thread_id: "t", turn_id: "live", item_id: "reply", text: "b" });
    }
    const reply = log.turns.at(-1)?.items.at(-1);
    expect(reply?.kind === "message" ? reply.text : "").toBe(`a${"b".repeat(20)}`);
    expect(reads).toBe(0);
  });

  test("a batch finds each tool call's row among other rows and later batches", () => {
    vi.useFakeTimers({ now: new Date("2026-12-08T00:00:00.000Z") });
    try {
      const at = "2026-01-01T00:00:00Z";
      const tool = (id: string, status: "running" | "completed"): Event => ({
        type: "tool_call",
        thread_id: "t",
        turn_id: "live",
        tool_call: {
          tool_call_id: id,
          name: "Bash",
          status,
          summary: id,
          input: null,
          output: null,
          started_at: at,
          completed_at: status === "running" ? null : at,
        },
      });
      const delta = (id: string): Event => ({
        type: "message_delta",
        thread_id: "t",
        turn_id: "live",
        item_id: id,
        text: "x",
      });
      const events: Event[] = [
        { type: "turn_started", thread_id: "t", turn_id: "live", started_at: at },
        tool("a", "running"),
        delta("m1"),
        tool("b", "running"),
        tool("a", "completed"),
        delta("m2"),
        tool("c", "running"),
        tool("b", "completed"),
        {
          type: "turn_completed",
          thread_id: "t",
          turn_id: "live",
          status: "completed",
          usage: {
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            cost_micros: 0,
            duration_ms: 0,
            generation_ms: 0,
            tps: 0,
          },
        },
        // Late updates for an ended turn: a known call and a new one.
        tool("c", "running"),
        tool("d", "running"),
      ];
      const entries = events.map((event, index) => ({ seq: index + 1, event }));
      const single = events.reduce((log, event) => foldEvent(log, event), createThreadLog());
      const whole = foldEvents(createThreadLog(), entries);
      expect(whole.turns).toEqual(single.turns);
      expect(whole.turns[0]?.items.map((item) => item.itemId)).toEqual([
        "tool:a",
        "m1",
        "tool:b",
        "m2",
        "tool:c",
        "tool:d",
      ]);
      // Every split gives the same log, and the first batch's stays as it was.
      for (let cut = 1; cut < entries.length; cut += 1) {
        const first = foldEvents(createThreadLog(), entries.slice(0, cut));
        const before = JSON.stringify(first.turns);
        expect(foldEvents(first, entries.slice(cut)).turns).toEqual(whole.turns);
        expect(JSON.stringify(first.turns)).toBe(before);
      }
    } finally {
      vi.useRealTimers();
    }
  });
});
