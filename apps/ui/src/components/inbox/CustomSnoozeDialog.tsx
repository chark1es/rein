import "@/styles/viewParts.css";

import { Settings2Icon } from "lucide-react";
import { useId, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { closeCustomSnooze, useCustomSnooze } from "@/features/threads/customSnooze";
import type { ThreadId } from "@/gen";
import { formatDateTime } from "@/lib/i18n";
import { routePath } from "@/lib/router";
import type { CustomSnoozeInput } from "@/lib/snooze";
import { localSnoozeDate, localSnoozeTime, resolveCustomSnooze } from "@/lib/snoozeChoices";
import { navigate, runBulkThreadAction, snoozeThread } from "@/lib/store/appStore";

type Unit = "minutes" | "hours" | "days";

/** Mounted once by the shell; shows while Custom snooze is open. */
export function CustomSnoozeDialog() {
  const threadIds = useCustomSnooze();
  return threadIds ? (
    <CustomSnoozeForm threadIds={threadIds} key={threadIds.join("\u0000")} />
  ) : null;
}

/**
 * Snooze → Custom… (T3's `CustomSnoozeDialog`): a date and time in this
 * device's time zone, or a duration in minutes, hours or days that starts
 * when it is confirmed. A time the clocks skip for daylight saving is refused.
 */
function CustomSnoozeForm({ threadIds }: { threadIds: readonly ThreadId[] }) {
  const { t } = useTranslation(["sidebar", "dialogs", "common"]);
  const id = useId();
  const [initial] = useState(() => new Date(Date.now() + 3_600_000));
  const [mode, setMode] = useState<CustomSnoozeInput["mode"]>("date");
  const [date, setDate] = useState(localSnoozeDate(initial));
  const [time, setTime] = useState(localSnoozeTime(initial));
  const [amount, setAmount] = useState("2");
  const [unit, setUnit] = useState<Unit>("hours");
  const [error, setError] = useState<string | null>(null);
  const input: CustomSnoozeInput = mode === "date" ? { mode, date, time } : { mode, amount, unit };
  // What confirming now would do, so the person sees the wake before they commit.
  const preview = resolveCustomSnooze(input, new Date());

  const submit = () => {
    const wake = resolveCustomSnooze(input, new Date());
    if (!wake) {
      setError(
        mode === "date"
          ? t("dialogs:customSnooze.invalidDate")
          : t("dialogs:customSnooze.invalidDuration"),
      );
      return;
    }
    closeCustomSnooze();
    // Several threads (a multi-select, ADR-146) go to each computer on its
    // own, with one Undo and one notice for any that did not snooze.
    if (threadIds.length > 1) {
      void runBulkThreadAction("snooze", threadIds, { until: wake.toISOString() });
    } else {
      for (const threadId of threadIds) void snoozeThread(threadId, wake.toISOString());
    }
  };
  const unitLabel = (value: Unit) => t(`dialogs:customSnooze.units.${value}`);

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) closeCustomSnooze();
      }}
    >
      <DialogContent size="sm">
        <form
          className="contents"
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          <DialogHeader>
            <DialogTitle>{t("dialogs:customSnooze.title")}</DialogTitle>
            <DialogDescription>{t("dialogs:customSnooze.description")}</DialogDescription>
          </DialogHeader>
          <DialogBody className="gap-4">
            <SegmentedControl
              width="full"
              aria-label={t("dialogs:customSnooze.mode")}
              value={mode}
              onValueChange={(value) => {
                if (value === "date" || value === "duration") setMode(value);
                setError(null);
              }}
            >
              <SegmentedControlItem value="date">
                {t("dialogs:customSnooze.dateMode")}
              </SegmentedControlItem>
              <SegmentedControlItem value="duration">
                {t("dialogs:customSnooze.durationMode")}
              </SegmentedControlItem>
            </SegmentedControl>
            {mode === "date" ? (
              <div className="grid grid-cols-2 gap-3">
                <label className="q-stack-label" htmlFor={`${id}-date`}>
                  <span>{t("dialogs:customSnooze.date")}</span>
                  <input
                    id={`${id}-date`}
                    className="q-input"
                    type="date"
                    required
                    min={localSnoozeDate(new Date())}
                    value={date}
                    onChange={(event) => {
                      setDate(event.target.value);
                      setError(null);
                    }}
                  />
                </label>
                <label className="q-stack-label" htmlFor={`${id}-time`}>
                  <span>{t("dialogs:customSnooze.time")}</span>
                  <input
                    id={`${id}-time`}
                    className="q-input"
                    type="time"
                    required
                    value={time}
                    onChange={(event) => {
                      setTime(event.target.value);
                      setError(null);
                    }}
                  />
                </label>
              </div>
            ) : (
              <div className="grid grid-cols-2 gap-3">
                <label className="q-stack-label" htmlFor={`${id}-amount`}>
                  <span>{t("dialogs:customSnooze.amount")}</span>
                  <input
                    id={`${id}-amount`}
                    className="q-input q-num"
                    type="number"
                    inputMode="decimal"
                    min={0}
                    step="any"
                    required
                    value={amount}
                    onChange={(event) => {
                      setAmount(event.target.value);
                      setError(null);
                    }}
                  />
                </label>
                <div className="q-stack-label">
                  <span id={`${id}-unit`}>{t("dialogs:customSnooze.unit")}</span>
                  <ChipSelect<Unit>
                    block
                    label={t("dialogs:customSnooze.unit")}
                    value={unit}
                    options={(["minutes", "hours", "days"] as const).map((value) => ({
                      value,
                      label: unitLabel(value),
                    }))}
                    onChange={(value) => {
                      setUnit(value);
                      setError(null);
                    }}
                  />
                </div>
              </div>
            )}
            {error ? (
              <p role="alert" className="q-field-error m-0">
                {error}
              </p>
            ) : (
              <p className="q-field-note m-0" aria-live="polite">
                {preview
                  ? t("dialogs:customSnooze.wakes", {
                      when: formatDateTime(preview, {
                        weekday: "short",
                        month: "short",
                        day: "numeric",
                        hour: "2-digit",
                        minute: "2-digit",
                      }),
                    })
                  : " "}
              </p>
            )}
          </DialogBody>
          <DialogFooter className="phone:flex-wrap">
            <Button
              type="button"
              variant="ghost"
              className="sm:mr-auto phone:w-full phone:flex-none"
              onClick={() => {
                closeCustomSnooze();
                navigate({
                  kind: "placeholder",
                  surface: "settings",
                  path: routePath({
                    kind: "placeholder",
                    surface: "settings",
                    path: "/settings/threads",
                  }),
                });
              }}
            >
              <Settings2Icon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              {t("dialogs:customSnooze.editOptions")}
            </Button>
            <Button type="button" variant="ghost" onClick={closeCustomSnooze}>
              {t("common:cancel")}
            </Button>
            <Button type="submit">{t("menu.snooze")}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
