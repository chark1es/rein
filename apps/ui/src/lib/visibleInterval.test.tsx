// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { useNow } from "@/hooks/use-now";
import { visibleInterval } from "./visibleInterval";

let visibility: DocumentVisibilityState = "visible";

function setVisibility(next: DocumentVisibilityState): void {
  visibility = next;
  document.dispatchEvent(new Event("visibilitychange"));
}

beforeEach(() => {
  vi.useFakeTimers();
  visibility = "visible";
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    get: () => visibility,
  });
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("visibleInterval", () => {
  it("runs nothing while the page is hidden and catches up once when shown", () => {
    const tick = vi.fn();
    const stop = visibleInterval(tick, 1_000);
    vi.advanceTimersByTime(3_000);
    expect(tick).toHaveBeenCalledTimes(3);

    setVisibility("hidden");
    vi.advanceTimersByTime(60_000);
    expect(tick).toHaveBeenCalledTimes(3);
    expect(vi.getTimerCount()).toBe(0);

    setVisibility("visible");
    expect(tick).toHaveBeenCalledTimes(4);
    vi.advanceTimersByTime(1_000);
    expect(tick).toHaveBeenCalledTimes(5);

    stop();
    setVisibility("hidden");
    setVisibility("visible");
    vi.advanceTimersByTime(5_000);
    expect(tick).toHaveBeenCalledTimes(5);
  });
});

describe("useNow", () => {
  function Clock({ every }: { every: number | null }) {
    return <output>{useNow(every)}</output>;
  }

  it("keeps no timer when told there is nothing to count", () => {
    render(<Clock every={null} />);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("shows the real time the moment a stopped clock starts", () => {
    vi.setSystemTime(1_000_000);
    const view = render(<Clock every={null} />);
    vi.setSystemTime(1_500_000);
    view.rerender(<Clock every={1_000} />);
    expect(Number(document.querySelector("output")?.textContent)).toBe(1_500_000);
    act(() => vi.advanceTimersByTime(1_000));
    expect(Number(document.querySelector("output")?.textContent)).toBe(1_501_000);
  });
});
