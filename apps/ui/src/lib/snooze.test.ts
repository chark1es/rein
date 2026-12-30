import { afterEach, describe, expect, it } from "vitest";

import type { ThreadSummary } from "@/gen";
import {
  canSnooze,
  firstSnoozePreset,
  hasQueuedTurnStart,
  pickSnoozePreset,
  resolveSnoozePreset,
  resolveSnoozePresets,
  type SnoozePresetSetting,
} from "./snooze";
import {
  insertSnoozeOption,
  localSnoozeDate,
  localSnoozeTime,
  orderSnoozeOptions,
  previewSnoozeOptions,
  resolveCustomSnooze,
  sameSnoozeOptions,
} from "./snoozeChoices";

// Local dates: the presets follow the person's own calendar.
const at = (year: number, month: number, day: number, hour: number, minute = 0) =>
  new Date(year, month - 1, day, hour, minute, 0, 0);

describe("resolveSnoozePresets", () => {
  it("offers T3's defaults soonest first on a weekday afternoon", () => {
    // Wednesday 2026-12-02 14:00.
    const now = at(2026, 12, 2, 14);
    const presets = resolveSnoozePresets(now);
    expect(presets.map((preset) => preset.label.key)).toEqual([
      "inHours",
      "inHours",
      "thisEvening",
      "tomorrow",
      "nextWeek",
    ]);
    expect(presets[0]?.wake.getTime()).toBe(now.getTime() + 3_600_000);
    expect(presets[2]?.wake).toEqual(at(2026, 12, 2, 18));
    expect(presets[3]?.wake).toEqual(at(2026, 12, 3, 9));
    expect(presets[4]?.wake).toEqual(at(2026, 12, 7, 9));
    // "Next week" does not name the day, so its time does.
    expect(presets[4]?.showDay).toBe(true);
    expect(presets[3]?.showDay).toBe(false);
  });

  it("leaves out this evening once it has passed", () => {
    const presets = resolveSnoozePresets(at(2026, 12, 2, 19));
    expect(presets.some((preset) => preset.label.key === "thisEvening")).toBe(false);
  });

  it("calls Monday tomorrow on a Sunday and keeps one row per wake minute", () => {
    // Sunday 2026-12-06 10:00: tomorrow 9:00 and Monday 9:00 are the same minute.
    const presets = resolveSnoozePresets(at(2026, 12, 6, 10));
    const labels = presets.map((preset) => preset.label.key);
    expect(labels.filter((key) => key === "tomorrow")).toHaveLength(1);
    expect(labels).not.toContain("nextWeek");
  });

  it("words durations by the largest whole unit", () => {
    const now = at(2026, 12, 2, 14);
    expect(resolveSnoozePreset({ kind: "after", minutes: 90 }, now)?.label).toEqual({
      key: "inMinutes",
      count: 90,
    });
    expect(resolveSnoozePreset({ kind: "after", minutes: 2 * 24 * 60 }, now)?.label).toEqual({
      key: "inDays",
      count: 2,
    });
  });
});

describe("pickSnoozePreset", () => {
  it("starts a duration when it is picked, not when the menu opened", () => {
    const opened = at(2026, 12, 2, 14);
    const shown = resolveSnoozePresets(opened);
    const picked = pickSnoozePreset(shown, "after:60", at(2026, 12, 2, 14, 5));
    expect(picked?.wake).toEqual(at(2026, 12, 2, 15, 5));
  });

  it("keeps the wake a set time showed", () => {
    const shown = resolveSnoozePresets(at(2026, 12, 2, 14));
    const picked = pickSnoozePreset(shown, "at:tomorrow:09:00", at(2026, 12, 2, 14, 5));
    expect(picked?.wake).toEqual(at(2026, 12, 3, 9));
  });
});

describe("canSnooze", () => {
  const NOW = Date.parse("2026-01-01T12:00:00.000Z");
  const summary = (patch: Partial<ThreadSummary>) =>
    ({
      agent_state: "idle",
      pending_guest_requests: 0,
      queued_count: 0,
      ...patch,
    }) as ThreadSummary;

  it("lets an idle or running thread snooze, as T3 does", () => {
    expect(canSnooze(summary({}), NOW)).toBe(true);
    expect(
      canSnooze(
        summary({
          agent_state: "thinking",
          last_user_message_at: "2026-01-01T11:59:00.000Z",
          last_turn_requested_at: "2026-01-01T11:59:00.000Z",
        }),
        NOW,
      ),
    ).toBe(true);
  });

  it("refuses a waiting guest message and a queued turn", () => {
    expect(canSnooze(summary({ pending_guest_requests: 2 }), NOW)).toBe(false);
    expect(canSnooze(summary({ agent_state: "queued" }), NOW)).toBe(false);
  });

  it("refuses a message typed during a turn for two minutes, as the daemon does", () => {
    const queued = summary({
      agent_state: "thinking",
      queued_count: 1,
      last_turn_requested_at: "2026-01-01T11:58:00.000Z",
      last_user_message_at: "2026-01-01T11:59:00.000Z",
    });
    expect(hasQueuedTurnStart(queued, NOW)).toBe(true);
    expect(canSnooze(queued, NOW)).toBe(false);
    expect(canSnooze(queued, NOW + 61_000)).toBe(true);
  });

  it("counts a message as delivered once a turn was requested or completed after it", () => {
    expect(
      hasQueuedTurnStart(
        summary({
          last_user_message_at: "2026-01-01T11:59:00.000Z",
          last_turn_completed_at: "2026-01-01T11:59:30.000Z",
        }),
        NOW,
      ),
    ).toBe(false);
  });
});

describe("configured snooze options", () => {
  it("lists a weekday as the next one after today, never today itself", () => {
    // Friday 2026-12-04 08:00: a Friday option means next Friday.
    const friday = at(2026, 12, 4, 8);
    const options: SnoozePresetSetting[] = [
      { kind: "at", day: "friday", time: "09:00" },
      { kind: "at", day: "saturday", time: "09:00" },
    ];
    const presets = resolveSnoozePresets(friday, options);
    expect(presets.map((preset) => preset.wake)).toEqual([at(2026, 12, 5, 9), at(2026, 12, 11, 9)]);
    // Saturday is tomorrow, so it reads "Tomorrow"; next Friday names the day.
    expect(presets[0]?.label).toEqual({ key: "tomorrow" });
    expect(presets[1]?.label).toMatchObject({ key: "weekday", next: true });
  });

  it("lists soonest first and keeps one row per wake minute", () => {
    const now = at(2026, 12, 2, 17);
    const options: SnoozePresetSetting[] = [
      { kind: "at", day: "tomorrow", time: "09:00" },
      { kind: "after", minutes: 60 },
      // 18:00 today is the same minute as "in 1 hour" from 17:00.
      { kind: "at", day: "today", time: "18:00" },
      { kind: "after", minutes: 30 },
    ];
    const presets = resolveSnoozePresets(now, options);
    expect(presets.map((preset) => preset.id)).toEqual([
      "after:30",
      "after:60",
      "at:tomorrow:09:00",
    ]);
  });

  it("hides a today option once its time has passed, and an empty list offers nothing", () => {
    const late = at(2026, 12, 2, 22);
    expect(resolveSnoozePresets(late, [{ kind: "at", day: "today", time: "21:00" }])).toEqual([]);
    expect(resolveSnoozePresets(late, [])).toEqual([]);
    expect(firstSnoozePreset(late, [])).toBeUndefined();
  });

  it("the shortcut takes the soonest option, whatever order settings keep", () => {
    const now = at(2026, 12, 2, 10);
    const first = firstSnoozePreset(now, [
      { kind: "at", day: "tomorrow", time: "09:00" },
      { kind: "after", minutes: 15 },
    ]);
    expect(first?.id).toBe("after:15");
    expect(first?.wake.getTime()).toBe(now.getTime() + 15 * 60_000);
  });

  it("previews why an option is missing from the menu", () => {
    const now = at(2026, 12, 2, 20);
    const previews = previewSnoozeOptions(
      [
        { kind: "after", minutes: 60 },
        { kind: "at", day: "today", time: "18:00" },
        { kind: "after", minutes: 60 },
        { kind: "at", day: "today", time: "21:00" },
      ],
      now,
    );
    expect(previews.map((preview) => preview.kind)).toEqual([
      "menu",
      "passed",
      "duplicate",
      "sameTime",
    ]);
  });

  it("orders settings rows the same way whatever the time", () => {
    const today18: SnoozePresetSetting = { kind: "at", day: "today", time: "18:00" };
    const today9: SnoozePresetSetting = { kind: "at", day: "today", time: "09:00" };
    const inHour: SnoozePresetSetting = { kind: "after", minutes: 60 };
    const inDay: SnoozePresetSetting = { kind: "after", minutes: 24 * 60 };
    const tomorrow: SnoozePresetSetting = { kind: "at", day: "tomorrow", time: "09:00" };
    const monday: SnoozePresetSetting = { kind: "at", day: "monday", time: "09:00" };
    const sunday: SnoozePresetSetting = { kind: "at", day: "sunday", time: "08:00" };
    expect(orderSnoozeOptions([sunday, monday, today18, inDay, tomorrow, today9, inHour])).toEqual([
      inHour,
      inDay,
      today9,
      today18,
      tomorrow,
      monday,
      sunday,
    ]);
    // An added option lands where it sorts; the rows already there keep their order.
    expect(insertSnoozeOption([inHour, tomorrow, monday], today18)).toEqual([
      inHour,
      today18,
      tomorrow,
      monday,
    ]);
    expect(insertSnoozeOption([monday, inHour], sunday)).toEqual([monday, inHour, sunday]);
    expect(sameSnoozeOptions([monday, inHour], [inHour, monday])).toBe(true);
    expect(sameSnoozeOptions([monday], [inHour])).toBe(false);
    expect(sameSnoozeOptions([monday], [monday, monday])).toBe(false);
  });
});

describe("resolveCustomSnooze", () => {
  const originalTz = process.env.TZ;
  afterEach(() => {
    if (originalTz === undefined) delete process.env.TZ;
    else process.env.TZ = originalTz;
  });

  it("starts a duration when it is confirmed; one day is 24 hours", () => {
    const now = at(2026, 12, 2, 10);
    expect(
      resolveCustomSnooze({ mode: "duration", amount: "1", unit: "days" }, now)?.getTime(),
    ).toBe(now.getTime() + 24 * 3_600_000);
    expect(
      resolveCustomSnooze({ mode: "duration", amount: "90", unit: "minutes" }, now)?.getTime(),
    ).toBe(now.getTime() + 90 * 60_000);
    expect(
      resolveCustomSnooze({ mode: "duration", amount: "1.5", unit: "hours" }, now)?.getTime(),
    ).toBe(now.getTime() + 90 * 60_000);
  });

  it("refuses an empty, zero, negative or non-numeric duration", () => {
    const now = at(2026, 12, 2, 10);
    for (const amount of ["", "0", "-2", "abc", "Infinity"]) {
      expect(resolveCustomSnooze({ mode: "duration", amount, unit: "hours" }, now)).toBeNull();
    }
  });

  it("takes a local date and time in the future and refuses the past", () => {
    const now = at(2026, 12, 2, 10);
    expect(resolveCustomSnooze({ mode: "date", date: "2026-12-03", time: "08:30" }, now)).toEqual(
      at(2026, 12, 3, 8, 30),
    );
    expect(
      resolveCustomSnooze({ mode: "date", date: "2026-12-02", time: "09:59" }, now),
    ).toBeNull();
    expect(
      resolveCustomSnooze({ mode: "date", date: "2026-12-02", time: "10:00" }, now),
    ).toBeNull();
  });

  it("refuses a date that rolls over and malformed fields", () => {
    const now = at(2026, 1, 2, 10);
    expect(
      resolveCustomSnooze({ mode: "date", date: "2026-02-30", time: "09:00" }, now),
    ).toBeNull();
    expect(resolveCustomSnooze({ mode: "date", date: "2026-2-3", time: "09:00" }, now)).toBeNull();
    expect(resolveCustomSnooze({ mode: "date", date: "2026-02-03", time: "9:00" }, now)).toBeNull();
  });

  it("refuses a local time the clocks skip for daylight saving", () => {
    process.env.TZ = "America/New_York";
    // 2027-03-14: clocks jump from 02:00 to 03:00 in New York.
    const now = new Date(2027, 2, 10, 12);
    expect(
      resolveCustomSnooze({ mode: "date", date: "2027-03-14", time: "02:30" }, now),
    ).toBeNull();
    const after = resolveCustomSnooze({ mode: "date", date: "2027-03-14", time: "03:30" }, now);
    expect(after && localSnoozeTime(after)).toBe("03:30");
    expect(after && localSnoozeDate(after)).toBe("2027-03-14");
    // A duration across the change is still exact hours.
    const day = resolveCustomSnooze(
      { mode: "duration", amount: "1", unit: "days" },
      new Date(2027, 2, 13, 12),
    );
    expect(day?.getTime()).toBe(new Date(2027, 2, 13, 12).getTime() + 24 * 3_600_000);
    expect(day && localSnoozeTime(day)).toBe("13:00");
  });

  it("puts a set-time option on the calendar day across daylight saving", () => {
    process.env.TZ = "America/New_York";
    // Saturday before the change: "tomorrow at 09:00" is 09:00 local, 23 hours later.
    const now = new Date(2027, 2, 13, 10);
    const tomorrow = resolveSnoozePreset({ kind: "at", day: "tomorrow", time: "09:00" }, now);
    expect(tomorrow && localSnoozeTime(tomorrow.wake)).toBe("09:00");
    expect(tomorrow?.wake.getTime()).toBe(now.getTime() + 22 * 3_600_000);
  });

  it("keeps tomorrow on the next day when the clocks skip its last hour", () => {
    process.env.TZ = "America/Nuuk";
    // Friday 2026-03-27 23:30: on Saturday the clocks go from 23:00 to
    // Sunday's midnight, so the same time a day later does not exist.
    const now = new Date(2026, 2, 27, 23, 30);
    const tomorrow = resolveSnoozePreset({ kind: "at", day: "tomorrow", time: "09:00" }, now);
    expect(tomorrow && localSnoozeDate(tomorrow.wake)).toBe("2026-03-28");
    expect(tomorrow && localSnoozeTime(tomorrow.wake)).toBe("09:00");
  });

  it("takes the second of a repeated time once the first has passed", () => {
    process.env.TZ = "America/Toronto";
    // 2027-11-07: 01:00 to 02:00 comes twice, first at -4 (05:00Z), then at -5.
    const date = { mode: "date", date: "2027-11-07", time: "01:30" } as const;
    const today = { kind: "at", day: "today", time: "01:30" } as const;
    const second = new Date("2027-11-07T06:30:00Z");

    const between = new Date("2027-11-07T06:15:00Z");
    expect(localSnoozeTime(between)).toBe("01:15");
    expect(resolveCustomSnooze(date, between)).toEqual(second);
    expect(resolveSnoozePreset(today, between)?.wake).toEqual(second);

    // Before the first it is the first, and after the second there is none.
    const before = new Date("2027-11-07T04:00:00Z");
    expect(resolveCustomSnooze(date, before)).toEqual(new Date("2027-11-07T05:30:00Z"));
    const after = new Date("2027-11-07T06:45:00Z");
    expect(resolveCustomSnooze(date, after)).toBeNull();
    expect(resolveSnoozePreset(today, after)).toBeNull();
    // A time that comes once stays past.
    expect(resolveCustomSnooze({ ...date, time: "00:30" }, between)).toBeNull();
  });
});
