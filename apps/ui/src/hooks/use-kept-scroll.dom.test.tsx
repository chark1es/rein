// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { forgetKeptScroll, useKeptScroll } from "./use-kept-scroll";

/** Each part's height; jsdom lays nothing out, so the tests say what is where. */
let heights: Record<string, number> = {};

function Panel({ of, parts = [] }: { of: string; parts?: string[] }) {
  const ref = useRef<HTMLDivElement>(null);
  useKeptScroll(ref, of);
  return (
    <div ref={ref} data-testid="panel">
      {parts.map((part) => (
        <div key={part} data-scroll-key={part} />
      ))}
    </div>
  );
}

const panel = () => screen.getByTestId("panel");
const scrollTo = (top: number) => {
  panel().scrollTop = top;
  fireEvent.scroll(panel());
};

const original = Element.prototype.getBoundingClientRect;
beforeEach(() => {
  forgetKeptScroll();
  heights = {};
  Element.prototype.getBoundingClientRect = function () {
    const parent = this.parentElement;
    if (!(this instanceof HTMLElement) || !this.dataset.scrollKey || !parent)
      return { top: 0 } as DOMRect;
    let top = -parent.scrollTop;
    for (const child of parent.children) {
      if (child === this) break;
      top += heights[(child as HTMLElement).dataset.scrollKey ?? ""] ?? 0;
    }
    return { top } as DOMRect;
  };
});
afterEach(() => {
  cleanup();
  Element.prototype.getBoundingClientRect = original;
});

describe("a panel's scroll place", () => {
  it("is there again after the panel was gone, for its own key only", () => {
    render(<Panel of="one" />);
    scrollTo(300);
    cleanup();
    render(<Panel of="two" />);
    expect(panel().scrollTop).toBe(0);
    cleanup();
    render(<Panel of="one" />);
    expect(panel().scrollTop).toBe(300);
  });

  it("starts at the top when the same element turns to something new", () => {
    const { rerender } = render(<Panel of="one" />);
    scrollTo(300);
    rerender(<Panel of="two" />);
    expect(panel().scrollTop).toBe(0);
    rerender(<Panel of="one" />);
    expect(panel().scrollTop).toBe(300);
  });

  it("follows the part it was in when what is above it changed", () => {
    heights = { a: 100, b: 500 };
    render(<Panel of="one" parts={["a", "b"]} />);
    scrollTo(150);
    cleanup();
    heights = { a: 400, b: 500 };
    render(<Panel of="one" parts={["a", "b"]} />);
    expect(panel().scrollTop).toBe(450);
  });

  it("waits for a part that loads later", async () => {
    heights = { a: 100, b: 500 };
    render(<Panel of="one" parts={["a", "b"]} />);
    scrollTo(150);
    cleanup();
    const { rerender } = render(<Panel of="one" />);
    expect(panel().scrollTop).toBe(0);
    await act(async () => rerender(<Panel of="one" parts={["a", "b"]} />));
    expect(panel().scrollTop).toBe(150);
  });

  it("gives way to a reader who scrolls while it waits (T3 Code #47636)", async () => {
    heights = { a: 100, b: 500 };
    render(<Panel of="one" parts={["a", "b"]} />);
    scrollTo(150);
    cleanup();
    const { rerender } = render(<Panel of="one" parts={["a"]} />);
    fireEvent.wheel(panel());
    scrollTo(40);
    await act(async () => rerender(<Panel of="one" parts={["a", "b"]} />));
    expect(panel().scrollTop).toBe(40);
    // And where they went is the place kept.
    cleanup();
    render(<Panel of="one" parts={["a", "b"]} />);
    expect(panel().scrollTop).toBe(40);
  });
});
