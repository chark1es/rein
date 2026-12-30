// @vitest-environment jsdom

import { cleanup, render } from "@testing-library/react";
import { useLayoutEffect, useRef, useState } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { observeResize } from "./observeResize";

let report: () => void = () => undefined;
const disconnect = vi.fn();

beforeEach(() => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      constructor(callback: () => void) {
        report = callback;
      }
      observe() {}
      disconnect = disconnect;
    },
  );
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

let width = 100;
function Measured() {
  const box = useRef<HTMLDivElement>(null);
  const [shown, setShown] = useState(0);
  useLayoutEffect(() => {
    const element = box.current;
    if (!element) return;
    const measure = () => setShown(width);
    measure();
    return observeResize(element, measure);
  }, []);
  return <div ref={box}>{shown}</div>;
}

it("has drawn the new size by the time the browser paints", () => {
  const { container, unmount } = render(<Measured />);
  expect(container.textContent).toBe("100");
  width = 240;
  // Outside `act`, as in a browser: nothing else flushes what React was told, and
  // the browser paints as soon as this returns.
  report();
  expect(container.textContent).toBe("240");
  unmount();
  expect(disconnect).toHaveBeenCalled();
});
