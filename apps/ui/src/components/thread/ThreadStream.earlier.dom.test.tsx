// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn, ThreadLog } from "@/lib/store/projection";

const mock = vi.hoisted(() => ({
  log: null as Partial<ThreadLog> | null,
  loadEarlierTurns: vi.fn(async () => undefined),
  scrollToOffset: vi.fn(),
}));

/** Every row is 100 px, after 72 px of padding (28 plus the earlier line). */
const ROW = 100;
const PAD = 72;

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
    getTotalSize: () => count * ROW,
    getVirtualItemForOffset: (offset: number) => {
      const index = Math.min(count - 1, Math.max(0, Math.floor((offset - PAD) / ROW)));
      return { index, start: PAD + index * ROW };
    },
    measureElement: () => undefined,
    scrollToIndex: () => undefined,
    scrollToOffset: mock.scrollToOffset,
    scrollToEnd: () => undefined,
    cancelScroll: () => undefined,
    scrollOffset: 0,
    takeSnapshot: () => [],
    measurementsCache: Array.from({ length: count }, (_, index) => ({ start: PAD + index * ROW })),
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

function turnNamed(id: string): StreamTurn {
  return { ...turn, id, items: turn.items.map((item) => ({ ...item, itemId: `${id}_reply` })) };
}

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

  it("keeps the row being read in place when older turns arrive above it", () => {
    mock.log = { earlier: 40 };
    const view = (turns: StreamTurn[]) => (
      <ThreadStream
        threadId="thread_1"
        summary={summary}
        turns={turns}
        pending={[]}
        onReply={() => undefined}
      />
    );
    const newest = ["turn_5", "turn_6", "turn_7"].map(turnNamed);
    const { container, rerender } = render(view(newest));
    const scroller = container.querySelector(".q-stream") as HTMLElement;
    // The reader scrolled up: turn_5 starts 58 px above the top of the view.
    Object.defineProperty(scroller, "scrollHeight", { value: 5_000, configurable: true });
    Object.defineProperty(scroller, "clientHeight", { value: 500, configurable: true });
    scroller.scrollTop = 130;
    fireEvent.keyDown(scroller, { key: "PageUp" });
    expect(screen.getByRole("button", { name: "Jump to latest" })).toBeTruthy();
    rerender(view([...newest]));
    mock.scrollToOffset.mockClear();

    const older = ["turn_1", "turn_2", "turn_3", "turn_4"].map(turnNamed);
    rerender(view([...older, ...newest]));
    // turn_5 now starts four rows lower; the view moves with it.
    expect(mock.scrollToOffset).toHaveBeenCalledWith(130 + 4 * ROW);
  });

  it("leaves the place alone while following the end", () => {
    mock.log = { earlier: 40 };
    const newest = ["turn_5", "turn_6"].map(turnNamed);
    const props = { threadId: "thread_1", summary, pending: [], onReply: () => undefined };
    const { rerender } = render(<ThreadStream {...props} turns={newest} />);
    mock.scrollToOffset.mockClear();
    rerender(<ThreadStream {...props} turns={[turnNamed("turn_1"), ...newest]} />);
    expect(mock.scrollToOffset).not.toHaveBeenCalled();
  });
});
