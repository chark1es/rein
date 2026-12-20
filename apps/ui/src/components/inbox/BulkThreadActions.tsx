import {
  AlarmClockIcon,
  AlarmClockOffIcon,
  CircleCheckIcon,
  type LucideIcon,
  PinIcon,
  PinOffIcon,
  RotateCcwIcon,
  XIcon,
} from "lucide-react";
import { type ReactNode, useMemo } from "react";
import { useTranslation } from "react-i18next";

import {
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuNote,
  MenuSeparator,
  MenuSub,
  MenuSubContent,
  MenuSubTrigger,
  MenuTrigger,
} from "@/components/ui/menu";
import { openCustomSnooze } from "@/features/threads/customSnooze";
import { settleManyAndAdvance } from "@/features/threads/flow";
import { useSnoozePresets } from "@/features/threads/lifecycleSettings";
import {
  clearThreadSelection,
  pickedThreadIds,
  useThreadSelection,
} from "@/features/threads/selection";
import { useNow } from "@/hooks/use-now";
import { pickSnoozePreset, resolveSnoozePresets } from "@/lib/snooze";
import {
  type AppState,
  fixedThreadId,
  getState,
  requestUnpinMany,
  runBulkThreadAction,
  summaryOf,
  threadDaemonNow,
  threadLifecycleFor,
  useApp,
} from "@/lib/store/appStore";
import { type BulkPlan, type BulkTarget, type BulkThreadAction, planBulk } from "@/lib/threadBulk";
import { snoozeWhen, useSnoozeLabel } from "./snoozeText";

/**
 * Runs one action on the picked threads it applies to, then clears the
 * selection (T3). Settle moves past the open thread when it is among them;
 * Unpin asks first when this device wants that, as one thread's menu does,
 * and the selection stays until the person confirms, so Cancel keeps it.
 */
export function actOnPicked(
  action: BulkThreadAction,
  plan: BulkPlan,
  options: { until?: string } = {},
): void {
  const ids = plan[action];
  if (action === "unpin" && ids.length > 0 && requestUnpinMany(ids) === "asking") return;
  clearThreadSelection();
  if (ids.length === 0 || action === "unpin") return;
  if (action === "settle") void settleManyAndAdvance(ids);
  else void runBulkThreadAction(action, ids, options);
}

/**
 * The picked threads, in the list's order, and what each action would act on.
 * Each one is planned by its id fixed to its computer, and by that computer's
 * own daemon version, so the requests (and their Undo) reach the thread
 * picked whichever computer is in front when they go.
 */
export function pickedTargets(state: AppState = getState()): BulkTarget[] {
  const targets: BulkTarget[] = [];
  for (const key of pickedThreadIds()) {
    const thread = summaryOf(key, state);
    if (thread === undefined) continue;
    targets.push({
      id: fixedThreadId(key, state),
      thread,
      lifecycle: threadLifecycleFor(key, state),
    });
  }
  return targets;
}

function usePickedPlan(): { count: number; plan: BulkPlan } {
  const selection = useThreadSelection();
  const now = useNow();
  // Read from the latest list, so a row that changed on another device since
  // it was picked is planned as it is now; the computer in front and each
  // computer's daemon version decide where each request goes and its shape.
  const threads = useApp((state) => state.threads);
  const elsewhere = useApp((state) => state.elsewhere);
  const focus = useApp((state) => state.focus);
  const lifecycle = useApp((state) => state.threadLifecycle);
  // biome-ignore lint/correctness/useExhaustiveDependencies: the lists are the trigger; summaries are read through `summaryOf`.
  const targets = useMemo(() => pickedTargets(), [selection, threads, elsewhere, focus, lifecycle]);
  // Each thread's windows are measured on its own daemon's clock.
  const timed = targets.map((target) => ({
    ...target,
    daemonNow: threadDaemonNow(target.id, now),
  }));
  return { count: selection.keys.size, plan: planBulk(timed, { now }) };
}

/** "Settle" for all of them, "Settle (3)" when it applies to only some. */
function useCounted(count: number): (label: string, applies: number) => string {
  const { t } = useTranslation("sidebar");
  return (label, applies) =>
    applies > 0 && applies < count
      ? t("select.withCount", { action: label, count: applies })
      : label;
}

/** The configured snooze choices as menu items, acting on the picked threads. */
function SnoozeChoices({ plan }: { plan: BulkPlan }) {
  const { t } = useTranslation("sidebar");
  const now = useNow();
  const configured = useSnoozePresets();
  const presets = useMemo(() => resolveSnoozePresets(new Date(now), configured), [now, configured]);
  const snoozeLabel = useSnoozeLabel();
  return (
    <>
      {presets.map((preset) => (
        <MenuItem
          key={preset.id}
          trailing={snoozeWhen(preset)}
          onSelect={() => {
            const picked = pickSnoozePreset(presets, preset.id, new Date(), configured);
            if (picked) actOnPicked("snooze", plan, { until: picked.wake.toISOString() });
          }}
        >
          {snoozeLabel(preset)}
        </MenuItem>
      ))}
      <MenuItem
        onSelect={() => {
          const ids = plan.snooze;
          clearThreadSelection();
          openCustomSnooze(ids);
        }}
      >
        {t("menu.snoozeCustom")}
      </MenuItem>
    </>
  );
}

/**
 * A multi-select's menu (ADR-146), in place of one thread's when the row
 * right-clicked or its ⋯ is one of several picked rows: each action the
 * picked threads allow, with how many it applies to when not all, the
 * snooze choices, and Clear selection.
 */
export function BulkMenuItems() {
  const { t } = useTranslation("sidebar");
  const { count, plan } = usePickedPlan();
  const counted = useCounted(count);
  const item = (action: BulkThreadAction, icon: ReactNode, label: string): ReactNode =>
    plan[action].length > 0 ? (
      <MenuItem key={action} icon={icon} onSelect={() => actOnPicked(action, plan)}>
        {counted(label, plan[action].length)}
      </MenuItem>
    ) : null;
  const nothing = Object.values(plan).every((ids) => ids.length === 0);
  return (
    <>
      <MenuGroup>
        <MenuGroupLabel>{t("select.menuLabel", { count })}</MenuGroupLabel>
        {item("pin", <PinIcon />, t("drag.verbs.pin"))}
        {item("unpin", <PinOffIcon />, t("drag.verbs.unpin"))}
        {item("settle", <CircleCheckIcon />, t("drag.verbs.settle"))}
        {item("unsettle", <RotateCcwIcon />, t("drag.verbs.unsettle"))}
        {plan.snooze.length > 0 ? (
          <MenuSub>
            <MenuSubTrigger icon={<AlarmClockIcon />}>
              {counted(t("menu.snooze"), plan.snooze.length)}
            </MenuSubTrigger>
            <MenuSubContent className="min-w-52">
              <SnoozeChoices plan={plan} />
            </MenuSubContent>
          </MenuSub>
        ) : null}
        {item("wake", <AlarmClockOffIcon />, t("drag.verbs.wake"))}
        {nothing ? <MenuNote>{t("select.nothing")}</MenuNote> : null}
      </MenuGroup>
      <MenuSeparator />
      <MenuItem icon={<XIcon />} onSelect={clearThreadSelection}>
        {t("select.clear")}
      </MenuItem>
    </>
  );
}

/** One of the Select bar's actions: an icon over its word, as the tab bar's tabs are. */
function BarAction({
  icon: Icon,
  label,
  disabled,
  onClick,
}: {
  icon: LucideIcon;
  label: string;
  disabled: boolean;
  onClick?: () => void;
}) {
  return (
    <button type="button" className="q-ph-tab" disabled={disabled} onClick={onClick}>
      <Icon className="q-icon s24" size={24} strokeWidth={1.5} aria-hidden />
      <span>{label}</span>
    </button>
  );
}

/**
 * The phone's Select bar (ADR-146), in the tab bar's place while Select mode
 * is on: a close button and the count, then Settle, Snooze and Pin for the picked
 * threads. Each turns into its opposite (Un-settle, Wake, Unpin) when that is
 * all the picked threads allow, as T3's bar does.
 */
export function PhoneSelectBar() {
  const { t } = useTranslation("sidebar");
  const { count, plan } = usePickedPlan();
  const counted = useCounted(count);
  // The opposite only when it applies; otherwise a disabled Settle, so a
  // selection of running threads never reads Un-settle.
  const settle: BulkThreadAction =
    plan.settle.length === 0 && plan.unsettle.length > 0 ? "unsettle" : "settle";
  const pin: BulkThreadAction = plan.pin.length === 0 && plan.unpin.length > 0 ? "unpin" : "pin";
  const wake = plan.snooze.length === 0 && plan.wake.length > 0;
  return (
    <div className="q-ph-tabbar q-ph-selbar" role="toolbar" aria-label={t("select.bar")}>
      <button
        type="button"
        className="q-ph-selbar-done"
        aria-label={t("select.clear")}
        onClick={clearThreadSelection}
      >
        <XIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
      </button>
      <span className="q-ph-selbar-count q-num" aria-live="polite">
        {count > 0 ? t("select.count", { count }) : t("select.hint")}
      </span>
      <BarAction
        icon={settle === "settle" ? CircleCheckIcon : RotateCcwIcon}
        label={counted(t(`drag.verbs.${settle}`), plan[settle].length)}
        disabled={plan[settle].length === 0}
        onClick={() => actOnPicked(settle, plan)}
      />
      {wake ? (
        <BarAction
          icon={AlarmClockOffIcon}
          label={counted(t("drag.verbs.wake"), plan.wake.length)}
          disabled={false}
          onClick={() => actOnPicked("wake", plan)}
        />
      ) : (
        <Menu>
          <MenuTrigger className="q-ph-tab" disabled={plan.snooze.length === 0}>
            <AlarmClockIcon className="q-icon s24" size={24} strokeWidth={1.5} aria-hidden />
            <span>{counted(t("menu.snooze"), plan.snooze.length)}</span>
          </MenuTrigger>
          <MenuContent side="top" align="end" className="min-w-56">
            <MenuGroup>
              <MenuGroupLabel>{t("menu.snooze")}</MenuGroupLabel>
              <SnoozeChoices plan={plan} />
            </MenuGroup>
          </MenuContent>
        </Menu>
      )}
      <BarAction
        icon={pin === "pin" ? PinIcon : PinOffIcon}
        label={counted(t(`drag.verbs.${pin}`), plan[pin].length)}
        disabled={plan[pin].length === 0}
        onClick={() => actOnPicked(pin, plan)}
      />
    </div>
  );
}
