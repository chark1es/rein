import { PlusIcon, XIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChipSelect } from "@/components/common/ChipSelect";
import { Button } from "@/components/ui/button";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { type FieldSpec, useScopedSettings } from "@/features/settingsScope/resource";
import { MixedLabel, OutdatedNote } from "@/features/settingsScope/ScopedControls";
import { lifecycleResource, snoozePresetsStored } from "@/features/threads/lifecycleSettings";
import type { SnoozePresetDay, ThreadLifecycleSettings } from "@/gen";
import { useNow } from "@/hooks/use-now";
import { formatDateTime } from "@/lib/i18n";
import {
  DEFAULT_SNOOZE_PRESETS,
  insertSnoozeOption,
  MAX_SNOOZE_PRESET_MINUTES,
  MAX_SNOOZE_PRESETS,
  orderSnoozeOptions,
  previewSnoozeOptions,
  type SnoozePresetSetting,
  sameSnoozeOptions,
} from "@/lib/snooze";
import { isImeKey } from "@/lib/softwareKeyboard";
import { cn } from "@/lib/utils";

const UNIT_MINUTES = { minutes: 1, hours: 60, days: 24 * 60 } as const;
type Unit = keyof typeof UNIT_MINUTES;
type When = "after" | SnoozePresetDay;
const WEEKDAYS = [
  "monday",
  "tuesday",
  "wednesday",
  "thursday",
  "friday",
  "saturday",
  "sunday",
] as const;
const WHEN_VALUES: readonly When[] = ["after", "today", "tomorrow", ...WEEKDAYS];
// 2024-01-01 was a Monday; the weekday names come from Intl in the active language.
const WEEKDAY_DATES: Record<(typeof WEEKDAYS)[number], Date> = {
  monday: new Date(2024, 0, 1, 12),
  tuesday: new Date(2024, 0, 2, 12),
  wednesday: new Date(2024, 0, 3, 12),
  thursday: new Date(2024, 0, 4, 12),
  friday: new Date(2024, 0, 5, 12),
  saturday: new Date(2024, 0, 6, 12),
  sunday: new Date(2024, 0, 7, 12),
};

// Offered in order when adding, skipping any already in the list (T3's ADD_CANDIDATES).
const ADD_CANDIDATES: readonly SnoozePresetSetting[] = [
  ...DEFAULT_SNOOZE_PRESETS,
  { kind: "after", minutes: 30 },
  { kind: "at", day: "saturday", time: "09:00" },
  { kind: "after", minutes: 24 * 60 },
];

function splitMinutes(minutes: number): { amount: number; unit: Unit } {
  if (minutes % UNIT_MINUTES.days === 0)
    return { amount: minutes / UNIT_MINUTES.days, unit: "days" };
  if (minutes % UNIT_MINUTES.hours === 0) {
    return { amount: minutes / UNIT_MINUTES.hours, unit: "hours" };
  }
  return { amount: minutes, unit: "minutes" };
}

function key(preset: SnoozePresetSetting): string {
  return preset.kind === "after" ? `after:${preset.minutes}` : `at:${preset.day}:${preset.time}`;
}

/**
 * One id per row that follows the option through a re-sort, a removal or an
 * edit, so a row's own state (the unit it shows) stays with it. An option
 * keeps its id when it is still at its place or has moved; a changed option
 * keeps the id of the row it replaced.
 */
function matchRowIds(
  before: readonly SnoozePresetSetting[],
  beforeIds: readonly string[],
  after: readonly SnoozePresetSetting[],
  fresh: () => string,
): string[] {
  const ids = after.map((preset, index) => {
    const old = before[index];
    return old && key(old) === key(preset) ? beforeIds[index] : undefined;
  });
  const used = new Set(ids);
  after.forEach((preset, index) => {
    if (ids[index]) return;
    const moved = before.findIndex(
      (old, at) => !used.has(beforeIds[at]) && key(old) === key(preset),
    );
    if (moved >= 0) {
      ids[index] = beforeIds[moved];
      used.add(beforeIds[moved]);
    }
  });
  after.forEach((_, index) => {
    const replaced = beforeIds[index];
    if (ids[index] || !replaced || used.has(replaced)) return;
    ids[index] = replaced;
    used.add(replaced);
  });
  return ids.map((id) => id ?? fresh());
}

function useRowIds(presets: readonly SnoozePresetSetting[]): string[] {
  const rows = useRef<{ presets: readonly SnoozePresetSetting[]; ids: string[] }>({
    presets: [],
    ids: [],
  });
  const counter = useRef(0);
  if (rows.current.presets !== presets) {
    const ids = matchRowIds(rows.current.presets, rows.current.ids, presets, () => {
      counter.current += 1;
      return `row-${counter.current}`;
    });
    rows.current = { presets, ids };
  }
  return rows.current.ids;
}

function nextCandidate(presets: readonly SnoozePresetSetting[]): SnoozePresetSetting {
  const used = new Set(presets.map(key));
  return (
    ADD_CANDIDATES.find((candidate) => !used.has(key(candidate))) ?? { kind: "after", minutes: 60 }
  );
}

/** Snooze options: a daemon whose settings carry the list at all. */
const SNOOZE_FIELD: FieldSpec<ThreadLifecycleSettings> = { present: snoozePresetsStored };

/**
 * Settings → Threads → Snooze options (T3's `SnoozePresetsRow`): the choices
 * every snooze menu lists, stored by the daemon so every device shares them.
 * Each change saves at once. Rows keep a fixed order (durations, then set
 * times by day) that ignores the clock: an added row goes straight to its
 * place, and an edited one moves only once focus leaves the list, so a row
 * never moves under the pointer or on its own.
 */
export function SnoozeOptionsSettings() {
  const { t } = useTranslation(["settings", "common"]);
  // One target set for the list: a daemon that does not store snooze options
  // is named and never written; one still answering is written to.
  const scoped = useScopedSettings(lifecycleResource, SNOOZE_FIELD);
  const { value: settings, saving } = scoped;

  if (scoped.writable.length === 0) {
    if (scoped.outdated.length === 0) return null;
    return (
      <div className="q-group" id="snooze-options">
        <h2>{t("threads.snooze.title")}</h2>
        <p className="q-field-note">{t("threads.snooze.updateDaemon")}</p>
      </div>
    );
  }
  if (scoped.targets.length === 0) {
    return (
      <div className="q-group" id="snooze-options">
        <h2>{t("threads.snooze.title")}</h2>
        <p className="q-field-note">{t("threads.snooze.updateDaemon")}</p>
      </div>
    );
  }
  // The auto-settle section shows the load error and its retry. While the read
  // runs this one holds the room of the usual list (ADR-299).
  if (!settings) {
    if (!scoped.loading) return null;
    return (
      <div className="q-group" id="snooze-options">
        <h2>{t("threads.snooze.title")}</h2>
        <div className="q-field">
          <div className="lab">
            <div className="t">{t("threads.snooze.options")}</div>
            <div className="s">{t("threads.snooze.optionsHint")}</div>
          </div>
        </div>
        <LoadingState label={t("common:loading")} bodyClassName="flex flex-col gap-2 py-2">
          {DEFAULT_SNOOZE_PRESETS.map((preset) => (
            <Skeleton
              key={JSON.stringify(preset)}
              shape="block"
              width="100%"
              height={28}
              className="phone:h-8.5"
            />
          ))}
        </LoadingState>
      </div>
    );
  }
  const presets = settings.snooze_presets ?? [];
  // The list is one value: under All computers a change writes the whole list
  // to every computer, so they end up with the same options.
  const mixed = scoped.mixed((value) => value.snooze_presets ?? DEFAULT_SNOOZE_PRESETS);
  const save = (next: readonly SnoozePresetSetting[]) =>
    void scoped.save({ snooze_presets: [...next] });

  return (
    <div className="q-group" id="snooze-options">
      <h2>{t("threads.snooze.title")}</h2>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("threads.snooze.options")}</div>
          <div className="s">{t("threads.snooze.optionsHint")}</div>
        </div>
        <div className="ctl">
          {mixed ? <MixedLabel /> : null}
          {!mixed && sameSnoozeOptions(presets, DEFAULT_SNOOZE_PRESETS) ? null : (
            <Button
              variant="ghost"
              size="sm"
              disabled={saving}
              onClick={() => save(orderSnoozeOptions(DEFAULT_SNOOZE_PRESETS))}
            >
              {t("threads.snooze.reset")}
            </Button>
          )}
        </div>
      </div>
      <SnoozeOptionList
        presets={presets}
        disabled={saving}
        onSave={save}
        current={() => scoped.current()?.snooze_presets ?? presets}
      />
      <OutdatedNote computers={scoped.skipped} />
    </div>
  );
}

function SnoozeOptionList({
  presets,
  disabled,
  onSave,
  current,
}: {
  presets: readonly SnoozePresetSetting[];
  disabled: boolean;
  onSave: (next: readonly SnoozePresetSetting[]) => void;
  /** The options as stored this moment, a blur's save included. */
  current: () => readonly SnoozePresetSetting[];
}) {
  const { t } = useTranslation("settings");
  const now = new Date(useNow(60_000));
  const previews = previewSnoozeOptions(presets, now);
  const ids = useRowIds(presets);
  const replaceAt = (index: number, next: SnoozePresetSetting) =>
    onSave(presets.map((preset, at) => (at === index ? next : preset)));
  const full = presets.length >= MAX_SNOOZE_PRESETS;

  return (
    <fieldset
      className="q-snooze-opts"
      aria-label={t("threads.snooze.options")}
      onBlur={(event) => {
        const list = event.currentTarget;
        const next = event.relatedTarget;
        if (next instanceof Node && list.contains(next)) return;
        // A select's popup portals out of the list; focus moving into it is not leaving.
        if (next instanceof Element && next.closest("[role='listbox']")) return;
        queueMicrotask(() => {
          if (list.contains(document.activeElement)) return;
          // The same blur may have just saved a typed value (a duration
          // commits on blur), so sort the list as it is now, not as this
          // render saw it (T3 sorts its current rows).
          const now = current();
          const sorted = orderSnoozeOptions(now);
          if (sorted.some((preset, index) => preset !== now[index])) onSave(sorted);
        });
      }}
    >
      {presets.map((preset, index) => {
        const preview = previews[index];
        return (
          <fieldset
            key={ids[index]}
            aria-label={t("threads.snooze.option", { number: index + 1 })}
            className="q-snooze-opt"
          >
            <SnoozeOptionFields
              preset={preset}
              disabled={disabled}
              onChange={(next) => replaceAt(index, next)}
            />
            <span className={cn("q-snooze-opt-preview", preview?.kind === "menu" && "q-num")}>
              {preview?.kind === "menu"
                ? // The fields already say "in 1 hour" or "tomorrow"; this names the day it lands on.
                  formatDateTime(preview.preset.wake, {
                    weekday: "short",
                    hour: "2-digit",
                    minute: "2-digit",
                  })
                : t(`threads.snooze.${preview?.kind ?? "passed"}`)}
            </span>
            <button
              type="button"
              className="q-ibtn hit-area"
              aria-label={t("threads.snooze.remove", { number: index + 1 })}
              disabled={disabled}
              onClick={() => onSave(presets.filter((_, at) => at !== index))}
            >
              <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            </button>
          </fieldset>
        );
      })}
      {previews.every((preview) => preview.kind !== "menu") ? (
        <p className="q-field-note">{t("threads.snooze.menuEmpty")}</p>
      ) : null}
      <div className="q-snooze-opts-add">
        <Button
          variant="ghost"
          size="sm"
          className="q-inline-start"
          disabled={disabled || full}
          // Straight to its place: the list never re-sorts a row nobody changed.
          onClick={() => onSave(insertSnoozeOption(presets, nextCandidate(presets)))}
        >
          <PlusIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("threads.snooze.add")}
        </Button>
        {full ? (
          <span className="q-faint">{t("threads.snooze.max", { count: MAX_SNOOZE_PRESETS })}</span>
        ) : null}
      </div>
    </fieldset>
  );
}

function SnoozeOptionFields({
  preset,
  disabled,
  onChange,
}: {
  preset: SnoozePresetSetting;
  disabled: boolean;
  onChange: (next: SnoozePresetSetting) => void;
}) {
  const { t } = useTranslation("settings");
  // Switching kind keeps the other kind's last value, so a misclick can be undone.
  const [memory, setMemory] = useState({ minutes: 60, time: "09:00" });
  const when: When = preset.kind === "after" ? "after" : preset.day;
  const whenLabel = (value: When) =>
    value === "after" || value === "today" || value === "tomorrow"
      ? t(`threads.snooze.when.${value}`)
      : formatDateTime(WEEKDAY_DATES[value], { weekday: "long" });
  return (
    <>
      <ChipSelect<When>
        label={t("threads.snooze.whenLabel")}
        value={when}
        disabled={disabled}
        block
        options={WHEN_VALUES.map((value) => ({ value, label: whenLabel(value) }))}
        onChange={(value) => {
          if (value === when) return;
          if (value === "after") {
            if (preset.kind === "at") setMemory({ ...memory, time: preset.time });
            onChange({ kind: "after", minutes: memory.minutes });
            return;
          }
          if (preset.kind === "after") setMemory({ ...memory, minutes: preset.minutes });
          onChange({
            kind: "at",
            day: value,
            time: preset.kind === "at" ? preset.time : memory.time,
          });
        }}
      />
      <span className="q-snooze-opt-detail">
        {preset.kind === "after" ? (
          <DurationFields
            minutes={preset.minutes}
            disabled={disabled}
            onChange={(minutes) => onChange({ kind: "after", minutes })}
          />
        ) : (
          <>
            <span className="q-faint">{t("threads.snooze.at")}</span>
            <input
              className="q-input q-num"
              type="time"
              aria-label={t("threads.snooze.time")}
              value={preset.time}
              disabled={disabled}
              onChange={(event) => {
                if (/^\d{2}:\d{2}$/.test(event.target.value)) {
                  onChange({ ...preset, time: event.target.value });
                }
              }}
            />
          </>
        )}
      </span>
    </>
  );
}

/** An amount and a unit; typing stays local until Enter or blur, as T3's field does. */
function DurationFields({
  minutes,
  disabled,
  onChange,
}: {
  minutes: number;
  disabled: boolean;
  onChange: (minutes: number) => void;
}) {
  const { t } = useTranslation("settings");
  // The chosen unit stays put while typing, so 59 → 60 minutes does not jump to hours.
  const [chosen, setChosen] = useState<Unit>(() => splitMinutes(minutes).unit);
  const unit = minutes % UNIT_MINUTES[chosen] === 0 ? chosen : splitMinutes(minutes).unit;
  const amount = minutes / UNIT_MINUTES[unit];
  const maxAmount = Math.floor(MAX_SNOOZE_PRESET_MINUTES / UNIT_MINUTES[unit]);
  const [text, setText] = useState(String(amount));
  useEffect(() => setText(String(amount)), [amount]);
  const commit = () => {
    const typed = Math.round(Number(text));
    if (!Number.isFinite(typed) || text.trim() === "") {
      setText(String(amount));
      return;
    }
    const next = Math.min(maxAmount, Math.max(1, typed));
    setText(String(next));
    if (next !== amount) onChange(next * UNIT_MINUTES[unit]);
  };
  return (
    <>
      <input
        className="q-input q-num q-input-num"
        type="number"
        inputMode="numeric"
        min={1}
        max={maxAmount}
        step={1}
        aria-label={t("threads.snooze.amount")}
        value={text}
        disabled={disabled}
        onChange={(event) => setText(event.target.value)}
        onBlur={commit}
        onKeyDown={(event) => {
          if (event.key === "Enter" && !isImeKey(event)) {
            event.preventDefault();
            commit();
          }
        }}
      />
      <ChipSelect<Unit>
        label={t("threads.snooze.unit")}
        value={unit}
        disabled={disabled}
        block
        options={(["minutes", "hours", "days"] as const).map((value) => ({
          value,
          label: t(`threads.snooze.units.${value}`, { count: amount }),
        }))}
        onChange={(value) => {
          if (value === unit) return;
          setChosen(value);
          onChange(Math.min(amount * UNIT_MINUTES[value], MAX_SNOOZE_PRESET_MINUTES));
        }}
      />
    </>
  );
}
