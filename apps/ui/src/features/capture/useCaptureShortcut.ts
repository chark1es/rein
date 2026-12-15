import { useEffect, useState } from "react";

import { windowCaptureBridge } from "@/lib/platform/windowCapture";

import { type CaptureShortcutState, captureShortcutState } from "./shortcut";

/**
 * Where the window capture shortcut stands in this desktop app (ADR-154),
 * for the Keyboard shortcuts dialog: live, waiting for the Wayland desktop,
 * clashing with a rein command, unreadable, or unavailable. Null elsewhere
 * and while capture is off.
 */
export function useCaptureShortcut(active: boolean): CaptureShortcutState | null {
  const [shortcut, setShortcut] = useState<CaptureShortcutState | null>(null);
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
            const state = captureShortcutState(status);
            setShortcut(state.kind === "off" ? null : state);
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
