import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const request = vi.hoisted(() => vi.fn());

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request }),
  clientFor: () => ({ request }),
}));

import {
  forgetResolvedImages,
  RETRY_UNAVAILABLE_MS,
  resolveMessageImage,
} from "./messageImages";

function answer(image: unknown) {
  return Promise.resolve({ type: "message_image", image });
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2026-12-09T12:00:00Z"));
  forgetResolvedImages();
  request.mockReset();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("remembered answers for images an agent showed", () => {
  it("keeps a ready image for the session", async () => {
    const blob = { id: "b_1", name: "a.png", mime: "image/png", size: 1, created_at: "" };
    request.mockReturnValue(answer({ state: "ready", blob }));
    await resolveMessageImage("thread_1", "/tmp/a.png");
    vi.advanceTimersByTime(RETRY_UNAVAILABLE_MS * 10);
    await resolveMessageImage("thread_1", "/tmp/a.png");
    expect(request).toHaveBeenCalledTimes(1);
  });

  it("asks again for a missing, oversized or non-image file once its answer is stale", async () => {
    for (const reason of ["missing", "too_large", "not_an_image"] as const) {
      forgetResolvedImages();
      request.mockReset();
      request.mockReturnValue(answer({ state: "unavailable", reason, name: "a.png" }));
      const first = await resolveMessageImage("thread_1", "/tmp/a.png");
      expect(first).toEqual({ state: "unavailable", reason, name: "a.png" });
      // A remount right away is answered from memory.
      await resolveMessageImage("thread_1", "/tmp/a.png");
      expect(request).toHaveBeenCalledTimes(1);
      // The agent writes the file; the next look after the window asks again.
      vi.advanceTimersByTime(RETRY_UNAVAILABLE_MS + 1);
      const blob = { id: "b_2", name: "a.png", mime: "image/png", size: 1, created_at: "" };
      request.mockReturnValue(answer({ state: "ready", blob }));
      const again = await resolveMessageImage("thread_1", "/tmp/a.png");
      expect(request).toHaveBeenCalledTimes(2);
      expect(again).toEqual({ state: "ready", blob });
    }
  });
});
