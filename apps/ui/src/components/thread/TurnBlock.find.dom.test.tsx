// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { closeThreadFind, openThreadFind, revealToolForFind } from "@/features/threadFind/store";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn } from "@/lib/store/projection";
import { setThreadToolCallMode } from "@/lib/toolCallMode";
import { openRowCount, resetOpenRows } from "./ToolCard";
import { TurnBlock, turnSummaryProps } from "./TurnBlock";

await ensureNamespaces(["composer", "ide", "thread"]);

const summary = {
  thread_id: "thread_find",
  parent_thread_id: null,
  host: "host_1",
  harness: "claude_code",
  title: "Find",
  workspace_path: "/work",
  model: "claude-sonnet",
  runtime_mode: "approval_required",
  agent_state: "done",
  tab: "done",
} as ThreadSummary;

const turn: StreamTurn = {
  id: "turn_1",
  startedAt: "2026-01-01T00:00:00Z",
  status: "completed",
  items: [
    {
      kind: "tool",
      itemId: "call_1",
      toolCall: {
        tool_call_id: "call_1",
        name: "Read",
        status: "completed",
        summary: "Read needle.ts",
        input: { path: "/work/needle.ts" },
        output: "the needle",
        started_at: "2026-01-01T00:00:00Z",
        completed_at: "2026-01-01T00:00:00.200Z",
      },
    },
    {
      kind: "message",
      itemId: "reply",
      role: "assistant",
      text: "Done.",
      attachments: [],
      streaming: false,
    },
  ],
  usage: null,
  changes: null,
};

function block(shown: StreamTurn) {
  return (
    <TurnBlock
      turn={shown}
      turns={[shown]}
      threadId="thread_find"
      {...turnSummaryProps(summary)}
      onReply={() => {}}
    />
  );
}

function show() {
  return render(block(turn));
}

/** The turn with a second call after the first, so both sit in a group. */
function grouped(output: string): StreamTurn {
  const [call, reply] = turn.items;
  if (call?.kind !== "tool" || !reply) throw new Error("the fixture changed");
  const second = { ...call.toolCall, tool_call_id: "call_2", summary: "Read other.ts", output };
  return { ...turn, items: [call, { kind: "tool", itemId: "call_2", toolCall: second }, reply] };
}

afterEach(() => {
  cleanup();
  closeThreadFind();
  resetOpenRows();
  setThreadToolCallMode("thread_find", null);
});

describe("tool-call modes and find in thread", () => {
  it("shows the call find reveals even when the thread hides tool calls", () => {
    setThreadToolCallMode("thread_find", "hide-all");
    const hidden = show();
    expect(hidden.container.textContent).not.toContain("needle.ts");
    hidden.unmount();

    openThreadFind("thread_find", "needle");
    revealToolForFind("call_1");
    const revealed = show();
    expect(revealed.container.textContent).toContain("needle");
    expect(screen.getByText("Done.")).toBeTruthy();
  });

  it("lets a call and its group be closed under the match, until the next step (ADR-315)", () => {
    const view = render(block(grouped("one line")));
    act(() => {
      openThreadFind("thread_find", "needle");
      revealToolForFind("call_1");
    });
    const row = (name: RegExp) => screen.getByRole("button", { name });
    const isOpen = (name: RegExp) => row(name).getAttribute("aria-expanded");
    expect(isOpen(/2 tool calls/)).toBe("true");
    expect(isOpen(/needle\.ts/)).toBe("true");

    fireEvent.click(row(/needle\.ts/));
    expect(isOpen(/needle\.ts/)).toBe("false");
    fireEvent.click(row(/2 tool calls/));
    expect(isOpen(/2 tool calls/)).toBe("false");
    // More output arrives: both stay shut.
    view.rerender(block(grouped("one line\nand another")));
    expect(isOpen(/2 tool calls/)).toBe("false");

    // The next match, in the same call, opens both again.
    act(() => revealToolForFind("call_1"));
    expect(isOpen(/2 tool calls/)).toBe("true");
    expect(isOpen(/needle\.ts/)).toBe("true");

    // None of it was the person's choice for these rows.
    act(() => closeThreadFind());
    expect(isOpen(/2 tool calls/)).toBe("false");
    expect(openRowCount()).toBe(0);
  });
});
