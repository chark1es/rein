import { ChevronDownIcon, ChevronRightIcon } from "lucide-react";
import { Fragment, type ReactNode, useState } from "react";

import {
  Menu,
  MenuContent,
  MenuGroupLabel,
  MenuRadioGroup,
  MenuRadioItem,
  MenuSeparator,
  MenuTrigger,
} from "@/components/ui/menu";
import { Tip } from "@/components/ui/tooltip";
import { cn } from "@/lib/utils";

/** One choice: a harness, a configured agent, a host. */
export type CompactPickerOption = {
  value: string;
  label: string;
  /** Shown but not choosable, with `hint` saying why. */
  disabled?: boolean;
  hint?: string;
  /** A face or glyph before the name, in the menu row. */
  icon?: ReactNode;
};

/** A titled run of options, such as the built-in harnesses, then configured agents. */
export type CompactPickerGroup = { key: string; label: string; options: CompactPickerOption[] };

/**
 * A single choice in the same compact style as the composer's model, effort
 * and permission triggers: the chosen option's name, and a short menu of the
 * options in titled groups. The new-thread draft uses it for the harness
 * (built-in harnesses, then configured ACP agents) and the host.
 */
export function CompactPicker({
  groups,
  value,
  onChange,
  label,
  placeholder,
  kind,
  align = "end",
  side = "top",
  disabled = false,
  triggerClassName = "q-model",
  open: openProp,
  onOpenChange,
  leading,
  format,
  chevron = "down",
}: {
  groups: readonly CompactPickerGroup[];
  /** The chosen option's value; "" when none. */
  value: string;
  onChange: (value: string) => void;
  /** Accessible name of the trigger and the menu: "Harness". */
  label: string;
  /** Shown while nothing is chosen (nothing detected yet). */
  placeholder: string;
  /** Names the control for styling and tests: `data-picker="<kind>"`. */
  kind: string;
  align?: "start" | "end";
  side?: "top" | "bottom";
  disabled?: boolean;
  triggerClassName?: string;
  /** Controlled open state, for a picker chord that opens the menu. */
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  /** An icon before the chosen option's name. */
  leading?: ReactNode;
  /** The trigger's text for the chosen option's name ("on atlas"); its accessible name keeps the name. */
  format?: (text: string) => string;
  /** A right chevron says the choice opens somewhere else, as T3's phone controls do. */
  chevron?: "down" | "right";
}) {
  const [ownOpen, setOwnOpen] = useState(false);
  const open = openProp ?? ownOpen;
  const setOpen = (next: boolean) => {
    if (openProp === undefined) setOwnOpen(next);
    onOpenChange?.(next);
  };
  const shown = groups.flatMap((group) => group.options).find((option) => option.value === value);
  const text = shown?.label ?? placeholder;
  // What the trigger shows; its accessible name holds it whole (WCAG 2.5.3).
  const visible = shown && format ? format(text) : text;
  const offered = groups.filter((group) => group.options.length > 0);

  return (
    <Menu open={open} onOpenChange={setOpen}>
      <Tip lazy label={text}>
        <MenuTrigger
          className={cn(triggerClassName, "min-w-0 shrink")}
          disabled={disabled || offered.length === 0}
          aria-label={`${label}: ${visible}`}
          data-picker={kind}
        >
          {leading}
          <span className={cn("min-w-0 truncate", !shown && "text-muted-foreground")}>
            {visible}
          </span>
          {chevron === "right" ? (
            <ChevronRightIcon className="q-icon s14 shrink-0" strokeWidth={1.5} aria-hidden />
          ) : (
            <ChevronDownIcon
              className={cn("q-icon s14 shrink-0", open && "q-rot180")}
              strokeWidth={1.5}
              aria-hidden
            />
          )}
        </MenuTrigger>
      </Tip>
      <MenuContent side={side} align={align} className="w-56">
        <MenuRadioGroup value={value} onValueChange={(next: string) => onChange(next)}>
          {offered.map((group, index) => (
            <Fragment key={group.key}>
              {index > 0 ? <MenuSeparator /> : null}
              <MenuGroupLabel>{group.label}</MenuGroupLabel>
              {group.options.map((option) => (
                <MenuRadioItem
                  key={option.value}
                  value={option.value}
                  label={option.label}
                  disabled={option.disabled}
                  title={option.hint}
                  closeOnSelect
                >
                  {option.icon ? (
                    // One line: the face, the name, and the hint at the end.
                    <span className="flex min-w-0 items-center gap-2">
                      {option.icon}
                      <span className="truncate">{option.label}</span>
                      {option.hint ? (
                        <span className="ms-auto truncate ps-3 text-xs text-muted-foreground">
                          {option.hint}
                        </span>
                      ) : null}
                    </span>
                  ) : (
                    <span className="truncate">{option.label}</span>
                  )}
                  {option.hint && !option.icon ? (
                    <span className="ms-auto truncate ps-3 text-xs text-muted-foreground">
                      {option.hint}
                    </span>
                  ) : null}
                </MenuRadioItem>
              ))}
            </Fragment>
          ))}
        </MenuRadioGroup>
      </MenuContent>
    </Menu>
  );
}
