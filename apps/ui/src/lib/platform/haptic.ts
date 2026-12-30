import { isPhoneApp } from "./phoneStart";
import { tauriInternals } from "./tauri";

type HapticKind = "selection" | "impact" | "success" | "error";

/** Never hold a gesture up for feedback. Older phone shells have no command. */
export function haptic(kind: HapticKind): void {
  if (!isPhoneApp()) return;
  void tauriInternals()
    ?.invoke("haptic", { kind })
    .catch(() => undefined);
}
