// @vitest-environment jsdom

import { cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn } from "@/lib/store/projection";

const virtual = vi.hoisted(() => ({
  scrollToIndex: vi.fn(),
  scrollToOffset: vi.fn(),
  offset: 0,
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) =>
    selector({ ui: { queuedEdit: null }, queues: {}, logs: {} }),
}));
vi.mock("@/hooks/use-media-query", () => ({
  useIsPhone: () => false,
  usePrefersReducedMotion: () => true,
}));
vi.mock("@/features/attachments/MessageAttachments", () => ({ MessageAttachments: () => null }));
vi.mock("@tanstack/react-virtual", () => ({
  observeElementRect: () => undefined,
  useVirtualizer: ({
    count,
    getItemKey,
    paddingStart,
  }: {
    count: number;
    getItemKey: (index: number) => string | number;
    paddingStart: number;
  }) => ({
    getVirtualItems: () => Array.from({ length: count }, (_, index) => ({ index, key: index })),
    getTotalSize: () => count * 160,
    // Every row unmeasured, at the 160 px estimate.
    getVirtualItemForOffset: (offset: number) => {
      if (count === 0) return undefined;
      const index = Math.min(count - 1, Math.max(0, Math.floor((offset - paddingStart) / 160)));
      return { index, key: getItemKey(index), start: paddingStart + index * 160, size: 160 };
    },
    measureElement: () => undefined,
    containerRef: () => undefined,
    scrollToIndex: virtual.scrollToIndex,
    scrollToOffset: virtual.scrollToOffset,
    scrollToEnd: () => undefined,
    cancelScroll: () => undefined,
    get scrollOffset() {
      return virtual.offset;
    },
    takeSnapshot: () => [],
    measurementsCache: [],
  }),
}));

import { forgetStreamPlaces } from "@/lib/store/streamPlaces";
import { ThreadStream } from "./ThreadStream";

await ensureNamespaces(["composer", "ide", "thread"]);

function turns(threadId: string, count: number, from = 0): StreamTurn[] {
  return Array.from({ length: count }, (_, index) => ({
    id: `${threadId}_turn_${from + index}`,
    startedAt: "2026-11-18T09:00:00Z",
    status: "completed" as const,
    items: [],
    usage: null,
    changes: null,
  }));
}

function summary(threadId: string, host = "host_1"): ThreadSummary {
  return {
    thread_id: threadId,
    host,
    harness: "codex",
    // Working: the receipt under a finished thread is not what this tests.
    agent_state: "thinking",
    tab: "working",
    working: true,
    queued_count: 0,
  } as unknown as ThreadSummary;
}

const noop = () => {};

function stream(
  threadId: string,
  count: number,
  {
    host = "host_1",
    from = 0,
    ids = threadId,
  }: { host?: string; from?: number; ids?: string } = {},
) {
  return (
    <ThreadStream
      key={`${host}:${threadId}`}
      threadId={threadId}
      summary={summary(threadId, host)}
      turns={turns(ids, count, from)}
      pending={[]}
      onReply={noop}
    />
  );
}

afterEach(() => {
  cleanup();
  forgetStreamPlaces();
  vi.clearAllMocks();
  virtual.offset = 0;
});

/** Scrolls the stream away from its end, as a reader going back up does. */
function scrollUp(container: HTMLElement): void {
  const scroller = container.querySelector(".q-stream") as HTMLElement;
  Object.defineProperty(scroller, "scrollHeight", { value: 5_000, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { value: 500, configurable: true });
  scroller.scrollTop = 4_500;
  fireEvent.scroll(scroller);
  // A wheel moving up leaves the end; the scroll it makes lands 1,200 px down.
  fireEvent.wheel(scroller, { deltaY: -100 });
  scroller.scrollTop = 1_200;
  fireEvent.scroll(scroller);
}

describe("ThreadStream place per thread (ADR-114)", () => {
  it("opens another thread at its end even after the last one was scrolled up", () => {
    const { container, rerender } = render(stream("a", 10));
    scrollUp(container);
    virtual.scrollToIndex.mockClear();

    rerender(stream("b", 6));
    expect(virtual.scrollToIndex).toHaveBeenCalledWith(5, { align: "end" });
    expect(virtual.scrollToOffset).not.toHaveBeenCalled();
  });

  it("puts a thread back where the reader left it", () => {
    const { container, rerender } = render(stream("a", 10));
    scrollUp(container);
    virtual.offset = 1_200;
    rerender(stream("b", 6));
    virtual.scrollToIndex.mockClear();

    rerender(stream("a", 10));
    expect(virtual.scrollToOffset).toHaveBeenCalledWith(1_200);
    expect(virtual.scrollToIndex).not.toHaveBeenCalledWith(9, { align: "end" });
  });

  // Left 1,200 px down with 28 px of padding above the rows: 52 px into the
  // eighth turn (index 7).
  function leaveScrolledUp(container: HTMLElement, rerender: (ui: React.ReactElement) => void) {
    scrollUp(container);
    virtual.offset = 1_200;
    rerender(stream("b", 6));
    virtual.scrollToIndex.mockClear();
    virtual.scrollToOffset.mockClear();
  }

  it("keeps the place on its turn when earlier turns left the log", () => {
    const { container, rerender } = render(stream("a", 10));
    leaveScrolledUp(container, rerender);

    // Read again with only its newest seven turns: turn 7 is now the fifth row.
    rerender(stream("a", 7, { from: 3 }));
    expect(virtual.scrollToOffset).toHaveBeenCalledWith(28 + 4 * 160 + 52);
  });

  it("opens at its end when the turn it was left on is gone", () => {
    const { container, rerender } = render(stream("a", 10));
    leaveScrolledUp(container, rerender);

    // Rebuilt with other turns (an edit cut them, or another log).
    rerender(stream("a", 4, { ids: "other" }));
    expect(virtual.scrollToOffset).not.toHaveBeenCalled();
    expect(virtual.scrollToIndex).toHaveBeenCalledWith(3, { align: "end" });
  });

  it("keeps each computer's thread of the same id apart", () => {
    const { container, rerender } = render(stream("a", 10));
    leaveScrolledUp(container, rerender);

    rerender(stream("a", 10, { host: "host_2" }));
    expect(virtual.scrollToOffset).not.toHaveBeenCalled();
    expect(virtual.scrollToIndex).toHaveBeenCalledWith(9, { align: "end" });
  });
});
