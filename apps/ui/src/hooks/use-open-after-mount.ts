import { useLayoutEffect, useRef, useState } from "react";

type OpenChange<Details> = (open: boolean, details: Details) => void;

type OpenProps<Details> = {
  open?: boolean | undefined;
  defaultOpen?: boolean | undefined;
  onOpenChange?: OpenChange<Details> | undefined;
};

type PassedOpenProps<Details> = {
  open?: boolean;
  defaultOpen?: boolean;
  onOpenChange?: OpenChange<Details>;
};

/**
 * Lets a dialog or sheet that is rendered already open still animate in.
 *
 * UI SDK treats a popup whose first render is open as restored state (its
 * opener is "initial"): a sheet then appears at its open position with no
 * rise, and its close still slides, so open and close don't match. Most of
 * rein's sheets mount only when they are needed (`{open ? <Sheet defaultOpen>
 * : null}`), so every one of them popped in. This renders the first pass
 * closed and opens in a layout effect, before the browser paints, so the
 * popup opens the way a trigger would open it and nothing waits a frame.
 * Popups that start closed get their props back unchanged.
 */
export function useOpenAfterMount<Details>(props: OpenProps<Details>): PassedOpenProps<Details> {
  const startsOpen = useRef(props.open ?? props.defaultOpen ?? false).current;
  const [mounted, setMounted] = useState(!startsOpen);
  const [inner, setInner] = useState(props.defaultOpen ?? false);
  useLayoutEffect(() => {
    if (startsOpen) setMounted(true);
  }, [startsOpen]);
  const { open, defaultOpen, onOpenChange } = props;
  if (!startsOpen) {
    return {
      ...(open === undefined ? {} : { open }),
      ...(defaultOpen === undefined ? {} : { defaultOpen }),
      ...(onOpenChange === undefined ? {} : { onOpenChange }),
    };
  }
  const controlled = open !== undefined;
  return {
    open: mounted && (controlled ? open : inner),
    onOpenChange: (next, details) => {
      if (!controlled) setInner(next);
      onOpenChange?.(next, details);
    },
  };
}
