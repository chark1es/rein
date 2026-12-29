import { useLayoutEffect } from "react";
import { isPhoneApp } from "./phoneStart";
import { isIosApp, tauriInternals } from "./tauri";

let sent = false;

/** Let the first committed screen paint before lifting the native cover. */
export function usePhoneDrawn(ready: boolean): void {
  useLayoutEffect(() => {
    if (!ready || sent || (!isPhoneApp() && !isIosApp())) return;
    const shell = tauriInternals();
    if (!shell) return;
    let frame = requestAnimationFrame(() => {
      frame = requestAnimationFrame(() => {
        if (sent) return;
        sent = true;
        // Older builds have no cover and no command.
        void shell.invoke("ui_drawn").catch(() => undefined);
      });
    });
    return () => cancelAnimationFrame(frame);
  }, [ready]);
}
