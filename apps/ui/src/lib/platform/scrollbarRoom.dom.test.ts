// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

import { bootScrollbarRoom } from "./scrollbarRoom";

const shown = () => document.documentElement.style.getPropertyValue("--scrollbar");

describe("bootScrollbarRoom", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    document.body.innerHTML = "";
    document.documentElement.style.removeProperty("--scrollbar");
  });

  it("measures the bar at once and again when it changes", () => {
    let bar = 11;
    let changed: () => void = () => undefined;
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(callback: () => void) {
          changed = callback;
        }
        observe() {}
        disconnect() {}
      },
    );
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
      this: HTMLElement,
    ) {
      return { width: this.parentElement === document.body ? 60 : 60 - bar } as DOMRect;
    });
    bootScrollbarRoom();
    expect(shown()).toBe("11px");
    // The mouse is unplugged from a Mac: bars overlay again.
    bar = 0;
    changed();
    expect(shown()).toBe("0px");
  });

  it("does nothing where the page cannot watch sizes", () => {
    vi.stubGlobal("ResizeObserver", undefined);
    bootScrollbarRoom();
    expect(shown()).toBe("");
  });
});
