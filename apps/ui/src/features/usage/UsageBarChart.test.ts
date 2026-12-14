import { describe, expect, it } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

import { nearestIndex, niceScale, stackTotals } from "./UsageBarChart";

await ensureNamespaces(["usage"]);

describe("usage bar chart", () => {
  it("selects the bar under the pointer and clamps at the edges", () => {
    expect(nearestIndex(0, 3)).toBe(0);
    expect(nearestIndex(0.24, 3)).toBe(0);
    expect(nearestIndex(0.34, 3)).toBe(1);
    expect(nearestIndex(1.5, 3)).toBe(2);
    expect(nearestIndex(0.7, 1)).toBe(0);
  });

  it("ends the axis on a round step with about four gridlines", () => {
    expect(niceScale(0)).toEqual({ max: 0, ticks: [0] });
    expect(niceScale(31_000)).toEqual({ max: 40_000, ticks: [0, 10_000, 20_000, 30_000, 40_000] });
    expect(niceScale(9)).toEqual({ max: 10, ticks: [0, 5, 10] });
  });

  it("scales each stack by visible values and treats absent buckets as empty", () => {
    expect(stackTotals([{ values: [5, 10] }, { values: [0, 9, 4] }], 3)).toEqual([5, 19, 4]);
    expect(stackTotals([], 2)).toEqual([0, 0]);
  });
});
