// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useSmoothText } from "./use-smooth-text";

let reducedMotion = false;
beforeEach(() => {
  reducedMotion = false;
  vi.useFakeTimers({
    toFake: ["setTimeout", "clearTimeout", "performance", "Date"],
  });
  // A 120 Hz display (ProMotion): a frame every 8 ms.
  window.requestAnimationFrame = (callback) =>
    setTimeout(() => callback(performance.now()), 1_000 / 120) as unknown as number;
  window.cancelAnimationFrame = (id) => clearTimeout(id);
  window.matchMedia = ((query: string) => ({
    matches: query.includes("reduce") && reducedMotion,
    media: query,
    onchange: null,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
  })) as unknown as typeof window.matchMedia;
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const painted: string[] = [];

/** Moves the clock one millisecond at a time, so each timer paints on its own. */
function advance(ms: number) {
  for (let step = 0; step < ms; step += 1) act(() => vi.advanceTimersByTime(1));
}
function Probe({ text, streaming = true }: { text: string; streaming?: boolean }) {
  const shown = useSmoothText(text, streaming);
  painted.push(shown);
  return <div>{shown}</div>;
}

/**
 * Streams `total` characters in chunks every 50 ms, like the daemon's flush.
 * Returns the paints per second while it streamed.
 */
function stream(total: number, chunk: number, paragraphs = true) {
  painted.length = 0;
  let text = "";
  const { rerender } = render(<Probe text={text} />);
  let elapsed = 0;
  let deltas = 0;
  while (text.length < total) {
    let piece = "word ".repeat(Math.ceil(chunk / 5)).slice(0, chunk);
    if (paragraphs && text.length % 400 < chunk) piece = `${piece}\n\n`;
    text += piece;
    deltas += 1;
    act(() => rerender(<Probe text={text} />));
    advance(50);
    elapsed += 50;
  }
  const perSecond = painted.length / (elapsed / 1_000);
  // Renders that handed Markdown a different text: the ones that parse.
  const changes = painted.filter((shown, index) => index > 0 && shown !== painted[index - 1]);
  const changesPerSecond = changes.length / (elapsed / 1_000);
  const deltasPerSecond = deltas / (elapsed / 1_000);
  advance(1_000);
  return { text, perSecond, deltasPerSecond, changesPerSecond };
}

describe("useSmoothText", () => {
  it("paints a streamed reply at most 30 times a second, whatever the display's rate", () => {
    const { text, perSecond, deltasPerSecond, changesPerSecond } = stream(2_000, 100);
    // On a 120 Hz display too, Markdown gets a new text at most 30 times a
    // second; a delta between two steps renders without changing it.
    expect(changesPerSecond).toBeLessThanOrEqual(30);
    expect(perSecond - deltasPerSecond).toBeLessThanOrEqual(30);
    expect(painted.at(-1)).toBe(text);
  });

  it("still reveals a burst gradually rather than all at once", () => {
    painted.length = 0;
    const { rerender } = render(<Probe text="" />);
    act(() => rerender(<Probe text={"word ".repeat(40)} />));
    advance(40);
    const partial = painted.at(-1) ?? "";
    expect(partial.length).toBeGreaterThan(0);
    expect(partial.length).toBeLessThan(200);
    advance(1_000);
    expect(painted.at(-1)).toBe("word ".repeat(40));
  });

  it("shows what a running reply already says on mount, and paces only what follows", () => {
    // Opening a running thread, or scrolling its row back, is not a new reply.
    painted.length = 0;
    const before = "word ".repeat(200);
    const { rerender } = render(<Probe text={before} />);
    expect(painted[0]).toBe(before);
    act(() => rerender(<Probe text={`${before}${"more ".repeat(40)}`} />));
    expect(painted.at(-1)).toBe(before);
    advance(40);
    const partial = painted.at(-1) ?? "";
    expect(partial.length).toBeGreaterThan(before.length);
    expect(partial.length).toBeLessThan(before.length + 200);
  });

  it("snaps to the whole text when its open block is big, so each delta paints once", () => {
    const { text, perSecond, deltasPerSecond } = stream(12_000, 400, false);
    // Past ~2 KB the open block is shown as it arrives: about one paint per
    // delta, the few before it reached 2 KB aside.
    expect(perSecond).toBeLessThanOrEqual(deltasPerSecond * 1.5);
    expect(painted.at(-1)).toBe(text);
  });

  it("shows everything at once with reduced motion or when not streaming", () => {
    reducedMotion = true;
    painted.length = 0;
    const { rerender } = render(<Probe text="abc" />);
    expect(painted.at(-1)).toBe("abc");
    reducedMotion = false;
    act(() => rerender(<Probe text="abcdef" streaming={false} />));
    expect(painted.at(-1)).toBe("abcdef");
  });
});
