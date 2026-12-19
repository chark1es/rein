// @vitest-environment jsdom
import { act, cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import { installPopupStubs } from "@/test/popups";

const palette = vi.hoisted(() => ({ broken: true }));
vi.mock("@/components/shell/lazyDialogs", async (original) => {
  const actual = await original<typeof import("@/components/shell/lazyDialogs")>();
  const { useApp } = await import("@/lib/store/appStore");
  return {
    ...actual,
    CommandPalette: () => {
      const open = useApp((state) => state.ui.paletteOpen);
      if (open && palette.broken) throw new Error("palette failed");
      return open ? <div data-testid="palette" /> : null;
    },
  };
});

// The sidebar is broken: one undefined read while drawing it.
vi.mock("@/components/shell/Sidebar", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/components/shell/Sidebar")>();
  return {
    ...actual,
    Sidebar: () => {
      throw new TypeError("Cannot read properties of undefined (reading 'title')");
    },
  };
});

// The daemon knows one saved project, named apart from its folder.
vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  // Event subscriptions are no-ops; only the project listing answers.
  const client = () =>
    new Proxy(
      {
        request: async (request: { type: string }) =>
          request.type === "list_projects"
            ? {
                type: "projects",
                projects: [
                  {
                    id: "project_1",
                    host: "host_1",
                    path: "/src/rein",
                    name: "Harness",
                    created_at: "2026-01-01T00:00:00Z",
                    git: true,
                  },
                ],
              }
            : new Promise(() => {}),
      },
      {
        get: (target, key) => (key in target ? target[key as keyof typeof target] : () => () => {}),
      },
    );
  return {
    ...actual,
    getClient: client,
    // Every project request names its computer (ADR-134).
    machineRef: (key?: string | null) => ({
      machine: key ?? actual.getState().focus ?? "local",
      client: client(),
    }),
  };
});

import { renderCrashCount, resetRenderHealthForTests } from "@/lib/renderHealth";
import { getState, setUi, store } from "@/lib/store/appStore";
import { createThreadLog } from "@/lib/store/projection";
import { AppShell } from "./AppShell";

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

const initial = getState();

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
  resetRenderHealthForTests();
  vi.restoreAllMocks();
});

describe("AppShell with a region that fails to draw", () => {
  it("keeps the conversation usable when the sidebar throws", { timeout: 60_000 }, async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    store.setState({
      ...getState(),
      localHostId: "host_1",
      threads: { thread_1: thread },
      logs: { thread_1: { ...createThreadLog(), loaded: true } },
      ui: {
        ...getState().ui,
        route: { kind: "thread", threadId: "thread_1" },
        selectedThreadId: "thread_1",
        layout: { ...getState().ui.layout, sidebarOpen: true },
      },
    });
    render(<AppShell />);
    // The sidebar's place says what happened and offers Try again…
    const failed = document.querySelector('[data-region-failed="sidebar"]');
    expect(failed).not.toBeNull();
    expect(failed?.textContent).toContain("Try again");
    // …and the thread beside it still draws.
    await waitFor(
      () => expect(document.querySelector(".q-th-name")?.textContent).toContain("Fix the parser"),
      { timeout: 30_000 },
    );
    // The catch is reported, so the phone's OTA check and the logs see it.
    expect(renderCrashCount()).toBeGreaterThan(0);
  });
});

it("closes and resets a failed palette on the same route", async () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  const view = render(<AppShell />);
  await act(async () => setUi({ paletteOpen: true }));
  expect(getState().ui.paletteOpen).toBe(false);
  palette.broken = false;
  await act(async () => setUi({ paletteOpen: true }));
  expect(view.getByTestId("palette")).toBeTruthy();
});
