// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { tellThreadsForgotten } from "@/lib/store/cache/forgotten";
import { ownedKey, pageOwner } from "@/lib/store/pageOwner";
import { forgetKeptScroll, keptPart, useKeptScroll } from "./use-kept-scroll";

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

  it("names the part it was in, and goes with the computer it was of", () => {
    heights = { a: 100, b: 500 };
    const here = ownedKey(pageOwner("machine:m_1"), "changes");
    const there = ownedKey(pageOwner("machine:m_2"), "changes");
    for (const of of [here, there]) {
      render(<Panel of={of} parts={["a", "b"]} />);
      scrollTo(150);
      cleanup();
    }
    expect(keptPart(here)).toBe("b");
    render(<Panel of={here} parts={["a", "b"]} />);
    tellThreadsForgotten((target) => target === "machine:m_1");
    expect(keptPart(here)).toBeNull();
    // Still on screen: its next scroll is not kept either.
    scrollTo(20);
    expect(keptPart(here)).toBeNull();
    expect(keptPart(there)).toBe("b");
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

const ROW = 40;
const VIEW = 200;
const ids = Array.from({ length: 30 }, (_, index) => `r${index}`);

/** A list whose rows sit deeper than the scroller's own children. */
function List({ rows }: { rows: string[] }) {
  const ref = useRef<HTMLDivElement>(null);
  useKeptScroll(ref, "list", "data-row-id");
  return (
    <div ref={ref} data-testid="panel">
      {rows.length > 0 ? (
        <section>
          {rows.map((id) => (
            <div key={id} data-row-id={id} />
          ))}
        </section>
      ) : (
        <p>Loading</p>
      )}
    </div>
  );
}

describe("a list's scroll place, by its rows", () => {
  /** Where a row's top edge stands in the view. */
  const edge = (id: string) =>
    document.querySelector(`[data-row-id=${id}]`)?.getBoundingClientRect().top;
  const without = (...gone: string[]) => ids.filter((id) => !gone.includes(id));

  beforeEach(() => {
    vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(VIEW);
    Element.prototype.getBoundingClientRect = function () {
      const list = this.closest<HTMLElement>("[data-testid=panel]");
      if (!list || !this.hasAttribute("data-row-id")) return { top: 0, bottom: VIEW } as DOMRect;
      const index = [...list.querySelectorAll("[data-row-id]")].indexOf(this);
      const top = index * ROW - list.scrollTop;
      return { top, bottom: top + ROW } as DOMRect;
    };
  });
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  /** Leaves the list with r10 cut 10 px into, at the top of the view. */
  function leave(): void {
    const { unmount } = render(<List rows={ids} />);
    panel().scrollTop = 410;
    expect(edge("r10")).toBe(-10);
    unmount();
  }

  it("follows its row when others above it came or went", () => {
    leave();
    render(<List rows={["new", ...without("r1", "r2")]} />);
    expect(edge("r10")).toBe(-10);
  });

  it("lands on the next row in view when the top one is gone", () => {
    leave();
    render(<List rows={without("r10")} />);
    expect(edge("r11")).toBe(30);
  });

  it("goes by the plain offset when none of the rows in view is left", () => {
    leave();
    render(<List rows={ids.map((id) => `other-${id}`)} />);
    expect(panel().scrollTop).toBe(410);
  });

  it("waits for the rows of a list that is still loading", async () => {
    leave();
    const { rerender } = render(<List rows={[]} />);
    expect(panel().scrollTop).toBe(0);
    await act(async () => rerender(<List rows={ids} />));
    expect(panel().scrollTop).toBe(410);
  });

  it("holds still once it is back, wherever its row goes", async () => {
    leave();
    const { rerender } = render(<List rows={ids} />);
    expect(panel().scrollTop).toBe(410);
    // r10 is settled: it moves to the end, and the list does not go after it.
    await act(async () => rerender(<List rows={[...without("r10"), "r10"]} />));
    expect(panel().scrollTop).toBe(410);
  });
});
