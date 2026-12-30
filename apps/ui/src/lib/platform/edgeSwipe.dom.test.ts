// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { COMMIT_PX, EDGE_PX, installEdgeSwipe, swipeCommits, swipeIntent } from "./edgeSwipe";

describe("reading a drag from the edge", () => {
  it("waits for a few pixels, then takes only a sideways one inwards", () => {
    expect(swipeIntent(6, 2)).toBe("unsure");
    expect(swipeIntent(20, 4)).toBe("back");
    expect(swipeIntent(12, 14)).toBe("other");
    expect(swipeIntent(2, -30)).toBe("other");
    expect(swipeIntent(-20, 0)).toBe("other");
  });

  it("goes back when let go far in, or flicked", () => {
    expect(swipeCommits(COMMIT_PX, 0)).toBe(true);
    expect(swipeCommits(COMMIT_PX - 1, 0)).toBe(false);
    expect(swipeCommits(40, 0.6)).toBe(true);
    expect(swipeCommits(12, 2)).toBe(false);
    // Drawn back towards the edge.
    expect(swipeCommits(COMMIT_PX + 40, -0.5)).toBe(false);
  });
});

type Finger = { x: number; y?: number; id?: number };

describe("the swipe", () => {
  const canGoBack = vi.fn<() => boolean>();
  const goBack = vi.fn<() => boolean>();
  let page: HTMLElement;
  let uninstall: () => void;

  /** jsdom has no way to make a TouchEvent with fingers. */
  function send(type: string, time: number, ...fingers: Finger[]): void {
    const event = new Event(type, { bubbles: true, cancelable: true });
    const touches = fingers.map(({ x, y = 300, id = 1 }) => ({
      identifier: id,
      clientX: x,
      clientY: y,
      target: page,
    }));
    Object.defineProperties(event, {
      touches: { value: type === "touchend" ? [] : touches },
      changedTouches: { value: touches },
      timeStamp: { value: time },
    });
    page.dispatchEvent(event);
  }

  const chevron = () => document.querySelector("[data-slot=edge-swipe]");

  beforeEach(() => {
    canGoBack.mockReset().mockReturnValue(true);
    goBack.mockReset().mockReturnValue(true);
    page = document.createElement("div");
    document.body.append(page);
    uninstall = installEdgeSwipe({ canGoBack, goBack });
  });

  afterEach(() => {
    uninstall();
    page.remove();
  });

  it("signals the commit distance once even when the finger crosses it again", () => {
    const invoke = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal("__TAURI_INTERNALS__", { invoke, transformCallback: vi.fn() });
    vi.stubGlobal("navigator", { userAgent: "iPhone" });
    try {
      send("touchstart", 0, { x: 0 });
      send("touchmove", 40, { x: COMMIT_PX - 1 });
      expect(invoke).not.toHaveBeenCalled();
      send("touchmove", 50, { x: COMMIT_PX });
      send("touchmove", 60, { x: 52 });
      send("touchmove", 70, { x: COMMIT_PX + 10 });
      expect(invoke).toHaveBeenCalledExactlyOnceWith("haptic", { kind: "selection" });
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("goes back once, with a chevron while the finger is down", () => {
    send("touchstart", 0, { x: 4 });
    expect(chevron()).toBeNull();
    send("touchmove", 40, { x: 30 });
    expect(chevron()).not.toBeNull();
    send("touchmove", 300, { x: 120 });
    send("touchend", 500, { x: 120 });
    expect(goBack).toHaveBeenCalledTimes(1);
    expect(chevron()).toBeNull();
  });

  it("does not go back when let go too soon", () => {
    send("touchstart", 0, { x: 4 });
    send("touchmove", 100, { x: 30 });
    send("touchend", 600, { x: 30 });
    expect(goBack).not.toHaveBeenCalled();
    expect(chevron()).toBeNull();
  });

  it("leaves a tap, a scroll and a press-and-drag alone", () => {
    send("touchstart", 0, { x: 4 });
    send("touchend", 60, { x: 4 });

    send("touchstart", 1_000, { x: 4 });
    send("touchmove", 1_040, { x: 6, y: 340 });
    send("touchmove", 1_080, { x: 140, y: 340 });
    send("touchend", 1_100, { x: 140, y: 340 });

    send("touchstart", 2_000, { x: 4 });
    send("touchmove", 2_900, { x: 140 });
    send("touchend", 2_950, { x: 140 });

    expect(goBack).not.toHaveBeenCalled();
    expect(chevron()).toBeNull();
  });

  it("starts only at the edge, and only with somewhere to go", () => {
    send("touchstart", 0, { x: EDGE_PX + 1 });
    send("touchmove", 40, { x: 160 });
    send("touchend", 60, { x: 160 });

    canGoBack.mockReturnValue(false);
    send("touchstart", 1_000, { x: 4 });
    send("touchmove", 1_040, { x: 160 });
    expect(chevron()).toBeNull();
    send("touchend", 1_060, { x: 160 });

    expect(goBack).not.toHaveBeenCalled();
  });

  it("leaves a sideways drag to what already answers one", () => {
    const swipe = () => {
      send("touchstart", 0, { x: 4 });
      send("touchmove", 40, { x: 30 });
      send("touchend", 300, { x: 160 });
    };
    page.dataset.ownDrag = "";
    swipe();
    delete page.dataset.ownDrag;
    page.scrollLeft = 40;
    swipe();
    expect(goBack).not.toHaveBeenCalled();
    page.scrollLeft = 0;
    swipe();
    expect(goBack).toHaveBeenCalledTimes(1);
  });

  it("ends with a second finger, or when a scroller takes the touch", () => {
    send("touchstart", 0, { x: 4 });
    send("touchmove", 40, { x: 60 });
    send("touchmove", 80, { x: 120 }, { x: 200, id: 2 });
    expect(chevron()).toBeNull();
    send("touchend", 100, { x: 120 });

    send("touchstart", 1_000, { x: 4 });
    send("touchmove", 1_040, { x: 120 });
    send("touchcancel", 1_060, { x: 120 });
    expect(chevron()).toBeNull();
    send("touchend", 1_080, { x: 120 });

    expect(goBack).not.toHaveBeenCalled();
  });

  it("still ends when the element under the finger left the page", () => {
    send("touchstart", 0, { x: 4 });
    send("touchmove", 40, { x: 60 });
    page.remove();
    send("touchmove", 200, { x: 130 });
    send("touchend", 400, { x: 130 });
    expect(goBack).toHaveBeenCalledTimes(1);
    expect(chevron()).toBeNull();
  });
});
