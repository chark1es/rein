/**
 * The little of the themes (ADR-150) the app needs before Settings opens: the
 * theme names, the shapes saved on this device, Quiet's page colours and the
 * code-block theme for each built-in. Kept apart from palette.ts so the
 * startup bundle does not carry the colour maths; theme-boot.js has already
 * painted the saved theme by the time the app runs.
 */

export type Mode = "light" | "dark";

/** The colours a theme is made from, per mode. Built-ins may use oklch(). */
export type Seeds = { bg: string; side: string; fg: string; accent: string };

export const SEED_KEYS = ["bg", "side", "fg", "accent"] as const satisfies ReadonlyArray<
  keyof Seeds
>;

export type BuiltInId = "quiet" | "paper" | "contrast" | "graphite";
export type PaletteId = BuiltInId | "custom";

export const BUILT_IN_IDS: readonly BuiltInId[] = ["quiet", "paper", "contrast", "graphite"];

/** A custom theme as saved on this device and exported as JSON. */
export type CustomTheme = { name: string; light: Seeds; dark: Seeds };

/** Quiet's page colour per mode (tokens.css `--bg`) as hex, for `theme-color`. */
export const QUIET_THEME_COLOR: Readonly<Record<Mode, string>> = {
  light: "#fdfdfe",
  dark: "#131416",
};

const GITHUB = { light: "github-light-default", dark: "github-dark-default" } as const;

/**
 * The code-block theme that paints with the page's own syntax tokens
 * (`--syn-kw` and the rest), which palette.ts lifts over 4.5:1 on the sunk
 * surface code sits on. Its colours are CSS variables, so one highlighted
 * block suits every palette.
 */
export const TOKEN_CODE_THEME = "rein-tokens";
const TOKENS = { light: TOKEN_CODE_THEME, dark: TOKEN_CODE_THEME } as const;

/**
 * The Shiki themes code blocks use with each built-in. A fixed theme stays
 * only where a test shows its colours read on that theme's sunk surface:
 * GitHub's comment grey falls under 4.5:1 on Paper's and Graphite's.
 */
const CODE_THEMES: Record<BuiltInId, Record<Mode, string>> = {
  quiet: GITHUB,
  paper: TOKENS,
  contrast: { light: "github-light-high-contrast", dark: "github-dark-high-contrast" },
  graphite: TOKENS,
};

/** The Shiki theme code blocks use for a palette in `mode`. */
export function paletteCodeTheme(id: PaletteId, mode: Mode): string {
  return (id === "custom" ? TOKENS : CODE_THEMES[id])[mode];
}

/** Whether `value` is a plain `#rrggbb` colour, the only form a custom theme stores. */
export function isHexColor(value: unknown): value is string {
  return typeof value === "string" && /^#[0-9a-f]{6}$/i.test(value);
}
