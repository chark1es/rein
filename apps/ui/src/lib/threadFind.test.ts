import { describe, expect, it } from "vitest";
import type { ToolCall } from "@/gen";
import type { StreamTurn } from "@/lib/store/projection";
import {
  countOccurrences,
  type FoldedItems,
  findMatches,
  findTarget,
  quotedOccurrence,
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
      {
        row: 0,
        turn: turns[0]?.id,
        key: toolFindKey("call_1"),
        occurrence: 0,
        toolCallId: "call_1",
      },
      { row: 0, turn: turns[0]?.id, key: "plan_1", occurrence: 0 },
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

describe("the message a search result names (ADR-314)", () => {
  const target = { turnId: "u4", itemId: "m6", quote: "deploy now", terms: ["deploy"] };
  const turn = (id: string, itemId: string, forkTurnId?: string): StreamTurn => {
    const base = message(id, id.startsWith("cue:") ? "user" : "assistant", "deploy now");
    const items = base.items.map((item) => ({ ...item, itemId }));
    return { ...base, items, ...(forkTurnId ? { forkTurnId } : {}) };
  };

  it("is that item in that turn, never one with the same name or the same words", () => {
    expect(findTarget([turn("u3", "m6"), turn("u4", "m5")], target)).toBeNull();
    expect(findTarget([turn("u3", "m6"), turn("u4", "m6"), turn("u5", "m6")], target)?.row).toBe(1);
  });

  it("finds the person's own message on the row that names its turn", () => {
    expect(findTarget([turn("cue:user:m6", "m6", "u3")], target)).toBeNull();
    expect(findTarget([turn("cue:user:m6", "m6", "u4")], target)?.row).toBe(0);
    // Queued behind another turn: the row names none.
    expect(findTarget([turn("cue:user:m6", "m6")], target)?.row).toBe(0);
  });

  it("takes the occurrence the quote holds, with its white space run together", () => {
    const text = `  deploy one\n\ndeploy two\n${"word ".repeat(40)}\n  deploy three, deploy four`;
    expect(quotedOccurrence(text, "deploy", "…word deploy three, deploy four")).toBe(2);
    expect(quotedOccurrence(text, "deploy", "deploy one deploy two…")).toBe(0);
    expect(quotedOccurrence(text, "deploy", "not in it")).toBe(0);
  });
});
