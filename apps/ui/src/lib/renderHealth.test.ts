// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  noteRenderCrash,
  renderCrashCount,
  resetRenderHealthForTests,
  waitForQuietRender,
} from "./renderHealth";

beforeEach(() => vi.useFakeTimers());
afterEach(() => {
  vi.useRealTimers();
  resetRenderHealthForTests();
});

describe("waitForQuietRender", () => {
  it("resolves once the window passes without a caught render error", async () => {
    const settled = vi.fn();
    void waitForQuietRender(5_000).then(settled);
    await vi.advanceTimersByTimeAsync(4_999);
    expect(settled).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(settled).toHaveBeenCalledTimes(1);
  });

  it("rejects as soon as a render error is caught in the window", async () => {
    const waiting = waitForQuietRender(5_000);
    await vi.advanceTimersByTimeAsync(2_000);
    noteRenderCrash();
    await expect(waiting).rejects.toThrow();
    expect(renderCrashCount()).toBe(1);
  });

  it("rejects at once when one was already caught", async () => {
    noteRenderCrash();
    await expect(waitForQuietRender(5_000)).rejects.toThrow();
  });
});
