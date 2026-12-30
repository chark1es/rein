// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import type { PendingMessage, StreamTurn } from "@/lib/store/projection";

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
    containerRef: () => undefined,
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

await ensureNamespaces(["composer", "ide", "thread"]);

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

function stream(text: string, pending: PendingMessage[] = []) {
  return (
    <ThreadStream
      threadId="thread_1"
      summary={summary}
      turns={[turn("turn_0", "Earlier", "completed"), turn("turn_1", text)]}
      pending={pending}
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
    const { scroller, column } = mount();
    // An image decoded, or a code block finished highlighting: no new text.
    layout(scroller, { top: 4_500, height: 5_200 });
    resized(column);
    // In the frame that shows the growth, not the one after it.
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
  });

  it("pins once for one growth, however many sizes report it", () => {
    const { scroller, column } = mount();
    layout(scroller, { top: 4_500, height: 5_200 });
    virtual.scrollToEnd.mockImplementationOnce(() => {
      scroller.scrollTop = 4_700;
    });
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

  it("lets a trackpad's small steps add up while a reply streams", () => {
    const { scroller, column, rerender } = mount();
    let text = "Hello";
    for (const top of [4_496, 4_492, 4_488]) {
      fireEvent.wheel(scroller, { deltaY: -4 });
      layout(scroller, { top });
      fireEvent.scroll(scroller);
      // The next token, between two steps.
      text += ", and more";
      rerender(stream(text));
      resized(column);
      runFrames();
      expect(screen.getByRole("button", { name: "Jump to latest" })).toBeTruthy();
    }
    expect(virtual.scrollToEnd).not.toHaveBeenCalled();
    // Back down, step by step: near the end counts again.
    layout(scroller, { top: 4_494 });
    fireEvent.scroll(scroller);
    expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
  });

  it("leaves on the first small step of a scrollbar drag, with a token after it", () => {
    const { scroller, column, rerender } = mount();
    rerender(stream("Hello, and more"));
    runFrames();
    virtual.scrollToEnd.mockClear();
    // No wheel, finger or key says so: only the place does.
    layout(scroller, { top: 4_496 });
    fireEvent.scroll(scroller);
    expect(screen.getByRole("button", { name: "Jump to latest" })).toBeTruthy();
    rerender(stream("Hello, and more, and more"));
    resized(column);
    runFrames();
    expect(virtual.scrollToEnd).not.toHaveBeenCalled();
  });

  it.each([
    ["leaves on a scrollbar moved a pixel at a time, with a token after each", 4_499, true],
    ["goes on following through what a browser rounds a place by", 4_499.5, false],
  ])("%s", (_what, top, leaves) => {
    const { scroller, rerender } = mount();
    virtual.scrollToEnd.mockImplementation(() => {
      scroller.scrollTop = 4_500;
    });
    let text = "Hello";
    const token = () => {
      text += ", and more";
      rerender(stream(text));
      runFrames();
      fireEvent.scroll(scroller);
    };
    token();
    for (let step = 0; step < 3; step += 1) {
      layout(scroller, { top });
      fireEvent.scroll(scroller);
      token();
    }
    expect(screen.queryByRole("button", { name: "Jump to latest" }) !== null).toBe(leaves);
    virtual.scrollToEnd.mockReset();
  });

  it("leaves for a finger however slowly it moves, and not for one that goes on up", () => {
    const { scroller } = mount();
    const touch = (clientY: number) => ({ touches: [{ clientY }] });
    fireEvent.touchStart(scroller, touch(300));
    for (const y of [298, 299, 300]) fireEvent.touchMove(scroller, touch(y));
    expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
    fireEvent.touchMove(scroller, touch(301));
    expect(screen.getByRole("button", { name: "Jump to latest" })).toBeTruthy();
  });

  it.each([
    ["a row above was measured taller", { top: 4_596, height: 5_100 }],
    ["content under the reader shrank", { top: 4_494, height: 4_994 }],
  ])("does not follow again because %s", (_what, moved) => {
    const { scroller } = mount();
    fireEvent.wheel(scroller, { deltaY: -4 });
    layout(scroller, { top: 4_496 });
    fireEvent.scroll(scroller);
    layout(scroller, moved);
    fireEvent.scroll(scroller);
    expect(screen.getByRole("button", { name: "Jump to latest" })).toBeTruthy();
  });

  it("goes on following when content shrank a little under it", () => {
    const { scroller, column } = mount();
    layout(scroller, { top: 4_495, height: 4_995 });
    fireEvent.scroll(scroller);
    layout(scroller, { top: 4_495, height: 5_200 });
    resized(column);
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
  });

  it("follows again once nothing is left to scroll", () => {
    const { scroller } = mount();
    fireEvent.wheel(scroller, { deltaY: -40 });
    layout(scroller, { top: 0, height: 500 });
    fireEvent.scroll(scroller);
    expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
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

  it("leaves on a scrollbar drag right after a pin, as while a reply streams", () => {
    const { scroller, column, rerender } = mount();
    vi.spyOn(performance, "now").mockReturnValue(performance.now());
    rerender(stream("Hello, and more"));
    runFrames();
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
    // No wheel, no finger, no key, and the pin is still settling.
    layout(scroller, { top: 4_300 });
    fireEvent.scroll(scroller);
    expect(screen.getByRole("button", { name: "Jump to latest" })).toBeTruthy();
    layout(scroller, { top: 4_300, height: 5_200 });
    resized(column);
    rerender(stream("Hello, and more and more"));
    runFrames();
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
  });

  it("leaves on a slow drag too, a pixel at a time", () => {
    const { scroller, rerender } = mount();
    vi.spyOn(performance, "now").mockReturnValue(performance.now());
    rerender(stream("Hello, and more"));
    runFrames();
    for (let top = 4_499; top >= 4_485; top -= 1) {
      layout(scroller, { top });
      fireEvent.scroll(scroller);
    }
    expect(screen.getByRole("button", { name: "Jump to latest" })).toBeTruthy();
  });

  it("goes on following when content shrank and grew again under it", () => {
    const { scroller, rerender } = mount();
    vi.spyOn(performance, "now").mockReturnValue(performance.now());
    rerender(stream("Hello, and more"));
    runFrames();
    layout(scroller, { top: 3_500, height: 4_000 });
    fireEvent.scroll(scroller);
    layout(scroller, { top: 3_500, height: 5_400 });
    fireEvent.scroll(scroller);
    expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
  });

  it("does not take a scroller inside the thread for its own scroll", () => {
    const { scroller, column } = mount();
    const well = document.createElement("div");
    column.append(well);
    scroller.scrollTop = 4_000;
    fireEvent.scroll(well);
    expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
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

describe("ThreadStream and a row the reader opens", () => {
  /** A fold in the stream, and the growth its opening brings. */
  function row(column: HTMLElement, attributes: Record<string, string>) {
    const button = document.createElement("button");
    for (const [name, value] of Object.entries(attributes)) button.setAttribute(name, value);
    column.append(button);
    return button;
  }

  it("keeps the row under the pointer, and follows again once it is closed", () => {
    const { scroller, column } = mount();
    const fold = row(column, { "aria-expanded": "false" });
    fireEvent.click(fold);
    fold.setAttribute("aria-expanded", "true");
    layout(scroller, { top: 4_500, height: 5_320 });
    resized(column);
    runFrames();
    runFrames();
    expect(virtual.scrollToEnd).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Jump to latest" })).toBeTruthy();

    fireEvent.click(fold);
    layout(scroller, { top: 4_500 });
    resized(column);
    runFrames();
    runFrames();
    expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
  });

  it("goes on following when what opened left the end in sight", () => {
    const { scroller, column } = mount();
    fireEvent.click(row(column, { "aria-expanded": "false" }));
    runFrames();
    runFrames();
    layout(scroller, { top: 4_500, height: 5_200 });
    resized(column);
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
  });

  it("does not stop for a menu, which opens over the thread", () => {
    const { scroller, column } = mount();
    fireEvent.click(row(column, { "aria-expanded": "false", "aria-haspopup": "menu" }));
    layout(scroller, { top: 4_500, height: 5_200 });
    resized(column);
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
  });
});

describe("ThreadStream and a message sent from here", () => {
  const sent = (id: string, over: Partial<PendingMessage> = {}): PendingMessage => ({
    id,
    text: "One more thing",
    attachments: [],
    at: new Date().toISOString(),
    sending: true,
    ...over,
  });

  it("goes to the new message, wherever the reader had scrolled", () => {
    const { scroller, rerender } = mount();
    fireEvent.wheel(scroller, { deltaY: -200 });
    virtual.scrollToEnd.mockClear();
    rerender(stream("Hello", [sent("p1")]));
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
    // The same row redrawn is not another send.
    fireEvent.wheel(scroller, { deltaY: -200 });
    rerender(stream("Hello", [sent("p1", { sending: false })]));
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
  });

  it("stays for one restored from before, and for one kept as Not sent", () => {
    const { scroller, rerender } = mount();
    fireEvent.wheel(scroller, { deltaY: -200 });
    virtual.scrollToEnd.mockClear();
    const before = new Date(Date.now() - 60_000).toISOString();
    rerender(
      stream("Hello", [
        sent("held", { at: before, waiting: true }),
        sent("kept", { sending: false, unsent: true }),
      ]),
    );
    expect(virtual.scrollToEnd).not.toHaveBeenCalled();
  });
});

describe("Reading back on a phone", () => {
  afterEach(() => {
    delete document.documentElement.dataset.keyboard;
  });

  /** A finger drag that scrolls the thread from its end to `top`. */
  function drag(scroller: HTMLElement, tops: number[]) {
    const touch = (clientY: number) => ({ touches: [{ clientY }] });
    fireEvent.touchStart(scroller, touch(300));
    let y = 300;
    for (const top of tops) {
      y += scroller.scrollTop - top;
      scroller.scrollTop = top;
      fireEvent.touchMove(scroller, touch(y));
    }
    fireEvent.touchEnd(scroller);
  }

  it("closes the keyboard once a drag went back, and not for one towards the end", () => {
    const { scroller } = mount();
    const box = document.createElement("textarea");
    document.body.append(box);
    document.documentElement.dataset.keyboard = "open";
    box.focus();
    drag(scroller, [4_490]);
    expect(document.activeElement).toBe(box);
    drag(scroller, [4_495, 4_500]);
    expect(document.activeElement).toBe(box);
    drag(scroller, [4_490, 4_480]);
    expect(document.activeElement).not.toBe(box);
    // With no keyboard up (a tablet's own keys) focus is left alone.
    delete document.documentElement.dataset.keyboard;
    box.focus();
    drag(scroller, [4_400]);
    expect(document.activeElement).toBe(box);
    box.remove();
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
    layout(scroller, { top: 4_500, height: 5_200 });
    resized(column);
    runFrames();
    expect(virtual.scrollToEnd).toHaveBeenCalledTimes(1);
  });

  it("is not shown for a turn or a match when nothing can be scrolled", () => {
    const { scroller } = mount();
    const jump = () =>
      act(() => {
        window.dispatchEvent(new CustomEvent("rein:turn", { detail: { direction: -1 } }));
      });
    layout(scroller, { top: 0, height: 400, client: 500 });
    jump();
    expect(screen.queryByRole("button", { name: "Jump to latest" })).toBeNull();
    layout(scroller, { top: 4_500 });
    jump();
    expect(screen.getByRole("button", { name: "Jump to latest" })).toBeTruthy();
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
