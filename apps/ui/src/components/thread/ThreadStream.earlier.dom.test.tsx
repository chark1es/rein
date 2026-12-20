// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn, ThreadLog } from "@/lib/store/projection";

const mock = vi.hoisted(() => ({
  log: null as Partial<ThreadLog> | null,
  loadEarlierTurns: vi.fn(async () => undefined),
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) =>
    selector({
      ui: { queuedEdit: null },
      queues: {},
      logs: mock.log ? { thread_1: mock.log } : {},
    }),
  loadEarlierTurns: mock.loadEarlierTurns,
}));
vi.mock("@/hooks/use-media-query", () => ({
  useIsPhone: () => false,
  usePrefersReducedMotion: () => true,
}));
vi.mock("@/features/attachments/MessageAttachments", () => ({ MessageAttachments: () => null }));
vi.mock("@tanstack/react-virtual", () => ({
  observeElementRect: () => undefined,
  useVirtualizer: ({ count }: { count: number }) => ({
    getVirtualItems: () => Array.from({ length: count }, (_, index) => ({ index, key: index })),
    getTotalSize: () => count * 160,
    getVirtualItemForOffset: () => undefined,
    measureElement: () => undefined,
    scrollToIndex: () => undefined,
    scrollToOffset: () => undefined,
    scrollToEnd: () => undefined,
    cancelScroll: () => undefined,
    scrollOffset: 0,
    takeSnapshot: () => [],
    measurementsCache: [],
  }),
}));

import { forgetStreamPlaces } from "@/lib/store/streamPlaces";
import { ThreadStream } from "./ThreadStream";

await ensureNamespaces(["composer", "ide"]);

/** The callbacks of every IntersectionObserver the stream made. */
const watchers: IntersectionObserverCallback[] = [];

beforeEach(() => {
  watchers.length = 0;
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      constructor(callback: IntersectionObserverCallback) {
        watchers.push(callback);
      }
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal("requestAnimationFrame", () => 1);
  vi.stubGlobal("cancelAnimationFrame", () => undefined);
});

afterEach(() => {
  cleanup();
  forgetStreamPlaces();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
  mock.log = null;
});

const summary = {
  thread_id: "thread_1",
  host: "host_1",
  harness: "codex",
  agent_state: "thinking",
  tab: "working",
  working: true,
  queued_count: 0,
} as unknown as ThreadSummary;

const turn: StreamTurn = {
  id: "turn_9",
  startedAt: "2026-11-18T09:00:00Z",
  status: "completed",
  items: [
    {
      kind: "message",
      itemId: "reply",
      role: "assistant",
      text: "The newest reply",
      attachments: [],
      streaming: false,
    },
  ],
  usage: null,
  changes: null,
};

function mount() {
  return render(
    <ThreadStream
      threadId="thread_1"
      summary={summary}
      turns={[turn]}
      pending={[]}
      onReply={() => undefined}
    />,
  );
}

describe("ThreadStream's earlier messages (ADR-229)", () => {
  it("shows nothing for a thread read whole", () => {
    mount();
    expect(screen.queryByRole("button", { name: "Show earlier messages" })).toBeNull();
    expect(watchers).toHaveLength(0);
  });

  it("loads the turns before when its line is clicked or scrolls into view", () => {
    mock.log = { earlier: 40 };
    mount();
    fireEvent.click(screen.getByRole("button", { name: "Show earlier messages" }));
    expect(mock.loadEarlierTurns).toHaveBeenCalledWith("thread_1");
    expect(watchers).toHaveLength(1);
    act(() => {
      watchers[0]?.(
        [{ isIntersecting: true } as IntersectionObserverEntry],
        {} as IntersectionObserver,
      );
    });
    expect(mock.loadEarlierTurns).toHaveBeenCalledTimes(2);
  });

  it("says it is loading, and offers a retry after a failure instead of looping", () => {
    mock.log = { earlier: 40, loadingEarlier: true };
    const view = mount();
    expect(screen.getByText("Loading earlier messages…")).toBeTruthy();
    expect(watchers).toHaveLength(0);
    view.unmount();

    mock.log = { earlier: 40, earlierFailed: true };
    mount();
    expect(watchers).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(mock.loadEarlierTurns).toHaveBeenCalledWith("thread_1");
  });
});
