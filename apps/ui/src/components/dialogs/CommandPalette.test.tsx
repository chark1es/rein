// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DIALOG_NAMESPACES } from "@/components/shell/lazyDialogs";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const mock = vi.hoisted(() => {
  const thread: ThreadSummary = {
    thread_id: "th_1",
    parent_thread_id: null,
    host: "host_1",
    harness: "claude_code",
    title: "Watch the PR",
    workspace_path: "/work/api",
    branch: "rein/pr-watch",
    model: "claude-sonnet",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "working",
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T00:00:00Z",
    agent_state: "done",
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
      generation_ms: 0,
      tps: 0,
    },
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    needs_attention: false,
    pending_guest_requests: 0,
    unread: false,
    placed_by_user: false,
    resume_at: null,
    rewind: "handoff",
    file_rewind: false,
    limit: null,
    queued_count: 0,
    queue_revision: 0,
    steer: true,
  };
  return {
    state: {
      connection: { status: "online" },
      hosts: {},
      threads: { th_1: thread } as Record<string, ThreadSummary>,
      logs: {},
      ui: {
        paletteOpen: true,
        route: { kind: "thread", threadId: "th_1" },
        layout: { sidebarOpen: true, panelOpen: false },
      },
    },
    request: vi.fn(async () => ({ type: "forge_repos", repos: [] })),
    closePalette: vi.fn(),
    openLinkPullRequest: vi.fn(),
    getClient: () => ({ request: mock.request }),
  };
});

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  closePalette: mock.closePalette,
  openLinkPullRequest: mock.openLinkPullRequest,
  getClient: mock.getClient,
  interruptThread: vi.fn(),
  navigate: vi.fn(),
  openNewThread: vi.fn(),
  openShortcuts: vi.fn(),
  openThread: vi.fn(),
  answerableApprovalIn: () => null,
  pushToast: vi.fn(),
  respondApproval: vi.fn(),
  setPanelTab: vi.fn(),
  setThreadAutoSettle: vi.fn(),
  snoozeThread: vi.fn(),
  threadArchiveFor: () => false,
  threadLifecycleSupported: () => true,
  threadDaemonNow: (_id: string, now: number) => now,
  togglePanel: vi.fn(),
  togglePin: vi.fn(),
  toggleSettle: vi.fn(),
  wakeThread: vi.fn(),
  toggleSidebar: vi.fn(),
  toggleTerminal: vi.fn(),
  toggleTheme: vi.fn(),
  toggleView: vi.fn(),
}));

vi.mock("@/hooks/use-media-query", () => ({ useIsPhone: () => false }));

import { openNewThread, snoozeThread } from "@/lib/store/appStore";
import { CommandPalette, rankGroups } from "./CommandPalette";

// The screen's own production preload list, not a hand-written superset.
await ensureNamespaces(DIALOG_NAMESPACES.commandPalette);

beforeEach(() => {
  cleanup();
  mock.request.mockClear();
  mock.closePalette.mockClear();
  mock.openLinkPullRequest.mockClear();
  // cmdk measures its list; jsdom has neither of these APIs.
  globalThis.ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
  Element.prototype.scrollIntoView = vi.fn();
});

afterEach(cleanup);

describe("command palette: link pull request", () => {
  it("offers the action for the focused thread and opens the dialog", async () => {
    render(<CommandPalette />);

    const action = screen.getByText("Link pull request…");
    fireEvent.click(action);

    expect(mock.openLinkPullRequest).toHaveBeenCalled();
  });
});

describe("command palette: new thread", () => {
  it("opens the project chooser rather than a draft somewhere", () => {
    render(<CommandPalette />);
    fireEvent.change(screen.getByRole("combobox"), { target: { value: "new thread" } });
    const row = screen
      .getAllByRole("option")
      .find((option) => option.textContent?.startsWith("New thread"));
    if (!row) throw new Error("no New thread row");
    fireEvent.click(row);
    expect(mock.closePalette).toHaveBeenCalled();
    // No target: the chooser asks which project, like the sidebar's button.
    expect(openNewThread).toHaveBeenCalledWith();
  });
});

describe("command palette: snooze", () => {
  it("offers T3's snooze presets, each with its wake time, as the thread menu does", () => {
    vi.useFakeTimers();
    // Wednesday 2026-12-02 14:00 local: every default preset is ahead.
    vi.setSystemTime(new Date(2026, 11, 2, 14, 0, 0, 0));
    try {
      render(<CommandPalette />);
      const snoozes = screen
        .getAllByRole("option")
        .map((option) => option.textContent ?? "")
        .filter((text) => text.startsWith("Snooze: ") && !text.startsWith("Snooze: Custom"));
      // Custom… follows the options, as in the thread menu.
      expect(screen.getByText("Snooze: Custom…")).toBeTruthy();
      const expected = [
        "Snooze: In 1 hour",
        "Snooze: In 3 hours",
        "Snooze: This evening",
        "Snooze: Tomorrow",
        "Snooze: Next week",
      ];
      expect(snoozes).toHaveLength(expected.length);
      // Each row shows its wake time, as the menu's do.
      snoozes.forEach((text, index) => {
        expect(text.startsWith(expected[index] ?? "")).toBe(true);
        expect(text).toMatch(/\d{2}:\d{2}/);
      });
      fireEvent.click(screen.getByText("Snooze: Tomorrow"));
      expect(snoozeThread).toHaveBeenCalledWith(
        "th_1",
        new Date(2026, 11, 3, 9, 0, 0, 0).toISOString(),
      );
    } finally {
      vi.useRealTimers();
    }
  });
});

function highlighted(): string | null | undefined {
  return document.querySelector("[data-highlighted]")?.textContent;
}

function options(): string[] {
  return screen.getAllByRole("option").map((option) => option.textContent ?? "");
}

describe("command palette keys, as cmdk had them", () => {
  it("closes on one Escape even with text typed", () => {
    render(<CommandPalette />);
    const input = screen.getByRole("combobox");
    fireEvent.change(input, { target: { value: "set" } });
    fireEvent.keyDown(input, { key: "Escape" });
    expect(mock.closePalette).toHaveBeenCalledTimes(1);
  });

  it("moves the highlight to the first and last result with Home and End", () => {
    render(<CommandPalette />);
    const input = screen.getByRole("combobox");
    const all = options();
    fireEvent.keyDown(input, { key: "End" });
    expect(highlighted()).toBe(all.at(-1));
    fireEvent.keyDown(input, { key: "Home" });
    expect(highlighted()).toBe(all[0]);
  });

  it("stops at the last result instead of wrapping", () => {
    render(<CommandPalette />);
    const input = screen.getByRole("combobox");
    const all = options();
    fireEvent.keyDown(input, { key: "End" });
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(highlighted()).toBe(all.at(-1));
    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(highlighted()).toBe(all.at(-2));
  });
});

describe("rankGroups", () => {
  const row = (key: string, value: string, disabled = false) => ({
    key,
    value,
    label: value,
    disabled,
    onSelect: () => {},
  });

  it("keeps groups in order even when a later one matches better, as cmdk did", () => {
    const ranked = rankGroups(
      [
        { key: "a", heading: "A", rows: [row("a1", "Open the settings archive")] },
        { key: "b", heading: "B", rows: [row("b1", "Settings")] },
        { key: "c", heading: "C", rows: [row("c1", "Terminal")] },
      ],
      "settings",
    );
    expect(ranked.map((group) => group.key)).toEqual(["a", "b"]);
  });

  it("sorts enabled rows by score and leaves disabled matches at the top", () => {
    const [group] = rankGroups(
      [
        {
          key: "a",
          heading: "A",
          rows: [
            row("weak", "Open the settings archive"),
            row("off", "Settings help", true),
            row("strong", "Settings"),
            row("none", "Terminal"),
          ],
        },
      ],
      "settings",
    );
    expect(group?.rows.map((r) => r.key)).toEqual(["off", "strong", "weak"]);
  });
});
