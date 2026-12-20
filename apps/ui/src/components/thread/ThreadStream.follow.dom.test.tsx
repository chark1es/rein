// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { StreamTurn } from "@/lib/store/projection";

const virtual = vi.hoisted(() => ({
  scrollToIndex: vi.fn(),
  scrollToEnd: vi.fn(),
  cancelScroll: vi.fn(),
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
  useVirtualizer: ({ count }: { count: number }) => ({
    getVirtualItems: () => Array.from({ length: count }, (_, index) => ({ index, key: index })),
    getTotalSize: () => count * 160,
    getVirtualItemForOffset: () => undefined,
    measureElement: () => undefined,
    scrollToIndex: virtual.scrollToIndex,
    scrollToOffset: () => undefined,
    scrollToEnd: virtual.scrollToEnd,
    cancelScroll: virtual.cancelScroll,
    scrollOffset: 0,
    takeSnapshot: () => [],
    measurementsCache: [],
  }),
}));

import { forgetStreamPlaces } from "@/lib/store/streamPlaces";
import { AT_END_PX, keyIntent } from "./streamFollow";
import { ThreadStream } from "./ThreadStream";

await ensureNamespaces(["composer", "ide"]);

/** Every ResizeObserver the stream made, to report size changes by hand. */
const observers: { callback: ResizeObserverCallback; targets: Element[] }[] = [];
/** Animation frames waiting to run. */
let frames: FrameRequestCallback[] = [];

beforeEach(() => {
  observers.length = 0;
  frames = [];
  vi.stubGlobal(
    "ResizeObserver",
    class {
      private readonly entry: { callback: ResizeObserverCallback; targets: Element[] };
      constructor(callback: ResizeObserverCallback) {
        this.entry = { callback, targets: [] };
        observers.push(this.entry);
      }
      observe(target: Element) {
        this.entry.targets.push(target);
      }
      unobserve() {}
      disconnect() {
        this.entry.targets = [];
      }
    },
  );
  vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
    frames.push(callback);
    return frames.length;
  });
  vi.stubGlobal("cancelAnimationFrame", (id: number) => {
    frames[id - 1] = () => undefined;
  });
});

afterEach(() => {
  cleanup();
  forgetStreamPlaces();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

function runFrames() {
  act(() => {
    const due = frames;
    frames = [];
    for (const frame of due) frame(0);
  });
}

/** Reports that `target` changed size, as the browser does. */
function resized(target: Element) {
  act(() => {
    for (const observer of observers) {
      if (observer.targets.includes(target)) {
        observer.callback([], {} as ResizeObserver);
      }
    }
  });
}

function turn(id: string, text: string, status: StreamTurn["status"] = "running"): StreamTurn {
  return {
    id,
    startedAt: "2026-11-18T09:00:00Z",
    status,
    items: [
      {
        kind: "message",
        itemId: `${id}_reply`,
        role: "assistant",
        text,
        attachments: [],
        streaming: status === "running",
      },
    ],
    usage: null,
    changes: null,
  };
}

const summary = {
  thread_id: "thread_1",
  host: "host_1",
  harness: "codex",
  agent_state: "thinking",
  tab: "working",
  working: true,
  queued_count: 0,
} as unknown as ThreadSummary;

function stream(text: string) {
  return (
    <ThreadStream
      threadId="thread_1"
      summary={summary}
      turns={[turn("turn_0", "Earlier", "completed"), turn("turn_1", text)]}
      pending={[]}
      onReply={() => undefined}
    />
  );
}

/** Lays the scroller out `height` tall with `top` scrolled. */
function layout(scroller: HTMLElement, { top, height = 5_000, client = 500 }: Layout) {
  Object.defineProperty(scroller, "scrollHeight", { value: height, configurable: true });
  Object.defineProperty(scroller, "clientHeight", { value: client, configurable: true });
  scroller.scrollTop = top;
}
type Layout = { top: number; height?: number; client?: number };

function mount(text = "Hello") {
  const view = render(stream(text));
  const scroller = view.container.querySelector(".q-stream") as HTMLElement;
  const column = view.container.querySelector(".q-col-v") as HTMLElement;
  layout(scroller, { top: 4_500 });
  fireEvent.scroll(scroller);
  runFrames();
  virtual.scrollToEnd.mockClear();
  virtual.scrollToIndex.mockClear();
  return { ...view, scroller, column };
}

describe("ThreadStream follows its end by size", () => {
  it("keeps the end in sight when the composer under it grows", () => {
    const { scroller } = mount();
    // The composer grew three lines: the scroller is shorter, its end hidden.
    layout(scroller, { top: 4_500, client: 420 });
    resized(scroller);
    runFrames();
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
  });

  it("keeps the end in sight when a row grows after the turn ended", () => {
    const { column } = mount();
    // An image decoded, or a code block finished highlighting: no new text.
    resized(column);
    runFrames();
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
  });

  it("pins once per frame however many sizes change", () => {
    const { scroller, column } = mount();
    resized(scroller);
    resized(column);
    resized(column);
    runFrames();
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
  });
});

describe("ThreadStream leaves the end on the reader's intent", () => {
  it("does not pull back a small scroll up when the next token arrives", () => {
    const { scroller, column, rerender } = mount();
    // 40 px up with the wheel: well inside any "near the bottom" threshold.
    fireEvent.wheel(scroller, { deltaY: -40 });
    layout(scroller, { top: 4_460 });
    fireEvent.scroll(scroller);
    rerender(stream("Hello, and more"));
    resized(column);
    runFrames();
    expect(virtual.scrollToEnd).not.toHaveBeenCalled();
    expect(virtual.scrollToIndex).not.toHaveBeenCalledWith(1, { align: "end" });
    // The pin that was still settling stops pulling against the reader.
    expect(virtual.cancelScroll).toHaveBeenCalled();
  });

  it("leaves on an upward scroll it did not make (a scrollbar drag)", () => {
    const { scroller, column } = mount();
    // Past the mount's own pin settling.
    vi.spyOn(performance, "now").mockReturnValue(performance.now() + 1_000);
    layout(scroller, { top: 3_000 });
    fireEvent.scroll(scroller);
    resized(column);
    runFrames();
    expect(virtual.scrollToEnd).not.toHaveBeenCalled();
  });

  it("leaves on Page Up and follows again on End", () => {
    const { scroller } = mount();
    fireEvent.keyDown(scroller, { key: "PageUp" });
    expect(screen.getByRole("button", { name: "Jump to latest" })).toBeTruthy();
    fireEvent.keyDown(scroller, { key: "End" });
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
  });

  it("does not stop following for a wheel when there is nothing above", () => {
    const { scroller, column } = mount();
    layout(scroller, { top: 0, height: 400, client: 500 });
    fireEvent.wheel(scroller, { deltaY: -40 });
    resized(column);
    runFrames();
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
  });
});

describe("Jump to latest", () => {
  it("shows once the reader left the end and takes them back", () => {
    const { scroller, column } = mount();
    expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
    fireEvent.wheel(scroller, { deltaY: -200 });
    const jump = screen.getByRole("button", { name: "Jump to latest" });
    fireEvent.click(jump);
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
    // Following again: the next growth pins.
    virtual.scrollToEnd.mockClear();
    resized(column);
    runFrames();
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
  });

  it("goes away when the reader scrolls back to the end themselves", () => {
    const { scroller } = mount();
    fireEvent.wheel(scroller, { deltaY: -200 });
    layout(scroller, { top: 4_000 });
    fireEvent.scroll(scroller);
    expect(screen.getByRole("button", { name: "Jump to latest" })).toBeTruthy();
    layout(scroller, { top: 4_500 - AT_END_PX });
    fireEvent.scroll(scroller);
    expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
  });
});

describe("keyIntent", () => {
  it("reads scroll keys, but not keys typed into a field", () => {
    const body = document.body;
    expect(keyIntent({ key: "PageUp", shiftKey: false, target: body })).toBe("leave");
    expect(keyIntent({ key: "Home", shiftKey: false, target: body })).toBe("leave");
    expect(keyIntent({ key: "ArrowUp", shiftKey: false, target: body })).toBe("leave");
    expect(keyIntent({ key: " ", shiftKey: true, target: body })).toBe("leave");
    expect(keyIntent({ key: " ", shiftKey: false, target: body })).toBeNull();
    expect(keyIntent({ key: "End", shiftKey: false, target: body })).toBe("end");
    const field = document.createElement("textarea");
    expect(keyIntent({ key: "ArrowUp", shiftKey: false, target: field })).toBeNull();
  });
});
