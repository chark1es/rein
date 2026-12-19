// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AgentGlyphSpec } from "@/lib/agent";
import { AgentGlyph } from "./AgentGlyph";
import { animatedOrbCount, ORB_FPS } from "./orbTicker";

/** Repaints per canvas, counted where each frame starts. */
const paints = new Map<HTMLCanvasElement, number>();
let reducedMotion = false;
let animationFrames = 0;

beforeEach(() => {
  reducedMotion = false;
  animationFrames = 0;
  paints.clear();
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance", "Date"] });
  // A 120 Hz display; nothing here should need it.
  window.requestAnimationFrame = (callback) => {
    animationFrames += 1;
    return setTimeout(() => callback(performance.now()), 1_000 / 120) as unknown as number;
  };
  window.cancelAnimationFrame = (id) => clearTimeout(id);
  window.matchMedia = ((query: string) => ({
    matches: query.includes("reduce") ? reducedMotion : false,
    media: query,
    addEventListener() {},
    removeEventListener() {},
  })) as unknown as typeof window.matchMedia;
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(function (
    this: HTMLCanvasElement,
  ) {
    // Every drawing call is accepted; `setTransform` opens each frame.
    const context: object = new Proxy(
      {},
      {
        get: (_target, key) =>
          key === "setTransform"
            ? () => paints.set(this, (paints.get(this) ?? 0) + 1)
            : () => context,
        set: () => true,
      },
    );
    return context as unknown as RenderingContext;
  });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
});

const working: AgentGlyphSpec = { kind: "orb", state: "working", speed: 0.9, label: "Thinking" };
const searching: AgentGlyphSpec = { kind: "orb", state: "searching", label: "Searching" };

function advance(ms: number) {
  for (let step = 0; step < ms; step += 1) act(() => vi.advanceTimersByTime(1));
}

describe("thinking orbs", () => {
  it("repaint every orb on screen from one clock at most 24 times a second", () => {
    render(
      <>
        <AgentGlyph glyph={working} />
        <AgentGlyph glyph={searching} size={16} />
        <AgentGlyph glyph={working} labelled />
      </>,
    );
    expect(animatedOrbCount()).toBe(3);
    paints.clear();
    advance(1_000);
    expect(paints.size).toBe(3);
    for (const count of paints.values()) {
      expect(count).toBeGreaterThanOrEqual(ORB_FPS - 1);
      expect(count).toBeLessThanOrEqual(ORB_FPS);
    }
    // One timer for all three, and no animation-frame loops.
    expect(vi.getTimerCount()).toBe(1);
    expect(animationFrames).toBe(0);
    cleanup();
    expect(animatedOrbCount()).toBe(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("draws one still frame with reduced motion or when paused", () => {
    reducedMotion = true;
    const { unmount } = render(<AgentGlyph glyph={working} />);
    advance(500);
    expect([...paints.values()]).toEqual([1]);
    unmount();
    reducedMotion = false;
    paints.clear();
    render(<AgentGlyph glyph={{ ...working, paused: true }} />);
    advance(500);
    expect([...paints.values()]).toEqual([1]);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("stops while the page is hidden and resumes when it is shown", () => {
    render(<AgentGlyph glyph={working} />);
    paints.clear();
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
    act(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    advance(1_000);
    expect(paints.size).toBe(0);
    expect(vi.getTimerCount()).toBe(0);
    Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
    act(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    advance(500);
    expect([...paints.values()][0]).toBeGreaterThanOrEqual(ORB_FPS / 2 - 1);
  });

  it("repaints in the new ink when the theme changes", async () => {
    render(<AgentGlyph glyph={{ ...working, paused: true }} />);
    expect([...paints.values()]).toEqual([1]);
    await act(async () => {
      document.documentElement.classList.add("dark");
    });
    expect([...paints.values()]).toEqual([2]);
    await act(async () => {
      document.documentElement.classList.remove("dark");
    });
    expect([...paints.values()]).toEqual([3]);
  });

  it("is not set up again when a class changes elsewhere without changing its ink", async () => {
    const getContext = vi.mocked(HTMLCanvasElement.prototype.getContext);
    const other = document.createElement("div");
    document.body.append(other);
    render(<AgentGlyph glyph={working} />);
    expect(animatedOrbCount()).toBe(1);
    const setups = getContext.mock.calls.length;
    await act(async () => {
      other.classList.add("open");
      document.documentElement.setAttribute("class", "app-ready");
    });
    expect(getContext.mock.calls.length).toBe(setups);
    expect(animatedOrbCount()).toBe(1);
    other.remove();
    document.documentElement.removeAttribute("class");
  });
});
