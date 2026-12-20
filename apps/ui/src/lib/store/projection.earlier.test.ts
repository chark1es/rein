import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { Event } from "@/gen";
import { longThreadEvents } from "@/test/longThread";
import { createThreadLog, foldEvents, prependEarlier, type ThreadLog } from "./projection";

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
    const joined = prependEarlier(
      fold(entries.filter(({ seq }) => seq <= cut)),
      tail,
      undefined,
    );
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
