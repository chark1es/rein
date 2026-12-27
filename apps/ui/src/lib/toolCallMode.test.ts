// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { afterEach, beforeEach, describe, expect, it } from "vitest";

import type { ToolCall } from "@/gen";
import type { TurnItem } from "@/lib/store/projection";
import {
  LEGACY_SHOW_TOOL_CALLS_KEY,
  MAX_THREAD_OVERRIDES,
  readToolCallMode,
  reloadToolCallModes,
  setThreadToolCallMode,
  setToolCallMode,
  THREAD_TOOL_CALL_MODES_KEY,
  TOOL_CALL_MODE_KEY,
  threadToolCallMode,
  threadToolCallOverride,
  visibleTurnItems,
} from "./toolCallMode";

function say(itemId: string, text: string, role: "user" | "assistant" = "assistant"): TurnItem {
  return { kind: "message", itemId, role, text, attachments: [], streaming: false };
}

function call(itemId: string, status: ToolCall["status"]): TurnItem {
  return {
    kind: "tool",
    itemId,
    toolCall: { id: itemId, name: "Bash", status } as unknown as ToolCall,
  };
}

const error: TurnItem = {
  kind: "error",
  itemId: "e1",
  message: "boom",
  hint: null,
  retryable: false,
};

const ids = (items: TurnItem[]) => items.map((item) => item.itemId);

beforeEach(() => {
  window.localStorage.clear();
  reloadToolCallModes();
});

afterEach(() => {
  window.localStorage.clear();
  reloadToolCallModes();
});

describe("the old Show tool calls switch", () => {
  it("migrates Off to Hide all and removes the old key", () => {
    window.localStorage.setItem(LEGACY_SHOW_TOOL_CALLS_KEY, "false");
    expect(readToolCallMode(window.localStorage)).toBe("hide-all");
    expect(window.localStorage.getItem(TOOL_CALL_MODE_KEY)).toBe("hide-all");
    expect(window.localStorage.getItem(LEGACY_SHOW_TOOL_CALLS_KEY)).toBeNull();
  });

  it("migrates On to Show all", () => {
    window.localStorage.setItem(LEGACY_SHOW_TOOL_CALLS_KEY, "true");
    expect(readToolCallMode(window.localStorage)).toBe("all");
    expect(window.localStorage.getItem(TOOL_CALL_MODE_KEY)).toBe("all");
  });

  it("shows everything when nothing was ever chosen", () => {
    expect(readToolCallMode(window.localStorage)).toBe("all");
    expect(window.localStorage.getItem(TOOL_CALL_MODE_KEY)).toBeNull();
  });

  it("keeps a saved mode over the old key", () => {
    window.localStorage.setItem(TOOL_CALL_MODE_KEY, "zen");
    window.localStorage.setItem(LEGACY_SHOW_TOOL_CALLS_KEY, "false");
    expect(readToolCallMode(window.localStorage)).toBe("zen");
  });

  it("ignores a damaged value", () => {
    window.localStorage.setItem(TOOL_CALL_MODE_KEY, "loud");
    expect(readToolCallMode(window.localStorage)).toBe("all");
  });
});

describe("per-thread choices", () => {
  it("override the device setting for that thread only", () => {
    setToolCallMode("hide-successful");
    setThreadToolCallMode("t1", "zen");
    expect(threadToolCallMode("t1")).toBe("zen");
    expect(threadToolCallMode("t2")).toBe("hide-successful");
    reloadToolCallModes();
    expect(threadToolCallMode("t1")).toBe("zen");
  });

  it("clear when the device setting is chosen, so the thread follows it again", () => {
    setThreadToolCallMode("t1", "zen");
    setThreadToolCallMode("t1", "all");
    expect(threadToolCallOverride("t1")).toBeNull();
    setToolCallMode("hide-all");
    expect(threadToolCallMode("t1")).toBe("hide-all");
  });

  it("keep at most the newest overrides", () => {
    for (let index = 0; index <= MAX_THREAD_OVERRIDES; index += 1) {
      setThreadToolCallMode(`t${index}`, "zen");
    }
    const stored = JSON.parse(window.localStorage.getItem(THREAD_TOOL_CALL_MODES_KEY) ?? "{}");
    expect(Object.keys(stored)).toHaveLength(MAX_THREAD_OVERRIDES);
    expect(threadToolCallOverride("t0")).toBeNull();
    expect(threadToolCallOverride(`t${MAX_THREAD_OVERRIDES}`)).toBe("zen");
  });
});

describe("what a turn shows", () => {
  const items = [
    say("m1", "Looking."),
    call("ok", "completed"),
    call("bad", "failed"),
    call("no", "denied"),
    call("run", "running"),
    error,
    say("m2", "Done."),
  ];

  it("shows everything in Show all", () => {
    expect(ids(visibleTurnItems(items, "all", "completed"))).toEqual(ids(items));
  });

  it("keeps running, failed and denied calls in Hide successful", () => {
    expect(ids(visibleTurnItems(items, "hide-successful", "running"))).toEqual([
      "m1",
      "bad",
      "no",
      "run",
      "e1",
      "m2",
    ]);
  });

  it("says in every language that Hide successful keeps denied calls too", () => {
    // The hint must match the filter above: failed and denied calls stay.
    const hints: Record<string, string> = {
      en: "denied",
      es: "deniega",
      ja: "拒否",
      "zh-CN": "拒绝",
    };
    for (const [locale, word] of Object.entries(hints)) {
      const strings = JSON.parse(
        readFileSync(resolve(__dirname, `i18n/locales/${locale}/thread.json`), "utf8"),
      ) as { toolCallModes?: { hideSuccessfulHint?: string } };
      expect(strings.toolCallModes?.hideSuccessfulHint, locale).toContain(word);
    }
  });

  it("drops every call in Hide all", () => {
    expect(ids(visibleTurnItems(items, "hide-all", "completed"))).toEqual(["m1", "e1", "m2"]);
  });

  it("shows only the final reply and errors in Zen once the turn ends", () => {
    expect(ids(visibleTurnItems(items, "zen", "completed"))).toEqual(["e1", "m2"]);
  });

  it("shows no reply in Zen while the turn runs", () => {
    expect(ids(visibleTurnItems(items, "zen", "running"))).toEqual(["e1"]);
  });

  it("keeps a reply finished before a steer in Zen", () => {
    const steered = [
      say("m1", "First answer."),
      call("t1", "completed"),
      say("s1", "Actually, do this.", "user"),
      say("m2", "Thinking out loud."),
      say("m3", "Final."),
    ];
    expect(ids(visibleTurnItems(steered, "zen", "completed"))).toEqual(["m1", "s1", "m3"]);
    expect(ids(visibleTurnItems(steered, "zen", "running"))).toEqual(["m1", "s1"]);
  });

  it("looks only at the very next message for a steer in Zen", () => {
    const steered = [
      say("m1", "Answer."),
      say("blank", " "),
      say("s1", "Do this.", "user"),
      { ...say("m2", "Cut off"), streaming: true } as TurnItem,
      say("s2", "And this.", "user"),
    ];
    // A blank reply still stands between m1 and the steer.
    expect(ids(visibleTurnItems(steered, "zen", "running"))).toEqual(["s1", "s2"]);
    expect(ids(visibleTurnItems(steered, "zen", "completed"))).toEqual(["s1", "m2", "s2"]);
  });
});
