// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const thread = vi.hoisted(() => ({ preload: vi.fn(async () => {}) }));
vi.mock("@/components/shell/AppShell", () => ({ AppShell: () => null }));
vi.mock("@/components/shell/lazyPanes", () => ({ preloadPanes: { thread: thread.preload } }));

import { noteRenderCrash, resetRenderHealthForTests } from "@/lib/renderHealth";

import { phoneOtaReady } from "./App";

beforeEach(() => vi.useFakeTimers());
afterEach(() => {
  vi.useRealTimers();
  resetRenderHealthForTests();
});

describe("phoneOtaReady", () => {
  it("waits for the thread chunk and then a few quiet seconds", async () => {
    const ready = vi.fn();
    void phoneOtaReady().then(ready);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(thread.preload).toHaveBeenCalled();
    expect(ready).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(ready).toHaveBeenCalledTimes(1);
  });

  it("keeps a bundle on probation when something fails to draw after first paint", async () => {
    const waiting = phoneOtaReady();
    await vi.advanceTimersByTimeAsync(1_000);
    // Data arrives and a region throws: the bundle must not be marked healthy.
    noteRenderCrash();
    await expect(waiting).rejects.toThrow();
  });
});
