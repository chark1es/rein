import { describe, expect, it } from "vitest";
import type { MessageItem, StreamTurn, TurnItem } from "@/lib/store/projection";
import { STEP_PAUSE_MS, TurnNews } from "./turnNews";

const reply = (id: string, streaming = false): MessageItem => ({
  kind: "message",
  itemId: id,
  role: "assistant",
  text: `words ${id}`,
  attachments: [],
  streaming,
});
const tool = (id: string, status = "running") =>
  ({
    kind: "tool",
    itemId: id,
    toolCall: { tool_call_id: id, name: `Tool ${id}`, status },
  }) as unknown as TurnItem;
const approval = { kind: "approval", itemId: "approval:1" } as unknown as TurnItem;
const turn = (
  id: string,
  items: TurnItem[],
  status: StreamTurn["status"] = "running",
): StreamTurn => ({
  id,
  startedAt: "2026-01-01T00:00:00Z",
  status,
  items,
  usage: null,
  changes: null,
});
const said = (id: string) => ({ kind: "message", text: `words ${id}` });

describe("what a screen reader is told of a thread (ADR-315)", () => {
  it("says a reply once, when it is whole, and the end of its turn", () => {
    const news = new TurnNews([turn("t1", [reply("a"), reply("b", true)])]);
    expect(news.next([turn("t1", [reply("a"), reply("b", true)])], 0)).toEqual([]);
    expect(news.next([turn("t1", [reply("a"), reply("b")])], 1)).toEqual([said("b")]);
    expect(news.next([turn("t1", [reply("a"), reply("b")])], 2)).toEqual([]);
    const over = [turn("t1", [reply("a"), reply("b"), reply("c")], "completed")];
    expect(news.next(over, 3)).toEqual([said("c"), { kind: "ended", status: "completed" }]);
    expect(news.next(over, 4)).toEqual([]);
  });

  it("says nothing of history, wherever it joins", () => {
    const live = turn("t5", [reply("a")]);
    const news = new TurnNews([live]);
    const older = turn("t1", [reply("old")], "completed");
    expect(news.next([older, live], 0)).toEqual([]);
    // A turn that was over by the time a dropped connection was back.
    const missed = turn("t6", [reply("m")], "completed");
    expect(news.next([older, { ...live, status: "completed" }, missed], 1)).toEqual([
      { kind: "ended", status: "completed" },
    ]);
  });

  it("ends one turn before it goes on with the next in the same update", () => {
    const news = new TurnNews([turn("t1", [])]);
    expect(
      news.next([turn("t1", [reply("a")], "completed"), turn("t2", [reply("b", true)])], 0),
    ).toEqual([said("a"), { kind: "ended", status: "completed" }]);
    expect(news.next([turn("t2", [reply("b")])], 1)).toEqual([said("b")]);
  });

  it("says a message and a question that come together, both", () => {
    const news = new TurnNews([turn("t1", [])]);
    expect(news.next([turn("t1", [reply("a"), approval])], 0)).toEqual([
      said("a"),
      { kind: "approval" },
    ]);
  });

  it("names a running step only after a pause", () => {
    const news = new TurnNews([turn("t1", [])]);
    expect(news.next([turn("t1", [tool("1")])], 0)).toEqual([{ kind: "step", tool: "Tool 1" }]);
    const second = [turn("t1", [tool("1", "completed"), tool("2")])];
    expect(news.next(second, 1_000)).toEqual([]);
    expect(news.next(second, STEP_PAUSE_MS)).toEqual([{ kind: "step", tool: "Tool 2" }]);
    expect(news.next(second, 3 * STEP_PAUSE_MS)).toEqual([]);
  });

  it("says only the newest of many replies read in at once", () => {
    const news = new TurnNews([]);
    const items = [reply("a"), reply("b"), reply("c")];
    expect(news.next([turn("t1", items)], 0)).toEqual([said("c")]);
  });
});
