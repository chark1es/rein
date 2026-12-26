/**
 * The numbers behind the year in review.
 *
 * Every computer keeps its own ledger, and a daemon's "global" report covers
 * only that ledger. So each connected computer is read by itself (see
 * `recapReads.ts`) and the answers are added up here. Nothing is estimated:
 * a computer that was not read adds nothing, and the page names it.
 *
 * Days and years are UTC, because the daemon's day buckets are: the year's
 * totals and its days then hold exactly the same turns, on every computer,
 * whatever time zone each one is in.
 */

import type { UsageRange, UsageReport, UsageTotals } from "@/gen";
import { trimModelId } from "@/lib/model-id";

import { isRowHidden, mergedRows } from "../usageStore";

export const DAY_MS = 24 * 60 * 60 * 1000;

export type DayUse = { tokens: number; turns: number };

/** What one computer's ledger holds for one year. */
export type ComputerYear = {
  turns: number;
  tokens: number;
  costMicros: number;
  activeMs: number;
  /** One entry per day of the year, 1 January first. */
  days: DayUse[];
  /** Tokens by harness slug. */
  harnesses: Array<{ key: string; tokens: number }>;
  /** Tokens by model row, merged as that computer merges them. */
  models: Array<{ key: string; tokens: number }>;
  /** The models each merged row holds. */
  merged: ReadonlyMap<string, readonly string[]>;
  /** Models hidden from Usage on that computer. */
  hidden: readonly string[];
};

export type RankedShare = { key: string; tokens: number };

/** A run of days, both ends included, as indexes into the year. */
export type DaySpan = { from: number; to: number };

export type YearReview = {
  year: number;
  turns: number;
  tokens: number;
  costMicros: number;
  activeMs: number;
  days: DayUse[];
  /** The last day that has begun; the rest of the year is still to come. */
  lastDay: number;
  /** The year is not over yet. */
  soFar: boolean;
  /** Days with at least one turn. */
  activeDays: number;
  /** The longest run of days with a turn each, or null when no two were in a row. */
  streak: DaySpan | null;
  /** The day that used the most tokens. */
  busiestDay: number | null;
  /** The month (0–11) that used the most tokens. */
  busiestMonth: number | null;
  /** Twelve months, January first. */
  months: Array<DayUse & { activeDays: number }>;
  /** Largest first. */
  harnesses: RankedShare[];
  /** Largest first, without models hidden from Usage on any computer read. */
  models: RankedShare[];
};

/** The year as the daemon's half-open range. */
export function yearRange(year: number): { since: string; until: string } & UsageRange {
  return {
    since: new Date(Date.UTC(year, 0, 1)).toISOString(),
    until: new Date(Date.UTC(year + 1, 0, 1)).toISOString(),
  };
}

export function daysInYear(year: number): number {
  return Math.round((Date.UTC(year + 1, 0, 1) - Date.UTC(year, 0, 1)) / DAY_MS);
}

export function daysInMonth(year: number, month: number): number {
  return new Date(Date.UTC(year, month + 1, 0)).getUTCDate();
}

/** The days of `month` (0–11), as indexes into the year. */
export function monthSpan(year: number, month: number): DaySpan {
  const from = Math.round((Date.UTC(year, month, 1) - Date.UTC(year, 0, 1)) / DAY_MS);
  return { from, to: from + daysInMonth(year, month) - 1 };
}

/** The moment day `index` of the year begins. */
export function dayStart(year: number, index: number): number {
  return Date.UTC(year, 0, 1) + index * DAY_MS;
}

/**
 * The year to open on. In January that is the year that just ended, which is
 * the one there is something to look back on.
 */
export function defaultYear(now: number): number {
  const date = new Date(now);
  return date.getUTCMonth() === 0 ? date.getUTCFullYear() - 1 : date.getUTCFullYear();
}

/** Input (cached input included) plus output, as the Usage page counts tokens. */
function tokensOf(totals: UsageTotals): number {
  return totals.input_tokens + totals.output_tokens;
}

/** One computer's year, from its report by harness (with days) and by model. */
export function computerYear(
  year: number,
  byHarness: UsageReport,
  byModel: UsageReport,
  hidden: readonly string[],
): ComputerYear {
  const days: DayUse[] = Array.from({ length: daysInYear(year) }, () => ({ tokens: 0, turns: 0 }));
  for (const point of byHarness.buckets) {
    const index = Math.floor((Date.parse(point.start) - Date.UTC(year, 0, 1)) / DAY_MS);
    const day = days[index];
    // The report's axis can run one day past the range; that day is not this year's.
    if (!day) continue;
    day.tokens += tokensOf(point.totals);
    day.turns += point.totals.turns;
  }
  const rows = (report: UsageReport) =>
    report.groups.map((group) => ({ key: group.key, tokens: tokensOf(group.totals) }));
  return {
    turns: byHarness.totals.turns,
    tokens: tokensOf(byHarness.totals),
    costMicros: byHarness.totals.cost_micros,
    activeMs: byHarness.totals.active_ms,
    days,
    harnesses: rows(byHarness),
    models: rows(byModel),
    merged: mergedRows(byModel.merged),
    hidden,
  };
}

function rank(rows: Iterable<{ key: string; tokens: number }>): RankedShare[] {
  const sums = new Map<string, number>();
  for (const row of rows) sums.set(row.key, (sums.get(row.key) ?? 0) + row.tokens);
  return [...sums]
    .map(([key, tokens]) => ({ key, tokens }))
    .filter((row) => row.tokens > 0)
    .sort((a, b) => b.tokens - a.tokens || a.key.localeCompare(b.key));
}

function longestStreak(days: readonly DayUse[]): DaySpan | null {
  let best: DaySpan | null = null;
  let from = -1;
  days.forEach((day, index) => {
    if (day.turns === 0) {
      from = -1;
      return;
    }
    if (from < 0) from = index;
    if (index > from && (best === null || index - from > best.to - best.from)) {
      best = { from, to: index };
    }
  });
  return best;
}

/** The index of the largest value above zero; the first one on a tie. */
function largest(values: readonly number[]): number | null {
  let best: number | null = null;
  values.forEach((value, index) => {
    if (value > 0 && (best === null || value > (values[best] ?? 0))) best = index;
  });
  return best;
}

/** Adds up what was read for `year`. */
export function combineYears(
  reads: readonly ComputerYear[],
  year: number,
  now: number,
): YearReview {
  const days: DayUse[] = Array.from({ length: daysInYear(year) }, (_, index) => ({
    tokens: reads.reduce((sum, read) => sum + (read.days[index]?.tokens ?? 0), 0),
    turns: reads.reduce((sum, read) => sum + (read.days[index]?.turns ?? 0), 0),
  }));
  const months = Array.from({ length: 12 }, (_, month) => {
    const { from, to } = monthSpan(year, month);
    const inMonth = days.slice(from, to + 1);
    return {
      tokens: inMonth.reduce((sum, day) => sum + day.tokens, 0),
      turns: inMonth.reduce((sum, day) => sum + day.turns, 0),
      activeDays: inMonth.filter((day) => day.turns > 0).length,
    };
  });
  // A computer whose clock runs ahead can have a turn on a day that has not
  // begun here; the line then reaches that day rather than dropping it.
  const today = Math.floor((now - Date.UTC(year, 0, 1)) / DAY_MS);
  const lastUsed = days.reduce((last, day, index) => (day.turns > 0 ? index : last), -1);
  const lastDay = Math.min(days.length - 1, Math.max(today, lastUsed));

  // A model hidden on one computer is kept out of the ranking for all of
  // them: the ranking can end up in a picture, and hidden means not shown.
  const hidden = new Set(reads.flatMap((read) => read.hidden.map((model) => trimModelId(model))));
  const members = new Map<string, Set<string>>();
  for (const read of reads) {
    for (const [row, models] of read.merged) {
      const known = members.get(row) ?? new Set<string>();
      for (const model of models) known.add(model);
      members.set(row, known);
    }
  }
  const models = rank(reads.flatMap((read) => read.models)).filter((row) => {
    const held = members.get(row.key);
    // "unknown" stands for turns with no model at all.
    return row.key !== "unknown" && !isRowHidden(row.key, held ? [...held] : undefined, hidden);
  });

  const sum = (pick: (read: ComputerYear) => number) =>
    reads.reduce((total, read) => total + pick(read), 0);
  return {
    year,
    turns: sum((read) => read.turns),
    tokens: sum((read) => read.tokens),
    costMicros: sum((read) => read.costMicros),
    activeMs: sum((read) => read.activeMs),
    days,
    lastDay,
    soFar: today < days.length - 1,
    activeDays: days.filter((day) => day.turns > 0).length,
    streak: longestStreak(days),
    busiestDay: largest(days.map((day) => day.tokens)),
    busiestMonth: largest(months.map((month) => month.tokens)),
    months,
    harnesses: rank(reads.flatMap((read) => read.harnesses)),
    models,
  };
}

/** How many days a span covers. */
export function spanLength(span: DaySpan): number {
  return span.to - span.from + 1;
}
