// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { ApprovalCard } from "@/components/thread/ApprovalCard";
import type { SubagentView, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { createThreadLog, type ThreadLog } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";

import { SubagentsPanel } from "./SubagentsPanel";
import { subagentStore } from "./subagentStore";

await ensureNamespaces(["thread"]);

// The answer fields load lazily in the app; here they are there at once.
vi.mock(
  "@/components/thread/lazyAnswers",
  async () => await import("@/components/thread/ApprovalAnswer"),
);

const initial = getState();
const initialSubagents = subagentStore.getState();

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
  subagentStore.setState(initialSubagents);
});

const thread = {
  thread_id: "thr_parent",
  host: "host_laptop",
  harness: "claude_code",
  title: "Fix the flaky login test",
  workspace_path: "/home/you/api",
  agent_state: "awaiting_approval",
  active_turn_id: "turn_1",
  waits: [],
} as unknown as ThreadSummary;

function remoteView(overrides: Partial<SubagentView> = {}): SubagentView {
  return {
    subagent_id: "sa_remote",
    parent_thread_id: thread.thread_id,
    child_thread_id: "thr_child",
    task: "Run the GPU benchmarks",
    harness: "codex",
    host: "host_studio",
    model: "gpt-5-codex",
    isolation: "shared",
    workspace_path: "/Users/you/api",
    branch: null,
    depth: 1,
    state: "running",
    agent_state: "thinking",
    progress: {
      turns_started: 1,
      turns_completed: 0,
      tokens: 1_000,
      elapsed_ms: 5_000,
      current: "working",
    },
    budget: { max_turns: 20, max_wall_time_secs: 900, max_tokens: 50_000 },
    context: { kind: "none" },
    credential: { label: "Studio's sign-in", shared_with_parent: false },
    created_at: new Date(Date.now() - 60_000).toISOString(),
    started_at: new Date(Date.now() - 60_000).toISOString(),
    finished_at: null,
    result: null,
    remote: {
      machine_id: "m_studio",
      machine_name: "Studio",
      reachable: true,
      last_seen: new Date().toISOString(),
    },
    ...overrides,
  };
}

function seed(view: SubagentView, log: ThreadLog = loaded([])): void {
  store.setState({
    ...getState(),
    threads: { [thread.thread_id]: thread },
    logs: { [thread.thread_id]: log },
  });
  subagentStore.setState({
    ...subagentStore.getState(),
    byThread: {
      [thread.thread_id]: {
        views: { [view.subagent_id]: view },
        loading: false,
        loaded: true,
        error: null,
      },
    },
  });
}

function loaded(items: ThreadLog["turns"][number]["items"]): ThreadLog {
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

describe("a subagent on another computer in the Subagents tab", () => {
  it("names the computer it runs on", () => {
    seed(remoteView());
    render(<SubagentsPanel thread={thread} />);
    const row = screen.getByTestId("subagents-active");
    expect(row.textContent).toContain("Run the GPU benchmarks");
    expect(row.textContent).toContain("Studio");
    expect(row.querySelector("[data-subagent-unreachable]")).toBeNull();
  });

  it("says when that computer can't be reached", () => {
    seed(
      remoteView({
        remote: {
          machine_id: "m_studio",
          machine_name: "Studio",
          reachable: false,
          last_seen: null,
        },
      }),
    );
    render(<SubagentsPanel thread={thread} />);
    const row = screen.getByTestId("subagents-active");
    expect(row.querySelector("[data-subagent-unreachable]")?.textContent).toContain(
      "Can't reach Studio",
    );
  });

  it("keeps a finished remote child in the folded group", () => {
    seed(
      remoteView({
        state: "completed",
        agent_state: "done",
        finished_at: new Date().toISOString(),
      }),
    );
    render(<SubagentsPanel thread={thread} />);
    const fold = screen.getByRole("button", { name: /Finished · 1/ });
    fireEvent.click(fold);
    expect(screen.getByTestId("subagents-finished").textContent).toContain("Studio");
  });
});

describe("the approval card for a subagent on another computer", () => {
  it("names the subagent and its computer", () => {
    seed(
      remoteView({ state: "awaiting_approval", agent_state: "awaiting_approval" }),
      loaded([
        {
          kind: "approval",
          itemId: "approval:remote:cue_1",
          approvalId: "remote:cue_1",
          approvalKind: "command",
          prompt: "[Subagent] nvidia-smi",
          options: [],
          subagentId: "sa_remote",
          nativeSubagent: null,
        },
      ]),
    );
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    expect(screen.getByText("Asked by subagent “Run the GPU benchmarks” on Studio")).toBeTruthy();
    expect(screen.getByText("nvidia-smi")).toBeTruthy();
  });

  it("asks a remote child's question with its suggestions, and says when it can't be reached", () => {
    seed(
      remoteView({
        state: "awaiting_approval",
        agent_state: "awaiting_approval",
        remote: {
          machine_id: "m_studio",
          machine_name: "Studio",
          reachable: false,
          last_seen: null,
        },
      }),
      loaded([
        {
          kind: "approval",
          itemId: "approval:remote:q1",
          approvalId: "remote:q1",
          approvalKind: "question",
          prompt: "[Subagent] Color: Which color?",
          options: [],
          subagentId: "sa_remote",
          nativeSubagent: "agent_1",
          questions: [
            {
              id: "Which color?",
              header: "Color",
              question: "Which color?",
              options: [
                { label: "Red", description: null },
                { label: "Blue", description: null },
              ],
              multi_select: false,
            },
          ],
        },
      ]),
    );
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    expect(screen.getByText("Which color?")).toBeTruthy();
    expect(screen.getByRole("button", { name: /^Blue/ })).toBeTruthy();
    expect(document.querySelector("[data-approval-unreachable]")?.textContent).toContain(
      "Can't reach Studio",
    );
  });
});
