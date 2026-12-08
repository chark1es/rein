/**
 * What this device is called on rein-connect (ADR-100).
 *
 * The desktop and phone apps ask their own shell (`device_info`): the
 * computer's host name ("DAPHOKINGPC"), the phone's model ("Pixel 9"),
 * "iPhone". Their WebView's user agent says only which browser engine the
 * shell embeds (Edge's WebView2 on Windows, Chrome's on Android), which is
 * how a desktop came to be called "rein · Edge", so it is never read for
 * them. The browser has no shell to ask, so it is named after the browser
 * and the system it runs on: "Chrome on Windows", "Safari on iPhone".
 */

import { i18n } from "@/lib/i18n";

/** The name and platform label a device registers with. */
export type DeviceLabel = {
  name: string;
  /** `windows`, `macos`, `linux`, `android`, `ios` or `web`. */
  platform: string;
};

type ShellDeviceInfo = { name?: string | null; platform?: string | null };

type TauriInternals = {
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
};

function tauri(): TauriInternals | null {
  if (typeof window === "undefined") return null;
  const candidate = (window as unknown as { __TAURI_INTERNALS__?: TauriInternals })
    .__TAURI_INTERNALS__;
  return typeof candidate?.invoke === "function" ? candidate : null;
}

/** The browser a user agent names, or null when it is none we know. */
export function browserName(ua: string): string | null {
  if (/EdgA?\/|Edg\//.test(ua)) return "Edge";
  if (/OPR\/|Opera/.test(ua)) return "Opera";
  if (/SamsungBrowser\//.test(ua)) return "Samsung Internet";
  if (/Firefox\/|FxiOS\//.test(ua)) return "Firefox";
  if (/CriOS\//.test(ua)) return "Chrome";
  if (/Chrome\//.test(ua)) return "Chrome";
  if (/Safari\//.test(ua)) return "Safari";
  return null;
}

/** The system a user agent names, as a person would say it. */
export function systemName(ua: string, touchPoints = 0): string | null {
  if (/iPhone|iPod/.test(ua)) return "iPhone";
  // iPadOS reports a Mac, but a Mac has no touch screen.
  if (/iPad/.test(ua) || (/Macintosh/.test(ua) && touchPoints > 1)) return "iPad";
  if (/Android/.test(ua)) return "Android";
  if (/CrOS/.test(ua)) return "ChromeOS";
  if (/Windows/.test(ua)) return "Windows";
  if (/Macintosh|Mac OS X/.test(ua)) return "Mac";
  if (/Linux/.test(ua)) return "Linux";
  return null;
}

/** The platform label a user agent names. */
export function platformFromUserAgent(ua: string, touchPoints = 0): string {
  if (/Android/i.test(ua)) return "android";
  if (/iPhone|iPad|iPod/i.test(ua) || (/Macintosh/.test(ua) && touchPoints > 1)) return "ios";
  if (/Macintosh/i.test(ua)) return "macos";
  if (/Windows/i.test(ua)) return "windows";
  if (/Linux|CrOS/i.test(ua)) return "linux";
  return "web";
}

/** "Chrome on Windows", in the app's language; "Browser" parts it can't tell. */
export function browserDeviceName(ua: string, touchPoints = 0): string {
  const browser = browserName(ua) ?? i18n.t("settings:devices.autoName.browser");
  const system = systemName(ua, touchPoints);
  return system === null
    ? browser
    : i18n.t("settings:devices.autoName.browserOn", { browser, system });
}

/** A shell's name for a platform, when it reported no host name or model. */
function fallbackName(platform: string): string {
  switch (platform) {
    case "android":
      return i18n.t("settings:devices.autoName.androidPhone");
    case "ios":
      return "iPhone";
    case "macos":
      return "Mac";
    case "windows":
      return i18n.t("settings:devices.autoName.windowsPc");
    default:
      return i18n.t("settings:devices.autoName.computer");
  }
}

function userAgent(): string {
  return typeof navigator === "undefined" ? "" : navigator.userAgent;
}

function touchPoints(): number {
  return typeof navigator === "undefined" ? 0 : (navigator.maxTouchPoints ?? 0);
}

let cached: Promise<DeviceLabel> | null = null;

/**
 * This device's name and platform, asked once per page load. A shell that
 * can't answer (a build without the command) falls back to its platform's
 * plain name, never to the WebView's engine.
 */
export function deviceLabel(): Promise<DeviceLabel> {
  cached ??= readDeviceLabel();
  return cached;
}

async function readDeviceLabel(): Promise<DeviceLabel> {
  const shell = tauri();
  if (shell === null) {
    return {
      name: browserDeviceName(userAgent(), touchPoints()),
      platform: platformFromUserAgent(userAgent(), touchPoints()),
    };
  }
  // The platform the shell was built for; the user agent only stands in
  // until it answers, and for a build without the command.
  let platform = platformFromUserAgent(userAgent(), touchPoints());
  try {
    const info = await shell.invoke<ShellDeviceInfo>("device_info");
    if (info?.platform) platform = info.platform;
    const name = info?.name?.trim();
    if (name) return { name, platform };
  } catch {
    // An older shell: fall through to the platform's name.
  }
  return { name: fallbackName(platform), platform };
}

/** Forgets the answer between tests. */
export function resetDeviceLabelForTests(): void {
  cached = null;
}
