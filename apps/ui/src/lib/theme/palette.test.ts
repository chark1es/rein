import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

import { contrast, parseColor } from "./color";
import {
  BUILT_IN_THEMES,
  type CustomTheme,
  deriveTheme,
  deriveTokens,
  type Mode,
  paletteCss,
  paletteThemeColor,
  paletteTokens,
  QUIET_SEEDS,
  startingCustomTheme,
  TEXT_FLOOR,
  THEME_TOKENS,
  UI_FLOOR,
} from "./palette";

const TOKENS_CSS = readFileSync(resolve(__dirname, "../../styles/tokens.css"), "utf8");

/** The plain oklch tokens of one tokens.css block (Quiet). */
function quietTokens(mode: Mode): Record<string, string> {
  const selector = mode === "light" ? ":root {" : ".dark {";
  const start = TOKENS_CSS.indexOf(selector);
  const block = TOKENS_CSS.slice(start, TOKENS_CSS.indexOf("\n}", start));
  const values: Record<string, string> = {};
  for (const match of block.matchAll(/--([a-z0-9-]+): (oklch\([^)]*\));/g)) {
    values[match[1] as string] = match[2] as string;
  }
  return values;
}

/**
 * DESIGN.md's checked pairs: [text, surface, floor]. Every theme must clear
 * each one in both modes.
 */
const PAIRS: Array<[string, string, number]> = [
  ["fg", "bg", TEXT_FLOOR],
  ["fg-2", "bg", TEXT_FLOOR],
  ["fg-3", "bg", TEXT_FLOOR],
  ["fg-3", "bg-side", TEXT_FLOOR],
  ["fg-3", "sel", TEXT_FLOOR],
  ["fg-3", "bg-sunk", TEXT_FLOOR],
  ["accent-fg", "accent", TEXT_FLOOR],
  ["accent-fg", "accent-hi", TEXT_FLOOR],
  ["accent-tx", "bg", TEXT_FLOOR],
  ["accent-tx", "sel", TEXT_FLOOR],
  ["accent-tx", "accent-soft", TEXT_FLOOR],
  ["warn", "bg", TEXT_FLOOR],
  ["warn", "warn-soft", TEXT_FLOOR],
  ["ok", "bg", TEXT_FLOOR],
  ["danger", "bg", TEXT_FLOOR],
  ["danger", "danger-soft", TEXT_FLOOR],
  ["add-tx", "add-bg", TEXT_FLOOR],
  ["del-tx", "del-bg", TEXT_FLOOR],
  ["syn-cm", "bg-sunk", TEXT_FLOOR],
  ["syn-kw", "bg-sunk", TEXT_FLOOR],
  ["focus", "bg", UI_FLOOR],
  ["line-strong", "bg", UI_FLOOR],
];

function failures(tokens: Record<string, string>): string[] {
  const out: string[] = [];
  for (const [text, surface, floor] of PAIRS) {
    const a = parseColor(tokens[text] ?? "");
    const b = parseColor(tokens[surface] ?? "");
    if (!a || !b) {
      out.push(`${text}/${surface}: missing`);
      continue;
    }
    const ratio = contrast(a, b);
    if (ratio < floor) out.push(`${text}/${surface}: ${ratio.toFixed(2)} < ${floor}`);
  }
  return out;
}

describe("built-in themes", () => {
  for (const theme of BUILT_IN_THEMES) {
    for (const mode of ["light", "dark"] as const) {
      it(`${theme.id} ${mode} clears every WCAG pair DESIGN.md checks`, () => {
        const tokens = theme.modes ? paletteTokens(theme.id, mode, null) : quietTokens(mode);
        expect(tokens).not.toBeNull();
        expect(failures(tokens as Record<string, string>)).toEqual([]);
      });
    }
  }

  it("keeps Quiet's seeds equal to tokens.css", () => {
    for (const mode of ["light", "dark"] as const) {
      const quiet = quietTokens(mode);
      expect(QUIET_SEEDS[mode]).toEqual({
        bg: quiet.bg,
        side: quiet["bg-side"],
        fg: quiet.fg,
        accent: quiet.accent,
      });
    }
  });

  it("derives tokens close to Quiet's hand-tuned ones from Quiet's seeds", () => {
    // The ladder was measured from Quiet: deriving from its seeds lands within
    // a hair of tokens.css, so a derived theme keeps Quiet's rhythm.
    for (const mode of ["light", "dark"] as const) {
      const derived = deriveTokens(QUIET_SEEDS[mode]);
      const quiet = quietTokens(mode);
      for (const key of ["bg-sunk", "fill", "hover", "sel", "line", "line-2", "fg-2"] as const) {
        const a = parseColor(derived[key]);
        const b = parseColor(quiet[key] ?? "");
        expect(Math.abs((a?.l ?? 0) - (b?.l ?? 1)), `${mode} ${key}`).toBeLessThan(0.012);
      }
    }
  });

  it("Quiet overrides nothing, so the page is tokens.css exactly", () => {
    expect(paletteCss("quiet", null)).toBe("");
  });
});

describe("custom themes", () => {
  it("keeps text readable whatever colours are picked", () => {
    // Mid-grey text on a mid-grey page and a pale accent: the derivation
    // pushes every text step over its floor rather than trusting the seeds.
    const awkward: CustomTheme = {
      name: "Fog",
      light: { bg: "#d0d0d0", side: "#c8c8c8", fg: "#808080", accent: "#9fc5ff" },
      dark: { bg: "#3a3a3a", side: "#333333", fg: "#777777", accent: "#203060" },
    };
    for (const mode of ["light", "dark"] as const) {
      const tokens = deriveTokens(awkward[mode]);
      const bad = failures(tokens).filter((failure) => !failure.startsWith("fg/"));
      expect(bad, mode).toEqual([]);
    }
  });

  it("lifts metadata lighter on a mid-grey page with white text (council r1)", () => {
    // #666666 counts as a light page, so toward ink is darker, where no grey
    // reaches 4.5:1. Lighter does.
    const derived = deriveTheme({
      bg: "#666666",
      side: "#666666",
      fg: "#ffffff",
      accent: "#9fc5ff",
    });
    expect(failures(derived.tokens)).toEqual([]);
    expect(derived.unreadable).toEqual([]);
  });

  it("reports what a light page beside a dark sidebar cannot keep readable", () => {
    const derived = deriveTheme({
      bg: "#ffffff",
      side: "#222222",
      fg: "#111111",
      accent: "#1f6fd1",
    });
    // No grey reaches 4.5:1 on both white and near-black.
    expect(derived.unreadable).toEqual(expect.arrayContaining(["fg", "fg-2", "fg-3"]));
    // Metadata takes the grey that reads best on both, and everything else
    // still clears its floor.
    const rest = failures(derived.tokens).filter((failure) => !/^fg(-2|-3)?\//.test(failure));
    expect(rest).toEqual([]);
  });

  it("gives the accent's label 4.5:1 on a mid-grey accent", () => {
    // White reaches only 4.4:1 on #777777; ink darkened far enough clears it.
    for (const mode of ["light", "dark"] as const) {
      const seeds =
        mode === "light"
          ? { bg: "#ffffff", side: "#f4f4f4", fg: "#111111", accent: "#777777" }
          : { bg: "#151515", side: "#101010", fg: "#eeeeee", accent: "#777777" };
      const derived = deriveTheme(seeds);
      expect(failures(derived.tokens).filter((f) => f.startsWith("accent-fg/"))).toEqual([]);
      expect(derived.unreadable).not.toContain("accent-fg");
    }
  });

  it("keeps the accent's label readable at rest, on hover and when pressed (council r2)", () => {
    // Hover and press paint accent-hi (quiet.css): under a dark label it
    // must step lighter, not darker, or even black falls under 4.5:1.
    for (const mode of ["light", "dark"] as const) {
      const seeds =
        mode === "light"
          ? { bg: "#ffffff", side: "#f4f4f4", fg: "#111111", accent: "#777777" }
          : { bg: "#151515", side: "#101010", fg: "#eeeeee", accent: "#777777" };
      const { tokens } = deriveTheme(seeds);
      const label = parseColor(tokens["accent-fg"]);
      const rest = parseColor(tokens.accent);
      const hover = parseColor(tokens["accent-hi"]);
      if (!label || !rest || !hover) throw new Error("missing token");
      // Resting, hover and pressed fills (the last two are both accent-hi).
      for (const [state, fill] of [
        ["rest", rest],
        ["hover", hover],
        ["press", hover],
      ] as const) {
        expect(contrast(label, fill), `${mode} ${state}`).toBeGreaterThanOrEqual(TEXT_FLOOR);
      }
      // The hover fill still differs from the resting one.
      expect(Math.abs(hover.l - rest.l), mode).toBeGreaterThan(0.03);
    }
  });

  it("reports nothing for any built-in", () => {
    for (const theme of BUILT_IN_THEMES) {
      if (!theme.modes) continue;
      for (const mode of ["light", "dark"] as const) {
        const { seeds, ladder } = theme.modes[mode];
        expect(deriveTheme(seeds, ladder).unreadable, `${theme.id} ${mode}`).toEqual([]);
      }
    }
  });

  it("puts a dark page's tokens on the dark selector and names its colour scheme", () => {
    const theme = startingCustomTheme("paper");
    const css = paletteCss("custom", theme);
    expect(css).toContain("html:root.light {");
    expect(css).toContain("html:root.dark {");
    expect(css).toMatch(/html:root\.dark \{\n {2}color-scheme: dark;/);
    for (const token of THEME_TOKENS) expect(css).toContain(`--${token}: oklch(`);
    // The new-thread composer's edge follows the theme's text on both halves.
    const [light, dark] = css.split("html:root.dark {");
    expect(light).toMatch(
      /--composer-line: color-mix\(in oklab, oklch\([^)]+\) 10%, transparent\);/,
    );
    expect(light).toMatch(/--composer-shadow: 0 1px 2px color-mix\(/);
    expect(dark).toMatch(/--composer-line: color-mix\(in oklab, oklch\([^)]+\) 7%, transparent\);/);
    expect(dark).toContain("--composer-shadow: 0 0 0 transparent;");
  });

  it("starts from hex seeds, which the colour fields can show", () => {
    const theme = startingCustomTheme();
    for (const mode of ["light", "dark"] as const) {
      for (const value of Object.values(theme[mode])) expect(value).toMatch(/^#[0-9a-f]{6}$/);
    }
  });

  it("gives the browser the theme's page colour", () => {
    expect(paletteThemeColor("quiet", null)).toEqual({ light: "#fdfdfe", dark: "#131416" });
    const colours = paletteThemeColor("graphite", null);
    expect(colours.light).toBe("#ffffff");
    expect(colours.dark).not.toBe("#131416");
  });
});
