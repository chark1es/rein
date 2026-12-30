import type * as React from "react";
import { useEffect, useState } from "react";

import { cn } from "@/lib/utils";

/**
 * One placeholder bar. It is the `q-skel` fill with the 1.6 s opacity pulse
 * (static at 70% under reduced motion, see quiet.css). `shape` picks the
 * corner treatment: `line` for text, `block` for cards and inputs, `circle`
 * for avatars, orbs and status dots. It renders a `span` (block-level via
 * CSS) so it is valid inside text containers such as `<p>` and buttons.
 */
function Skeleton({
  className,
  shape = "line",
  width,
  height,
  style,
  ...props
}: React.ComponentProps<"span"> & {
  shape?: "line" | "block" | "circle";
  width?: number | string | undefined;
  height?: number | string | undefined;
}) {
  return (
    <span
      data-slot="skeleton"
      aria-hidden="true"
      className={cn(
        "q-skel q-skel-bar",
        shape === "circle" && "q-skel-circle",
        shape === "block" && "q-skel-block",
        className,
      )}
      style={{ width, height, ...style }}
      {...props}
    />
  );
}

/** How long a load runs before its placeholders show (matches `q-skel-wait`). */
export const LOADING_DELAY_MS = 180;

/**
 * The visually hidden `role="status"` that names a load. It mounts empty and
 * gets its text after `delayMs` (default 180 ms): a live region announces
 * changes, not the text it was created with, and a load that ends sooner
 * announces nothing. Place it beside the busy content, never inside an
 * `aria-busy` element.
 */
function LoadingAnnouncement({
  label,
  delayMs = LOADING_DELAY_MS,
}: {
  label: string;
  delayMs?: number | undefined;
}) {
  const [announced, setAnnounced] = useState(delayMs <= 0);
  useEffect(() => {
    if (delayMs <= 0) {
      setAnnounced(true);
      return;
    }
    const timer = window.setTimeout(() => setAnnounced(true), delayMs);
    return () => window.clearTimeout(timer);
  }, [delayMs]);
  return (
    <span role="status" className="sr-only">
      {announced ? label : ""}
    </span>
  );
}

/**
 * The accessible wrapper for every loading placeholder.
 *
 * - The placeholder area is `aria-busy` and its bars are hidden from assistive
 *   tech.
 * - The name of what is loading goes to a visually hidden `role="status"`
 *   element that sits beside the busy area, not inside it, so `aria-busy`
 *   never holds the announcement back. It mounts empty and gets its text after
 *   the same 180 ms the bars wait: a live region announces changes, not the
 *   text it was created with, and a fast load announces nothing at all.
 * - The bars only appear after that delay (`q-skel-wait`), so a fast load
 *   never flashes. Passing `delayMs` lets a skeleton handed off from chunk
 *   loading to data loading keep the remaining wait without restarting it.
 */
function LoadingState({
  label,
  className,
  bodyClassName,
  inline = false,
  delayMs = LOADING_DELAY_MS,
  children,
  ...props
}: Omit<React.ComponentProps<"div">, "children"> & {
  label: string;
  bodyClassName?: string;
  /** Render spans, for a placeholder inside a `<p>` or other text container. */
  inline?: boolean;
  /** Remaining reveal delay in ms; defaults to 180 ms. */
  delayMs?: number | undefined;
  children: React.ReactNode;
}) {
  const Outer = inline ? "span" : "div";
  const Body = inline ? "span" : "div";
  const clampedDelay = Math.max(0, Math.round(delayMs));
  const delayStyle =
    clampedDelay !== LOADING_DELAY_MS ? { animationDelay: `${clampedDelay}ms` } : undefined;
  return (
    <Outer className={className} {...props}>
      <LoadingAnnouncement label={label} delayMs={clampedDelay} />
      <Body
        aria-busy="true"
        className={cn("q-skel-wait", inline && "block", bodyClassName)}
        style={delayStyle}
      >
        {children}
      </Body>
    </Outer>
  );
}

/**
 * For a settings group drawn with stand-in values while the real ones are read:
 * spread on the group. Its headings, words and rows are the real ones, so it has
 * its final size from the start, which bars of a guessed height never have. A
 * control shows its shape and not the value, and nothing in it can be used
 * (`[data-held]`, settings.css). Pass what is true of a new computer, since that is
 * what most answers say, and never let it go on after a read that failed.
 */
function heldProps(waiting: boolean) {
  // Hidden as well as inert: a stand-in is never read out as the setting.
  return waiting
    ? { "data-held": "", "aria-busy": true as const, "aria-hidden": true as const, inert: true }
    : {};
}

/**
 * A settings group (`.q-group`) that stands in its final shape while `waiting`
 * (`heldProps`). The name of what is read is said beside it, since nothing inside
 * an inert part is.
 */
function HeldGroup({
  waiting,
  label,
  className,
  ...props
}: React.ComponentProps<"div"> & { waiting: boolean; label: string }) {
  return (
    <>
      {waiting ? <LoadingAnnouncement label={label} /> : null}
      <div className={cn("q-group", className)} {...heldProps(waiting)} {...props} />
    </>
  );
}

/** A few lines of body text. */
function SkeletonText({ lines = 2, className }: { lines?: number; className?: string }) {
  return (
    <div className={cn("q-skel-text", className)}>
      {Array.from({ length: lines }, (_, index) => (
        <Skeleton
          // biome-ignore lint/suspicious/noArrayIndexKey: static placeholder lines
          key={index}
          width={index === lines - 1 && lines > 1 ? "58%" : "92%"}
          height={10}
        />
      ))}
    </div>
  );
}

const FIELD_WIDTHS = ["44%", "58%", "36%", "52%"];

/**
 * Settings rows shaped like `.q-field`: a label with its hint on the left and
 * a control on the right (`control` picks a button, a switch, a text input or
 * nothing).
 */
function SkeletonFields({
  rows = 2,
  control = "button",
}: {
  rows?: number;
  control?: "button" | "switch" | "input" | "none";
}) {
  return (
    <>
      {FIELD_WIDTHS.slice(0, rows).map((width) => (
        <div key={width} className="q-field">
          <div className="lab q-skel-text" style={{ flex: 1, gap: 7 }}>
            <Skeleton width={width} height={10} />
            <Skeleton width="72%" height={8} />
          </div>
          {/* Controls sit in `.ctl` like the real ones, so the responsive row
              rules (stacking, the lone-switch row on a phone) apply alike. */}
          {control === "button" ? (
            <div className="ctl" style={{ flex: "0 1 auto" }}>
              <Skeleton shape="block" width={72} height={28} />
            </div>
          ) : null}
          {control === "input" ? (
            <div className="ctl">
              <Skeleton shape="block" width="100%" height={30} />
            </div>
          ) : null}
          {control === "switch" ? (
            <div className="ctl" style={{ flex: "0 1 auto" }}>
              <span data-slot="switch-skeleton">
                <Skeleton shape="block" className="q-skel-switch" />
              </span>
            </div>
          ) : null}
        </div>
      ))}
    </>
  );
}

/** A switch that is still reading its value: the toggle's own footprint. */
function SwitchSkeleton({ label }: { label: string }) {
  return (
    <LoadingState label={label} data-slot="switch-skeleton">
      <Skeleton shape="block" className="q-skel-switch" />
    </LoadingState>
  );
}

export {
  HeldGroup,
  heldProps,
  LoadingAnnouncement,
  LoadingState,
  Skeleton,
  SkeletonFields,
  SkeletonText,
  SwitchSkeleton,
};
