import { useEffect, useState } from "react";

import { windowCaptureBridge } from "@/lib/platform/windowCapture";

/** The capture shortcut as the dialog shows it. */
export type LiveCaptureShortcut = {
  /** rein's chord form. */
  chord: string;
  /** Wayland: how the desktop describes the trigger it bound, if it said. */
  desktop: string | null;
};

/**
 * The window capture shortcut while it works in this desktop app (ADR-154),
 * for the Keyboard shortcuts dialog; null elsewhere, when off, or when the
 * OS or the desktop did not take it.
 */
export function useCaptureShortcut(active: boolean): LiveCaptureShortcut | null {
  const [shortcut, setShortcut] = useState<LiveCaptureShortcut | null>(null);
  useEffect(() => {
    if (!active) return;
    let cancelled = false;
    let stop: (() => void) | null = null;
    void windowCaptureBridge().then(async (bridge) => {
      if (!bridge || cancelled) return;
      const read = () =>
        void bridge
          .status()
          .then((status) => {
            if (cancelled) return;
            const error = status.shortcut_error;
            const live =
              status.supported &&
              status.settings.enabled &&
              error !== "taken" &&
              error !== "declined" &&
              error !== "portal_unavailable";
            setShortcut(
              live
                ? { chord: status.settings.shortcut, desktop: status.bound_trigger ?? null }
                : null,
            );
          })
          .catch(() => undefined);
      read();
      // The portal answers later; the dialog follows what it said.
      const unlisten = await bridge.onStatus(read);
      if (cancelled) unlisten();
      else stop = unlisten;
    });
    return () => {
      cancelled = true;
      stop?.();
    };
  }, [active]);
  return shortcut;
}
