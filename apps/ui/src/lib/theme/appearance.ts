import { useSyncExternalStore } from "react";

import { CUSTOM_CSS_RULES, type CustomCssProblem, customCssProblem } from "./customCss";
import {
  BUILT_IN_IDS,
  type CustomTheme,
  isHexColor,
  type Mode,
  type PaletteId,
  paletteCodeTheme,
  QUIET_THEME_COLOR,
  SEED_KEYS,
  type Seeds,
} from "./themeIds";

export {
  CUSTOM_CSS_MAX,
  CUSTOM_CSS_RULES,
  type CustomCssProblem,
  customCssProblem,
} from "./customCss";

/**
 * This device's appearance beyond light and dark (ADR-150): the theme, the
 * person's own theme, custom CSS and the title bar tint. Everything here is
 * saved per device in local storage, like `rein.theme`; a computer's colour
 * lives on its daemon instead (`machineColors.ts`).
 *
 * public/theme-boot.js reads `rein.themeBoot`, a copy of what to put on the
 * page that this module writes on every change, so a reload paints the right
 * theme before the app's script runs.
 *
 * The colour maths (palette.ts) is not in the startup bundle. At startup the
 * theme's sheet comes from that boot copy, which theme-boot.js has already
 * painted; palette.ts is loaded when the theme changes, when the copy is
 * missing or for another theme, and once after startup to bring a copy
 * written by an older build up to date. Quiet, the reset and safe mode need
 * none of it.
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
  /** Which theme `css` and `color` are for (`paletteKey`). */
  key: string;
  css: string;
  color: Record<Mode, string>;
  customCss: string;
  /** The custom CSS rules `customCss` passed (`CUSTOM_CSS_RULES`). */
  cssRules: number;
};

type PaletteModule = typeof import("./palette");

/** A theme's sheet and page colours, ready to put on the page. */
type Painted = { key: string; css: string; color: Record<Mode, string> };

const QUIET: Painted = { key: "quiet", css: "", color: QUIET_THEME_COLOR };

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

const PALETTE_IDS = new Set<string>([...BUILT_IN_IDS, "custom"]);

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
    if (!isHexColor(colour)) return null;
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

/**
 * Names what a theme's sheet depends on: the theme, and for the person's own
 * its colours (not its name). Two equal keys paint the same sheet.
 */
function paletteKey(palette: PaletteId, custom: CustomTheme | null): string {
  if (palette !== "custom") return palette;
  return custom ? `custom:${JSON.stringify([custom.light, custom.dark])}` : "quiet";
}

function readBoot(): BootRecord | null {
  try {
    const parsed = JSON.parse(read(KEYS.boot) ?? "null") as Partial<BootRecord> | null;
    if (
      parsed?.v !== 1 ||
      typeof parsed.key !== "string" ||
      typeof parsed.css !== "string" ||
      !isHexColor(parsed.color?.light) ||
      !isHexColor(parsed.color?.dark)
    ) {
      return null;
    }
    return parsed as BootRecord;
  } catch {
    return null;
  }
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
    customCss: css,
    // A saved sheet that would be refused now is not applied.
    customCssOn: read(KEYS.cssOn) === "true" && customCssProblem(css) === null,
    titlebarTint: read(KEYS.tint) === "true",
    safeMode: typeof window !== "undefined" && safeModeRequested(window.location.search),
  };
}

let state: Appearance = load();
const listeners = new Set<() => void>();

/** The last sheet worked out or read from the boot copy, by its key. */
let painted: Painted | null = null;
let paletteModule: PaletteModule | null = null;
let paletteLoading: Promise<PaletteModule> | null = null;
/** Whether the boot copy has been checked against this build's palette.ts. */
let refreshScheduled = false;

function seedFromBoot(): void {
  const record = readBoot();
  painted = record ? { key: record.key, css: record.css, color: record.color } : null;
}
seedFromBoot();

/** Loads the colour maths; resolves at once once loaded. */
export function loadPalette(): Promise<PaletteModule> {
  if (!paletteLoading) {
    paletteLoading = import("./palette").then(
      (module) => {
        paletteModule = module;
        return module;
      },
      (error: unknown) => {
        // Offline with a stale cache, say: try again on the next change.
        paletteLoading = null;
        throw error;
      },
    );
  }
  return paletteLoading;
}

/** Whether palette.ts has been loaded, for tests of the startup path. */
export function paletteLoaded(): boolean {
  return paletteModule !== null;
}

/**
 * A theme's sheet and page colours if they are known now: Quiet always; any
 * other from the boot copy or, once loaded, from palette.ts. `null` while
 * palette.ts is still on its way.
 */
function resolve(palette: PaletteId, custom: CustomTheme | null): Painted | null {
  const key = paletteKey(palette, custom);
  if (key === "quiet") return QUIET;
  if (painted?.key === key) return painted;
  if (!paletteModule) return null;
  painted = {
    key,
    css: paletteModule.paletteCss(palette, custom),
    color: paletteModule.paletteThemeColor(palette, custom),
  };
  return painted;
}

/**
 * Brings a sheet read from the boot copy up to date with this build once
 * the app is idle: an update may derive a theme a little differently.
 */
function scheduleRefresh(): void {
  if (refreshScheduled || paletteModule) return;
  refreshScheduled = true;
  const run = () => {
    void loadPalette()
      .then(() => {
        // Worked out again from palette.ts, not taken from the boot copy.
        painted = null;
        applyAppearance();
      })
      .catch(() => undefined);
  };
  const idle = (window as Window & { requestIdleCallback?: (fn: () => void, o?: object) => number })
    .requestIdleCallback;
  if (idle) idle(run, { timeout: 5_000 });
  else setTimeout(run, 2_000);
}

/** Applies again once palette.ts is here, for a theme it must work out. */
function applyWhenLoaded(): void {
  void loadPalette()
    .then(() => applyAppearance())
    .catch(() => undefined);
}

export function getAppearance(): Appearance {
  return state;
}

/** Re-reads what is saved, for tests and after storage changes elsewhere. */
export function reloadAppearance(): void {
  state = load();
  seedFromBoot();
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
  // In safe mode the page shows Quiet, but the next normal boot must paint
  // what is now saved, not the copy from before this change.
  if (next.safeMode) saveBoot({ ...next, safeMode: false });
  for (const listener of listeners) listener();
}

/** The palette on the page now: Quiet in safe mode. */
function effectivePalette(appearance: Appearance = state): PaletteId {
  return appearance.safeMode ? "quiet" : appearance.palette;
}

/** The browser `theme-color` for a resolved mode, following the theme. */
export function themeColorFor(mode: Mode): string {
  const palette = effectivePalette();
  const known = resolve(palette, state.custom);
  if (known) return known.color[mode];
  // Still loading: the colour last painted stands until it is here.
  return (painted ?? QUIET).color[mode];
}

/** The Shiki theme code blocks use now: Quiet's in safe mode. */
export function codeThemeFor(mode: Mode, appearance: Appearance = state): string {
  return paletteCodeTheme(effectivePalette(appearance), mode);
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
 * Writes the boot copy for `saved`, what is saved on this device (never the
 * safe-mode view). A theme palette.ts must still work out is left out until
 * it has, so the next boot never paints a sheet that is no longer chosen.
 */
function saveBoot(saved: Appearance): void {
  const known = resolve(saved.palette, saved.custom);
  if (!known) {
    // Written again from whatever is saved by then, safe mode or not.
    void loadPalette()
      .then(() => saveBoot({ ...state, safeMode: false }))
      .catch(() => undefined);
  }
  const sheet = known ?? QUIET;
  const customCss =
    saved.customCssOn && customCssProblem(saved.customCss) === null ? saved.customCss : "";
  const record: BootRecord = {
    v: 1,
    key: sheet.key,
    css: sheet.css,
    color: sheet.color,
    customCss,
    cssRules: CUSTOM_CSS_RULES,
  };
  write(KEYS.boot, sheet.css || customCss ? JSON.stringify(record) : null);
}

/**
 * Puts the appearance on the page and saves the boot copy. The theme's sheet
 * goes in `<head>` (its selectors outrank tokens.css anywhere); custom CSS
 * goes last in `<body>`, after every sheet the app loads, so it wins ties.
 */
export function applyAppearance(): void {
  if (typeof document === "undefined") return;
  const palette = effectivePalette();
  const root = document.documentElement;
  const known = resolve(palette, state.custom);
  if (known) {
    styleElement(PALETTE_STYLE_ID, document.head).textContent = known.css;
    root.dataset.palette = palette;
    const mode: Mode = root.classList.contains("dark") ? "dark" : "light";
    for (const meta of document.querySelectorAll<HTMLMetaElement>('meta[name="theme-color"]')) {
      meta.content = known.color[mode];
    }
    if (palette !== "quiet" && !paletteModule) scheduleRefresh();
  } else {
    // What is on the page stays until palette.ts is here.
    applyWhenLoaded();
  }
  const custom = !state.safeMode && state.customCssOn ? state.customCss : "";
  if (custom && document.body) {
    styleElement(CUSTOM_CSS_STYLE_ID, document.body).textContent = custom;
  } else {
    document.getElementById(CUSTOM_CSS_STYLE_ID)?.remove();
  }
  // theme-boot.js reads this: once it is set, the app decides what is on
  // the page, so a late boot step adds nothing the app took away.
  revision += 1;
  root.dataset.paletteRev = String(revision);
  // Safe mode changes nothing saved, the boot copy included.
  if (!state.safeMode) saveBoot(state);
}

export function setPalette(palette: PaletteId): void {
  if (palette === "custom" && !state.custom) return;
  setAppearance({ ...state, palette });
}

/** Saves the person's theme and puts it on the page. */
export function setCustomTheme(custom: CustomTheme): void {
  setAppearance({ ...state, custom, palette: "custom" });
}

/**
 * Puts back a theme choice and the person's own theme together, for Undo of
 * a change an agent made: `custom` may be none, as it was before.
 */
export function restoreTheme(palette: PaletteId, custom: CustomTheme | null): void {
  setAppearance({ ...state, custom, palette: palette === "custom" && !custom ? "quiet" : palette });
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
