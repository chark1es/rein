import { afterEach, describe, expect, it, vi } from "vitest";

import { markColdStart, markFrame, markResume, resetConnectTimingForTests } from "./connectTiming";

afterEach(() => {
  resetConnectTimingForTests();
  vi.restoreAllMocks();
});

describe("connect timing marks (ADR-113)", () => {
  it("measures a cold start to the first frame once, then each resume to the next frame", () => {
    const debug = vi.spyOn(console, "debug").mockImplementation(() => undefined);
    markColdStart();
    // A later attempt in the same page load is not a cold start.
    markColdStart();
    expect(markFrame()).toEqual(expect.any(Number));
    expect(markFrame()).toBeNull();

    markResume();
    expect(markFrame()).toEqual(expect.any(Number));
    expect(markFrame()).toBeNull();

    // Dev builds (and tests) log one line per measurement, nothing else.
    expect(debug.mock.calls.map(([line]) => String(line).replace(/\d+ ms$/, "N ms"))).toEqual([
      "[rein] cold start → first frame: N ms",
      "[rein] resume → live again: N ms",
    ]);
  });

  it("measures nothing for a frame without a start", () => {
    expect(markFrame()).toBeNull();
  });
});
