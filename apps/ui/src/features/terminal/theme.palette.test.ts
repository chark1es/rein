// @vitest-environment jsdom
import { afterEach, beforeAll, describe, expect, it } from "vitest";

import { loadPalette, reloadAppearance, setCustomTheme, setPalette } from "@/lib/theme/appearance";
import { contrast, parseColor, toHex } from "@/lib/theme/color";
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
    // ANSI hues stay the dark palette's where they already read.
    expect(theme.red).toBe(terminalTheme(true).red);
  });

  it("stays dark when pinned dark, whatever the theme", () => {
    document.documentElement.className = "light";
    document.documentElement.setAttribute("data-terminal-theme", "dark");
    reloadAppearance();
    setPalette("graphite");
    expect(currentTerminalTheme()).toEqual(terminalTheme(true));
  });

  it("lifts every ANSI colour over 4.5:1 on a mid-grey custom page (council r2)", () => {
    // Quiet's light blue #145ec1 reads 1.13:1 on this page's sunk surface.
    const seeds = { bg: "#666666", side: "#666666", fg: "#ffffff", accent: "#9fc5ff" };
    for (const mode of ["light", "dark"] as const) {
      document.documentElement.className = mode;
      reloadAppearance();
      setCustomTheme({ name: "Grey", light: seeds, dark: seeds });
      setPalette("custom");
      const theme = currentTerminalTheme();
      const surface = parseColor(theme.background ?? "");
      expect(surface, mode).toBeTruthy();
      if (!surface) continue;
      expect(theme.background).toBe(
        hex(
          paletteTokens("custom", mode, { name: "", light: seeds, dark: seeds })?.["bg-sunk"] ?? "",
        ),
      );
      for (const slot of [
        "black",
        "red",
        "green",
        "yellow",
        "blue",
        "magenta",
        "cyan",
        "white",
        "brightBlack",
        "brightRed",
        "brightGreen",
        "brightYellow",
        "brightBlue",
        "brightMagenta",
        "brightCyan",
        "brightWhite",
      ] as const) {
        const color = parseColor(theme[slot] ?? "");
        expect(color, `${mode} ${slot}`).toBeTruthy();
        if (!color) continue;
        expect(contrast(color, surface), `${mode} ${slot} ${theme[slot]}`).toBeGreaterThanOrEqual(
          4.5,
        );
      }
    }
  });
});
