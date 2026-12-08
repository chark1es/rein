// @vitest-environment jsdom

import { cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import type { StreamTurn } from "@/lib/store/projection";

const virtual = vi.hoisted(() => ({
  scrollToIndex: vi.fn(),
  scrollToOffset: vi.fn(),
  offset: 0,
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) =>
    selector({ ui: { queuedEdit: null }, queues: {} }),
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
    measureElement: () => undefined,
    scrollToIndex: virtual.scrollToIndex,
    scrollToOffset: virtual.scrollToOffset,
    get scrollOffset() {
      return virtual.offset;
    },
    takeSnapshot: () => [],
  }),
}));

import { forgetStreamPlaces, ThreadStream } from "./ThreadStream";

function turns(threadId: string, count: number): StreamTurn[] {
  return Array.from({ length: count }, (_, index) => ({
    id: `${threadId}_turn_${index}`,
    startedAt: "2026-11-18T09:00:00Z",
    status: "completed" as const,
    items: [],
    usage: null,
    changes: null,
  }));
}

function summary(threadId: string): ThreadSummary {
  return {
    thread_id: threadId,
    host: "host_1",
    harness: "codex",
    // Working: the receipt under a finished thread is not what this tests.
    agent_state: "thinking",
    tab: "working",
    working: true,
    queued_count: 0,
  } as unknown as ThreadSummary;
}

const noop = () => {};

function stream(threadId: string, count: number) {
  return (
    <ThreadStream
      key={threadId}
      threadId={threadId}
      summary={summary(threadId)}
      turns={turns(threadId, count)}
      pending={[]}
      onReply={noop}
    />
  );
}

afterEach(() => {
  cleanup();
  forgetStreamPlaces();
  vi.clearAllMocks();
});

/** Scrolls the stream away from its end, as a reader going back up does. */
function scrollUp(container: HTMLElement): void {
  const scroller = container.querySelector(".q-stream") as HTMLElement;
  Object.defineProperty(scroller, "scrollHeight", { value: 5_000, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { value: 500, configurable: true });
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
});
