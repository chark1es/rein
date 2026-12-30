/**
 * Ages, durations and countdowns in the language the UI shows.
 */
import {
  activeLocale,
  type ClockUnit,
  formatList,
  formatNumber,
  type Locale,
  relativeFormat,
} from "./index";

const RELATIVE_STEPS: Array<[Intl.RelativeTimeFormatUnit, number]> = [
  ["second", 60],
  ["minute", 60],
  ["hour", 24],
  ["day", 7],
  ["week", 4.34524],
  ["month", 12],
  ["year", Number.POSITIVE_INFINITY],
];

/** "3 minutes ago" / "in 2 hours", in the active language. */
export function formatRelativeTime(
  value: Date | number | string,
  now: number = Date.now(),
  options: Intl.RelativeTimeFormatOptions = { numeric: "auto" },
): string {
  const time = value instanceof Date ? value.getTime() : new Date(value).getTime();
  if (Number.isNaN(time)) return "";
  let delta = (time - now) / 1000;
  const format = relativeFormat(activeLocale(), options);
  for (const [unit, size] of RELATIVE_STEPS) {
    if (Math.abs(delta) < size) return format.format(Math.round(delta), unit);
    delta /= size;
  }
  return format.format(Math.round(delta), "year");
}

/**
 * A length of time as hours, minutes and seconds in the active language
 * ("2 hr 30 min" / "2小时30分钟"). The largest two non-zero units are shown.
 */
export function formatDuration(ms: number): string {
  const total = Number.isFinite(ms) && ms > 0 ? Math.round(ms / 1000) : 0;
  const parts: Array<[number, "hour" | "minute" | "second"]> = [
    [Math.floor(total / 3600), "hour"],
    [Math.floor((total % 3600) / 60), "minute"],
    [total % 60, "second"],
  ];
  const shown = parts.filter(([amount]) => amount > 0).slice(0, 2);
  const picked = shown.length ? shown : [[0, "second"] as const];
  // Intl's short units put a space before each Japanese unit and none after
  // it ("6 時間30 分"); Japanese takes its unit words from CLOCK_UNITS instead.
  if (activeLocale() === "ja") {
    return picked.map(([amount, unit]) => formatClockUnit(amount, unit)).join("");
  }
  const units = picked.map(([amount, unit]) =>
    formatNumber(amount, { style: "unit", unit, unitDisplay: "short" }),
  );
  return new Intl.ListFormat(activeLocale(), { style: "narrow", type: "unit" }).format(units);
}

/**
 * How Chinese and Japanese write a clock figure's units: the unit word sits
 * right after the number, with no space on either side ("2分05秒",
 * "1時間30分"). Intl's narrow units fall back to Latin letters in Japanese
 * ("2m05s") and its short units add a space before each unit ("2 分05 秒"),
 * so these languages take their units from here. Every other language uses
 * Intl's narrow units ("2m 05s", "2min 05s"). A setting in code, not in the
 * catalogue, so a translated value can never change how the code reads it.
 */
const CLOCK_UNITS: Partial<Record<Locale, Record<ClockUnit, string>>> = {
  "zh-CN": { millisecond: "毫秒", second: "秒", minute: "分", hour: "小时", day: "天" },
  ja: { millisecond: "ミリ秒", second: "秒", minute: "分", hour: "時間", day: "日" },
};

/**
 * One amount of a clock unit in the active language: "450ms", "1.7s" in
 * English, "450毫秒" in Chinese, "1.7秒" in Japanese.
 */
export function formatClockUnit(
  value: number,
  unit: ClockUnit,
  options: Intl.NumberFormatOptions = {},
): string {
  const words = CLOCK_UNITS[activeLocale()];
  if (words) return `${formatNumber(value, options)}${words[unit]}`;
  return formatNumber(value, { ...options, style: "unit", unit, unitDisplay: "narrow" });
}

/**
 * A length of time for a ticking figure or a table cell, as at most two units
 * with the second padded so the width holds: "9s", "2m 05s", "1h 30m" in
 * English, "2分05秒" and "1小时30分" in Chinese, "1時間30分" in Japanese.
 */
export function formatClock(seconds: number): string {
  const total = Number.isFinite(seconds) && seconds > 0 ? Math.round(seconds) : 0;
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const rest = total % 60;
  const pad = { minimumIntegerDigits: 2 };
  const pair = (major: string, minor: string) =>
    CLOCK_UNITS[activeLocale()] ? `${major}${minor}` : formatList([major, minor], "unit", "narrow");
  if (hours > 0) {
    return pair(formatClockUnit(hours, "hour"), formatClockUnit(minutes, "minute", pad));
  }
  if (minutes > 0) {
    return pair(formatClockUnit(minutes, "minute"), formatClockUnit(rest, "second", pad));
  }
  return formatClockUnit(rest, "second");
}

/**
 * How long until a far-off moment, coarse enough for a clock that ticks every
 * half minute: whole minutes under an hour ("14m"), hours and minutes under a
 * day ("2h 14m"), then days and hours ("4d 6h", "4天6小时", "4日6時間").
 */
export function formatCountdown(seconds: number): string {
  const total = Number.isFinite(seconds) && seconds > 0 ? Math.ceil(seconds) : 0;
  if (total < 3600) return formatClockUnit(Math.max(1, Math.ceil(total / 60)), "minute");
  if (total < 86_400) return formatClock(total);
  const days = Math.floor(total / 86_400);
  const hours = Math.floor((total % 86_400) / 3600);
  const major = formatClockUnit(days, "day");
  if (hours === 0) return major;
  const minor = formatClockUnit(hours, "hour");
  return CLOCK_UNITS[activeLocale()]
    ? `${major}${minor}`
    : formatList([major, minor], "unit", "narrow");
}
