/**
 * Snooze menu choices, ported from T3 Code's `threadSettled.ts`
 * (`resolveSnoozePreset`, `resolveSnoozePresets`, `pickSnoozePreset`,
 * `resolveCustomSnooze`).
 *
 * The options are configurable in Settings → Threads → Snooze options and
 * stored by the daemon with its thread settings, so every device lists the
 * same ones; T3's five defaults apply until someone changes them. Words are
 * not built here: each choice names a catalogue key (`sidebar:snooze.*`) and
 * the menu words it.
 */
import type { SnoozePresetSetting, ThreadSummary } from "@/gen";

export type { SnoozePresetSetting };

const WEEKDAY_INDEX = {
  sunday: 0,
  monday: 1,
  tuesday: 2,
  wednesday: 3,
  thursday: 4,
  friday: 5,
  saturday: 6,
} as const;

/** T3's `MAX_SNOOZE_PRESETS`; the daemon refuses more. */
export const MAX_SNOOZE_PRESETS = 8;
/** T3's `MAX_SNOOZE_PRESET_MINUTES`: 30 days. */
export const MAX_SNOOZE_PRESET_MINUTES = 30 * 24 * 60;

export const DEFAULT_SNOOZE_PRESETS: readonly SnoozePresetSetting[] = [
  { kind: "after", minutes: 60 },
  { kind: "after", minutes: 180 },
  { kind: "at", day: "today", time: "18:00" },
  { kind: "at", day: "tomorrow", time: "09:00" },
  { kind: "at", day: "monday", time: "09:00" },
];

/** How a choice is worded: a catalogue key and, for durations, a count. */
export type SnoozeLabel =
  | { key: "inMinutes" | "inHours" | "inDays"; count: number }
  | { key: "thisMorning" | "thisAfternoon" | "thisEvening" | "tomorrow" | "nextWeek" }
  | { key: "weekday"; weekday: Date; next: boolean };

export type SnoozePreset = {
  id: string;
  label: SnoozeLabel;
  /** When it wakes. */
  wake: Date;
  /** Whether the time shown beside it should name the day too. */
  showDay: boolean;
};

export function snoozePresetId(setting: SnoozePresetSetting): string {
  return setting.kind === "after"
    ? `after:${setting.minutes}`
    : `at:${setting.day}:${setting.time}`;
}

/**
 * The next time the clock reads `hour`:`minute` on a local day (`day` may run
 * past the month's end), or the first time it does when all have passed.
 *
 * Built in one step from the day asked for, never by moving a time from day to
 * day: an hour the clocks skip before midnight would carry it into the day
 * after. Where they go back, the same time comes twice, and the second may
 * still be ahead.
 */
function localTime(
  year: number,
  month: number,
  day: number,
  hour: number,
  minute: number,
  now: Date,
): Date {
  const first = new Date(year, month, day, hour, minute);
  if (first.getTime() > now.getTime()) return first;
  // A change's size is the difference between the offsets around it: an hour
  // nearly everywhere, half an hour on Lord Howe Island.
  const after = new Date(first.getTime() + 24 * 3_600_000);
  const back = after.getTimezoneOffset() - first.getTimezoneOffset();
  if (back <= 0) return first;
  const second = new Date(first.getTime() + back * 60_000);
  const same = second.getHours() === first.getHours() && second.getMinutes() === first.getMinutes();
  return same && second.getTime() > now.getTime() ? second : first;
}

function durationLabel(minutes: number): SnoozeLabel {
  if (minutes % (24 * 60) === 0) return { key: "inDays", count: minutes / (24 * 60) };
  if (minutes % 60 === 0) return { key: "inHours", count: minutes / 60 };
  return { key: "inMinutes", count: minutes };
}

function daysAhead(setting: Extract<SnoozePresetSetting, { kind: "at" }>, now: Date): number {
  if (setting.day === "today") return 0;
  if (setting.day === "tomorrow") return 1;
  return (WEEKDAY_INDEX[setting.day] - now.getDay() + 7) % 7 || 7;
}

/** Labels follow the real day gap, so a Monday option on a Sunday reads "Tomorrow". */
function atLabel(
  setting: Extract<SnoozePresetSetting, { kind: "at" }>,
  ahead: number,
  wake: Date,
): SnoozeLabel {
  if (ahead === 0) {
    const hour = Number(setting.time.slice(0, 2));
    return { key: hour < 12 ? "thisMorning" : hour < 17 ? "thisAfternoon" : "thisEvening" };
  }
  if (ahead === 1) return { key: "tomorrow" };
  if (setting.day === "monday") return { key: "nextWeek" };
  return { key: "weekday", weekday: wake, next: ahead === 7 };
}

export function resolveSnoozePreset(setting: SnoozePresetSetting, now: Date): SnoozePreset | null {
  if (setting.kind === "after") {
    const wake = new Date(now.getTime() + setting.minutes * 60_000);
    return {
      id: snoozePresetId(setting),
      label: durationLabel(setting.minutes),
      wake,
      showDay: wake.toDateString() !== now.toDateString(),
    };
  }
  const ahead = daysAhead(setting, now);
  const wake = localTime(
    now.getFullYear(),
    now.getMonth(),
    now.getDate() + ahead,
    Number(setting.time.slice(0, 2)),
    Number(setting.time.slice(3)),
    now,
  );
  // A today option whose time has passed is left out until tomorrow.
  if (wake.getTime() <= now.getTime()) return null;
  // "Next week" does not name the wake day, so its time shows the day.
  const namesDay = !(ahead > 1 && setting.day === "monday");
  return {
    id: snoozePresetId(setting),
    label: atLabel(setting, ahead, wake),
    wake,
    showDay: !namesDay && wake.toDateString() !== now.toDateString(),
  };
}

/** The snooze menu: soonest first, one row per wake minute. */
export function resolveSnoozePresets(
  now: Date,
  presets: readonly SnoozePresetSetting[] = DEFAULT_SNOOZE_PRESETS,
): SnoozePreset[] {
  const minute = (preset: SnoozePreset) => Math.floor(preset.wake.getTime() / 60_000);
  const seen = new Set<number>();
  return presets
    .flatMap((setting) => resolveSnoozePreset(setting, now) ?? [])
    .sort((a, b) => minute(a) - minute(b))
    .filter((preset) => {
      if (seen.has(minute(preset))) return false;
      seen.add(minute(preset));
      return true;
    });
}

/**
 * A choice as picked. A duration starts when it is picked, not when the menu
 * opened; a set time keeps the wake the menu showed.
 */
export function pickSnoozePreset(
  shown: readonly SnoozePreset[],
  id: string,
  now: Date,
  presets: readonly SnoozePresetSetting[] = DEFAULT_SNOOZE_PRESETS,
): SnoozePreset | undefined {
  const original = shown.find((preset) => preset.id === id);
  const ahead = original && original.wake.getTime() > now.getTime() ? original : undefined;
  const duration = presets.find(
    (candidate) => candidate.kind === "after" && snoozePresetId(candidate) === id,
  );
  return (duration && resolveSnoozePreset(duration, now)) ?? ahead;
}

/** What a row in Settings → Snooze options will put in the menu. */
export type SnoozeOptionPreview =
  | { kind: "menu"; preset: SnoozePreset }
  | { kind: "passed" | "duplicate" | "sameTime" };

/**
 * Each option as the settings page previews it (T3's `SnoozePresetList`):
 * the menu row it makes, or why it makes none right now (a today time that
 * has passed, the same option twice, or the same wake minute as one above).
 */
export function previewSnoozeOptions(
  presets: readonly SnoozePresetSetting[],
  now: Date,
): SnoozeOptionPreview[] {
  const ids = new Set<string>();
  const minutes = new Set<number>();
  return presets.map((setting) => {
    const preset = resolveSnoozePreset(setting, now);
    if (!preset) return { kind: "passed" };
    if (ids.has(preset.id)) return { kind: "duplicate" };
    const minute = Math.floor(preset.wake.getTime() / 60_000);
    if (minutes.has(minute)) return { kind: "sameTime" };
    ids.add(preset.id);
    minutes.add(minute);
    return { kind: "menu", preset };
  });
}

// Today, tomorrow, then the week from Monday: a fixed order, not the coming days.
const DAY_RANK: Record<Extract<SnoozePresetSetting, { kind: "at" }>["day"], number> = {
  today: 0,
  tomorrow: 1,
  monday: 2,
  tuesday: 3,
  wednesday: 4,
  thursday: 5,
  friday: 6,
  saturday: 7,
  sunday: 8,
};

/**
 * Where an option sits in the settings list: durations shortest first, then
 * set times by day and time. The menu sorts by wake time itself; this order
 * ignores the clock, so a row only moves when it is edited.
 */
export function compareSnoozeOptions(a: SnoozePresetSetting, b: SnoozePresetSetting): number {
  const rank = (setting: SnoozePresetSetting): [number, number] =>
    setting.kind === "after"
      ? [0, setting.minutes]
      : [1 + DAY_RANK[setting.day], Number(setting.time.replace(":", ""))];
  const [dayA, minuteA] = rank(a);
  const [dayB, minuteB] = rank(b);
  return dayA - dayB || minuteA - minuteB;
}

/** The options in the settings list's order (stable for equal options). */
export function orderSnoozeOptions(presets: readonly SnoozePresetSetting[]): SnoozePresetSetting[] {
  return presets
    .map((setting, index) => ({ setting, index }))
    .sort((a, b) => compareSnoozeOptions(a.setting, b.setting) || a.index - b.index)
    .map(({ setting }) => setting);
}

/** The list with one more option, placed where it sorts without moving the others. */
export function insertSnoozeOption(
  presets: readonly SnoozePresetSetting[],
  option: SnoozePresetSetting,
): SnoozePresetSetting[] {
  const at = presets.findIndex((preset) => compareSnoozeOptions(option, preset) < 0);
  return at < 0 ? [...presets, option] : [...presets.slice(0, at), option, ...presets.slice(at)];
}

/** Whether two lists hold the same options, in any order. */
export function sameSnoozeOptions(
  left: readonly SnoozePresetSetting[],
  right: readonly SnoozePresetSetting[],
): boolean {
  const ids = (presets: readonly SnoozePresetSetting[]) => presets.map(snoozePresetId).sort();
  const a = ids(left);
  const b = ids(right);
  return a.length === b.length && a.every((id, index) => id === b[index]);
}

/** How a custom snooze is entered (T3's `CustomSnoozeInput`). */
export type CustomSnoozeInput =
  | { mode: "date"; date: string; time: string }
  | { mode: "duration"; amount: string; unit: "minutes" | "hours" | "days" };

const UNIT_MS = { minutes: 60_000, hours: 3_600_000, days: 24 * 3_600_000 } as const;

/** A local `YYYY-MM-DD`. */
export function localSnoozeDate(date: Date): string {
  return `${String(date.getFullYear()).padStart(4, "0")}-${String(date.getMonth() + 1).padStart(2, "0")}-${String(date.getDate()).padStart(2, "0")}`;
}

/** A local `HH:MM`. */
export function localSnoozeTime(date: Date): string {
  return `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
}

/**
 * When a custom snooze wakes, or `null` when it is not a time in the future
 * (T3's `resolveCustomSnooze`). A duration starts now, when it is confirmed,
 * and one day is 24 hours. A date and time are local; a date that rolls over
 * (February 30) or a time the clocks skip for daylight saving is refused
 * rather than moved. One they repeat is the next of the two.
 */
export function resolveCustomSnooze(input: CustomSnoozeInput, now: Date): Date | null {
  let wake: Date;
  if (input.mode === "duration") {
    if (input.amount.trim() === "") return null;
    const amount = Number(input.amount);
    if (!Number.isFinite(amount) || amount <= 0) return null;
    wake = new Date(now.getTime() + amount * UNIT_MS[input.unit]);
  } else {
    if (!/^\d{4}-\d{2}-\d{2}$/.test(input.date) || !/^\d{2}:\d{2}$/.test(input.time)) return null;
    const [year = 0, month = 0, day = 0] = input.date.split("-").map(Number);
    const [hour = 0, minute = 0] = input.time.split(":").map(Number);
    wake = localTime(year, month - 1, day, hour, minute, now);
    if (localSnoozeDate(wake) !== input.date || localSnoozeTime(wake) !== input.time) return null;
  }
  return Number.isFinite(wake.getTime()) && wake.getTime() > now.getTime() ? wake : null;
}

/** The choice the snooze shortcut takes: the soonest menu option, as T3's menus list them. */
export function firstSnoozePreset(
  now: Date,
  presets: readonly SnoozePresetSetting[] = DEFAULT_SNOOZE_PRESETS,
): SnoozePreset | undefined {
  return resolveSnoozePresets(now, presets)[0];
}

/** T3's `QUEUED_TURN_START_GRACE_MS`: the daemon's `QUEUED_TURN_START_GRACE`. */
export const QUEUED_TURN_START_GRACE_MS = 2 * 60_000;

/**
 * Whether a message the person sent is still waiting for its turn to start
 * (T3's `hasQueuedTurnStart`, the daemon's `has_queued_turn_start`): a turn
 * is queued, or a message arrived in the last two minutes and no turn was
 * requested or completed after it. A message typed while a turn runs waits in
 * the queue, so it counts too. Bounded both ways, so a skewed clock or a
 * start that never came cannot hold it forever.
 *
 * `now` is on the daemon's clock (`threadDaemonNow`), as the daemon measures
 * the window: this device's own clock can be minutes off from it.
 */
export function hasQueuedTurnStart(thread: ThreadSummary, now: number): boolean {
  if (thread.agent_state === "queued") return true;
  if (!thread.last_user_message_at) return false;
  const messageAt = Date.parse(thread.last_user_message_at);
  if (!Number.isFinite(messageAt)) return false;
  if (Math.abs(now - messageAt) > QUEUED_TURN_START_GRACE_MS) return false;
  return [thread.last_turn_requested_at, thread.last_turn_completed_at].every((at) => {
    const parsed = at ? Date.parse(at) : Number.NaN;
    return !Number.isFinite(parsed) || parsed < messageAt;
  });
}

/**
 * Whether a snooze would be accepted. The daemon refuses while a guest
 * message waits or a turn is about to start, including a message queued
 * behind a running turn (T3's `canSnooze`). It refuses an approval too but
 * not a question, and the summary reports both as `awaiting_approval`, so
 * that one refusal is left to the daemon.
 */
export function canSnooze(thread: ThreadSummary, now: number): boolean {
  return (thread.pending_guest_requests ?? 0) === 0 && !hasQueuedTurnStart(thread, now);
}
