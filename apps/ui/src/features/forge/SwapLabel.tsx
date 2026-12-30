import { type ComponentProps, useState } from "react";

export { SwapLabel } from "@/components/common/SwapLabel";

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
