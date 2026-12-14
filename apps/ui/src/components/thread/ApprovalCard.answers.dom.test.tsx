// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import type { HostSummary, ThreadSummary } from "@/gen";
import { getState, store } from "@/lib/store/appStore";
import { type ApprovalItem, createThreadLog } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";

import { ApprovalCard } from "./ApprovalCard";

const respondApproval = vi.hoisted(() => vi.fn(async () => {}));
vi.mock("@/lib/store/appStore", async (original) => ({
  ...(await original<typeof import("@/lib/store/appStore")>()),
  respondApproval,
}));

const initial = getState();

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
  respondApproval.mockClear();
});

const thread = {
  thread_id: "thr_ask",
  host: "host_atlas",
  harness: "claude_code",
  title: "Pick a color",
  workspace_path: "/home/you/site",
  agent_state: "awaiting_approval",
  active_turn_id: "turn_1",
  waits: [],
} as unknown as ThreadSummary;

function seed(approval: ApprovalItem): void {
  const log = createThreadLog();
  log.loaded = true;
  log.turns.push({
    id: "turn_1",
    startedAt: new Date().toISOString(),
    status: "running",
    items: [approval],
    usage: null,
    changes: null,
  });
  store.setState({
    ...getState(),
    connection: { ...getState().connection, status: "online" },
    hosts: { host_atlas: { host_id: "host_atlas", name: "atlas", online: true } as HostSummary },
    threads: { [thread.thread_id]: thread },
    logs: { [thread.thread_id]: log },
  });
}

const colorQuestion = {
  id: "Which color do you prefer?",
  header: "Color",
  question: "Which color do you prefer?",
  options: [
    { label: "Red", description: "Write red" },
    { label: "Blue", description: null },
  ],
  multi_select: false,
};

describe("ApprovalCard answers (ADR-156)", () => {
  it("answers a lone question with one tap on a suggestion", () => {
    seed({
      kind: "approval",
      itemId: "approval:q1",
      approvalId: "q1",
      approvalKind: "question",
      prompt: "Color: Which color do you prefer?",
      options: [
        { id: "Red", label: "Red" },
        { id: "Blue", label: "Blue" },
      ],
      questions: [colorQuestion],
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    expect(screen.getByText("Which color do you prefer?")).toBeTruthy();
    expect(screen.getByText("Write red")).toBeTruthy();
    expect(screen.queryByText("Always allow")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /^Blue/ }));
    expect(respondApproval).toHaveBeenCalledWith(
      thread.thread_id,
      "q1",
      "approve",
      JSON.stringify({ "Which color do you prefer?": "Blue" }),
    );
  });

  it("sends the person's own words, and every question's answer at once", () => {
    seed({
      kind: "approval",
      itemId: "approval:q2",
      approvalId: "q2",
      approvalKind: "question",
      prompt: "Color: Which color do you prefer?\nName?",
      options: [],
      questions: [
        colorQuestion,
        {
          id: "Name?",
          header: null,
          question: "Name?",
          options: [
            { label: "a.txt", description: null },
            { label: "b.txt", description: null },
          ],
          multi_select: true,
        },
      ],
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    const send = screen.getByRole("button", { name: "Send answer" }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    fireEvent.change(
      screen.getByRole("textbox", { name: "Answer to: Which color do you prefer?" }),
      {
        target: { value: "dark green" },
      },
    );
    fireEvent.click(screen.getByRole("button", { name: "a.txt" }));
    fireEvent.click(screen.getByRole("button", { name: "b.txt" }));
    expect(send.disabled).toBe(false);
    fireEvent.click(send);
    expect(respondApproval).toHaveBeenCalledWith(
      thread.thread_id,
      "q2",
      "approve",
      JSON.stringify({ "Which color do you prefer?": "dark green", "Name?": ["a.txt", "b.txt"] }),
    );
  });

  it("skips a question as a denial", () => {
    seed({
      kind: "approval",
      itemId: "approval:q3",
      approvalId: "q3",
      approvalKind: "question",
      prompt: "Color?",
      options: [],
      questions: [{ ...colorQuestion, options: [] }],
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    fireEvent.click(screen.getByRole("button", { name: "Skip" }));
    expect(respondApproval).toHaveBeenCalledWith(thread.thread_id, "q3", "deny", undefined);
  });

  it("answers a question without structure in plain text (Codex)", () => {
    seed({
      kind: "approval",
      itemId: "approval:q4",
      approvalId: "q4",
      approvalKind: "question",
      prompt: "Which branch?",
      options: [{ id: "main", label: "main" }],
    });
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "release" } });
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    expect(respondApproval).toHaveBeenCalledWith(thread.thread_id, "q4", "approve", "release");
  });

  it("shows a plan as Markdown with approve and keep planning", () => {
    seed({
      kind: "approval",
      itemId: "approval:p1",
      approvalId: "p1",
      approvalKind: "plan",
      prompt: "# Plan: create x.txt\n\n1. Write it.",
      options: [],
    });
    const { container } = render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    expect(container.querySelector("[data-approval-plan] h1")?.textContent).toBe(
      "Plan: create x.txt",
    );
    fireEvent.change(screen.getByRole("textbox", { name: "What should change? (optional)" }), {
      target: { value: "also mention the size" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Keep planning" }));
    expect(respondApproval).toHaveBeenLastCalledWith(
      thread.thread_id,
      "p1",
      "deny",
      "also mention the size",
    );
    fireEvent.click(screen.getByRole("button", { name: "Approve plan" }));
    expect(respondApproval).toHaveBeenLastCalledWith(thread.thread_id, "p1", "approve", undefined);
  });
});
