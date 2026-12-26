// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

import { bindTouchScroll } from "./touch-scroll";

let release: (() => void) | null = null;
afterEach(() => {
  release?.();
  release = null;
});

function setup() {
  const element = document.createElement("div");
  const scroll = vi.fn();
  release = bindTouchScroll(element, () => 20, scroll);
  const touch = (type: string, ys: number[]) => {
    const event = new Event(type, { bubbles: true, cancelable: true });
    Object.assign(event, {
      touches: ys.map((clientY, identifier) => ({ identifier, clientX: 5, clientY })),
    });
    element.dispatchEvent(event);
    return event;
  };
  return { scroll, touch };
}

describe("touch scrolling", () => {
  it("moves the output with the finger, a line per cell, and keeps the rest", () => {
    const { scroll, touch } = setup();
    touch("touchstart", [100]);
    // Down: older output comes into view.
    expect(touch("touchmove", [150]).defaultPrevented).toBe(true);
    expect(scroll).toHaveBeenLastCalledWith(-2, { clientX: 5, clientY: 150 });
    touch("touchmove", [160]);
    expect(scroll).toHaveBeenLastCalledWith(-1, { clientX: 5, clientY: 160 });
    touch("touchmove", [120]);
    expect(scroll).toHaveBeenLastCalledWith(2, { clientX: 5, clientY: 120 });
    expect(scroll).toHaveBeenCalledTimes(3);
  });

  it("leaves a tap to xterm, and a second finger alone", () => {
    const { scroll, touch } = setup();
    touch("touchstart", [100]);
    expect(touch("touchmove", [104]).defaultPrevented).toBe(false);
    touch("touchend", []);
    touch("touchstart", [100, 200]);
    touch("touchmove", [180, 300]);
    expect(scroll).not.toHaveBeenCalled();
  });
});
