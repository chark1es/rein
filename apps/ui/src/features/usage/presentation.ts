import type {
  AccountLimit,
  AccountLimitMachine,
  LimitWindow,
  UsageBucketPoint,
  UsageGroupBy,
} from "@/gen";
import { harnessFromKey, harnessLabel } from "@/lib/entities";
import { activeLocale, formatDateTime, formatList, formatNumber, i18n } from "@/lib/i18n";
import { formatClock, formatClockUnit, formatCountdown } from "@/lib/i18n/durations";

const SERIES_COLORS = ["var(--s1)", "var(--s2)", "var(--s3)", "var(--s4)"];

/** Stable colour per key so a harness keeps its hue across scopes. */
export function seriesColor(key: string, index: number): string {
  const harness = key.toLowerCase();
  if (harness.includes("claude")) return "var(--s1)";
  if (harness.includes("codex") || harness.includes("gpt")) return "var(--s2)";
  if (harness.includes("opencode")) return "var(--s3)";
  if (harness.includes("antigravity") || harness.includes("gemini")) return "var(--s4)";
  return SERIES_COLORS[index % SERIES_COLORS.length] ?? "var(--fg-2)";
}

/**
 * How a usage group or series key reads. A harness key is the ledger's slug
 * ("claude-code"), shown by its name; any other key is shown as stored.
 */
export function groupLabel(key: string, groupBy: UsageGroupBy | null | undefined): string {
  if (groupBy !== "harness") return key;
  const harness = harnessFromKey(key);
  return harness ? harnessLabel(harness) : key;
}

/** A length of time for a stat or a table cell: "9s", "2m 05s", "1h 30m". */
export function formatSpan(ms: number): string {
  return formatClock(ms / 1000);
}

/** Milliseconds below a second, seconds with one decimal above it. */
export function firstToken(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return "—";
  // Rounded first, so 999.6 ms reads "1.0s", never "1,000ms".
  const whole = Math.round(ms);
  if (whole < 1000) return formatClockUnit(whole, "millisecond");
  return formatClockUnit(ms / 1000, "second", {
    minimumFractionDigits: 1,
    maximumFractionDigits: 1,
  });
}

/** A share already rounded to a whole percent (0–100), written the language's way. */
export function formatPercent(value: number): string {
  return formatNumber(value / 100, { style: "percent" });
}

/**
 * How full a thread's context is: the tokens it holds, the window when known,
 * and the share of it used (0–100, rounded down, so 100 % means full).
 */
export type ContextFill = {
  used: number;
  window: number | null;
  percent: number | null;
  /**
   * Where the harness compacts by itself, when that is known (ADR-245):
   * Claude Code at its window less 33k tokens. The meter marks it.
   */
  compactAt?: number | null;
};

/** What Claude Code keeps free below its window before it compacts. */
export const CLAUDE_COMPACT_RESERVE = 33_000;

/** The token count a harness compacts at by itself, when known (ADR-245). */
export function compactThreshold(
  harness: string | null | undefined,
  window: number | null,
): number | null {
  if (harness !== "claude_code" || window === null || window <= CLAUDE_COMPACT_RESERVE) {
    return null;
  }
  return window - CLAUDE_COMPACT_RESERVE;
}

export function contextFill(
  used: number | null | undefined,
  window: number | null | undefined,
  harness?: string | null,
): ContextFill | null {
  if (used === null || used === undefined || !Number.isFinite(used) || used <= 0) return null;
  const max = window !== null && window !== undefined && window > 0 ? window : null;
  const percent = max === null ? null : Math.min(100, Math.floor((used / max) * 100));
  const compactAt = compactThreshold(harness, max);
  return compactAt === null
    ? { used, window: max, percent }
    : { used, window: max, percent, compactAt };
}

/** Amber from 80 % of the window, red from 90 %, as T3 Code marks it. */
export function contextTone(percent: number | null): "" | "warn" | "danger" {
  if (percent === null) return "";
  if (percent >= 90) return "danger";
  if (percent >= 80) return "warn";
  return "";
}

/** A rate in tokens per second, or "—" when none was measured. */
export function formatRate(tps: number | null | undefined): string {
  if (tps === null || tps === undefined || !Number.isFinite(tps) || tps <= 0) return "—";
  return formatNumber(Math.round(tps));
}

/**
 * A compact token count split into its number and its unit ("12.4" and "K",
 * "1.2" and "万"), so a stat can set the unit smaller.
 */
export function tokenParts(count: number): { value: string; unit: string | undefined } {
  const parts = new Intl.NumberFormat(activeLocale(), {
    notation: "compact",
    maximumFractionDigits: 1,
  }).formatToParts(count);
  const unitText = parts
    .filter((part) => part.type === "compact")
    .map((part) => part.value)
    .join("");
  const value = parts
    .filter((part) => part.type !== "compact")
    .map((part) => part.value)
    .join("")
    .trim();
  return { value, unit: unitText || undefined };
}

/** A chart axis amount in dollars, narrow enough for the 42 px axis column. */
export function axisMoney(dollars: number): string {
  return formatNumber(dollars, {
    style: "currency",
    currency: "USD",
    currencyDisplay: "narrowSymbol",
    maximumFractionDigits: dollars > 0 && dollars < 10 ? 2 : 0,
  });
}

export function percent(part: number, whole: number): number {
  if (!Number.isFinite(part) || !Number.isFinite(whole) || whole <= 0) return 0;
  return Math.max(0, Math.min(100, Math.round((part / whole) * 100)));
}

export function bucketLabel(point: UsageBucketPoint, bucket: "hour" | "day" | null): string {
  const date = new Date(point.start);
  if (Number.isNaN(date.getTime())) return "—";
  if (bucket === "hour") {
    return formatDateTime(date, { hour: "2-digit", minute: "2-digit", hour12: false });
  }
  return formatDateTime(date, { month: "short", day: "numeric" });
}

/** One stacked bar's total, used only for the chart's scale. */
export function bucketTotal(point: UsageBucketPoint, metric: "tokens" | "cost"): number {
  return metric === "cost"
    ? point.totals.cost_micros / 1_000_000
    : point.totals.input_tokens + point.totals.output_tokens;
}

/**
 * A resume countdown is the one place seconds matter: the user is waiting for
 * it. The number is rendered from the daemon's `resume_at`, never scheduled in
 * the UI.
 */
export function countdownPrecise(iso: string | null, now = Date.now()): string {
  if (!iso) return i18n.t("usage:time.unknown");
  const then = Date.parse(iso);
  if (!Number.isFinite(then)) return i18n.t("usage:time.unknown");
  const delta = then - now;
  if (delta <= 0) return i18n.t("usage:time.now");
  return formatClock(Math.ceil(delta / 1000));
}

/**
 * How much of a window is used, 0–100: the provider's percentage, else the
 * share of a credit metric's allowance. `null` when neither is reported.
 */
export function windowUsedPercent(window: LimitWindow): number | null {
  if (window.used_percent !== null && Number.isFinite(window.used_percent)) {
    return Math.max(0, Math.min(100, window.used_percent));
  }
  if (window.used !== null && window.limit !== null && window.limit > 0) {
    return Math.max(0, Math.min(100, (window.used / window.limit) * 100));
  }
  return null;
}

/**
 * How much of a window is left, as a whole percent. A sliver left never
 * rounds to 0 % and a sliver used never rounds to 100 %, so the figure only
 * says "empty" or "untouched" when it is.
 */
export function windowRemainingPercent(window: LimitWindow): number | null {
  const used = windowUsedPercent(window);
  if (used === null) return null;
  const left = 100 - used;
  if (left <= 0) return 0;
  if (left >= 100) return 100;
  return Math.max(1, Math.min(99, Math.round(left)));
}

/** Window kinds that bound everything an account does over their span. */
const SPAN_KINDS: ReadonlySet<LimitWindow["kind"]> = new Set([
  "session",
  "daily",
  "weekly",
  "monthly",
]);

/** A span for a window that names its kind but not its length. */
const KIND_MINUTES: Partial<Record<LimitWindow["kind"], number>> = {
  session: 300,
  daily: 1440,
  weekly: 10_080,
  monthly: 43_200,
};

/**
 * How long a window runs, in minutes: its own length, else the usual length
 * of its kind (OpenCode Go reports a monthly limit without one).
 */
function spanMinutes(window: LimitWindow): number | null {
  return window.window_minutes ?? KIND_MINUTES[window.kind] ?? null;
}

/**
 * Whether a window limits the whole account, not one model or metric. A
 * scoped window's id names its scope after a colon (`seven_day:fable`).
 */
function isAccountWide(window: LimitWindow): boolean {
  return SPAN_KINDS.has(window.kind) && !window.id.includes(":") && spanMinutes(window) !== null;
}

/**
 * The used-up windows that stop `window` from being used; empty when none do.
 *
 * Once an account-wide limit is reached, nothing it covers can be used until
 * it resets, whatever that window's own meter says: a weekly limit at 0 %
 * leaves the 5-hour window and a model's weekly window nothing to spend. Only
 * a window at least as long counts; a used-up 5-hour window leaves the week's
 * allowance for later. Antigravity's buckets are separate quotas per model
 * family, so none of them stands for another. Every blocker is returned: the
 * window opens only once the last of them resets.
 */
export function blockingWindows(
  window: LimitWindow,
  windows: LimitWindow[],
  provider?: string,
): LimitWindow[] {
  if (provider === "antigravity" || window.kind === "credits") return [];
  const span = spanMinutes(window);
  if (span === null) return [];
  return windows.filter(
    (other) =>
      other.id !== window.id &&
      isAccountWide(other) &&
      (spanMinutes(other) ?? 0) >= span &&
      windowRemainingPercent(other) === 0,
  );
}

/** Amber when a quarter or less is left, red when nothing is. */
export function limitTone(remaining: number | null): "" | "warn" | "danger" {
  if (remaining === null) return "";
  if (remaining <= 0) return "danger";
  if (remaining <= 25) return "warn";
  return "";
}

/** A window's length as a name: "5-hour", "Daily", "Weekly", "3-day", "Monthly". */
export function windowSpanName(minutes: number): string {
  const t = i18n.t.bind(i18n);
  if (minutes === 1440) return t("usage:accountLimits.window.daily");
  if (minutes === 10_080) return t("usage:accountLimits.window.weekly");
  if (minutes >= 40_320 && minutes <= 44_640) return t("usage:accountLimits.window.monthly");
  if (minutes % 1440 === 0) {
    return t("usage:accountLimits.window.days", { count: minutes / 1440 });
  }
  if (minutes % 60 === 0) return t("usage:accountLimits.window.hours", { count: minutes / 60 });
  return t("usage:accountLimits.window.minutes", { count: minutes });
}

/** Words Antigravity's quota buckets use after the family, worded here. */
const ANTIGRAVITY_PARTS: Record<
  string,
  "daily" | "weekly" | "monthly" | "quota" | "reportedQuota"
> = {
  daily: "daily",
  weekly: "weekly",
  monthly: "monthly",
  quota: "quota",
  "reported quota": "reportedQuota",
};

/**
 * An Antigravity window: the model family first, then the span ("Gemini ·
 * 5-hour", "Claude & GPT · Weekly"). The family keeps the provider's name;
 * the "(shared)" the daemon adds to the Claude and GPT bucket is dropped,
 * since one meter for both already says so.
 */
function antigravityWindowName(window: LimitWindow, label: string): string {
  const t = i18n.t.bind(i18n);
  const family = (raw: string) => raw.replace(/\s*\(shared\)\s*$/i, "").trim();
  const known = window.kind === "session" || window.kind === "weekly" || window.kind === "daily";
  if (known && window.window_minutes) {
    return t("usage:accountLimits.window.family", {
      family: family(label),
      window: windowSpanName(window.window_minutes),
    });
  }
  const split = label.lastIndexOf(" · ");
  if (split < 0) return family(label);
  const part = label.slice(split + 3).trim();
  const key = ANTIGRAVITY_PARTS[part.toLowerCase()];
  return t("usage:accountLimits.window.family", {
    family: family(label.slice(0, split)),
    window: key ? t(`usage:accountLimits.window.${key}`) : part,
  });
}

/**
 * What a window is called. Known ids and lengths are worded here; anything
 * else keeps the provider's own label (a model, a plugin metric). `provider`
 * picks a provider's own naming, Antigravity's family-first one.
 */
export function windowName(window: LimitWindow, provider?: string): string {
  const t = i18n.t.bind(i18n);
  const { id, label } = window;
  if (provider === "antigravity" && label) return antigravityWindowName(window, label);
  if (id === "five_hour") return windowSpanName(300);
  if (id === "seven_day") return windowSpanName(10_080);
  if (id.startsWith("seven_day:")) {
    return t("usage:accountLimits.window.scoped", {
      window: windowSpanName(10_080),
      scope: label ?? id.slice("seven_day:".length),
    });
  }
  if (id === "extra_usage") return t("usage:accountLimits.window.extraUsage");
  if (window.kind === "credits") return label ?? t("usage:accountLimits.window.credits");
  const span = window.window_minutes ? windowSpanName(window.window_minutes) : null;
  if (label) {
    // An extra Codex limit names itself and keeps one id per window length.
    const part = id.slice(id.lastIndexOf(":") + 1);
    const perWindow = id.includes(":") && (part === "primary" || part === "secondary");
    return perWindow && span
      ? t("usage:accountLimits.window.scoped", { window: span, scope: label })
      : label;
  }
  return span ?? t(`usage:accountLimits.window.${window.kind}`);
}

/** A currency code reads as money; any other unit is written after the number. */
function isCurrency(unit: string | null): unit is string {
  if (!unit || !/^[A-Z]{3}$/.test(unit)) return false;
  try {
    new Intl.NumberFormat("en", { style: "currency", currency: unit });
    return true;
  } catch {
    return false;
  }
}

function amount(value: number, unit: string | null): string {
  const fraction = Number.isInteger(value) ? 0 : 2;
  if (isCurrency(unit)) {
    return formatNumber(value, {
      style: "currency",
      currency: unit,
      currencyDisplay: "narrowSymbol",
      minimumFractionDigits: fraction,
      maximumFractionDigits: fraction,
    });
  }
  return formatNumber(value, { maximumFractionDigits: 2 });
}

/**
 * What is left of a credit metric ("$12.40 of $20 left", "300 of 500 requests
 * left"), or `null` for a window that only reports a percentage.
 */
export function windowAmountLeft(window: LimitWindow): string | null {
  if (window.used === null || window.limit === null || window.limit <= 0) return null;
  const left = Math.max(0, window.limit - window.used);
  const values = { left: amount(left, window.unit), limit: amount(window.limit, window.unit) };
  if (window.unit && !isCurrency(window.unit)) {
    return i18n.t("usage:accountLimits.amountLeftUnit", { ...values, unit: window.unit });
  }
  return i18n.t("usage:accountLimits.amountLeft", values);
}

/** How long until a window resets: "14m", "2h 14m", "4d 6h"; `null` once due or unknown. */
export function resetCountdown(iso: string | null, now = Date.now()): string | null {
  if (!iso) return null;
  const then = Date.parse(iso);
  if (!Number.isFinite(then) || then <= now) return null;
  return formatCountdown((then - now) / 1000);
}

/**
 * A machine as the Limits view names it: the answering daemon's own one is
 * "this machine" whatever connect calls it; one without a name is "another
 * machine".
 */
export function machineName(machine: AccountLimitMachine, start = false): string {
  const t = i18n.t.bind(i18n);
  if (machine.local) {
    return start
      ? t("usage:accountLimits.thisMachine")
      : t("usage:accountLimits.thisMachineInline");
  }
  if (machine.label) return machine.label;
  return start
    ? t("usage:accountLimits.otherMachine")
    : t("usage:accountLimits.otherMachineInline");
}

/**
 * Where else an account was found, as one short phrase: "Also on orion",
 * "Also on orion, atlas", "Also via home", "Also on orion, via home". A
 * machine's own CLIs read as the machine; a proxy profile reads as the
 * profile. `null` when the account was found only where it is listed.
 */
export function alsoOnText(account: AccountLimit): string | null {
  const machines: string[] = [];
  const proxies: string[] = [];
  for (const sighting of account.also_in) {
    if (sighting.kind === "proxy") {
      const name = sighting.label || sighting.source_id;
      if (name && !proxies.includes(name)) proxies.push(name);
    } else {
      const name = machineName(sighting.machine);
      if (!machines.includes(name)) machines.push(name);
    }
  }
  const t = i18n.t.bind(i18n);
  const list = (names: string[]) => formatList(names, "conjunction", "narrow");
  if (machines.length > 0 && proxies.length > 0) {
    return t("usage:accountLimits.alsoOnVia", { machines: list(machines), proxies: list(proxies) });
  }
  if (machines.length > 0) return t("usage:accountLimits.alsoOn", { machines: list(machines) });
  if (proxies.length > 0) return t("usage:accountLimits.alsoVia", { proxies: list(proxies) });
  return null;
}
