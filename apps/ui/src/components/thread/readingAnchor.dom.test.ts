// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { NOTE_AFTER_MS, ReadingAnchor, SETTLE_MS } from "./readingAnchor";

/** Where the paragraph being read starts in the column, and its height. */
let start = 900;
let height = 100;
let resize: (width: number) => void = () => undefined;
let scroller: HTMLElement;
let column: HTMLElement;
let following = false;
let detach: () => void = () => undefined;

const box = (top: number, tall: number) => ({ top, height: tall, left: 0, width: 600 }) as DOMRect;

beforeEach(() => {
  vi.useFakeTimers();
  start = 900;
  height = 100;
  following = false;
  vi.stubGlobal(
    "ResizeObserver",
    class {
      constructor(callback: (entries: unknown[]) => void) {
        resize = (width) => callback([{ contentRect: { width } }]);
      }
      observe() {}
      disconnect() {}
    },
  );
  document.body.innerHTML =
    '<div id="s"><div id="c"><div class="q-vrow" data-row-key="t1"><p id="p">words</p></div></div></div>';
  scroller = document.getElementById("s") as HTMLElement;
  column = document.getElementById("c") as HTMLElement;
  const row = column.firstElementChild as HTMLElement;
  const paragraph = document.getElementById("p") as HTMLElement;
  scroller.getBoundingClientRect = () => box(50, 500);
  row.getBoundingClientRect = () => box(50 - scroller.scrollTop, start + height + 1_000);
  paragraph.getBoundingClientRect = () => box(50 + start - scroller.scrollTop, height);
  document.elementsFromPoint = () => [paragraph, row, column, scroller];
  detach = new ReadingAnchor(() => following).attach(scroller, column);
  resize(600);
  scroller.scrollTop = 880;
  scroller.dispatchEvent(new Event("scroll"));
  vi.advanceTimersByTime(NOTE_AFTER_MS);
});

afterEach(() => {
  detach();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
});

/** Where the paragraph is on screen, from the top of the view. */
const shownAt = () => start - scroller.scrollTop;

describe("the line being read, when the column gets another width (ADR-315)", () => {
  it("stays where it was, also through a drag", () => {
    expect(shownAt()).toBe(20);
    for (const [width, at] of [
      [500, 1_100],
      [400, 1_400],
      [700, 760],
    ] as const) {
      start = at;
      resize(width);
      expect(shownAt()).toBe(20);
    }
  });

  it("is held by its share of a paragraph that starts above the view", () => {
    scroller.scrollTop = 950;
    scroller.dispatchEvent(new Event("scroll"));
    vi.advanceTimersByTime(NOTE_AFTER_MS);
    start = 1_200;
    height = 200;
    resize(300);
    expect(scroller.scrollTop).toBe(1_300);
  });

  it("does nothing when only the height changes, or while the end is followed", () => {
    start = 1_100;
    resize(600);
    expect(scroller.scrollTop).toBe(880);
    following = true;
    resize(500);
    expect(scroller.scrollTop).toBe(880);
  });

  it("lets go once the reader moves by themselves", () => {
    start = 1_100;
    resize(500);
    scroller.dispatchEvent(new Event("wheel"));
    scroller.scrollTop = 300;
    vi.advanceTimersByTime(NOTE_AFTER_MS - 1);
    expect(scroller.scrollTop).toBe(300);
    // Where they are by then is what holds next.
    vi.advanceTimersByTime(SETTLE_MS + NOTE_AFTER_MS);
    start = 1_150;
    resize(450);
    expect(scroller.scrollTop).toBe(350);
  });
});
