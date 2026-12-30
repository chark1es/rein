// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { Profiler } from "react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { DIALOG_NAMESPACES } from "@/components/shell/lazyDialogs";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn } from "@/lib/store/projection";
import { createThreadLog } from "@/lib/store/projection";

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    forkThread: vi.fn(async () => true),
    unarchiveThread: vi.fn(async () => true),
  };
});

const extras = vi.hoisted(() => ({ on: false }));
vi.mock("@/features/threads/extras", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/features/threads/extras")>()),
  useThreadExtras: () => extras.on,
}));

import { closeThreadFind, getThreadFind } from "@/features/threadFind/store";
import { useKeyboardShortcuts } from "@/hooks/use-keyboard-shortcuts";
import { forkThread, getClient, getState, store, unarchiveThread } from "@/lib/store/appStore";
import { CommandPalette } from "./CommandPalette";

// The screen's own production preload list, not a hand-written superset.
await ensureNamespaces(DIALOG_NAMESPACES.commandPalette);

const summary: ThreadSummary = {
  thread_id: "thread_1",
  parent_thread_id: null,
  host: "host_1",
  harness: "claude_code",
  title: "Fix the parser",
  workspace_path: "/work",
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
  usage: {
    input_tokens: 0,
    output_tokens: 0,
    cached_input_tokens: 0,
    cost_micros: 0,
    duration_ms: 0,
    generation_ms: 0,
    tps: 0,
  },
  needs_attention: false,
  pending_guest_requests: 0,
  unread: false,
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
};

function turn(overrides: Partial<StreamTurn> = {}): StreamTurn {
  return {
    id: "turn_1",
    startedAt: "2026-01-01T00:00:00Z",
    status: "completed",
    items: [
      {
        kind: "message",
        itemId: "item_1",
        role: "assistant",
        text: "Fixed the parser.",
        attachments: [],
        streaming: false,
      },
    ],
    usage: null,
    changes: null,
    ...overrides,
  };
}

function renderPalette(
  turns: StreamTurn[],
  thread: ThreadSummary = summary,
  others: ThreadSummary[] = [],
) {
  store.setState({
    ...getState(),
    threads: {
      thread_1: thread,
      ...Object.fromEntries(others.map((other) => [other.thread_id, other])),
    },
    logs: { thread_1: { ...createThreadLog(), loaded: true, turns } },
    ui: {
      ...getState().ui,
      route: { kind: "thread", threadId: "thread_1" },
      paletteOpen: true,
    },
  });
  render(<CommandPalette />);
}

function forkItem(): HTMLElement {
  const label = screen.getByText("Fork from latest turn");
  const item = label.closest('[data-slot="command-item"]');
  if (!(item instanceof HTMLElement)) throw new Error("the fork row is not a command item");
  return item;
}

beforeAll(() => {
  Element.prototype.hasPointerCapture ??= () => false;
  Element.prototype.setPointerCapture ??= () => undefined;
  Element.prototype.releasePointerCapture ??= () => undefined;
  Element.prototype.scrollIntoView ??= () => undefined;
  Object.defineProperty(window, "matchMedia", {
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    }),
  });
  class ResizeObserverStub {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  Object.defineProperty(window, "ResizeObserver", {
    writable: true,
    value: ResizeObserverStub,
  });
  Object.defineProperty(globalThis, "ResizeObserver", {
    writable: true,
    value: ResizeObserverStub,
  });
});

describe("CommandPalette fork from latest turn", () => {
  afterEach(() => {
    cleanup();
    vi.mocked(forkThread).mockClear();
  });

  it("is disabled while the newest turn is running", async () => {
    renderPalette([turn({ status: "running" })]);
    const item = await waitFor(() => forkItem());
    expect(item.hasAttribute("data-disabled")).toBe(true);
    fireEvent.click(item);
    expect(forkThread).not.toHaveBeenCalled();
  });

  it("forks the latest settled turn", async () => {
    renderPalette([turn()]);
    const item = await waitFor(() => forkItem());
    expect(item.hasAttribute("data-disabled")).toBe(false);
    fireEvent.click(item);
    await waitFor(() => expect(forkThread).toHaveBeenCalledWith("thread_1", "turn_1"));
  });
});

describe("CommandPalette while closed", () => {
  afterEach(cleanup);

  it("draws nothing again while a reply streams into the open thread", () => {
    store.setState({
      ...getState(),
      threads: { thread_1: summary },
      logs: { thread_1: { ...createThreadLog(), loaded: true, turns: [turn()] } },
      ui: { ...getState().ui, route: { kind: "thread", threadId: "thread_1" }, paletteOpen: false },
    });
    let commits = 0;
    render(
      <Profiler id="palette" onRender={() => (commits += 1)}>
        <CommandPalette />
      </Profiler>,
    );
    const before = commits;
    act(() => {
      for (let token = 0; token < 20; token += 1) {
        const state = getState();
        const log = state.logs.thread_1;
        if (!log) throw new Error("no log");
        store.setState({
          ...state,
          threads: { thread_1: { ...summary, last_activity: `2026-01-01T00:00:${token}Z` } },
          logs: { thread_1: { ...log, turns: [turn({ status: "running" })] } },
        });
      }
    });
    expect(commits).toBe(before);

    // Opening it shows the thread as it is now.
    act(() => store.setState({ ...getState(), ui: { ...getState().ui, paletteOpen: true } }));
    expect(commits).toBeGreaterThan(before);
    expect(forkItem().hasAttribute("data-disabled")).toBe(true);
  });
});

describe("CommandPalette for a chat", () => {
  afterEach(cleanup);

  it("offers Link pull request only for a thread in a project", async () => {
    renderPalette([turn()]);
    await waitFor(() => expect(screen.getByText("Link pull request…")).toBeTruthy());
    cleanup();

    renderPalette([turn()], { ...summary, chat: true });
    await waitFor(() => forkItem());
    expect(screen.queryByText("Link pull request…")).toBeNull();
  });
});

describe("CommandPalette and side chats", () => {
  afterEach(() => {
    cleanup();
    extras.on = false;
  });

  it("never lists a side chat among the recent threads", async () => {
    const side: ThreadSummary = {
      ...summary,
      thread_id: "side_1",
      title: "Why is CI red?",
      side_chat_of: "thread_1",
      last_activity: "2026-01-03T00:00:00Z",
    };
    const other: ThreadSummary = {
      ...summary,
      thread_id: "thread_2",
      title: "Tidy the docs",
      last_activity: "2026-01-02T00:00:00Z",
    };
    renderPalette([turn()], summary, [side, other]);
    await waitFor(() => expect(screen.getByText("Tidy the docs")).toBeTruthy());
    expect(screen.queryByText("Why is CI red?")).toBeNull();
  });

  it("never finds a side chat when searching", async () => {
    const side: ThreadSummary = {
      ...summary,
      thread_id: "side_1",
      title: "Why is the deploy red?",
      side_chat_of: "thread_1",
    };
    const other: ThreadSummary = {
      ...summary,
      thread_id: "thread_2",
      title: "Make the deploy green",
    };
    renderPalette([turn()], summary, [side, other]);
    const input = await waitFor(() => screen.getByRole("combobox"));
    act(() => {
      fireEvent.change(input, { target: { value: "deploy" } });
    });
    await waitFor(() => expect(screen.getByText("Make the deploy green")).toBeTruthy());
    expect(screen.queryByText("Why is the deploy red?")).toBeNull();
  });

  it("offers Turn into project for a chat but never for its side chat", async () => {
    extras.on = true;
    renderPalette([turn()], { ...summary, chat: true });
    await waitFor(() => expect(screen.getByText("Turn chat into project")).toBeTruthy());
    cleanup();

    renderPalette([turn()], { ...summary, chat: true, side_chat_of: "thread_0" });
    await waitFor(() => forkItem());
    expect(screen.queryByText("Turn chat into project")).toBeNull();
  });
});

describe("CommandPalette while messages are searched", () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it("says that nothing matches only once they were, and offers a failed search again", async () => {
    const answers: { resolve: (page: unknown) => void; reject: (cause: Error) => void }[] = [];
    vi.spyOn(getClient(), "request").mockImplementation(((request: { type: string }) =>
      request.type === "search_threads"
        ? new Promise((resolve, reject) => answers.push({ resolve, reject }))
        : new Promise(() => undefined)) as never);
    renderPalette([turn()]);
    const nothing = /No commands match that/;
    await act(async () => {
      fireEvent.change(screen.getByRole("combobox"), { target: { value: "zzqqzz" } });
    });
    expect(screen.getByText("Searching messages…")).toBeTruthy();
    expect(screen.queryByText(nothing)).toBeNull();
    await waitFor(() => expect(answers).toHaveLength(1));
    await act(async () => answers[0]?.reject(new Error("socket closed")));
    expect(screen.queryByText(nothing)).toBeNull();
    fireEvent.click(screen.getByText("Search messages again"));
    await waitFor(() => expect(answers).toHaveLength(2));
    await act(async () => answers[1]?.resolve({ hits: [] }));
    expect(screen.queryByText("Search messages again")).toBeNull();
    expect(screen.getByText(nothing)).toBeTruthy();
  });

  it.each([
    ["the message it names", { turn_id: "u4", item_id: "m6" }],
    ["its words alone where the daemon names none", {}],
  ])("opens find on %s (ADR-314)", async (_, ids) => {
    vi.spyOn(getClient(), "request").mockImplementation((async (request: { type: string }) => {
      if (request.type !== "search_threads") return new Promise(() => undefined);
      const hit = { thread_id: "thread_1", kind: "message", snippet: "deploy zzqq now", ...ids };
      return { hits: [hit] };
    }) as never);
    renderPalette([turn()]);
    await act(async () => {
      fireEvent.change(screen.getByRole("combobox"), { target: { value: "zzqq" } });
    });
    fireEvent.click(await screen.findByText("deploy zzqq now"));
    await waitFor(() => expect(getThreadFind().open).toBe(true));
    expect(getThreadFind().query).toBe("zzqq");
    const jump = getThreadFind().jump;
    if ("turn_id" in ids) expect(jump?.target).toMatchObject({ turnId: "u4", itemId: "m6" });
    else expect(jump).toBeNull();
    act(() => closeThreadFind());
  });
});

function Shortcuts() {
  useKeyboardShortcuts();
  return null;
}

describe("CommandPalette keyboard", () => {
  afterEach(() => {
    cleanup();
    vi.mocked(forkThread).mockClear();
  });

  it("highlights the best match as you type, runs it with Enter and moves with the arrows", async () => {
    renderPalette([turn()]);
    const input = screen.getByRole("combobox");
    await act(async () => {
      fireEvent.change(input, { target: { value: "fork" } });
    });
    const highlighted = () =>
      document.querySelector('[data-slot="command-item"][data-highlighted]')?.textContent;
    expect(highlighted()).toContain("Fork from latest turn");
    await act(async () => {
      fireEvent.keyDown(input, { key: "Enter" });
    });
    await waitFor(() => expect(forkThread).toHaveBeenCalledWith("thread_1", "turn_1"));
  });

  it("moves between rows with the arrow keys and stops at the ends, as cmdk did", async () => {
    renderPalette([turn()]);
    const input = screen.getByRole("combobox");
    const items = () => [...document.querySelectorAll('[data-slot="command-item"]')];
    const highlightedIndex = () =>
      items().findIndex((item) => item.hasAttribute("data-highlighted"));
    await act(async () => {
      input.focus();
    });
    expect(highlightedIndex()).toBe(0);
    await act(async () => {
      fireEvent.keyDown(input, { key: "ArrowDown" });
    });
    expect(highlightedIndex()).toBe(1);
    await act(async () => {
      fireEvent.keyDown(input, { key: "ArrowUp" });
      fireEvent.keyDown(input, { key: "ArrowUp" });
    });
    expect(highlightedIndex()).toBe(0);
  });

  it("closes on Ctrl+K through the global shortcut, which the field must not swallow", async () => {
    render(<Shortcuts />);
    renderPalette([turn()]);
    const input = screen.getByRole("combobox");
    await act(async () => {
      input.focus();
      fireEvent.keyDown(input, { key: "k", ctrlKey: true });
    });
    await waitFor(() => expect(getState().ui.paletteOpen).toBe(false));
  });

  it("closes on Escape", async () => {
    renderPalette([turn()]);
    await act(async () => {
      fireEvent.keyDown(screen.getByRole("combobox"), { key: "Escape" });
    });
    await waitFor(() => expect(getState().ui.paletteOpen).toBe(false));
  });
});

describe("command palette: the archive (ADR-274)", () => {
  const settled = { settled_override: "settled", section: "settled", tab: "settled" } as const;
  const archived = { ...settled, archived_at: "2026-01-02T00:00:00Z" };
  const item = (label: string) => screen.queryByText(label)?.closest("[data-slot=command-item]");

  afterEach(() => {
    cleanup();
    store.setState({ ...getState(), threadLifecycle: 1 });
  });

  it("offers Restore in place of the settle row on an archived thread", () => {
    store.setState({ ...getState(), threadLifecycle: 6 });
    renderPalette([], { ...summary, ...archived });
    expect(item("Un-settle thread")).toBeFalsy();
    expect(item("Archive thread")).toBeFalsy();
    fireEvent.click(item("Restore from archive") as HTMLElement);
    expect(unarchiveThread).toHaveBeenCalledWith("thread_1");
  });

  it("offers Archive beside settle, only on a computer that has the archive", () => {
    store.setState({ ...getState(), threadLifecycle: 5 });
    renderPalette([], summary);
    expect(item("Settle thread")).toBeTruthy();
    expect(item("Archive thread")).toBeFalsy();
    cleanup();

    store.setState({ ...getState(), threadLifecycle: 6 });
    renderPalette([], { ...summary, ...settled });
    expect(item("Un-settle thread")).toBeTruthy();
    expect(item("Archive thread")).toBeTruthy();
    expect(item("Restore from archive")).toBeFalsy();
    cleanup();

    renderPalette([], { ...summary, side_chat_of: "thread_0" });
    expect(item("Archive thread")).toBeFalsy();
  });
});
