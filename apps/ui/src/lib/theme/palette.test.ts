import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

import { contrast, parseColor } from "./color";
import {
  BUILT_IN_THEMES,
  type CustomTheme,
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

  it("puts a dark page's tokens on the dark selector and names its colour scheme", () => {
    const theme = startingCustomTheme("paper");
    const css = paletteCss("custom", theme);
    expect(css).toContain("html:root.light {");
    expect(css).toContain("html:root.dark {");
    expect(css).toMatch(/html:root\.dark \{\n {2}color-scheme: dark;/);
    for (const token of THEME_TOKENS) expect(css).toContain(`--${token}: oklch(`);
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
