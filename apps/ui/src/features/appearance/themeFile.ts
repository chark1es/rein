import { customThemeFrom } from "@/lib/theme/appearance";
import type { CustomTheme } from "@/lib/theme/themeIds";

/**
 * Theme files (ADR-150): a custom theme exported as JSON and read back.
 * Only the Appearance settings use them, so they load with that page.
 */

/** The export format's marker, so an import can say what a file is not. */
export const THEME_FORMAT = "rein.theme";
export const THEME_VERSION = 1;

export type ImportResult =
  | { ok: true; theme: CustomTheme }
  | { ok: false; reason: "notJson" | "notTheme" | "newer" };

/** Reads an exported theme file. */
export function parseThemeJson(text: string): ImportResult {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return { ok: false, reason: "notJson" };
  }
  if (!value || typeof value !== "object") return { ok: false, reason: "notTheme" };
  const record = value as Record<string, unknown>;
  if (record.format !== THEME_FORMAT) return { ok: false, reason: "notTheme" };
  if (typeof record.version === "number" && record.version > THEME_VERSION) {
    return { ok: false, reason: "newer" };
  }
  const theme = customThemeFrom(record);
  return theme ? { ok: true, theme } : { ok: false, reason: "notTheme" };
}

/** The file a theme exports to. */
export function themeJson(theme: CustomTheme): string {
  return `${JSON.stringify(
    {
      format: THEME_FORMAT,
      version: THEME_VERSION,
      name: theme.name,
      light: theme.light,
      dark: theme.dark,
    },
    null,
    2,
  )}\n`;
}

/** The file name a theme exports to. */
export function themeFileName(theme: CustomTheme): string {
  return `${(theme.name || "rein-theme").replace(/[^\w.-]+/g, "-")}.json`;
}

/**
 * Saves a theme file through a temporary anchor. The anchor is on the page
 * and its URL lives on for a while, because WebKit (the Mac app, iOS) can
 * cancel a download whose blob URL is revoked in the same tick, as
 * MemorySettings and fileActions also allow for.
 */
export function downloadTheme(theme: CustomTheme): void {
  const blob = new Blob([themeJson(theme)], { type: "application/json" });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = themeFileName(theme);
  anchor.rel = "noopener";
  document.body.append(anchor);
  anchor.click();
  anchor.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}
