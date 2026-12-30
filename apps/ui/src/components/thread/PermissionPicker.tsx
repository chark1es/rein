import {
  MenuRadioGroup as MenuRadioGroupPrimitive,
  MenuRadioItem as MenuRadioItemPrimitive,
} from "@ui-sdk/react/menu";
import {
  ArrowRightIcon,
  FilePenLineIcon,
  HandIcon,
  ListChecksIcon,
  type LucideIcon,
  ShieldOffIcon,
} from "lucide-react";
import { type KeyboardEvent, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { BusyIcon } from "@/components/common/BusyIcon";
import { Menu, MenuContent, MenuNote, MenuTrigger } from "@/components/ui/menu";
import { Tip } from "@/components/ui/tooltip";
import type { RuntimeMode } from "@/gen";
import { focusBack } from "@/lib/focus";
import { type ModeChoice, modeLabel } from "@/lib/threadControls";
import { cn } from "@/lib/utils";

/** Each permission mode's glyph, in the trigger and in the row. */
export const MODE_ICONS: Record<RuntimeMode, LucideIcon> = {
  approval_required: HandIcon,
  auto_accept_edits: FilePenLineIcon,
  plan: ListChecksIcon,
  full_access: ShieldOffIcon,
};

/**
 * Left and Right move along the row. A menu moves with Up and Down only, and
 * this row reads across.
 */
function moveAcross(event: KeyboardEvent<HTMLDivElement>) {
  if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
  const items = Array.from(
    event.currentTarget.querySelectorAll<HTMLElement>('[role="menuitemradio"]'),
  );
  const index = items.indexOf(document.activeElement as HTMLElement);
  const rtl = getComputedStyle(event.currentTarget).direction === "rtl";
  const forward = (event.key === "ArrowRight") !== rtl;
  const next = items[index + (forward ? 1 : -1)];
  if (index < 0 || !next) return;
  event.preventDefault();
  event.stopPropagation();
  next.focus();
}

/** The modes whose hint the menu can show: every offered mode, and the current one. */
function hintModes(modes: readonly ModeChoice[], value: RuntimeMode): RuntimeMode[] {
  const offered = modes.map((mode) => mode.value);
  return offered.includes(value) ? offered : [...offered, value];
}

/**
 * The composer's permission control: the mode's glyph (and its name when it
 * is not the default), opening one segmented row of the modes the harness
 * offers. The hovered or focused mode is named under the row, with what it
 * lets the agent do.
 *
 * An agent that names no mode rein can map gets a note instead of a row: the
 * agent manages its own mode, and rein never offers one the daemon would
 * refuse.
 */
export function PermissionPicker({
  modes,
  value,
  pending,
  next = null,
  maybe = null,
  onChange,
  allowReselect = false,
  showLabel = true,
  open,
  onOpenChange,
  align = "end",
  side = "top",
  disabled = false,
  triggerClassName = "q-model",
  hiddenTrigger = false,
}: {
  /** The modes the harness offers; empty when the agent manages its own. */
  modes: readonly ModeChoice[];
  /** The mode in force: always the one that is named and checked. */
  value: RuntimeMode;
  /**
   * The mode asked for that the computer has not confirmed. The control keeps
   * its width and the name in force: the busy mark takes the icon's place, a
   * dashed line goes round it, and the tip and the menu name the mode.
   */
  pending?: RuntimeMode | null;
  /**
   * The mode the thread has, which the running turn may not have taken up: it
   * counts from the next turn. Shown as `pending` is, but nothing is busy.
   */
  next?: RuntimeMode | null;
  /**
   * The loosest mode the running turn may have, when nobody can say which one it
   * has. The control then says "maybe" and claims neither.
   */
  maybe?: RuntimeMode | null;
  onChange: (mode: RuntimeMode) => void;
  /** Drafts can turn the checked fallback or default into an explicit choice. */
  allowReselect?: boolean;
  /** Show the mode's name beside its glyph (it is always the accessible name). */
  showLabel?: boolean;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  align?: "start" | "end";
  side?: "top" | "bottom";
  disabled?: boolean;
  triggerClassName?: string;
  /**
   * The trigger is out of sight and out of the tab order, there only so the
   * permission shortcut opens the menu where no room is left for the control
   * (the phone composer's one row, ADR-165). Closing gives focus back to
   * where it was, not to the hidden trigger.
   */
  hiddenTrigger?: boolean;
}) {
  const { t } = useTranslation(["composer", "common"]);
  const descriptionId = useId();
  const changed = useRef(false);
  const [preview, setPreview] = useState<RuntimeMode | null>(null);
  const shown = preview ?? value;
  const Icon = MODE_ICONS[maybe ?? value] ?? HandIcon;
  const valueLabel = maybe ? t("controls.maybe", { mode: modeLabel(maybe) }) : modeLabel(value);
  /** What is to come after the mode in force, by its name. */
  const coming = pending ?? next;
  const changing = pending
    ? t("controls.changingTo", { mode: modeLabel(pending) })
    : next
      ? t("controls.fromNextTurn", { mode: modeLabel(next) })
      : null;
  const why = maybe ? t("controls.maybeWhy", { mode: modeLabel(next ?? value) }) : null;
  const name = [`${t("controls.permissions")}: ${valueLabel}`, why, changing]
    .filter(Boolean)
    .join(" · ");
  /** What had focus when the menu opened, for a hidden trigger to give it back. */
  const focusedBefore = useRef<HTMLElement | null>(null);

  return (
    <Menu
      {...(open === undefined ? {} : { open })}
      onOpenChange={(next, details) => {
        if (next) {
          changed.current = false;
        } else {
          setPreview(null);
          // The SDK skips onValueChange when the checked row is activated.
          if (allowReselect && details.reason === "item-press" && !changed.current) onChange(value);
        }
        if (next && document.activeElement instanceof HTMLElement) {
          focusedBefore.current = document.activeElement;
        }
        onOpenChange?.(next);
      }}
    >
      <Tip lazy label={name} disabled={hiddenTrigger}>
        <MenuTrigger
          className={hiddenTrigger ? "q-perm-anchor" : cn(triggerClassName, "shrink-0")}
          disabled={disabled}
          aria-label={name}
          tabIndex={hiddenTrigger ? -1 : undefined}
          aria-hidden={hiddenTrigger ? true : undefined}
          data-permission-trigger=""
          data-pending={pending ?? undefined}
          data-next={(!pending && next) || undefined}
          data-maybe={maybe ?? undefined}
        >
          {/* The same size as the icon it stands in for: nothing beside it moves. */}
          {pending ? (
            <BusyIcon className="s14 shrink-0" />
          ) : (
            <Icon className="q-icon s14 shrink-0" strokeWidth={1.5} aria-hidden />
          )}
          {showLabel ? <span className="truncate">{valueLabel}</span> : null}
        </MenuTrigger>
      </Tip>
      {/* The closing menu puts the focus on its trigger, whose name says it. One
          out of sight has no name to read, and the focus goes elsewhere. */}
      {hiddenTrigger ? (
        <span className="sr-only" aria-live="polite">
          {changing ?? why}
        </span>
      ) : null}
      <MenuContent
        side={side}
        align={align}
        className="w-68"
        {...(hiddenTrigger ? { finalFocus: () => focusBack(focusedBefore.current) } : {})}
      >
        <div className="grid gap-1.5 px-2 pt-1 pb-1.5">
          {/* One line while a change is on its way, so the row under it stays put. */}
          <div className="flex min-h-4 items-center gap-1 text-xs font-medium text-muted-foreground">
            {coming ? (
              <>
                <ArrowRightIcon
                  className="size-3 shrink-0 rtl:rotate-180"
                  strokeWidth={1.5}
                  aria-hidden
                />
                <span className={cn("font-normal", pending && "truncate")} data-asked-mode="">
                  {pending ? modeLabel(pending) : changing}
                </span>
              </>
            ) : (
              t("controls.permissions")
            )}
          </div>
          {why ? (
            <p className="m-0 text-xs text-muted-foreground" data-mode-unknown="">
              {why}
            </p>
          ) : null}
          {modes.length > 0 ? (
            <>
              <MenuRadioGroupPrimitive
                aria-label={t("controls.permissionMode")}
                value={value}
                onValueChange={(next: string) => {
                  changed.current = true;
                  onChange(next as RuntimeMode);
                }}
                className="flex rounded-md bg-muted p-0.5 dark:shadow-[inset_0_0_0_1px_var(--line)]"
                onKeyDown={moveAcross}
              >
                {modes.map((mode) => {
                  const ModeIcon = MODE_ICONS[mode.value];
                  return (
                    <MenuRadioItemPrimitive
                      key={mode.value}
                      value={mode.value}
                      label={mode.label}
                      aria-label={mode.label}
                      aria-describedby={`${mode.value === coming ? `${descriptionId}-changing ` : ""}${descriptionId}-${mode.value}`}
                      closeOnSelect
                      onPointerEnter={() => setPreview(mode.value)}
                      onPointerLeave={() => setPreview(null)}
                      onFocus={() => setPreview(mode.value)}
                      onBlur={() => setPreview(null)}
                      className={cn(
                        "flex h-7 flex-1 cursor-default items-center justify-center rounded-sm text-muted-foreground outline-none phone:h-10",
                        "data-checked:bg-card data-checked:text-foreground data-checked:shadow-[inset_0_0_0_1px_var(--input)]",
                        mode.value === coming &&
                          "text-foreground outline-1 -outline-offset-1 outline-input outline-dashed",
                        "data-highlighted:text-foreground not-data-checked:data-highlighted:bg-accent",
                        "focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-ring focus-visible:outline-solid",
                      )}
                    >
                      <ModeIcon className="size-3.5" strokeWidth={1.5} aria-hidden />
                    </MenuRadioItemPrimitive>
                  );
                })}
              </MenuRadioGroupPrimitive>
              {/* Every mode's name and hint share one cell, so the box is always
                  as tall as the longest hint. If it followed the hovered hint,
                  a one-line hint (Plan) would shrink the menu, the row would
                  slide out from under the pointer, the hint would switch back,
                  and the menu would resize over and over. */}
              <div className="grid min-h-9" aria-hidden data-mode-hints="">
                {hintModes(modes, value).map((mode) => (
                  <div
                    key={mode}
                    className={cn("col-start-1 row-start-1", mode !== shown && "invisible")}
                    data-shown={mode === shown ? "" : undefined}
                  >
                    <div className="text-sm text-foreground">{modeLabel(mode)}</div>
                    <div className="text-xs text-muted-foreground">
                      {t(`controls.modeHints.${mode}`)}
                    </div>
                  </div>
                ))}
              </div>
              {/* Every segment's description, for its aria-describedby. */}
              <div className="sr-only">
                {changing ? <span id={`${descriptionId}-changing`}>{changing}</span> : null}
                {modes.map((mode) => (
                  <span key={mode.value} id={`${descriptionId}-${mode.value}`}>
                    {t(`controls.modeHints.${mode.value}`)}
                  </span>
                ))}
              </div>
            </>
          ) : null}
        </div>
        {modes.length === 0 ? (
          <MenuNote>{t("controls.agentManagesMode", { mode: modeLabel(value) })}</MenuNote>
        ) : null}
      </MenuContent>
    </Menu>
  );
}
