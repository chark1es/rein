// @vitest-environment jsdom
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import { loadPalette, reloadAppearance, setPalette } from "@/lib/theme/appearance";
import { parseColor, toHex } from "@/lib/theme/color";
import { paletteTokens } from "@/lib/theme/palette";
import { currentTerminalTheme, terminalTheme } from "./theme";

// The colour maths loads on demand; here it is loaded up front so each
// change applies at once.
beforeAll(async () => {
  await loadPalette();
});

afterEach(() => {
  window.localStorage.clear();
  document.documentElement.className = "";
  document.documentElement.removeAttribute("data-terminal-theme");
  document.head.innerHTML = "";
  reloadAppearance();
});

const hex = (value: string) => toHex(parseColor(value) ?? { l: 0, c: 0, h: 0 });

describe("the terminal follows the theme (ADR-150)", () => {
  it("keeps Quiet's hand-tuned palette", () => {
    document.documentElement.className = "light";
    reloadAppearance();
    expect(currentTerminalTheme()).toEqual(terminalTheme(false));
  });

  it("takes another theme's sunk surface, text and accent", () => {
    document.documentElement.className = "dark";
    reloadAppearance();
    setPalette("paper");
    const tokens = paletteTokens("paper", "dark", null);
    const theme = currentTerminalTheme();
    expect(theme.background).toBe(hex(tokens?.["bg-sunk"] ?? ""));
    expect(theme.foreground).toBe(hex(tokens?.fg ?? ""));
    expect(theme.cursor).toBe(hex(tokens?.["accent-tx"] ?? ""));
    // ANSI hues stay the dark palette's.
    expect(theme.red).toBe(terminalTheme(true).red);
  });

  it("stays dark when pinned dark, whatever the theme", () => {
    document.documentElement.className = "light";
    document.documentElement.setAttribute("data-terminal-theme", "dark");
    reloadAppearance();
    setPalette("graphite");
    expect(currentTerminalTheme()).toEqual(terminalTheme(true));
  });
});
