// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import { ApprovalCard } from "@/components/thread/ApprovalCard";
import type { NativeSubagent, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { createThreadLog, type ThreadLog } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";

import { SubagentsPanel } from "./SubagentsPanel";
import { subagentStore } from "./subagentStore";

await ensureNamespaces(["thread"]);

const initial = getState();
const initialSubagents = subagentStore.getState();

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
  subagentStore.setState(initialSubagents);
});

const thread = {
  thread_id: "thr_native",
  host: "host_atlas",
  harness: "claude_code",
  title: "Build the landing page",
  workspace_path: "/home/you/site",
  agent_state: "awaiting_approval",
  active_turn_id: "turn_1",
  waits: [],
} as unknown as ThreadSummary;

function native(overrides: Partial<NativeSubagent> & Pick<NativeSubagent, "task_id" | "title">) {
  return {
    tool_call_id: null,
    prompt: "Do the thing",
    agent_type: "general-purpose",
    model: "claude-opus-5-5",
    status: "running",
    background: false,
    depth: 1,
    parent_task_id: null,
    started_at: new Date(Date.now() - 60_000).toISOString(),
    finished_at: null,
    activity: null,
    tool_uses: 1,
    tokens: 1_200,
    summary: null,
    ...overrides,
  } satisfies NativeSubagent;
}

function seed(log: ThreadLog): void {
  store.setState({
    ...getState(),
    threads: { [thread.thread_id]: thread },
    logs: { [thread.thread_id]: log },
  });
  // rein's own list is loaded and empty, so the panel never asks a daemon.
  subagentStore.setState({
    ...subagentStore.getState(),
    byThread: { [thread.thread_id]: { views: {}, loading: false, loaded: true, error: null } },
  });
}

function logWith(items: ThreadLog["turns"][number]["items"]): ThreadLog {
  const log = createThreadLog();
  log.loaded = true;
  log.turns.push({
    id: "turn_1",
    startedAt: new Date().toISOString(),
    status: "running",
    items,
    usage: null,
    changes: null,
  });
  return log;
}

describe("the Subagents tab", () => {
  it("lists live subagents and folds finished ones under a count", () => {
    seed(
      logWith([
        {
          kind: "native_subagent",
          itemId: "native:done",
          subagent: native({
            task_id: "done",
            title: "Collect the copy",
            status: "completed",
            finished_at: new Date(Date.now() - 30_000).toISOString(),
            summary: "Collected.",
          }),
        },
        {
          kind: "native_subagent",
          itemId: "native:live",
          subagent: native({
            task_id: "live",
            title: "Write index.html",
            status: "awaiting_approval",
          }),
        },
      ]),
    );
    render(<SubagentsPanel thread={thread} />);

    expect(screen.getByTestId("subagents-active").textContent).toContain("Write index.html");
    expect(screen.queryByTestId("subagents-finished")).toBeNull();
    expect(screen.getByText("2 subagents · 1 waiting on you")).toBeTruthy();

    const fold = screen.getByRole("button", { name: /Finished · 1/ });
    expect(fold.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(fold);
    expect(screen.getByTestId("subagents-finished").textContent).toContain("Collect the copy");
  });
});

describe("the approval card", () => {
  it("names the harness subagent that asks", () => {
    seed(
      logWith([
        {
          kind: "native_subagent",
          itemId: "native:live",
          subagent: native({
            task_id: "live",
            title: "Write index.html",
            status: "awaiting_approval",
          }),
        },
        {
          kind: "approval",
          itemId: "approval:cue_1",
          approvalId: "cue_1",
          approvalKind: "file_change",
          prompt: "Write C:\\Users\\you\\site\\index.html",
          options: [],
          subagentId: null,
          nativeSubagent: "live",
        },
      ]),
    );
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    expect(screen.getByText("Asked by subagent “Write index.html”")).toBeTruthy();
    expect(screen.getByText("Write C:\\Users\\you\\site\\index.html")).toBeTruthy();
  });

  it("says nothing extra when the thread's own agent asks", () => {
    seed(
      logWith([
        {
          kind: "approval",
          itemId: "approval:cue_2",
          approvalId: "cue_2",
          approvalKind: "command",
          prompt: "pnpm test",
          options: [],
        },
      ]),
    );
    const { container } = render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    expect(container.querySelector("[data-approval-asker]")).toBeNull();
  });
});
