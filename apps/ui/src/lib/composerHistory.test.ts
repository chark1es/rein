import { describe, expect, it } from "vitest";

import type { MessageRole, ThreadSummary } from "@/gen";
import type { StreamTurn, ThreadLog, TurnItem } from "@/lib/store/projection";
import {
  caretOnFirstLine,
  draftPrompts,
  movedPromptIndex,
  sentPrompts,
  stepPromptHistory,
} from "./composerHistory";

function message(role: MessageRole, text: string): TurnItem {
  return {
    kind: "message",
    itemId: `${role}:${text}`,
    role,
    text,
    attachments: [],
    streaming: false,
  };
}

function turn(id: string, items: TurnItem[]): StreamTurn {
  return {
    id,
    startedAt: "2026-01-01T12:00:00.000Z",
    status: "completed",
    items,
    usage: null,
    changes: null,
  };
}

function log(turns: StreamTurn[], pendingText: string[] = []): ThreadLog {
  return {
    turns,
    nextSeq: 0,
    loaded: true,
    loading: false,
    approvals: {},
    guestRequests: [],
    pending: pendingText.map((text, index) => ({
      id: `pending-${index}`,
      text,
      attachments: [],
      at: "2026-01-01T12:00:00.000Z",
      sending: true,
    })),
    cutTurns: [],
  };
}

describe("sentPrompts", () => {
  it("reads user messages in order and skips assistant text and blanks", () => {
    const thread = log([
      turn("1", [message("user", "first prompt"), message("assistant", "answer")]),
      turn("2", [message("user", "  "), message("user", "second prompt")]),
    ]);

    expect(sentPrompts(thread)).toEqual(["first prompt", "second prompt"]);
  });

  it("includes messages still pending and collapses immediate repeats", () => {
    const thread = log(
      [turn("1", [message("user", "deploy")]), turn("2", [message("user", "deploy")])],
      ["deploy", "and verify"],
    );

    expect(sentPrompts(thread)).toEqual(["deploy", "and verify"]);
  });

  it("returns nothing without a log", () => {
    expect(sentPrompts(undefined)).toEqual([]);
    expect(sentPrompts(null)).toEqual([]);
  });
});

describe("stepPromptHistory", () => {
  const prompts = ["one", "two", "three"];

  it("saves the in-progress text on the first step back", () => {
    const step = stepPromptHistory({
      direction: "backward",
      prompts,
      state: { index: -1, draft: "" },
      current: "half-typed",
    });

    expect(step).toEqual({ index: 2, draft: "half-typed", text: "three" });
  });

  it("walks back to the oldest prompt and stops there", () => {
    const first = stepPromptHistory({
      direction: "backward",
      prompts,
      state: { index: 2, draft: "half-typed" },
      current: "three",
    });
    expect(first).toEqual({ index: 1, draft: "half-typed", text: "two" });
    if (!first) throw new Error("expected a prompt");

    const second = stepPromptHistory({
      direction: "backward",
      prompts,
      state: { index: first.index, draft: first.draft },
      current: "two",
    });
    expect(second).toEqual({ index: 0, draft: "half-typed", text: "one" });
    if (!second) throw new Error("expected a prompt");

    expect(
      stepPromptHistory({
        direction: "backward",
        prompts,
        state: { index: second.index, draft: second.draft },
        current: "one",
      }),
    ).toBeNull();
  });

  it("walks forward and finally restores the in-progress text", () => {
    let step = stepPromptHistory({
      direction: "forward",
      prompts,
      state: { index: 0, draft: "half-typed" },
      current: "one",
    });
    expect(step).toEqual({ index: 1, draft: "half-typed", text: "two" });

    step = stepPromptHistory({
      direction: "forward",
      prompts,
      state: { index: 2, draft: "half-typed" },
      current: "three",
    });
    expect(step).toEqual({ index: -1, draft: "", text: "half-typed" });
  });

  it("does nothing without prompts or outside history mode", () => {
    expect(
      stepPromptHistory({
        direction: "backward",
        prompts: [],
        state: { index: -1, draft: "" },
        current: "text",
      }),
    ).toBeNull();
    expect(
      stepPromptHistory({
        direction: "forward",
        prompts,
        state: { index: -1, draft: "" },
        current: "text",
      }),
    ).toBeNull();
  });
});

describe("caretOnFirstLine", () => {
  it("accepts a caret on the first line with no selection", () => {
    expect(caretOnFirstLine("hello", 0, 0)).toBe(true);
    expect(caretOnFirstLine("hello", 3, 3)).toBe(true);
    expect(caretOnFirstLine("hello\nworld", 4, 4)).toBe(true);
    expect(caretOnFirstLine("", 0, 0)).toBe(true);
  });

  it("rejects a caret past the first newline", () => {
    expect(caretOnFirstLine("hello\nworld", 5, 5)).toBe(true);
    expect(caretOnFirstLine("hello\nworld", 6, 6)).toBe(false);
    expect(caretOnFirstLine("hello\nworld", 8, 8)).toBe(false);
    expect(caretOnFirstLine("\n", 1, 1)).toBe(false);
  });

  it("rejects any selection", () => {
    expect(caretOnFirstLine("hello", 1, 3)).toBe(false);
  });
});

describe("draftPrompts", () => {
  const log = (texts: string[]) =>
    ({
      turns: [{ items: texts.map((text) => ({ kind: "message", role: "user", text })) }],
      pending: [],
    }) as unknown as ThreadLog;
  const thread = (id: string, workspace: string, at: string, extra = {}) =>
    ({
      thread_id: id,
      host: "h",
      workspace_path: workspace,
      last_activity: at,
      ...extra,
    }) as ThreadSummary;

  it("recalls the folder's prompts, oldest thread first, without repeats", () => {
    const prompts = draftPrompts(
      [
        thread("b", "/code/api", "2026-12-02"),
        thread("a", "/code/api/", "2026-12-01"),
        thread("c", "/code/web", "2026-12-03"),
        thread("d", "/code/api", "2026-12-04", { chat: true }),
      ],
      { a: log(["one", "two"]), b: log(["two", "three"]), c: log(["web"]), d: log(["chat"]) },
      "h",
      "/code/api",
    );
    expect(prompts).toEqual(["one", "two", "three"]);
  });

  it("recalls nothing for a chat or another host", () => {
    const threads = [thread("a", "/code/api", "2026-12-01")];
    const logs = { a: log(["one"]) };
    expect(draftPrompts(threads, logs, "h", null)).toEqual([]);
    expect(draftPrompts(threads, logs, "other", "/code/api")).toEqual([]);
  });
});

describe("goal prompts (ADR-144)", () => {
  it("are rein's, so prompt recall never offers them", () => {
    const goalPrompt: TurnItem = {
      ...message("user", "Continue working toward the goal (turn 2 of 20): ship"),
      itemId: "item_goal_0190abc_0190def",
    };
    const prompts = sentPrompts(
      log([turn("t1", [message("user", "fix the parser")]), turn("t2", [goalPrompt])]),
    );
    expect(prompts).toEqual(["fix the parser"]);
  });
});

describe("movedPromptIndex", () => {
  it("follows a prompt when older ones load before it and new ones after", () => {
    expect(movedPromptIndex(["c", "d"], ["a", "b", "c", "d"], 0)).toBe(2);
    expect(movedPromptIndex(["c", "d"], ["a", "b", "c", "d", "e"], 1)).toBe(3);
    expect(movedPromptIndex(["c", "d"], ["c", "d", "e"], 0)).toBe(0);
  });

  it("is not fooled by a prompt sent before with the same words", () => {
    expect(movedPromptIndex(["yes", "go"], ["yes", "no", "yes", "go"], 0)).toBe(2);
  });

  it("stays inside a history that was replaced", () => {
    expect(movedPromptIndex(["a", "b", "c"], ["x"], 2)).toBe(0);
    expect(movedPromptIndex(["a"], [], -1)).toBe(-1);
  });
});
