// @vitest-environment jsdom
/**
 * "Show output" on a run reaches a terminal panel that is actually on screen
 * (ADR-147), whatever covers the thread when the person clicks it: the real
 * shell renders, and the panel that mounts takes the queued terminal.
 */
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import type { ProjectActionRun, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";

// Every request waits forever: the shell renders from the store alone.
vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  const client = () =>
    new Proxy(
      { computer: 1, request: async () => new Promise(() => {}) },
      {
        get: (target, key) => (key in target ? target[key as keyof typeof target] : () => () => {}),
      },
    );
  return {
    ...actual,
    getClient: client,
    machineRef: (key?: string | null) => ({
      machine: key ?? actual.getState().focus ?? "local",
      client: client(),
    }),
  };
});

/** Terminals the mounted panel took from the queue, per thread. */
const taken: Array<{ threadId: string; terminalId: string }> = [];

// The panel as far as the queue is concerned: it takes its thread's queued
// terminals when it mounts and whenever more arrive, as the real one does.
vi.mock("@/features/terminal/TerminalPanel", async () => {
  const { useEffect } = await import("react");
  const queue = await import("@/features/terminal/attachQueue");
  return {
    TerminalPanel: ({ threadId, hidden }: { threadId: string; hidden?: boolean }) => {
      const queued = queue.useQueuedTerminalCount(threadId);
      useEffect(() => {
        for (const attach of queue.takeTerminalAttaches(threadId)) taken.push(attach);
      }, [threadId, queued]);
      return (
        <section aria-label="Terminal" data-thread={threadId} hidden={hidden ?? false}>
          terminal
        </section>
      );
    },
  };
});

import { AppShell } from "@/components/shell/AppShell";
import { readNewThreadDraft, writeNewThreadDraft } from "@/lib/drafts";
import { getState, store } from "@/lib/store/appStore";
import { createThreadLog } from "@/lib/store/projection";
import { hasQueuedTerminal, resetTerminalAttachesForTests } from "../terminal/attachQueue";
import { showRunOutput } from "./notices";

await ensureNamespaces(["thread"]);

const thread = {
  thread_id: "thread_1",
  parent_thread_id: null,
  host: "host_1",
  harness: "claude_code",
  title: "Fix the parser",
  workspace_path: "/src/rein",
  model: "claude-sonnet",
  runtime_mode: "approval_required",
  reasoning_efforts: [],
  reasoning_efforts_reported: false,
  models: [],
  fast: false,
  tab: "done",
  placed_by_user: false,
  pinned: false,
  snoozed_until: null,
  last_activity: "2026-01-01T00:00:00Z",
  agent_state: "done",
  needs_attention: false,
  unread: false,
  usage: {
    input_tokens: 0,
    output_tokens: 0,
    cached_input_tokens: 0,
    cost_micros: 0,
    duration_ms: 0,
    generation_ms: 0,
    tps: 0,
  },
  pending_guest_requests: 0,
  queued_count: 0,
  queue_revision: 0,
  steer: false,
  resume_at: null,
  limit: null,
  ttft_ms: null,
  context_window: null,
  context_fill_percent: null,
  rewind: "handoff",
  file_rewind: false,
} as unknown as ThreadSummary;

const run: ProjectActionRun = {
  run_id: "run_1",
  host: "host_1",
  thread_id: "thread_1",
  action: "Setup",
  command: "bun install",
  trigger: "worktree_create",
  cwd: "/src/rein",
  terminal_id: "term_1",
  started_at: "2026-01-01T00:00:00Z",
  exit: { status: 1, signal: null, at: "2026-01-01T00:01:00Z" },
};

const initial = getState();

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
  resetTerminalAttachesForTests();
  taken.length = 0;
});

/** The thread is open, with `ui` covering it in some way. */
function openThreadWith(ui: Partial<ReturnType<typeof getState>["ui"]>): void {
  const base = getState();
  store.setState({
    ...base,
    localHostId: "host_1",
    threads: { thread_1: thread },
    logs: { thread_1: { ...createThreadLog(), loaded: true } },
    ui: {
      ...base.ui,
      route: { kind: "thread", threadId: "thread_1" },
      selectedThreadId: "thread_1",
      ...ui,
      layout: {
        ...base.ui.layout,
        view: "thread",
        sidebarOpen: false,
        terminalOpen: false,
        ...ui.layout,
      },
    },
  });
}

async function expectTerminalShown(): Promise<void> {
  // The terminal pane is lazy: its first import can outlast waitFor's 1 s
  // default on a loaded machine.
  await waitFor(
    () => {
      const panel = screen.getByRole("region", { name: "Terminal", hidden: true });
      expect(panel.getAttribute("data-thread")).toBe("thread_1");
      expect(panel.hidden).toBe(false);
    },
    { timeout: 15_000 },
  );
  await waitFor(() =>
    expect(taken).toEqual([{ threadId: "thread_1", terminalId: "term_1", label: "Setup" }]),
  );
  expect(hasQueuedTerminal("thread_1")).toBe(false);
}

describe("Show output", () => {
  it("reveals the thread behind a new-thread draft and keeps the draft's text", async () => {
    writeNewThreadDraft("host_1", "/src/rein", "half a prompt");
    openThreadWith({
      newThreadOpen: true,
      newThreadPreset: { host: "host_1", workspace: "/src/rein" },
    });
    render(<AppShell />);
    act(() => showRunOutput(run));
    await expectTerminalShown();
    expect(getState().ui.newThreadOpen).toBe(false);
    expect(readNewThreadDraft("host_1", "/src/rein")).toBe("half a prompt");
  });

  it("puts a maximised right panel back beside the thread", async () => {
    openThreadWith({
      panelMaximized: true,
      layout: { ...getState().ui.layout, panelOpen: true, panelTab: "files" },
    });
    render(<AppShell />);
    expect(document.querySelector(".q-rp-max")).not.toBeNull();
    act(() => showRunOutput(run));
    await expectTerminalShown();
    expect(getState().ui.panelMaximized).toBe(false);
  });

  it("puts a full-width preview back in the panel", async () => {
    openThreadWith({
      preview: { threadId: "thread_1", path: "/src/rein/index.html" },
      previewExpanded: true,
    });
    render(<AppShell />);
    act(() => showRunOutput(run));
    await expectTerminalShown();
    const { ui } = getState();
    expect(ui.previewExpanded).toBe(false);
    expect(ui.preview).toEqual({ threadId: "thread_1", path: "/src/rein/index.html" });
    expect(ui.layout.panelOpen && ui.layout.panelTab).toBe("preview");
  });
});
