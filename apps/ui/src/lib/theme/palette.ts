/**
 * Themes as token overrides (ADR-150).
 *
 * Quiet, the default, is tokens.css itself and overrides nothing. Every other
 * theme, built-in or the person's own, is four seed colours per mode (page,
 * sidebar, text and accent) from which one function derives the rest of
 * DESIGN.md's tokens on Quiet's own ladder, then pushes any text, accent or
 * status colour that would fall below its WCAG floor back over it. So a
 * custom theme cannot make metadata unreadable, and the contrast test covers
 * every built-in through the same code.
 */

import { contrast, formatOklch, mix, type Oklch, parseColor, toHex } from "./color";
import {
  type BuiltInId,
  type CustomTheme,
  type Mode,
  type PaletteId,
  QUIET_THEME_COLOR,
  type Seeds,
} from "./themeIds";

export type { BuiltInId, CustomTheme, Mode, PaletteId, Seeds } from "./themeIds";
export { SEED_KEYS } from "./themeIds";

/** The tokens a theme sets; the rest of tokens.css follows from them. */
export const THEME_TOKENS = [
  "bg",
  "bg-side",
  "bg-raised",
  "bg-sunk",
  "fill",
  "fill-2",
  "hover",
  "sel",
  "line",
  "line-2",
  "line-strong",
  "fg",
  "fg-2",
  "fg-3",
  "accent",
  "accent-hi",
  "accent-fg",
  "accent-tx",
  "accent-soft",
  "focus",
  "warn",
  "warn-dot",
  "warn-soft",
  "ok",
  "ok-dot",
  "danger",
  "danger-soft",
  "add-bg",
  "add-tx",
  "del-bg",
  "del-tx",
  "syn-kw",
  "syn-str",
  "syn-fn",
  "syn-cm",
] as const;

export type ThemeToken = (typeof THEME_TOKENS)[number];
export type Tokens = Record<ThemeToken, string>;

/**
 * How far each surface sits from the page toward the text (negative: away
 * from it), and each text step from the text toward the page. Measured from
 * Quiet's own tokens, so a derived theme keeps Quiet's rhythm.
 */
type Ladder = Record<
  | "raised"
  | "sunk"
  | "fill"
  | "fill2"
  | "hover"
  | "sel"
  | "line"
  | "line2"
  | "lineStrong"
  | "fg2"
  | "fg3",
  number
>;

const LADDER: Record<Mode, Ladder> = {
  light: {
    raised: -0.006,
    sunk: 0.022,
    fill: 0.051,
    fill2: 0.089,
    hover: 0.042,
    sel: 0.07,
    line: 0.102,
    line2: 0.172,
    lineStrong: 0.478,
    fg2: 0.293,
    fg3: 0.382,
  },
  dark: {
    raised: 0.056,
    sunk: -0.024,
    fill: 0.066,
    fill2: 0.126,
    hover: 0.042,
    sel: 0.082,
    line: 0.103,
    line2: 0.205,
    lineStrong: 0.49,
    fg2: 0.245,
    fg3: 0.404,
  },
};

/** Quiet's status and syntax hues, which a derived theme starts from. */
const STATUS: Record<
  Mode,
  Record<
    "warn" | "warnDot" | "ok" | "okDot" | "danger" | "add" | "del" | "kw" | "str" | "fn" | "cm",
    string
  >
> = {
  light: {
    warn: "oklch(0.5 0.11 62)",
    warnDot: "oklch(0.76 0.15 72)",
    ok: "oklch(0.49 0.12 150)",
    okDot: "oklch(0.64 0.15 150)",
    danger: "oklch(0.52 0.19 27)",
    add: "oklch(0.45 0.12 150)",
    del: "oklch(0.5 0.18 27)",
    kw: "oklch(0.47 0.15 300)",
    str: "oklch(0.48 0.11 150)",
    fn: "oklch(0.47 0.13 250)",
    cm: "oklch(0.52 0.01 260)",
  },
  dark: {
    warn: "oklch(0.83 0.12 80)",
    warnDot: "oklch(0.79 0.14 76)",
    ok: "oklch(0.78 0.13 150)",
    okDot: "oklch(0.7 0.14 150)",
    danger: "oklch(0.73 0.15 25)",
    add: "oklch(0.79 0.13 150)",
    del: "oklch(0.75 0.14 25)",
    kw: "oklch(0.78 0.11 300)",
    str: "oklch(0.79 0.11 150)",
    fn: "oklch(0.79 0.1 250)",
    cm: "oklch(0.62 0.01 260)",
  },
};

/** WCAG floors: body-size text 4.5, a focus ring or input outline 3. */
export const TEXT_FLOOR = 4.5;
export const UI_FLOOR = 3;

function must(value: string): Oklch {
  const color = parseColor(value);
  // i18n-ignore-next-line: a seed that does not parse is a bug, never shown to the person
  if (!color) throw new Error(`not a colour: ${value}`);
  return color;
}

/** The lowest contrast `color` has against any colour in `against`. */
function weakest(color: Oklch, against: Oklch[]): number {
  return Math.min(...against.map((other) => contrast(color, other)));
}

/**
 * Walks `color` in lightness, a step at a time, one way (`+1` lighter, `-1`
 * darker) until it clears `target` against every colour in `against`, or
 * the end of the range. Chroma eases off as it goes, so it never leaves the
 * gamut. Returns the first colour that clears, or the best one passed.
 */
function walk(color: Oklch, against: Oklch[], target: number, way: 1 | -1) {
  let out = color;
  let best = color;
  let bestScore = weakest(color, against);
  for (let step = 0; step < 101; step++) {
    const score = weakest(out, against);
    if (score >= target) return { color: out, ok: true };
    if (score > bestScore) {
      best = out;
      bestScore = score;
    }
    if ((way > 0 && out.l >= 1) || (way < 0 && out.l <= 0)) break;
    out = { ...out, l: Math.min(1, Math.max(0, out.l + way * 0.01)), c: out.c * 0.985 };
  }
  return { color: best, ok: false };
}

/**
 * `color`, moved in lightness until it reaches `floor` against every colour
 * in `against`. It tries toward ink first (darker on a light page, lighter on
 * a dark one), then the other way, since a mid-grey page can need text
 * lighter than itself. When neither way gets there, the colour that reads
 * best is returned, and `deriveTheme` reports the shortfall.
 */
function lift(color: Oklch, against: Oklch[], floor: number, darkPage: boolean): Oklch {
  const target = floor + 0.05;
  if (weakest(color, against) >= target) return color;
  const first = walk(color, against, target, darkPage ? 1 : -1);
  if (first.ok) return first.color;
  const second = walk(color, against, target, darkPage ? -1 : 1);
  if (second.ok) return second.color;
  return weakest(first.color, against) >= weakest(second.color, against)
    ? first.color
    : second.color;
}

/**
 * The pairs a derived theme must keep readable, as [text, surfaces, floor]:
 * DESIGN.md's checked pairs. A pair below its floor after the lift is one
 * these seeds cannot support, and the editor says so.
 */
export const READABLE_PAIRS: ReadonlyArray<readonly [ThemeToken, readonly ThemeToken[], number]> = [
  ["fg", ["bg", "bg-side"], TEXT_FLOOR],
  ["fg-2", ["bg", "bg-side", "sel", "bg-sunk", "bg-raised"], TEXT_FLOOR],
  ["fg-3", ["bg", "bg-side", "sel", "bg-sunk", "bg-raised"], TEXT_FLOOR],
  ["accent-fg", ["accent"], TEXT_FLOOR],
  ["accent-tx", ["bg", "sel", "accent-soft", "bg-raised"], TEXT_FLOOR],
  ["warn", ["bg", "warn-soft"], TEXT_FLOOR],
  ["ok", ["bg"], TEXT_FLOOR],
  ["danger", ["bg", "danger-soft"], TEXT_FLOOR],
  ["add-tx", ["add-bg"], TEXT_FLOOR],
  ["del-tx", ["del-bg"], TEXT_FLOOR],
  ["syn-kw", ["bg-sunk"], TEXT_FLOOR],
  ["syn-str", ["bg-sunk"], TEXT_FLOOR],
  ["syn-fn", ["bg-sunk"], TEXT_FLOOR],
  ["syn-cm", ["bg-sunk"], TEXT_FLOOR],
  ["focus", ["bg"], UI_FLOOR],
  ["line-strong", ["bg"], UI_FLOOR],
];

export type DerivedTheme = {
  tokens: Tokens;
  /**
   * The text tokens still below their floor on some surface after the lift:
   * empty unless the seeds leave no readable colour (a light page beside a
   * dark sidebar, say). `fg` is the person's own pick and is never moved.
   */
  unreadable: ThemeToken[];
};

/** The full token set for one mode's seeds. */
export function deriveTokens(seeds: Seeds, ladder?: Partial<Ladder>): Tokens {
  return deriveTheme(seeds, ladder).tokens;
}

/** The token set for one mode's seeds, and the pairs they cannot keep readable. */
export function deriveTheme(seeds: Seeds, ladder?: Partial<Ladder>): DerivedTheme {
  const bg = must(seeds.bg);
  const side = must(seeds.side);
  const fg = must(seeds.fg);
  const accent = must(seeds.accent);
  // The page decides which way "toward ink" is, whatever the mode is called.
  const darkPage = bg.l < 0.5;
  const mode: Mode = darkPage ? "dark" : "light";
  const step = { ...LADDER[mode], ...ladder };
  const toward = (t: number) => mix(bg, fg, t);

  const raised = toward(step.raised);
  const sunk = toward(step.sunk);
  const fill = toward(step.fill);
  const fill2 = toward(step.fill2);
  const hover = toward(step.hover);
  const sel = toward(step.sel);
  const line = toward(step.line);
  const line2 = toward(step.line2);
  const lineStrong = lift(toward(step.lineStrong), [bg], UI_FLOOR, darkPage);

  const readOn = [bg, side, sel, sunk, raised];
  const fg2 = lift(mix(fg, bg, step.fg2), readOn, TEXT_FLOOR, darkPage);
  const fg3 = lift(mix(fg, bg, step.fg3), readOn, TEXT_FLOOR, darkPage);

  const accentHi = { ...accent, l: accent.l - (darkPage ? 0.045 : 0.05) };
  // The button label: white when it reads, else ink darkened as far as it
  // must go. Pure white or black always clears 4.5:1 on some side of any
  // accent, so one of the two does.
  const white = { l: 1, c: 0, h: accent.h };
  const ink = lift({ l: 0.2, c: 0.01, h: accent.h }, [accent], TEXT_FLOOR, false);
  const accentFg =
    contrast(white, accent) >= TEXT_FLOOR || contrast(white, accent) >= contrast(ink, accent)
      ? white
      : ink;
  const accentSoft = mix(bg, accent, darkPage ? 0.2 : 0.09);
  const accentStart = darkPage
    ? { l: Math.max(accent.l, 0.7), c: accent.c * 0.7, h: accent.h }
    : accent;
  const accentTx = lift(accentStart, [bg, sel, accentSoft, raised], TEXT_FLOOR, darkPage);
  const focus = lift(
    darkPage
      ? { l: accent.l + 0.14, c: accent.c * 0.82, h: accent.h }
      : { ...accent, l: accent.l + 0.06 },
    [bg],
    UI_FLOOR,
    darkPage,
  );

  const hue = STATUS[mode];
  const warnDot = must(hue.warnDot);
  const okDot = must(hue.okDot);
  const dangerBase = must(hue.danger);
  const warnSoft = mix(bg, warnDot, darkPage ? 0.16 : 0.11);
  const dangerSoft = mix(bg, dangerBase, darkPage ? 0.14 : 0.07);
  const addBg = mix(bg, must(hue.add), darkPage ? 0.14 : 0.08);
  const delBg = mix(bg, must(hue.del), darkPage ? 0.14 : 0.07);
  const text = (value: string | Oklch, on: Oklch[]) =>
    lift(typeof value === "string" ? must(value) : value, on, TEXT_FLOOR, darkPage);

  const tokens: Record<ThemeToken, Oklch> = {
    bg,
    "bg-side": side,
    "bg-raised": raised,
    "bg-sunk": sunk,
    fill,
    "fill-2": fill2,
    hover,
    sel,
    line,
    "line-2": line2,
    "line-strong": lineStrong,
    fg,
    "fg-2": fg2,
    "fg-3": fg3,
    accent,
    "accent-hi": accentHi,
    "accent-fg": accentFg,
    "accent-tx": accentTx,
    "accent-soft": accentSoft,
    focus,
    warn: text(hue.warn, [bg, warnSoft]),
    "warn-dot": warnDot,
    "warn-soft": warnSoft,
    ok: text(hue.ok, [bg]),
    "ok-dot": okDot,
    danger: text(dangerBase, [bg, dangerSoft]),
    "danger-soft": dangerSoft,
    "add-bg": addBg,
    "add-tx": text(hue.add, [addBg]),
    "del-bg": delBg,
    "del-tx": text(hue.del, [delBg]),
    "syn-kw": text(hue.kw, [sunk]),
    "syn-str": text(hue.str, [sunk]),
    "syn-fn": text(hue.fn, [sunk]),
    "syn-cm": text(hue.cm, [sunk]),
  };
  const out = {} as Tokens;
  for (const key of THEME_TOKENS) out[key] = formatOklch(tokens[key]);
  // Checked on the colours as written to the page, after rounding.
  const unreadable: ThemeToken[] = [];
  for (const [text, surfaces, floor] of READABLE_PAIRS) {
    const color = parseColor(out[text]);
    if (!color) continue;
    const on = surfaces.flatMap((surface) => parseColor(out[surface]) ?? []);
    if (weakest(color, on) < floor) unreadable.push(text);
  }
  return { tokens: out, unreadable };
}

// ---------------------------------------------------------------------------
// Built-in themes
// ---------------------------------------------------------------------------

export type BuiltInTheme = {
  id: BuiltInId;
  /** Seeds per mode; `null` for Quiet, which is tokens.css. */
  modes: Record<Mode, { seeds: Seeds; ladder?: Partial<Ladder> }> | null;
};

/**
 * Quiet's own seeds (tokens.css), which a new custom theme starts from.
 * Kept equal to tokens.css by a test.
 */
export const QUIET_SEEDS: Record<Mode, Seeds> = {
  light: {
    bg: "oklch(0.995 0.0015 260)",
    side: "oklch(0.97 0.0025 260)",
    fg: "oklch(0.21 0.006 260)",
    accent: "oklch(0.54 0.18 258)",
  },
  dark: {
    bg: "oklch(0.19 0.004 260)",
    side: "oklch(0.163 0.004 260)",
    fg: "oklch(0.945 0.003 260)",
    accent: "oklch(0.56 0.17 258)",
  },
};

export const BUILT_IN_THEMES: readonly BuiltInTheme[] = [
  { id: "quiet", modes: null },
  {
    // Warm paper and warm charcoal; the accent stays the blue that means you.
    id: "paper",
    modes: {
      light: {
        seeds: {
          bg: "oklch(0.982 0.008 85)",
          side: "oklch(0.955 0.011 82)",
          fg: "oklch(0.24 0.014 65)",
          accent: "oklch(0.53 0.17 258)",
        },
      },
      dark: {
        seeds: {
          bg: "oklch(0.2 0.008 70)",
          side: "oklch(0.172 0.008 70)",
          fg: "oklch(0.93 0.014 85)",
          accent: "oklch(0.56 0.16 258)",
        },
      },
    },
  },
  {
    // Darker text, stronger hairlines and metadata close to body text.
    id: "contrast",
    modes: {
      light: {
        seeds: {
          bg: "oklch(1 0 0)",
          side: "oklch(0.962 0.003 260)",
          fg: "oklch(0.13 0.005 260)",
          accent: "oklch(0.47 0.19 258)",
        },
        ladder: { fg2: 0.16, fg3: 0.24, line: 0.17, line2: 0.3, lineStrong: 0.56, sel: 0.09 },
      },
      dark: {
        seeds: {
          bg: "oklch(0.13 0.004 260)",
          side: "oklch(0.1 0.004 260)",
          fg: "oklch(0.985 0.002 260)",
          accent: "oklch(0.5 0.19 258)",
        },
        ladder: { fg2: 0.14, fg3: 0.24, line: 0.17, line2: 0.31, lineStrong: 0.58, sel: 0.1 },
      },
    },
  },
  {
    // Untinted greys, and a deeper dark for OLED phones.
    id: "graphite",
    modes: {
      light: {
        seeds: {
          bg: "oklch(1 0 0)",
          side: "oklch(0.965 0 0)",
          fg: "oklch(0.2 0 0)",
          accent: "oklch(0.54 0.18 258)",
        },
      },
      dark: {
        seeds: {
          bg: "oklch(0.155 0 0)",
          side: "oklch(0.115 0 0)",
          fg: "oklch(0.94 0 0)",
          accent: "oklch(0.56 0.17 258)",
        },
      },
    },
  },
];

export function builtInTheme(id: string): BuiltInTheme | undefined {
  return BUILT_IN_THEMES.find((theme) => theme.id === id);
}

// ---------------------------------------------------------------------------
// The person's own theme
// ---------------------------------------------------------------------------

/** A new custom theme: Quiet's seeds, as hex so the colour fields show them. */
export function startingCustomTheme(from: BuiltInId = "quiet"): CustomTheme {
  const base = builtInTheme(from)?.modes;
  const seeds = (mode: Mode): Seeds => {
    const source = base ? base[mode].seeds : QUIET_SEEDS[mode];
    return {
      bg: toHex(must(source.bg)),
      side: toHex(must(source.side)),
      fg: toHex(must(source.fg)),
      accent: toHex(must(source.accent)),
    };
  };
  return { name: "", light: seeds("light"), dark: seeds("dark") };
}

/** The tokens a palette sets for `mode`, or `null` for Quiet (tokens.css). */
export function paletteTokens(
  id: PaletteId,
  mode: Mode,
  custom: CustomTheme | null,
): Tokens | null {
  if (id === "custom") return custom ? deriveTokens(custom[mode]) : null;
  const theme = builtInTheme(id);
  if (!theme?.modes) return null;
  const { seeds, ladder } = theme.modes[mode];
  return deriveTokens(seeds, ladder);
}

/**
 * The style sheet that puts a palette on the page. `html:root.<mode>` outranks
 * tokens.css's `:root`, `.dark` and its `prefers-color-scheme` block wherever
 * either sheet sits, so the boot script can insert it before the app's CSS.
 */
export function paletteCss(id: PaletteId, custom: CustomTheme | null): string {
  const blocks: string[] = [];
  for (const mode of ["light", "dark"] as const) {
    const tokens = paletteTokens(id, mode, custom);
    if (!tokens) continue;
    const scheme = (parseColor(tokens.bg)?.l ?? 1) < 0.5 ? "dark" : "light";
    const lines = THEME_TOKENS.map((key) => `  --${key}: ${tokens[key]};`).join("\n");
    blocks.push(`html:root.${mode} {\n  color-scheme: ${scheme};\n${lines}\n}`);
  }
  return blocks.join("\n");
}

/** The page colour per mode as hex, for the browser's `theme-color`. */
export function paletteThemeColor(id: PaletteId, custom: CustomTheme | null): Record<Mode, string> {
  const out = { ...QUIET_THEME_COLOR };
  for (const mode of ["light", "dark"] as const) {
    const tokens = paletteTokens(id, mode, custom);
    const bg = tokens ? parseColor(tokens.bg) : null;
    if (bg) out[mode] = toHex(bg);
  }
  return out;
}
