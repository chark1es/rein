import { describe, expect, it } from "vitest";

import type { StreamTurn } from "@/lib/store/projection";
import { forkableTurn, latestForkableTurn } from "./fork";

function turn(input: Partial<StreamTurn> & { id: string }): StreamTurn {
  return {
    startedAt: "2026-01-01T00:00:00Z",
    status: "completed",
    items: [
      {
        kind: "message",
        itemId: `${input.id}:item`,
        role: "assistant",
        text: "done",
        attachments: [],
        streaming: false,
      },
    ],
    usage: null,
    changes: null,
    ...input,
  };
}

function cue(input: { id: string; turnId: string; imported?: boolean }): StreamTurn {
  const turn: StreamTurn = {
    id: `cue:user:${input.id}`,
    startedAt: "2026-01-01T00:00:00Z",
    status: "completed",
    items: [
      {
        kind: "message",
        itemId: input.id,
        role: "user",
        text: "a prompt",
        attachments: [],
        streaming: false,
      },
    ],
    usage: null,
    changes: null,
    forkTurnId: input.turnId,
  };
  if (input.imported) turn.imported = true;
  return turn;
}

describe("forkableTurn", () => {
  it("names a finished daemon turn", () => {
    const row = turn({ id: "turn_1" });
    expect(forkableTurn(row, [row])).toBe("turn_1");
  });

  it("refuses a running turn", () => {
    const row = turn({ id: "turn_1", status: "running" });
    expect(forkableTurn(row, [row])).toBeNull();
  });

  it("uses the real turn id behind a copied user cue", () => {
    const row = cue({ id: "item_1", turnId: "turn_imported", imported: true });
    expect(forkableTurn(row, [row])).toBe("turn_imported");
  });

  it("does not offer a live cue whose turn is still running", () => {
    const row = cue({ id: "item_1", turnId: "turn_1" });
    const daemon = turn({ id: "turn_1", status: "running" });
    expect(forkableTurn(row, [row, daemon])).toBeNull();
  });

  it("offers a prompt-only turn once its daemon turn settled", () => {
    // The agent answered nothing, so the turn has no items of its own; the cue
    // still names it, and its settled state is what enables the fork.
    const row = cue({ id: "item_1", turnId: "turn_1" });
    const daemon = turn({ id: "turn_1", items: [] });
    expect(forkableTurn(row, [row, daemon])).toBe("turn_1");
  });

  it("does not offer a cue whose turn has not started", () => {
    const row = cue({ id: "item_1", turnId: "turn_queued" });
    expect(forkableTurn(row, [row])).toBeNull();
  });

  it("does not offer a turn without content", () => {
    const row = turn({ id: "turn_1", items: [] });
    expect(forkableTurn(row, [row])).toBeNull();
  });

  it("refuses a prompt row whose owner could not be named", () => {
    // An older journal's queued prompt: the projection refused to point it at
    // the turn it was filed under, so there is no turn to fork.
    const row: StreamTurn = {
      ...cue({ id: "item_1", turnId: "turn_1" }),
    };
    delete row.forkTurnId;
    expect(forkableTurn(row, [row, turn({ id: "turn_1" })])).toBeNull();
    expect(latestForkableTurn([turn({ id: "turn_0" }), row])).toBeNull();
  });
});

describe("latestForkableTurn", () => {
  it("is null while the newest turn is unsettled", () => {
    const log = [turn({ id: "turn_1" }), turn({ id: "turn_2", status: "running" })];
    expect(latestForkableTurn(log)).toBeNull();
  });

  it("names the newest turn once it settles", () => {
    const log = [turn({ id: "turn_1" }), turn({ id: "turn_2" })];
    expect(latestForkableTurn(log)).toBe("turn_2");
  });

  it("returns null when nothing is finished", () => {
    expect(latestForkableTurn([turn({ id: "turn_1", status: "running" })])).toBeNull();
    expect(latestForkableTurn([])).toBeNull();
  });

  it("resolves a prompt-only turn through its cue", () => {
    const log = [cue({ id: "item_1", turnId: "turn_1" }), turn({ id: "turn_1", items: [] })];
    expect(latestForkableTurn(log)).toBe("turn_1");
  });

  it("stops at a later prompt still waiting behind a promoted turn", () => {
    // B was promoted and its daemon row lands after C's cue, but C was sent
    // later and is still waiting; the newest logical turn is C.
    const settledA = turn({ id: "turn_a" });
    const cueB = cue({ id: "item_b", turnId: "turn_b" });
    const cueC = cue({ id: "item_c", turnId: "turn_c" });
    const daemonB = turn({ id: "turn_b" });
    expect(latestForkableTurn([settledA, cueB, cueC, daemonB])).toBeNull();
    // Once C runs and settles, it is the newest turn again.
    const daemonC = turn({ id: "turn_c" });
    expect(latestForkableTurn([settledA, cueB, cueC, daemonB, daemonC])).toBe("turn_c");
  });

  it("skips a move or provider-switch divider to the real turn before it", () => {
    const settled = turn({ id: "turn_1" });
    const moved = turn({
      id: "moved:/work/api:2026-01-01T00:01:00Z",
      divider: true,
      items: [{ kind: "thread_moved", itemId: "moved", from: "/work/app", to: "/work/api" }],
    });
    const switched = turn({
      id: "switch:claude_code:codex:2026-01-01T00:02:00Z",
      divider: true,
      items: [{ kind: "harness_switch", itemId: "switch", from: "claude_code", to: "codex" }],
    });
    expect(forkableTurn(moved, [settled, moved])).toBeNull();
    expect(forkableTurn(switched, [settled, switched])).toBeNull();
    expect(latestForkableTurn([settled, moved])).toBe("turn_1");
    expect(latestForkableTurn([settled, switched])).toBe("turn_1");
    expect(latestForkableTurn([settled, moved, switched])).toBe("turn_1");
  });
});

describe("latestForkableTurn cost", () => {
  /** Turns whose `forkTurnId` reads are counted. */
  function counted(count: number): { turns: StreamTurn[]; reads: () => number } {
    let reads = 0;
    const turns = Array.from({ length: count }, (_, index) => {
      const row = turn({ id: `turn_${index}` });
      Object.defineProperty(row, "forkTurnId", {
        enumerable: true,
        get() {
          reads += 1;
          return undefined;
        },
      });
      return row;
    });
    return { turns, reads: () => reads };
  }

  it("reads each row a fixed number of times, however long the thread", () => {
    const { turns, reads } = counted(2_000);
    expect(latestForkableTurn(turns)).toBe("turn_1999");
    // A scan per row would read 2,000 × 2,000 times.
    expect(reads()).toBeLessThanOrEqual(turns.length * 4);
  });

  it("answers the same rows again without reading them", () => {
    const { turns, reads } = counted(100);
    latestForkableTurn(turns);
    const first = reads();
    expect(latestForkableTurn(turns)).toBe("turn_99");
    expect(reads()).toBe(first);
  });
});

describe("forkableTurn cost", () => {
  it("looks a cue's daemon turn up without scanning the rows for every cue", () => {
    let reads = 0;
    const counted = (id: string): StreamTurn => {
      const row = turn({ id: "placeholder" });
      Object.defineProperty(row, "id", {
        enumerable: true,
        get() {
          reads += 1;
          return id;
        },
      });
      return row;
    };
    const count = 1_000;
    const cues = Array.from({ length: count }, (_, index) =>
      cue({ id: `item_${index}`, turnId: `turn_${index}` }),
    );
    const turns = [
      ...cues,
      ...Array.from({ length: count }, (_, index) => counted(`turn_${index}`)),
    ];
    for (const row of cues) expect(forkableTurn(row, turns)).toBe(row.forkTurnId);
    // One index of the rows, not a scan per cue (1,000 × 1,000 reads).
    expect(reads).toBeLessThanOrEqual(count * 3);
  });
});
