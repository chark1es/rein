import { isDemoMode } from "@/features/demo/demoMode";
import { i18n } from "@/lib/i18n";
import type { DeviceAlertsState } from "./devicePush";

/**
 * One sentence about the phone's real notification state, or `null` while the
 * phone is still being read (the settings row shows a placeholder line).
 */
export function deviceStatusLine(
  device: DeviceAlertsState | null,
  signedIn: boolean,
): string | null {
  // The demo account (ADR-069) has no relay to register this phone with.
  if (isDemoMode()) return i18n.t("shell:demo.unavailable");
  if (!signedIn) return i18n.t("settings:notifications.device.signIn");
  if (device === null) return null;
  if (device.available === false) return i18n.t("settings:notifications.device.unavailable");
  if (device.available === null) return i18n.t("settings:notifications.device.checkFailed");
  if (device.permission === "denied") return i18n.t("settings:notifications.device.blocked");
  if (device.permission === "default") return i18n.t("settings:notifications.device.willAsk");
  if (device.enabled && device.registered) {
    return i18n.t("settings:notifications.device.registered");
  }
  if (device.enabled) return i18n.t("settings:notifications.device.unconfirmed");
  return i18n.t("settings:notifications.device.off");
}

/**
 * What this Connect server's push sender state means, or `null` when it is
 * fine or not yet known.
 *
 * A failed status call is not evidence that the server has no sender; saying
 * so would send the person to their operator for the wrong reason.
 */
export function deviceAvailabilityNote(device: DeviceAlertsState | null): string | null {
  if (device === null) return null;
  if (device.configured === false) {
    return i18n.t("settings:notifications.device.noSender");
  }
  if (device.configured === null && device.error !== null) {
    return i18n.t("settings:notifications.device.senderUnknown");
  }
  return null;
}

/**
 * Whether the device switch can be flipped right now.
 *
 * An unknown answer (`available === null`) is not a build without push, so
 * the switch stays usable and the person can try again.
 */
export function deviceToggleUsable(
  device: DeviceAlertsState | null,
  signedIn: boolean,
  busy: boolean,
): boolean {
  if (isDemoMode() || !signedIn || device === null || busy) return false;
  return device.available !== false && device.permission !== "denied";
}
