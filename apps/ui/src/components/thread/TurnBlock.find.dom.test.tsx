// @vitest-environment jsdom

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { closeThreadFind, openThreadFind, revealToolForFind } from "@/features/threadFind/store";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn } from "@/lib/store/projection";
import { setThreadToolCallMode } from "@/lib/toolCallMode";
import { TurnBlock, turnSummaryProps } from "./TurnBlock";

await ensureNamespaces(["composer", "ide"]);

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

function show() {
  return render(
    <TurnBlock
      turn={turn}
      turns={[turn]}
      threadId="thread_find"
      {...turnSummaryProps(summary)}
      onReply={() => {}}
    />,
  );
}

afterEach(() => {
  cleanup();
  closeThreadFind();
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
});
