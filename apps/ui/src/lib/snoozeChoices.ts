/**
 * Choosing a snooze: the presets a person edits in Settings and the custom
 * time of the dialog. When a thread wakes is worked out in snooze.ts.
 */
import type { SnoozePresetSetting } from "@/gen";
import {
  type CustomSnoozeInput,
  localTime,
  resolveSnoozePreset,
  type SnoozeOptionPreview,
  snoozePresetId,
} from "./snooze";

/** T3's `MAX_SNOOZE_PRESETS`; the daemon refuses more. */
export const MAX_SNOOZE_PRESETS = 8;

/** T3's `MAX_SNOOZE_PRESET_MINUTES`: 30 days. */
export const MAX_SNOOZE_PRESET_MINUTES = 30 * 24 * 60;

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
