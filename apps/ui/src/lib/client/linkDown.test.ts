// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { LINK_GRACE_MS, linkDownAt, onPageShown } from "./linkDown";

describe("when a link counts as lost (ADR-297)", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(1_000_000);
  });
  afterEach(() => vi.useRealTimers());

  it("is never while it is up, and at once when the client gave up", () => {
    expect(linkDownAt({ status: "online" })).toBeNull();
    expect(linkDownAt({ status: "offline", downSince: Date.now() })).toBe(0);
    expect(linkDownAt(undefined)).toBe(0);
  });

  it("counts from when the link went down while the client reconnects", () => {
    const downSince = Date.now() - 1_000;
    expect(linkDownAt({ status: "degraded", downSince })).toBe(downSince + LINK_GRACE_MS);
    expect(linkDownAt({ status: "connecting", downSince })).toBe(downSince + LINK_GRACE_MS);
    expect(linkDownAt({ status: "degraded", downSince }, 10_000)).toBe(downSince + 10_000);
  });

  it("never calls a first connect lost before it has failed", () => {
    expect(linkDownAt({ status: "connecting", downSince: null })).toBe(Number.POSITIVE_INFINITY);
  });

  it("starts the wait over when the page is shown again", () => {
    const shown = vi.fn();
    const stop = onPageShown(shown);
    const downSince = Date.now();
    vi.setSystemTime(downSince + 60_000);
    document.dispatchEvent(new Event("visibilitychange"));
    expect(shown).toHaveBeenCalledTimes(1);
    expect(linkDownAt({ status: "degraded", downSince })).toBe(Date.now() + LINK_GRACE_MS);
    stop();
  });
});
