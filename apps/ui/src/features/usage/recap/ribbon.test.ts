import { describe, expect, it, vi } from "vitest";

vi.mock("@/lib/store/appStore", () => ({}));
vi.mock("@/lib/client/frames", () => ({}));

const { centrePath, halfThickness, RIBBON, ribbonPath } = await import("./ribbon");
const { daysInYear, monthSpan } = await import("./recapData");

function year(value: number, used: Record<number, number> = {}) {
  return {
    year: value,
    days: Array.from({ length: daysInYear(value) }, (_, index) => ({
      tokens: used[index] ?? 0,
      turns: used[index] ? 1 : 0,
    })),
  };
}

const count = (path: string, command: string) => path.split(command).length - 1;

describe("halfThickness", () => {
  it("grows with use and keeps a quiet day and a barely used one apart", () => {
    const quiet = halfThickness(0, 100);
    const little = halfThickness(1, 100);
    expect(quiet).toBeLessThan(little);
    expect(little).toBeLessThan(halfThickness(50, 100));
    // The thickest strap still fits in half a row, so months never touch.
    expect(halfThickness(100, 100)).toBeLessThan(RIBBON.row / 2);
    expect(halfThickness(5, 0)).toBe(quiet);
  });
});

describe("ribbonPath", () => {
  it("draws every day on both edges and turns between the twelve months", () => {
    for (const value of [2026, 2028]) {
      const path = ribbonPath(year(value), { from: 0, to: daysInYear(value) - 1 });
      expect(count(path, "Q")).toBe(2 * daysInYear(value));
      expect(count(path, "A")).toBe(2 * 11);
      expect(path).toMatch(/^M.*Z$/);
      expect(path).not.toContain("NaN");
    }
  });

  it("draws only the days asked for, turning when they cross into a new month", () => {
    const january = ribbonPath(year(2026), monthSpan(2026, 0));
    expect(count(january, "Q")).toBe(2 * 31);
    expect(count(january, "A")).toBe(0);
    expect(count(ribbonPath(year(2026), { from: 29, to: 32 }), "A")).toBe(2);
  });

  it("is empty for a span with no day in it", () => {
    expect(ribbonPath(year(2026), { from: 0, to: -1 })).toBe("");
    expect(centrePath(year(2026), { from: 365, to: 364 })).toBe("");
  });
});
