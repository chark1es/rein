import { useSyncExternalStore } from "react";

import { isHex } from "./color";
import {
  BUILT_IN_THEMES,
  type CustomTheme,
  type Mode,
  type PaletteId,
  paletteCodeTheme,
  paletteCss,
  paletteThemeColor,
  SEED_KEYS,
  type Seeds,
  THEME_FORMAT,
  THEME_VERSION,
} from "./palette";

/**
 * This device's appearance beyond light and dark (ADR-150): the theme, the
 * person's own theme, custom CSS and the title bar tint. Everything here is
 * saved per device in local storage, like `rein.theme`; a computer's colour
 * lives on its daemon instead (`machineColors.ts`).
 *
 * public/theme-boot.js reads `rein.themeBoot`, a copy of what to put on the
 * page that this module writes on every change, so a reload paints the right
 * theme before the app's script runs.
 */

export const KEYS = {
  palette: "rein.palette",
  custom: "rein.customTheme",
  css: "rein.customCss",
  cssOn: "rein.customCssOn",
  tint: "rein.titlebarTint",
  boot: "rein.themeBoot",
} as const;

/** The element ids theme-boot.js and this module share. */
export const PALETTE_STYLE_ID = "rein-palette";
export const CUSTOM_CSS_STYLE_ID = "rein-custom-css";

/** Largest custom CSS kept, in characters. */
export const CUSTOM_CSS_MAX = 32_000;

export type Appearance = {
  palette: PaletteId;
  custom: CustomTheme | null;
  customCss: string;
  customCssOn: boolean;
  /** Tint the title bar with the open thread's computer colour. */
  titlebarTint: boolean;
  /**
   * The page was opened with `?safe-mode`: the theme and custom CSS stay
   * off for this window, without changing what is saved.
   */
  safeMode: boolean;
};

/** What theme-boot.js reads. Keep its reader in step. */
export type BootRecord = {
  v: 1;
  css: string;
  color: Record<Mode, string>;
  customCss: string;
};

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage;
  } catch {
    return null;
  }
}

function read(key: string): string | null {
  try {
    return storage()?.getItem(key) ?? null;
  } catch {
    return null;
  }
}

function write(key: string, value: string | null): void {
  try {
    if (value === null) storage()?.removeItem(key);
    else storage()?.setItem(key, value);
  } catch {
    // Non-fatal: the change still applies for this session.
  }
}

const PALETTE_IDS = new Set<string>([...BUILT_IN_THEMES.map((theme) => theme.id), "custom"]);

/** Whether the URL asks for safe mode: `?safe-mode` (any value but `0`). */
export function safeModeRequested(search: string): boolean {
  const value = new URLSearchParams(search).get("safe-mode");
  return value !== null && value !== "0" && value !== "false";
}

function cleanName(value: unknown): string {
  return typeof value === "string"
    ? value
        .replace(/\p{Cc}/gu, "")
        .trim()
        .slice(0, 60)
    : "";
}

function seedsFrom(value: unknown): Seeds | null {
  if (!value || typeof value !== "object") return null;
  const record = value as Record<string, unknown>;
  const out = {} as Seeds;
  for (const key of SEED_KEYS) {
    const colour = record[key];
    // Only `#rrggbb`: these strings go into a style sheet, so nothing else
    // may reach it.
    if (!isHex(colour)) return null;
    out[key] = colour.toLowerCase();
  }
  return out;
}

/** A saved or imported theme, or `null` when it is not one. */
export function customThemeFrom(value: unknown): CustomTheme | null {
  if (!value || typeof value !== "object") return null;
  const record = value as Record<string, unknown>;
  const light = seedsFrom(record.light);
  const dark = seedsFrom(record.dark);
  if (!light || !dark) return null;
  return { name: cleanName(record.name), light, dark };
}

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

export type CustomCssProblem = "tooLong" | "import" | "url" | "imageSet";

/** CSS with its escapes decoded, so `\75rl(` reads as `url(`. */
function unescapeCss(css: string): string {
  return css
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/\\([0-9a-f]{1,6})\s?/gi, (_, hex: string) => {
      const code = Number.parseInt(hex, 16);
      return code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : "";
    })
    .replace(/\\([^\n])/g, "$1");
}

/**
 * Why custom CSS is refused, or `null` when it is fine. Anything that loads
 * from elsewhere is refused (like T3 Code): `@import`, `image-set()` and a
 * `url()` other than `data:` or `#id`, so a style sheet can never send what
 * is on screen to a server.
 */
export function customCssProblem(css: string): CustomCssProblem | null {
  if (css.length > CUSTOM_CSS_MAX) return "tooLong";
  const text = unescapeCss(css).toLowerCase();
  if (text.includes("@import")) return "import";
  if (/image-set\s*\(|(^|[^a-z-])src\s*\(/.test(text)) return "imageSet";
  for (const match of text.matchAll(/url\s*\(\s*(['"]?)\s*([^)'"]*)/g)) {
    const target = (match[2] ?? "").trim();
    if (!target.startsWith("data:") && !target.startsWith("#")) return "url";
  }
  return null;
}

function load(): Appearance {
  const palette = read(KEYS.palette);
  let custom: CustomTheme | null = null;
  try {
    const raw = read(KEYS.custom);
    custom = raw ? customThemeFrom(JSON.parse(raw)) : null;
  } catch {
    custom = null;
  }
  const css = read(KEYS.css) ?? "";
  return {
    palette:
      palette && PALETTE_IDS.has(palette) && (palette !== "custom" || custom)
        ? (palette as PaletteId)
        : "quiet",
    custom,
    // A saved sheet that would be refused now is not applied.
    customCss: css,
    customCssOn: read(KEYS.cssOn) === "true" && customCssProblem(css) === null,
    titlebarTint: read(KEYS.tint) === "true",
    safeMode: typeof window !== "undefined" && safeModeRequested(window.location.search),
  };
}

let state: Appearance = load();
const listeners = new Set<() => void>();

export function getAppearance(): Appearance {
  return state;
}

/** Re-reads what is saved, for tests and after storage changes elsewhere. */
export function reloadAppearance(): void {
  state = load();
  applyAppearance();
  for (const listener of listeners) listener();
}

function setAppearance(next: Appearance): void {
  state = next;
  write(KEYS.palette, next.palette === "quiet" ? null : next.palette);
  write(KEYS.custom, next.custom ? JSON.stringify(next.custom) : null);
  write(KEYS.css, next.customCss ? next.customCss : null);
  write(KEYS.cssOn, next.customCssOn ? "true" : null);
  write(KEYS.tint, next.titlebarTint ? "true" : null);
  applyAppearance();
  for (const listener of listeners) listener();
}

/** The palette on the page now: Quiet in safe mode. */
function effectivePalette(appearance: Appearance = state): PaletteId {
  return appearance.safeMode ? "quiet" : appearance.palette;
}

/** The browser `theme-color` for a resolved mode, following the theme. */
export function themeColorFor(mode: Mode): string {
  return paletteThemeColor(effectivePalette(), state.custom)[mode];
}

/** The Shiki theme code blocks use now. */
export function codeThemeFor(mode: Mode): string {
  return paletteCodeTheme(effectivePalette(), mode);
}

/** Bumped on every applied change, so watchers of the page can re-read tokens. */
let revision = 0;

function styleElement(id: string, parent: HTMLElement): HTMLStyleElement {
  const existing = document.getElementById(id);
  if (existing instanceof HTMLStyleElement) {
    if (existing.parentElement !== parent) parent.appendChild(existing);
    return existing;
  }
  const style = document.createElement("style");
  style.id = id;
  parent.appendChild(style);
  return style;
}

/**
 * Puts the appearance on the page and saves the boot copy. The theme's sheet
 * goes in `<head>` (its selectors outrank tokens.css anywhere); custom CSS
 * goes last in `<body>`, after every sheet the app loads, so it wins ties.
 */
export function applyAppearance(): void {
  if (typeof document === "undefined") return;
  const palette = effectivePalette();
  const css = paletteCss(palette, state.custom);
  const custom = !state.safeMode && state.customCssOn ? state.customCss : "";
  styleElement(PALETTE_STYLE_ID, document.head).textContent = css;
  const customStyle = document.getElementById(CUSTOM_CSS_STYLE_ID);
  if (custom && document.body)
    styleElement(CUSTOM_CSS_STYLE_ID, document.body).textContent = custom;
  else customStyle?.remove();
  const root = document.documentElement;
  root.dataset.palette = palette;
  revision += 1;
  root.dataset.paletteRev = String(revision);
  const mode: Mode = root.classList.contains("dark") ? "dark" : "light";
  for (const meta of document.querySelectorAll<HTMLMetaElement>('meta[name="theme-color"]')) {
    meta.content = themeColorFor(mode);
  }
  // Safe mode changes nothing saved, the boot copy included.
  if (state.safeMode) return;
  const record: BootRecord = {
    v: 1,
    css,
    color: paletteThemeColor(palette, state.custom),
    customCss: custom,
  };
  write(KEYS.boot, css || custom ? JSON.stringify(record) : null);
}

export function setPalette(palette: PaletteId): void {
  if (palette === "custom" && !state.custom) return;
  setAppearance({ ...state, palette });
}

/** Saves the person's theme and puts it on the page. */
export function setCustomTheme(custom: CustomTheme): void {
  setAppearance({ ...state, custom, palette: "custom" });
}

/** Saves custom CSS, or says why not. Saving turns it on. */
export function setCustomCss(css: string): CustomCssProblem | null {
  const problem = customCssProblem(css);
  if (problem) return problem;
  setAppearance({ ...state, customCss: css, customCssOn: css.trim().length > 0 });
  return null;
}

export function setCustomCssOn(on: boolean): void {
  if (on && customCssProblem(state.customCss) !== null) return;
  setAppearance({ ...state, customCssOn: on && state.customCss.trim().length > 0 });
}

export function setTitlebarTint(on: boolean): void {
  setAppearance({ ...state, titlebarTint: on });
}

/**
 * The way back from a theme or sheet that broke the page (the
 * `appearance.reset` chord): Quiet, custom CSS off. The person's theme and
 * sheet are kept, to fix and turn on again.
 */
export function resetAppearance(): void {
  setAppearance({ ...state, palette: "quiet", customCssOn: false });
}

export function useAppearance(): Appearance {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => state,
    () => state,
  );
}
