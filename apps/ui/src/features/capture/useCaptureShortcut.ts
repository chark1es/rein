import { useEffect, useState } from "react";

import { windowCaptureBridge } from "@/lib/platform/windowCapture";

/**
 * The window capture shortcut while capture is on in this desktop app
 * (ADR-154), for the Keyboard shortcuts dialog; null elsewhere or when off.
 */
export function useCaptureShortcut(active: boolean): string | null {
  const [shortcut, setShortcut] = useState<string | null>(null);
  useEffect(() => {
    if (!active) return;
    let cancelled = false;
    void windowCaptureBridge()
      .then((bridge) => bridge?.status())
      .then((status) => {
        if (cancelled) return;
        setShortcut(status?.supported && status.settings.enabled ? status.settings.shortcut : null);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [active]);
  return shortcut;
}
