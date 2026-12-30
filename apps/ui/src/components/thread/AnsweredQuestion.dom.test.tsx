// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { ThreadSummary, ToolCall } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { ApprovalItem, StreamTurn, ToolItem } from "@/lib/store/projection";
import { setThreadToolCallMode } from "@/lib/toolCallMode";
import { resetOpenRows } from "./ToolCard";
import { TurnBlock, turnSummaryProps } from "./TurnBlock";

await ensureNamespaces(["composer", "ide", "thread"]);

const summary = {
  thread_id: "thread_q",
  parent_thread_id: null,
  host: "host_1",
  harness: "claude_code",
  title: "Questions",
  workspace_path: "/work",
  model: "claude-sonnet",
  runtime_mode: "approval_required",
  agent_state: "done",
  tab: "done",
} as ThreadSummary;

const call = (id: string): ToolItem => ({
  kind: "tool",
  itemId: id,
  toolCall: {
    tool_call_id: id,
    name: "Read",
    status: "completed",
    summary: `${id}.ts`,
    input: null,
    output: null,
    started_at: "2026-01-01T00:00:00Z",
    completed_at: "2026-01-01T00:00:00Z",
  } as ToolCall,
});

const question: ApprovalItem = {
  kind: "approval",
  itemId: "approval:q",
  approvalId: "q",
  approvalKind: "question",
  prompt: "Which colour?",
  options: [],
  questions: [
    { id: "q1", header: null, question: "Which colour?", options: [], multi_select: false },
    { id: "q2", header: null, question: "Which size?", options: [], multi_select: false },
  ],
  answers: [["Blue"], []],
};

function show(asked: ApprovalItem) {
  const turn: StreamTurn = {
    id: "turn_1",
    startedAt: "2026-01-01T00:00:00Z",
    status: "completed",
    items: [call("a"), asked, call("b")],
    usage: null,
    changes: null,
  };
  return render(
    <TurnBlock
      turn={turn}
      turns={[turn]}
      threadId="thread_q"
      {...turnSummaryProps(summary)}
      onReply={() => {}}
    />,
  );
}

afterEach(() => {
  cleanup();
  resetOpenRows();
  setThreadToolCallMode("thread_q", null);
});

describe("an answered question in its turn (ADR-315)", () => {
  it("stands between the calls around it and opens to every answer", () => {
    show(question);
    const rows = screen.getAllByRole("button").map((row) => row.textContent ?? "");
    const at = rows.findIndex((text) => text.includes("Blue"));
    expect(rows[at]).toContain("Which colour?");
    expect(rows[at - 1]).toContain("a.ts");
    expect(rows[at + 1]).toContain("b.ts");

    fireEvent.click(screen.getByRole("button", { name: /Blue/ }));
    expect(screen.getAllByRole("definition").map((each) => each.textContent)).toEqual([
      "Blue",
      "No answer",
    ]);
    // It only reads: there is nothing to answer with.
    expect(screen.queryByRole("textbox")).toBeNull();
  });

  it("stays when tool calls are hidden", () => {
    setThreadToolCallMode("thread_q", "hide-all");
    show(question);
    expect(screen.getByRole("button", { name: /Blue/ })).toBeTruthy();
    expect(screen.queryByText("a.ts")).toBeNull();
  });

  it("shows nothing for one that has no answer yet, and splits no calls", () => {
    const { answers: _none, ...open } = question;
    const { container } = show(open);
    expect(container.textContent).not.toContain("Which colour?");
    expect(screen.getByRole("button", { name: /2 tool calls/ })).toBeTruthy();
  });
});
