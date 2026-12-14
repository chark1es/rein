// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CUSTOM_CSS_RULES } from "./customCss";

/**
 * The startup path (ADR-150): the colour maths (palette.ts) is not in the
 * startup bundle, so a fresh app paints the saved theme from the boot copy
 * and loads palette.ts only when it must. Each test imports a fresh copy of
 * the module, as a page load does.
 */

const SOURCE = readFileSync(resolve(__dirname, "appearance.ts"), "utf8");

type Module = typeof import("./appearance");

async function fresh(): Promise<Module> {
  vi.resetModules();
  return import("./appearance");
}

function sheet(): string | null {
  return document.getElementById("rein-palette")?.textContent ?? null;
}

const BOOT_CSS = "html:root.light {\n  --bg: oklch(0.9 0 0);\n}";

function saveBoot(key: string, css = BOOT_CSS) {
  window.localStorage.setItem(
    "rein.themeBoot",
    JSON.stringify({
      v: 1,
      key,
      css,
      color: { light: "#e3e3e3", dark: "#111111" },
      customCss: "",
      cssRules: CUSTOM_CSS_RULES,
    }),
  );
}

beforeEach(() => {
  window.localStorage.clear();
  window.history.replaceState(null, "", "/");
  document.head.innerHTML = '<meta name="theme-color" content="#fdfdfe">';
  document.body.innerHTML = "";
  document.documentElement.className = "light";
  // Timers fire only when a test moves the clock, so an idle refresh from
  // one test never lands in the next.
  vi.useFakeTimers({ toFake: ["setTimeout"] });
});

afterEach(() => {
  vi.useRealTimers();
});

describe("appearance at startup", () => {
  it("does not import palette.ts at the top", () => {
    expect(SOURCE).not.toMatch(/^import[^;]*from "\.\/palette";/m);
    expect(SOURCE).not.toMatch(/^import[^;]*from "\.\/color";/m);
  });

  it("paints the saved theme from the boot copy without loading palette.ts", async () => {
    window.localStorage.setItem("rein.palette", "paper");
    saveBoot("paper");
    const appearance = await fresh();
    appearance.applyAppearance();
    expect(sheet()).toBe(BOOT_CSS);
    expect(appearance.themeColorFor("light")).toBe("#e3e3e3");
    expect(appearance.paletteLoaded()).toBe(false);
  });

  it("resets and enters safe mode at once, with nothing to load", async () => {
    window.localStorage.setItem("rein.palette", "paper");
    window.localStorage.setItem("rein.customCss", "p { color: red; }");
    window.localStorage.setItem("rein.customCssOn", "true");
    saveBoot("paper");
    const appearance = await fresh();
    appearance.applyAppearance();
    appearance.resetAppearance();
    expect(sheet()).toBe("");
    expect(document.getElementById("rein-custom-css")).toBeNull();
    expect(window.localStorage.getItem("rein.themeBoot")).toBeNull();
    expect(appearance.paletteLoaded()).toBe(false);

    window.localStorage.setItem("rein.palette", "paper");
    saveBoot("paper");
    window.history.replaceState(null, "", "/?safe-mode");
    const safe = await fresh();
    safe.applyAppearance();
    expect(sheet()).toBe("");
    expect(safe.paletteLoaded()).toBe(false);
  });

  it("works out a theme the boot copy is not for once palette.ts is here", async () => {
    window.localStorage.setItem("rein.palette", "graphite");
    saveBoot("paper");
    const appearance = await fresh();
    appearance.applyAppearance();
    // What theme-boot.js painted stays until then.
    expect(sheet()).toBeNull();
    await appearance.loadPalette();
    await vi.waitFor(() => expect(sheet()).toContain("html:root.dark {"));
    expect(document.documentElement.dataset.palette).toBe("graphite");
    expect(JSON.parse(window.localStorage.getItem("rein.themeBoot") ?? "{}").key).toBe("graphite");
  });

  it("brings a boot copy from an older build up to date once idle", async () => {
    window.localStorage.setItem("rein.palette", "paper");
    saveBoot("paper");
    const appearance = await fresh();
    appearance.applyAppearance();
    expect(sheet()).toBe(BOOT_CSS);
    await vi.advanceTimersByTimeAsync(2_000);
    await appearance.loadPalette();
    await vi.waitFor(() => expect(sheet()).toContain("html:root.dark {"));
    expect(sheet()).not.toBe(BOOT_CSS);
  });

  it("leaves storage alone in safe mode, even with a copy to refresh", async () => {
    window.localStorage.setItem("rein.palette", "paper");
    saveBoot("paper");
    const before = window.localStorage.getItem("rein.themeBoot");
    window.history.replaceState(null, "", "/?safe-mode=1");
    const appearance = await fresh();
    appearance.applyAppearance();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(window.localStorage.getItem("rein.themeBoot")).toBe(before);
    expect(appearance.paletteLoaded()).toBe(false);
  });
});
