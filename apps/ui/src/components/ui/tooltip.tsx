import {
  TooltipContent as TooltipContentPrimitive,
  Tooltip as TooltipPrimitive,
  TooltipTrigger as TooltipTriggerPrimitive,
} from "@ui-sdk/react/tooltip";
import * as React from "react";

import { KeyCaps, ShortcutCaps } from "@/components/ui/kbd";
import { popupMotionClassName } from "@/components/ui/popover";
import type { CommandId } from "@/lib/keybindings";
import { cn } from "@/lib/utils";

const TOOLTIP_DELAY = 300;

function Tooltip({
  delay = TOOLTIP_DELAY,
  ...props
}: React.ComponentProps<typeof TooltipPrimitive>) {
  return <TooltipPrimitive delay={delay} {...props} />;
}

const TooltipTrigger = TooltipTriggerPrimitive;

function TooltipContent({
  className,
  sideOffset = 6,
  collisionPadding = 8,
  ...props
}: Omit<React.ComponentProps<typeof TooltipContentPrimitive>, "className"> & {
  className?: string;
}) {
  return (
    <TooltipContentPrimitive
      sideOffset={sideOffset}
      collisionPadding={collisionPadding}
      className={cn(
        "pointer-events-none inline-flex max-w-72 items-center gap-2 rounded-lg border border-border bg-popover px-2.5 py-1.5 text-xs text-pretty wrap-anywhere text-popover-foreground shadow-popup",
        popupMotionClassName,
        "data-instant:transition-none",
        className,
      )}
      {...props}
    />
  );
}

type TipProps = {
  /** What the control does, in a few words. */
  label: React.ReactNode;
  /** A rebindable command whose current keys to show. */
  command?: CommandId | undefined;
  /** Fixed keys to show, space-separated, when there is no command. */
  keys?: string | undefined;
  side?: React.ComponentProps<typeof TooltipContentPrimitive>["side"];
  /** Whether the tooltip names the control or only adds to its own name. */
  type?: "label" | "description";
  disabled?: boolean | undefined;
  /**
   * Mounted only while it shows: for a control that repeats down a list, or whose
   * own words are the tip's. It needs a name of its own. A screen reader hears a
   * tip in plain words all the same, when it says more than the name.
   */
  lazy?: boolean;
  /** With `lazy`: the tip only repeats, uncut, what the control already reads. */
  silent?: boolean;
  /** The control. It keeps its own element, props and children. */
  children: React.ReactElement;
};

/** A tooltip on an existing control, with its shortcut when it has one. */
function Tip({
  label,
  command,
  keys,
  side = "bottom",
  type,
  disabled,
  lazy = false,
  silent = false,
  children,
}: TipProps) {
  const [open, setOpen] = React.useState(false);
  const own = children.props as { "aria-label"?: string; "aria-description"?: string };
  const said =
    lazy && !silent && !disabled && typeof label === "string" && !own["aria-label"]?.includes(label)
      ? (own["aria-description"] ?? label)
      : undefined;
  return (
    <Tooltip
      {...(type ? { type } : lazy ? { type: "description" as const } : {})}
      {...(disabled ? { disabled } : {})}
      {...(lazy ? { onOpenChange: setOpen } : {})}
    >
      <TooltipTrigger render={children} {...(said ? { "aria-description": said } : {})} />
      {!lazy || open ? (
        <TooltipContent side={side}>
          <span className="min-w-0">{label}</span>
          {command ? <ShortcutCaps command={command} /> : keys ? <KeyCaps value={keys} /> : null}
        </TooltipContent>
      ) : null}
    </Tooltip>
  );
}

export { Tip, type TipProps, Tooltip, TooltipContent, TooltipTrigger };
