// @vitest-environment jsdom

import { act, cleanup, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn } from "@/lib/store/projection";

type Extractor = (range: {
  startIndex: number;
  endIndex: number;
  overscan: number;
  count: number;
}) => number[];
/** What the stream asked the virtualizer to draw with. */
const virtual = vi.hoisted(() => ({ rangeExtractor: null as Extractor | null }));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) =>
    selector({ ui: { queuedEdit: null }, queues: {}, logs: {} }),
}));
vi.mock("@/hooks/use-media-query", () => ({
  useIsPhone: () => false,
  usePrefersReducedMotion: () => true,
}));
vi.mock("@/features/attachments/MessageAttachments", () => ({ MessageAttachments: () => null }));
vi.mock("@tanstack/react-virtual", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@tanstack/react-virtual")>()),
  useVirtualizer: ({ count, rangeExtractor }: { count: number; rangeExtractor: Extractor }) => {
    virtual.rangeExtractor = rangeExtractor;
    return {
      getVirtualItems: () => Array.from({ length: count }, (_, index) => ({ index, key: index })),
      getTotalSize: () => count * 160,
      getVirtualItemForOffset: () => undefined,
      measureElement: () => undefined,
      containerRef: () => undefined,
      scrollToIndex: () => undefined,
      scrollToOffset: () => undefined,
      scrollToEnd: () => undefined,
      cancelScroll: () => undefined,
      scrollOffset: 0,
      takeSnapshot: () => [],
      measurementsCache: [],
    };
  },
}));

import { ThreadStream } from "./ThreadStream";

await ensureNamespaces(["composer", "ide", "thread"]);

afterEach(() => {
  window.getSelection()?.removeAllRanges();
  cleanup();
});

const turns: StreamTurn[] = Array.from({ length: 40 }, (_, index) => ({
  id: `turn_${index}`,
  startedAt: "2026-11-18T09:00:00Z",
  status: "completed",
  items: [
    {
      kind: "message",
      itemId: `reply_${index}`,
      role: "assistant",
      text: `Reply ${index}`,
      attachments: [],
      streaming: false,
    },
  ],
  usage: null,
  changes: null,
}));

const summary = {
  thread_id: "thread_1",
  host: "host_1",
  harness: "codex",
  agent_state: "thinking",
  working: true,
  queued_count: 0,
} as unknown as ThreadSummary;

it("keeps every row a selection runs through, and lets them go with it", () => {
  const { container } = render(
    <ThreadStream
      threadId="thread_1"
      summary={summary}
      turns={turns}
      pending={[]}
      onReply={() => undefined}
    />,
  );
  const words = (index: number) =>
    container.querySelector(`[data-find-item="reply_${index}"] p`)?.firstChild as Text;
  const select = (from: number, to: number) =>
    act(() => {
      window.getSelection()?.setBaseAndExtent(words(from), 0, words(to), 3);
      document.dispatchEvent(new Event("selectionchange"));
    });
  // Scrolled on to turns 20 to 22.
  const drawn = () =>
    virtual.rangeExtractor?.({ startIndex: 20, endIndex: 22, overscan: 1, count: 40 });

  expect(drawn()).toEqual([19, 20, 21, 22, 23]);
  select(15, 21);
  expect(drawn()).toEqual([15, 16, 17, 18, 19, 20, 21, 22, 23]);
  // Dragged upwards: the ends are the other way around.
  select(25, 21);
  expect(drawn()).toEqual([19, 20, 21, 22, 23, 24, 25]);
  act(() => {
    window.getSelection()?.removeAllRanges();
    document.dispatchEvent(new Event("selectionchange"));
  });
  expect(drawn()).toEqual([19, 20, 21, 22, 23]);
});
