// @vitest-environment jsdom

import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { HostSummary, ThreadSummary } from "@/gen";
import { getState, store } from "@/lib/store/appStore";
import { type ApprovalItem, createThreadLog } from "@/lib/store/projection";

import { PhoneApprovalSummary, planPreview } from "./PhoneApprovalSummary";

const initial = getState();
afterEach(() => {
  cleanup();
  store.setState(initial);
});

const thread = {
  thread_id: "thr_phone",
  host: "host_atlas",
  harness: "claude_code",
  title: "Fix the CI auth failure",
  workspace_path: "/home/you/site",
  agent_state: "awaiting_approval",
  active_turn_id: "turn_1",
  waits: [],
} as unknown as ThreadSummary;

function preview(approval: ApprovalItem): HTMLElement {
  const log = createThreadLog();
  log.loaded = true;
  store.setState({
    ...getState(),
    hosts: { host_atlas: { host_id: "host_atlas", name: "atlas", online: true } as HostSummary },
    threads: { [thread.thread_id]: thread },
    logs: { [thread.thread_id]: log },
  });
  const { container } = render(
    <PhoneApprovalSummary
      thread={thread}
      hostName="atlas"
      approval={approval}
      onReview={() => {}}
    />,
  );
  const line = container.querySelector<HTMLElement>(".q-ph-ask-cmd");
  if (!line) throw new Error("no preview line");
  return line;
}

const PLAN =
  "## Fix the CI-only auth failure\n\n1. Pin the clock once in `tests/setup.ts`.\n2. Add a **regression** test.\n- Leave the API as it is.";

describe("the phone's approval preview", () => {
  it("shows a plan as plain text, not raw Markdown in the code font", () => {
    const line = preview({
      kind: "approval",
      itemId: "approval:p1",
      approvalId: "p1",
      approvalKind: "plan",
      prompt: PLAN,
      options: [],
    });
    expect(line.textContent).toBe(
      "Fix the CI-only auth failure · Pin the clock once in tests/setup.ts. · Add a regression test. · Leave the API as it is.",
    );
    expect(line.classList.contains("q-ph-ask-text")).toBe(true);
  });

  it("shows a question's own text in the body font", () => {
    const line = preview({
      kind: "approval",
      itemId: "approval:q1",
      approvalId: "q1",
      approvalKind: "question",
      prompt: "Clock: Which clock should the regression test pin?",
      options: [],
      questions: [
        {
          id: "Which clock should the regression test pin?",
          header: "Clock",
          question: "Which clock should the regression test pin?",
          options: [],
          multi_select: false,
        },
      ],
    });
    expect(line.textContent).toBe("Which clock should the regression test pin?");
    expect(line.classList.contains("q-ph-ask-text")).toBe(true);
  });

  it("keeps a command as written, in the code font", () => {
    const line = preview({
      kind: "approval",
      itemId: "approval:c1",
      approvalId: "c1",
      approvalKind: "command",
      prompt: "CI=1 pnpm vitest run --project auth",
      options: [],
    });
    expect(line.textContent).toBe("CI=1 pnpm vitest run --project auth");
    expect(line.classList.contains("q-ph-ask-text")).toBe(false);
  });

  it("keeps snake_case names and links' words in a plan", () => {
    expect(planPreview("# Rename `user_id`\n* See [the docs](https://x.test) for snake_case")).toBe(
      "Rename user_id · See the docs for snake_case",
    );
  });
});
