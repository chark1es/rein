import { describe, expect, it } from "vitest";
import type { ToolCall } from "@/gen";
import type { StreamTurn } from "@/lib/store/projection";
import {
  countOccurrences,
  type FoldedItems,
  findMatches,
  stepMatch,
  toolFindKey,
} from "./threadFind";

function message(id: string, role: "user" | "assistant", text: string): StreamTurn {
  return {
    id,
    startedAt: "2026-11-18T09:00:00Z",
    status: "completed",
    items: [{ kind: "message", itemId: `${id}_m`, role, text, attachments: [], streaming: false }],
    usage: null,
    changes: null,
  };
}

const call = (id: string, output: string): ToolCall =>
  ({
    tool_call_id: id,
    name: "Bash",
    summary: "",
    input: { command: "cargo test" },
    output,
    status: "completed",
    started_at: "2026-11-18T09:00:00Z",
    completed_at: "2026-11-18T09:00:01Z",
    stats: null,
  }) as unknown as ToolCall;

describe("findMatches", () => {
  it("finds every occurrence across all rows, in reading order", () => {
    // 400 rows: far more than a virtualized stream ever renders at once.
    const turns = Array.from({ length: 400 }, (_, index) =>
      message(
        `t${index}`,
        index % 2 ? "assistant" : "user",
        index === 7 || index === 390 ? "Needle and needle" : "hay",
      ),
    );
    const matches = findMatches(turns, "NEEDLE");
    expect(matches.map((match) => [match.row, match.occurrence])).toEqual([
      [7, 0],
      [7, 1],
      [390, 0],
      [390, 1],
    ]);
    expect(matches[0]?.key).toBe("t7_m");
  });

  it("finds text in folded tool output and plans, naming the tool call", () => {
    const turns: StreamTurn[] = [
      {
        ...message("t0", "assistant", "running the tests"),
        items: [
          { kind: "tool", itemId: "x", toolCall: call("call_1", "error: flaky_auth failed") },
          {
            kind: "plan",
            itemId: "plan_1",
            entries: [{ content: "Fix flaky_auth", status: "pending" }],
          } as StreamTurn["items"][number],
        ],
      },
    ];
    const matches = findMatches(turns, "flaky_auth");
    expect(matches).toEqual([
      { row: 0, key: toolFindKey("call_1"), occurrence: 0, toolCallId: "call_1" },
      { row: 0, key: "plan_1", occurrence: 0 },
    ]);
  });

  it("has nothing for a blank query", () => {
    expect(findMatches([message("t0", "user", "text")], "   ")).toEqual([]);
  });

  it("folds an item again only when it changed", () => {
    const folded: FoldedItems = new WeakMap();
    let reads = 0;
    const counted = (id: string, text: string): StreamTurn => {
      const turn = message(id, "assistant", text);
      const item = turn.items[0] as StreamTurn["items"][number];
      Object.defineProperty(item, "text", {
        get: () => {
          reads += 1;
          return text;
        },
      });
      return turn;
    };
    const earlier = Array.from({ length: 50 }, (_, index) => counted(`t${index}`, "needle"));
    expect(findMatches([...earlier, counted("live", "a needle")], "needle", folded)).toHaveLength(
      51,
    );
    reads = 0;
    // The running reply grew: the fold replaced its item, and no other.
    const grown = [...earlier, counted("live", "a needle, a needle")];
    expect(findMatches(grown, "needle", folded)).toHaveLength(52);
    expect(reads).toBe(1);
  });

  it("ignores case and accents on Latin letters", () => {
    expect(countOccurrences("Configuración y CONFIGURACION", "configuracion")).toBe(2);
  });
});

describe("stepMatch", () => {
  it("wraps both ways and starts at an end", () => {
    expect(stepMatch(2, 3, 1)).toBe(0);
    expect(stepMatch(0, 3, -1)).toBe(2);
    expect(stepMatch(-1, 3, 1)).toBe(0);
    expect(stepMatch(-1, 3, -1)).toBe(2);
    expect(stepMatch(0, 0, 1)).toBe(-1);
  });
});
