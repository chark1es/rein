import { formatDateTime, formatNumber } from "@/lib/i18n";

import { dayStart } from "./recapData";

/** A month's name. Days are UTC here (see `recapData.ts`), so its name is too. */
export function monthName(year: number, month: number, style: "long" | "short"): string {
  return formatDateTime(Date.UTC(year, month, 1), { month: style, timeZone: "UTC" });
}

/** A day of the year without its year: "14 October". */
export function dayName(year: number, index: number): string {
  return formatDateTime(dayStart(year, index), {
    month: "long",
    day: "numeric",
    timeZone: "UTC",
  });
}

/** A share of the year. Something that was used never reads as 0%. */
export function percentText(part: number, whole: number): string {
  if (whole <= 0 || part <= 0) return formatNumber(0, { style: "percent" });
  return formatNumber(Math.max(0.01, part / whole), {
    style: "percent",
    maximumFractionDigits: 0,
  });
}
