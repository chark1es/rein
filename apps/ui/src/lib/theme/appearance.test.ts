// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import {
  CUSTOM_CSS_MAX,
  CUSTOM_CSS_STYLE_ID,
  customCssProblem,
  getAppearance,
  KEYS,
  PALETTE_STYLE_ID,
  parseThemeJson,
  reloadAppearance,
  resetAppearance,
  setCustomCss,
  setCustomCssOn,
  setCustomTheme,
  setPalette,
  themeColorFor,
  themeJson,
} from "./appearance";
import { startingCustomTheme } from "./palette";

function paletteSheet(): string {
  return document.getElementById(PALETTE_STYLE_ID)?.textContent ?? "";
}

function customSheet(): HTMLElement | null {
  return document.getElementById(CUSTOM_CSS_STYLE_ID);
}

function boot(): { css: string; customCss: string; color: { light: string; dark: string } } | null {
  const raw = window.localStorage.getItem(KEYS.boot);
  return raw ? JSON.parse(raw) : null;
}

beforeEach(() => {
  window.localStorage.clear();
  window.history.replaceState(null, "", "/");
  document.head.innerHTML = '<meta name="theme-color" content="#fdfdfe">';
  document.body.innerHTML = "";
  document.documentElement.className = "light";
  reloadAppearance();
});

afterEach(() => {
  window.history.replaceState(null, "", "/");
});

describe("themes on the page", () => {
  it("overrides nothing for Quiet and saves no boot copy", () => {
    expect(getAppearance().palette).toBe("quiet");
    expect(paletteSheet()).toBe("");
    expect(boot()).toBeNull();
    expect(document.documentElement.dataset.palette).toBe("quiet");
  });

  it("puts a built-in theme's tokens on the page and keeps them for the next boot", () => {
    setPalette("paper");
    expect(paletteSheet()).toContain("html:root.light {");
    expect(paletteSheet()).toContain("--bg-side: oklch(");
    expect(document.documentElement.dataset.palette).toBe("paper");
    // The status bar follows the theme's own page colour.
    const meta = document.querySelector<HTMLMetaElement>('meta[name="theme-color"]');
    expect(meta?.content).toBe(themeColorFor("light"));
    expect(meta?.content).not.toBe("#fdfdfe");
    expect(boot()).toMatchObject({ css: paletteSheet(), customCss: "" });
  });

  it("keeps the choice across a reload", () => {
    setPalette("graphite");
    reloadAppearance();
    expect(getAppearance().palette).toBe("graphite");
    expect(paletteSheet()).toContain("html:root.dark {");
  });

  it("drops the boot copy when going back to Quiet", () => {
    setPalette("contrast");
    expect(boot()).not.toBeNull();
    setPalette("quiet");
    expect(boot()).toBeNull();
    expect(paletteSheet()).toBe("");
  });

  it("saves the person's theme and shows it at once", () => {
    const theme = { ...startingCustomTheme(), name: "Harbour" };
    theme.light.accent = "#1f6fd1";
    setCustomTheme(theme);
    expect(getAppearance().palette).toBe("custom");
    expect(JSON.parse(window.localStorage.getItem(KEYS.custom) ?? "{}")).toMatchObject({
      name: "Harbour",
    });
    reloadAppearance();
    expect(getAppearance().custom?.light.accent).toBe("#1f6fd1");
    expect(paletteSheet()).toContain("--accent: oklch(");
  });

  it("ignores a saved custom theme whose colours are not plain hex", () => {
    window.localStorage.setItem(KEYS.palette, "custom");
    const bad = startingCustomTheme();
    bad.light.bg = "red; } body { display: none";
    window.localStorage.setItem(KEYS.custom, JSON.stringify(bad));
    reloadAppearance();
    expect(getAppearance().palette).toBe("quiet");
    expect(getAppearance().custom).toBeNull();
    expect(paletteSheet()).not.toContain("display: none");
  });
});

describe("theme files", () => {
  it("reads back what it exports", () => {
    const theme = { ...startingCustomTheme("paper"), name: "Warm" };
    const result = parseThemeJson(themeJson(theme));
    expect(result).toEqual({ ok: true, theme });
  });

  it("refuses files that are not rein themes, and colours that could break out of CSS", () => {
    expect(parseThemeJson("not json")).toEqual({ ok: false, reason: "notJson" });
    expect(parseThemeJson("{}")).toEqual({ ok: false, reason: "notTheme" });
    const theme = JSON.parse(themeJson(startingCustomTheme()));
    expect(parseThemeJson(JSON.stringify({ ...theme, version: 99 }))).toEqual({
      ok: false,
      reason: "newer",
    });
    theme.dark.fg = "#fff;}*{color:red";
    expect(parseThemeJson(JSON.stringify(theme))).toEqual({ ok: false, reason: "notTheme" });
  });
});

describe("custom CSS", () => {
  it("allows inline data and fragment references", () => {
    expect(customCssProblem('[data-slot="button"] { border-radius: 2px; }')).toBeNull();
    expect(customCssProblem("a { background: url(data:image/png;base64,AAAA); }")).toBeNull();
    expect(customCssProblem("a { mask: url('#shape'); }")).toBeNull();
  });

  it("refuses anything that loads from elsewhere, however it is spelt", () => {
    expect(customCssProblem('@import "https://example.com/x.css";')).toBe("import");
    expect(customCssProblem("@IMPORT url(x.css);")).toBe("import");
    expect(customCssProblem("a { background: url(https://example.com/a.png) }")).toBe("url");
    expect(customCssProblem('a { background: url( "//example.com/a" ) }')).toBe("url");
    // A CSS escape spells url( without the letters.
    expect(customCssProblem("a { background: \\75rl(https://example.com/a) }")).toBe("url");
    expect(customCssProblem("a { background: u\\rl(https://example.com/a) }")).toBe("url");
    expect(customCssProblem("a { background: image-set('x.png' 1x) }")).toBe("imageSet");
    expect(customCssProblem("a { background: src('x.png') }")).toBe("imageSet");
    expect(customCssProblem("a{}".repeat(CUSTOM_CSS_MAX))).toBe("tooLong");
  });

  it("puts accepted CSS last in the body and keeps it for the next boot", () => {
    document.body.innerHTML = "<div id=app></div>";
    expect(setCustomCss("body { letter-spacing: 1px; }")).toBeNull();
    const sheet = customSheet();
    expect(sheet?.parentElement).toBe(document.body);
    expect(document.body.lastElementChild).toBe(sheet);
    expect(sheet?.textContent).toBe("body { letter-spacing: 1px; }");
    expect(boot()?.customCss).toBe("body { letter-spacing: 1px; }");
  });

  it("saves nothing it refuses", () => {
    expect(setCustomCss("@import 'x.css';")).toBe("import");
    expect(getAppearance().customCss).toBe("");
    expect(customSheet()).toBeNull();
  });

  it("turns off and on without losing the sheet", () => {
    setCustomCss("p { color: red; }");
    setCustomCssOn(false);
    expect(customSheet()).toBeNull();
    expect(getAppearance().customCss).toBe("p { color: red; }");
    setCustomCssOn(true);
    expect(customSheet()?.textContent).toBe("p { color: red; }");
  });
});

describe("the way back", () => {
  it("the reset chord's action brings Quiet back and turns custom CSS off, keeping both", () => {
    setCustomTheme(startingCustomTheme("paper"));
    setCustomCss("* { display: none; }");
    resetAppearance();
    expect(getAppearance()).toMatchObject({ palette: "quiet", customCssOn: false });
    expect(getAppearance().custom).not.toBeNull();
    expect(getAppearance().customCss).toBe("* { display: none; }");
    expect(customSheet()).toBeNull();
    expect(paletteSheet()).toBe("");
    // The next boot paints nothing of either.
    expect(boot()).toBeNull();
  });

  it("?safe-mode leaves the theme and CSS off for this window without changing what is saved", () => {
    setPalette("paper");
    setCustomCss("* { display: none; }");
    const saved = window.localStorage.getItem(KEYS.boot);
    window.history.replaceState(null, "", "/?safe-mode=1");
    reloadAppearance();
    expect(getAppearance().safeMode).toBe(true);
    expect(paletteSheet()).toBe("");
    expect(customSheet()).toBeNull();
    expect(document.documentElement.dataset.palette).toBe("quiet");
    expect(window.localStorage.getItem(KEYS.boot)).toBe(saved);
    expect(window.localStorage.getItem(KEYS.palette)).toBe("paper");
    // Without the flag, everything comes back.
    window.history.replaceState(null, "", "/");
    reloadAppearance();
    expect(paletteSheet()).not.toBe("");
    expect(customSheet()).not.toBeNull();
  });
});
