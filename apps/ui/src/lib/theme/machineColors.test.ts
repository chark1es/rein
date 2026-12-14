import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

import { contrast, parseColor } from "./color";
import { MACHINE_COLOR_ORDER, MACHINE_COLORS } from "./machineColors";
import { BUILT_IN_THEMES, paletteTokens, UI_FLOOR } from "./palette";

const TOKENS_CSS = readFileSync(resolve(__dirname, "../../styles/tokens.css"), "utf8");

function quiet(mode: "light" | "dark", token: string): string {
  const selector = mode === "light" ? ":root {" : ".dark {";
  const start = TOKENS_CSS.indexOf(selector);
  const block = TOKENS_CSS.slice(start, TOKENS_CSS.indexOf("\n}", start));
  return new RegExp(`--${token}: (oklch\\([^)]*\\));`).exec(block)?.[1] ?? "";
}

describe("computer colours", () => {
  it("offers each colour once, in the picker's order", () => {
    expect(new Set(MACHINE_COLOR_ORDER).size).toBe(Object.keys(MACHINE_COLORS).length);
  });

  // A mark is a non-text graphic: 3:1 against what it sits on (WCAG 1.4.11).
  for (const theme of BUILT_IN_THEMES) {
    for (const mode of ["light", "dark"] as const) {
      it(`stays visible on ${theme.id} ${mode}'s page and sidebar`, () => {
        const tokens = paletteTokens(theme.id, mode, null);
        const surfaces = tokens
          ? [tokens.bg, tokens["bg-side"], tokens.sel]
          : [quiet(mode, "bg"), quiet(mode, "bg-side"), quiet(mode, "sel")];
        const low: string[] = [];
        for (const [name, value] of Object.entries(MACHINE_COLORS)) {
          const mark = parseColor(value);
          for (const surface of surfaces) {
            const under = parseColor(surface);
            if (!mark || !under) throw new Error("unparsed colour");
            const ratio = contrast(mark, under);
            if (ratio < UI_FLOOR) low.push(`${name} on ${surface}: ${ratio.toFixed(2)}`);
          }
        }
        expect(low).toEqual([]);
      });
    }
  }
});
