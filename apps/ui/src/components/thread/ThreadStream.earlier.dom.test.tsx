// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn, ThreadLog } from "@/lib/store/projection";

const mock = vi.hoisted(() => ({
  log: null as Partial<ThreadLog> | null,
  limited: false,
  loadEarlierTurns: vi.fn(async () => undefined),
  scrollToOffset: vi.fn(),
  scrollToIndex: vi.fn(),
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
  limitThreadReads: () => mock.limited,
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
    containerRef: () => undefined,
    scrollToIndex: mock.scrollToIndex,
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

await ensureNamespaces(["composer", "ide", "thread"]);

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
  mock.limited = false;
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

  it("keeps a short page on a slow link until the reader asks for more", () => {
    mock.log = { earlier: 40 };
    mock.limited = true;
    mount();
    expect(watchers).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Show earlier messages" }));
    expect(mock.loadEarlierTurns).toHaveBeenCalledWith("thread_1");
  });

  it("says it is loading, and offers a retry after a failure instead of looping", () => {
    mock.log = { earlier: 40, loadingEarlier: true };
    const view = mount();
    const busy = screen.getByRole("button", { name: "Loading earlier messages…" });
    expect(busy.getAttribute("aria-busy")).toBe("true");
    expect(screen.getByRole("status").textContent).toBe("Loading earlier messages…");
    expect(watchers).toHaveLength(0);
    fireEvent.click(busy);
    expect(mock.loadEarlierTurns).not.toHaveBeenCalled();
    view.unmount();

    mock.log = { earlier: 40, earlierFailed: true };
    mount();
    expect(watchers).toHaveLength(0);
    expect(screen.getByRole("status").textContent).toBe("Couldn't load earlier messages.");
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(mock.loadEarlierTurns).toHaveBeenCalledWith("thread_1");
  });

  it("keeps one button, and keyboard focus on it, while the turns load", () => {
    mock.log = { earlier: 40 };
    const props = { threadId: "thread_1", summary, pending: [], onReply: () => undefined };
    const { rerender } = render(<ThreadStream {...props} turns={[turn]} />);
    const button = screen.getByRole("button", { name: "Show earlier messages" });
    const status = screen.getByRole("status");
    expect(status.textContent).toBe("");
    button.focus();
    mock.log = { earlier: 40, loadingEarlier: true };
    rerender(<ThreadStream {...props} turns={[turn]} />);
    expect(screen.getByRole("button", { name: "Loading earlier messages…" })).toBe(button);
    expect(button.getAttribute("aria-disabled")).toBe("true");
    expect(document.activeElement).toBe(button);
    expect(screen.getByRole("status")).toBe(status);
    expect(status.textContent).toBe("Loading earlier messages…");
  });

  it("waits, without asking, while the log is read again", () => {
    mock.log = { earlier: 40, loading: true };
    mount();
    expect(watchers).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Show earlier messages" }));
    expect(mock.loadEarlierTurns).not.toHaveBeenCalled();
  });

  it("steps the turn shortcuts on from the same turn when older turns join above", () => {
    mock.log = { earlier: 40 };
    const props = { threadId: "thread_1", summary, pending: [], onReply: () => undefined };
    const newest = ["turn_5", "turn_6", "turn_7"].map(turnNamed);
    const { rerender } = render(<ThreadStream {...props} turns={newest} />);
    const step = (direction: number) =>
      act(() => {
        window.dispatchEvent(new CustomEvent("rein:turn", { detail: { direction } }));
      });
    step(-1);
    step(-1);
    expect(mock.scrollToIndex).toHaveBeenLastCalledWith(0, { align: "start" });

    const older = ["turn_1", "turn_2", "turn_3", "turn_4"].map(turnNamed);
    rerender(<ThreadStream {...props} turns={[...older, ...newest]} />);
    // From turn_5 (now row 4): Next is turn_6, Previous is turn_4.
    step(1);
    expect(mock.scrollToIndex).toHaveBeenLastCalledWith(5, { align: "start" });
    step(-1);
    step(-1);
    expect(mock.scrollToIndex).toHaveBeenLastCalledWith(3, { align: "start" });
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

  /** Older turns just arrived above a reader who had scrolled up: still settling. */
  function settling() {
    let frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (frame: FrameRequestCallback) => frames.push(frame));
    vi.stubGlobal("cancelAnimationFrame", (id: number) => {
      frames[id - 1] = () => undefined;
    });
    const runFrames = () =>
      act(() => {
        const due = frames;
        frames = [];
        for (const frame of due) frame(0);
      });
    mock.log = { earlier: 40 };
    const props = { threadId: "thread_1", summary, pending: [], onReply: () => undefined };
    const newest = ["turn_5", "turn_6", "turn_7"].map(turnNamed);
    const { container, rerender } = render(<ThreadStream {...props} turns={newest} />);
    const scroller = container.querySelector(".q-stream") as HTMLElement;
    Object.defineProperty(scroller, "scrollHeight", { value: 5_000, configurable: true });
    Object.defineProperty(scroller, "clientHeight", { value: 500, configurable: true });
    scroller.scrollTop = 130;
    fireEvent.keyDown(scroller, { key: "PageUp" });
    rerender(<ThreadStream {...props} turns={[...newest]} />);
    runFrames();

    const older = ["turn_1", "turn_2"].map(turnNamed);
    rerender(<ThreadStream {...props} turns={[...older, ...newest]} />);
    mock.scrollToOffset.mockClear();
    runFrames();
    // Still settling, as long as nobody asked for another place.
    expect(mock.scrollToOffset).toHaveBeenCalled();
    /** Whether the frames that are left still move the view. */
    const stillPlaces = () => {
      mock.scrollToOffset.mockClear();
      for (let frame = 0; frame < 10; frame += 1) runFrames();
      return mock.scrollToOffset.mock.calls.length > 0;
    };
    return { scroller, stillPlaces };
  }

  it.each([
    ["find", () => new CustomEvent("rein:find-row", { detail: { threadId: "thread_1", row: 1 } })],
    ["a turn shortcut", () => new CustomEvent("rein:turn", { detail: { direction: -1 } })],
  ])("stops putting the reader back once %s moves them", (_name, move) => {
    const { stillPlaces } = settling();
    act(() => void window.dispatchEvent(move()));
    expect(mock.scrollToIndex).toHaveBeenCalled();
    expect(stillPlaces()).toBe(false);
  });

  it.each<[string, (scroller: HTMLElement) => void]>([
    ["the wheel", (scroller) => void fireEvent.wheel(scroller, { deltaY: 40 })],
    ["a finger", (scroller) => void fireEvent.touchMove(scroller, { touches: [{ clientY: 9 }] })],
    ["the scrollbar", (scroller) => void fireEvent.pointerDown(scroller)],
    ["Page Down", (scroller) => void fireEvent.keyDown(scroller, { key: "PageDown" })],
    ["an arrow", (scroller) => void fireEvent.keyDown(scroller, { key: "ArrowUp" })],
    // A scrollbar no press is reported of, or assistive technology.
    [
      "a scroll nobody announced",
      (scroller) => {
        scroller.scrollTop = 20;
      },
    ],
  ])("stops putting the reader back once they scroll with %s", (_name, scroll) => {
    const { scroller, stillPlaces } = settling();
    act(() => scroll(scroller));
    expect(stillPlaces()).toBe(false);
  });

  it("goes on putting the reader back through a press or a key that scrolls nothing", () => {
    const { scroller, stillPlaces } = settling();
    fireEvent.pointerDown(scroller.querySelector("[data-row-key]") as Element);
    fireEvent.keyDown(scroller, { key: "Shift" });
    expect(stillPlaces()).toBe(true);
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
