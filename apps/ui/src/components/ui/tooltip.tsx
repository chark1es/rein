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

/**
 * A button that says why it does nothing now. With a `reason` it is
 * `aria-disabled` and ignores presses: a natively disabled button takes no focus
 * and, in some browsers, no pointer, so nobody would find the reason. Without one
 * it is an ordinary button, with `tip` for what it does.
 */
function HeldButton({
  reason,
  tip,
  command,
  side,
  disabled,
  onClick,
  ...props
}: React.ComponentProps<"button"> & {
  reason: string | null;
  tip?: string | undefined;
  command?: CommandId | undefined;
  side?: TipProps["side"];
}) {
  const held = reason !== null;
  return (
    <Tip
      lazy
      label={reason ?? tip}
      command={held ? undefined : command}
      disabled={!held && !tip}
      {...(side ? { side } : {})}
    >
      <button
        type="button"
        {...props}
        disabled={!held && disabled}
        aria-disabled={held || undefined}
        onClick={(event) => {
          if (held) event.preventDefault();
          else onClick?.(event);
        }}
      />
    </Tip>
  );
}

/**
 * A tooltip on a button that is natively disabled much of the time and still has
 * something to say then (Send, off until there is something to send). The spot
 * around it takes the pointer; the button keeps its own description.
 */
function SpotTip({
  label,
  command,
  side = "top",
  children,
}: {
  label: string | null;
  command?: CommandId | undefined;
  side?: TipProps["side"];
  children: React.ReactElement;
}) {
  const [open, setOpen] = React.useState(false);
  return (
    <Tooltip type="description" onOpenChange={setOpen} {...(label ? {} : { disabled: true })}>
      <TooltipTrigger render={<span className="q-tip-spot" />}>{children}</TooltipTrigger>
      {open && label ? (
        <TooltipContent side={side}>
          <span className="min-w-0">{label}</span>
          {command ? <ShortcutCaps command={command} /> : null}
        </TooltipContent>
      ) : null}
    </Tooltip>
  );
}

/** Text that ellipsizes, with a tooltip of the full value only while it is cut off. */
function TruncatedText({
  children,
  className,
  render,
}: {
  children: string;
  className?: string;
  render?: React.ReactElement;
}) {
  const ref = React.useRef<HTMLElement | null>(null);
  return (
    <Tooltip
      type="label"
      onOpenChange={(open, details) => {
        const node = ref.current;
        if (open && node && node.scrollWidth <= node.clientWidth) details.cancel();
      }}
    >
      <TooltipTrigger
        ref={ref as React.Ref<HTMLButtonElement>}
        render={render ?? <span />}
        className={cn("block min-w-0 truncate", className)}
      >
        {children}
      </TooltipTrigger>
      <TooltipContent side="bottom" align="start">
        {children}
      </TooltipContent>
    </Tooltip>
  );
}

/**
 * A tooltip naming a control only while a narrow toolbar has collapsed its
 * text label (marked `.q-clabel`) away; with the label on screen it stays shut.
 * With a `reason` (why the control does nothing now) it opens at any width and
 * says that instead. One wrapper for both, so the control stays mounted, and
 * keeps the focus, when it goes from one to the other.
 */
function CollapsedLabelTip({
  label,
  reason = null,
  children,
}: {
  label: string;
  reason?: string | null;
  children: React.ReactElement;
}) {
  const ref = React.useRef<HTMLElement | null>(null);
  // Mounted only while open: the label is already on the page, once.
  const [open, setOpen] = React.useState(false);
  return (
    <Tooltip
      {...(reason ? { type: "description" as const } : {})}
      onOpenChange={(next, details) => {
        const text = ref.current?.querySelector(".q-clabel");
        if (!reason && next && text && text.getBoundingClientRect().width > 1) {
          details.cancel();
          return;
        }
        setOpen(next);
      }}
    >
      <TooltipTrigger ref={ref as React.Ref<HTMLButtonElement>} render={children} />
      {open ? <TooltipContent side="bottom">{reason ?? label}</TooltipContent> : null}
    </Tooltip>
  );
}

export {
  CollapsedLabelTip,
  HeldButton,
  SpotTip,
  Tip,
  type TipProps,
  Tooltip,
  TooltipContent,
  TooltipTrigger,
  TruncatedText,
};
