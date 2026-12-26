import { describe, expect, it, vi } from "vitest";

import type { UsageReport, UsageTotals } from "@/gen";

vi.mock("@/lib/store/appStore", () => ({}));
vi.mock("@/lib/client/frames", () => ({}));

const { combineYears, computerYear, daysInYear, defaultYear, monthSpan, yearRange } = await import(
  "./recapData"
);

const LATER = Date.UTC(2027, 5, 1);

function totals(tokens: number, turns: number): UsageTotals {
  return {
    input_tokens: tokens,
    output_tokens: 0,
    cached_input_tokens: 0,
    cached_creation_tokens: 0,
    cost_micros: tokens * 10,
    ttft_ms: 0,
    tps: 0,
    wall_ms: turns * 1_000,
    generation_ms: 0,
    active_ms: turns * 1_000,
    idle_ms: 0,
    runtime_ms: 0,
    turns,
  };
}

/** A report with one turn per 10 tokens on each day given. */
function report(
  days: Record<string, number>,
  groups: Record<string, number>,
  merged?: Record<string, string>,
): UsageReport {
  const tokens = Object.values(days).reduce((sum, value) => sum + value, 0);
  return {
    scope: "global",
    scope_id: null,
    range: { since: null, until: null },
    group_by: "harness",
    bucket: "day",
    series_group_by: null,
    totals: totals(tokens, tokens / 10),
    buckets: Object.entries(days).map(([day, value]) => ({
      start: `${day}T00:00:00Z`,
      end: `${day}T23:59:59Z`,
      totals: totals(value, value / 10),
    })),
    series: [],
    groups: Object.entries(groups).map(([key, value]) => ({ key, totals: totals(value, 1) })),
    ...(merged ? { merged } : {}),
  };
}

function computer(
  days: Record<string, number>,
  models: Record<string, number> = {},
  options: { hidden?: string[]; merged?: Record<string, string> } = {},
) {
  const tokens = Object.values(days).reduce((sum, value) => sum + value, 0);
  return computerYear(
    2026,
    report(days, { codex: tokens }),
    report(days, models, options.merged),
    options.hidden ?? [],
  );
}

describe("the year's edges", () => {
  it("are UTC, half open, and know leap years", () => {
    expect(yearRange(2026)).toEqual({
      since: "2026-01-01T00:00:00.000Z",
      until: "2027-01-01T00:00:00.000Z",
    });
    expect(daysInYear(2026)).toBe(365);
    expect(daysInYear(2028)).toBe(366);
    expect(monthSpan(2028, 1)).toEqual({ from: 31, to: 59 });
    expect(monthSpan(2026, 11)).toEqual({ from: 334, to: 364 });
  });

  it("open on the year that just ended during January", () => {
    expect(defaultYear(Date.UTC(2027, 0, 31, 23))).toBe(2026);
    expect(defaultYear(Date.UTC(2027, 1, 1))).toBe(2027);
  });

  it("leave out a bucket the report's axis runs past the year", () => {
    const read = computer({ "2026-12-31": 10, "2027-01-01": 0 });
    expect(read.days).toHaveLength(365);
    expect(read.days[364]).toEqual({ tokens: 10, turns: 1 });
  });
});

describe("combineYears", () => {
  it("adds up every computer, day by day", () => {
    const review = combineYears(
      [computer({ "2026-03-01": 100, "2026-03-02": 50 }), computer({ "2026-03-02": 200 })],
      2026,
      LATER,
    );
    expect(review.tokens).toBe(350);
    expect(review.turns).toBe(35);
    expect(review.costMicros).toBe(3_500);
    expect(review.activeMs).toBe(35_000);
    expect(review.activeDays).toBe(2);
    expect(review.busiestMonth).toBe(2);
    expect(review.busiestDay).toBe(60);
    expect(review.months[2]).toEqual({ tokens: 350, turns: 35, activeDays: 2 });
    expect(review.harnesses).toEqual([{ key: "codex", tokens: 350 }]);
    expect(review.soFar).toBe(false);
    expect(review.lastDay).toBe(364);
  });

  it("finds a streak that only the computers together make", () => {
    const review = combineYears(
      [
        computer({ "2026-01-30": 10, "2026-02-01": 10, "2026-06-01": 10 }),
        computer({ "2026-01-31": 10, "2026-06-02": 10 }),
      ],
      2026,
      LATER,
    );
    expect(review.streak).toEqual({ from: 29, to: 31 });
  });

  it("has no streak when no two days were in a row, and nothing at all when empty", () => {
    expect(
      combineYears([computer({ "2026-01-01": 10, "2026-01-03": 10 })], 2026, LATER).streak,
    ).toBeNull();
    const empty = combineYears([], 2026, LATER);
    expect(empty).toMatchObject({
      turns: 0,
      streak: null,
      busiestDay: null,
      busiestMonth: null,
      harnesses: [],
      models: [],
    });
  });

  it("ends the line today while the year runs, or on a later day another clock used", () => {
    const now = Date.UTC(2026, 0, 10, 12);
    const review = combineYears([computer({ "2026-01-02": 10 })], 2026, now);
    expect(review).toMatchObject({ soFar: true, lastDay: 9 });
    expect(combineYears([computer({ "2026-01-11": 10 })], 2026, now).lastDay).toBe(10);
  });

  it("ranks models without unknown ones or any hidden on one of the computers", () => {
    const day = { "2026-03-01": 100 };
    const review = combineYears(
      [
        computer(day, { "model-a": 40, secret: 90, unknown: 500 }),
        computer(day, { "model-a": 60, "model-b": 70, secret: 5 }, { hidden: [" secret "] }),
      ],
      2026,
      LATER,
    );
    expect(review.models).toEqual([
      { key: "model-a", tokens: 100 },
      { key: "model-b", tokens: 70 },
    ]);
  });

  it("hides a merged row only when every model in it is hidden", () => {
    const day = { "2026-03-01": 100 };
    const merged = { "route/a": "Mine", a: "Mine" };
    const models = { Mine: 100 };
    const ranked = (hidden: string[]) =>
      combineYears([computer(day, models, { merged, hidden })], 2026, LATER).models;
    expect(ranked(["a"])).toHaveLength(1);
    expect(ranked(["a", "route/a"])).toEqual([]);
  });
});
