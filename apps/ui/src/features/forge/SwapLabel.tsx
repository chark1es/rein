import { type ComponentProps, type ReactNode, useState } from "react";
import "./SwapLabel.css";

/**
 * The words of a button that says something else while it works. All of them
 * are laid out in one cell, so the button is as wide as the longest from the
 * start; only the one at `on` is seen or read out.
 */
export function SwapLabel({ on, labels }: { on: number; labels: readonly ReactNode[] }) {
  return (
    <span className="q-swap q-swap-label">
      {labels.map((label, index) => (
        <span
          // biome-ignore lint/suspicious/noArrayIndexKey: a fixed list, told apart by place
          key={index}
          className="q-swap-i"
          data-on={index === on || undefined}
          aria-hidden={index !== on || undefined}
        >
          {label}
        </span>
      ))}
    </span>
  );
}

/**
 * A button that never drops the keyboard's focus. A browser takes the focus
 * from a button that turns itself off, so one that has it stays focusable and
 * says that it is off instead, until the person moves on.
 */
export function ActButton({
  busy = false,
  disabled = false,
  onClick,
  onFocus,
  onBlur,
  ...props
}: ComponentProps<"button"> & { busy?: boolean }) {
  const [focused, setFocused] = useState(false);
  const off = busy || disabled;
  return (
    <button
      type="button"
      {...props}
      disabled={off && !focused}
      aria-disabled={(off && focused) || undefined}
      aria-busy={busy || undefined}
      data-disabled={off || undefined}
      onFocus={(event) => {
        setFocused(true);
        onFocus?.(event);
      }}
      onBlur={(event) => {
        // A window that loses the focus gives it back to the same button.
        if (document.activeElement !== event.currentTarget) setFocused(false);
        onBlur?.(event);
      }}
      onClick={(event) => {
        if (off) event.preventDefault();
        else onClick?.(event);
      }}
    />
  );
}
