// @vitest-environment jsdom

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { applyTheme, THEME_COLOR } from "@/lib/store/appStore";
import {
  CUSTOM_CSS_RULES,
  CUSTOM_CSS_STYLE_ID,
  KEYS,
  loadPalette,
  PALETTE_STYLE_ID,
  reloadAppearance,
  resetAppearance,
  setCustomCss,
  setPalette,
  themeColorFor,
} from "@/lib/theme/appearance";

// The real file index.html loads before the first paint.
const SOURCE = readFileSync(resolve(__dirname, "../../../public/theme-boot.js"), "utf8");

function systemDark(dark: boolean) {
  vi.stubGlobal(
    "matchMedia",
    vi.fn((query: string) => ({
      matches: dark && query === "(prefers-color-scheme: dark)",
      media: query,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    })),
  );
}

/** Runs the boot script as index.html does, served from `src`. */
function boot(src = "http://localhost/theme-boot.js", search = "") {
  window.history.replaceState(null, "", `/${search}`);
  Object.defineProperty(document, "currentScript", {
    configurable: true,
    value: { src },
  });
  new Function(SOURCE)();
}

function root() {
  const el = document.documentElement;
  return {
    dark: el.classList.contains("dark"),
    light: el.classList.contains("light"),
    theme: el.dataset.theme,
  };
}

beforeAll(async () => {
  await loadPalette();
});

/** A new page: nothing the app put there before. */
function freshPage() {
  document.getElementById(PALETTE_STYLE_ID)?.remove();
  document.getElementById(CUSTOM_CSS_STYLE_ID)?.remove();
  delete document.documentElement.dataset.paletteRev;
  delete document.documentElement.dataset.palette;
}

afterEach(() => {
  freshPage();
  document.getElementById(PALETTE_STYLE_ID)?.remove();
  document.getElementById(CUSTOM_CSS_STYLE_ID)?.remove();
  document.documentElement.className = "";
  delete document.documentElement.dataset.theme;
  document.head.innerHTML = "";
  window.localStorage.clear();
  vi.unstubAllGlobals();
});

describe("theme-boot.js", () => {
  it("puts a saved dark theme on the page when the system is light", () => {
    systemDark(false);
    window.localStorage.setItem("rein.theme", "dark");
    boot();
    expect(root()).toEqual({ dark: true, light: false, theme: "dark" });
  });

  it("puts a saved light theme on the page when the system is dark", () => {
    systemDark(true);
    window.localStorage.setItem("rein.theme", "light");
    boot();
    expect(root()).toEqual({ dark: false, light: true, theme: "light" });
  });

  it("follows the system when nothing is saved", () => {
    systemDark(true);
    boot();
    expect(root().theme).toBe("dark");
  });

  it("reads the key of a build served under a sub-path", () => {
    systemDark(false);
    window.localStorage.setItem("rein.theme", "light");
    window.localStorage.setItem("/app/rein.theme", "dark");
    boot("http://localhost/app/theme-boot.js");
    expect(root().theme).toBe("dark");
  });

  it("lets ?theme= win over the saved theme, as the app does", () => {
    systemDark(false);
    window.localStorage.setItem("rein.theme", "light");
    boot(undefined, "?theme=dark");
    expect(root().theme).toBe("dark");
  });

  it("ignores a saved value it does not know", () => {
    systemDark(false);
    window.localStorage.setItem("rein.theme", "sepia");
    boot();
    expect(root().theme).toBe("light");
  });

  it("colours the theme-color meta like the page", () => {
    systemDark(false);
    window.localStorage.setItem("rein.theme", "dark");
    document.head.innerHTML = '<meta name="theme-color" content="#fdfdfe">';
    boot();
    expect(document.querySelector('meta[name="theme-color"]')?.getAttribute("content")).toBe(
      THEME_COLOR.dark,
    );
  });

  it("sets what applyTheme sets, so the app takes over without a change", () => {
    systemDark(false);
    window.localStorage.setItem("rein.theme", "dark");
    document.head.innerHTML = '<meta name="theme-color" content="#fdfdfe">';
    boot();
    const booted = { ...root(), className: document.documentElement.className };
    const meta = document.querySelector('meta[name="theme-color"]')?.getAttribute("content");
    document.documentElement.className = "";
    applyTheme("dark");
    expect({ ...root(), className: document.documentElement.className }).toEqual(booted);
    expect(document.querySelector('meta[name="theme-color"]')?.getAttribute("content")).toBe(meta);
  });
});

describe("applyTheme", () => {
  it("colours every theme-color meta, including the hosted light/dark pair", () => {
    systemDark(true);
    document.head.innerHTML = [
      '<meta name="theme-color" media="(prefers-color-scheme: light)" content="#fdfdfe">',
      '<meta name="theme-color" media="(prefers-color-scheme: dark)" content="#131416">',
    ].join("");
    applyTheme("light");
    const colours = [...document.querySelectorAll('meta[name="theme-color"]')].map((meta) =>
      meta.getAttribute("content"),
    );
    expect(colours).toEqual([THEME_COLOR.light, THEME_COLOR.light]);
  });
});

describe("theme-boot.js with a theme (ADR-150)", () => {
  /** What the app saved for the next boot, then a fresh page. */
  function savedThenReloaded(save: () => void, mode: "light" | "dark" = "light") {
    window.localStorage.setItem("rein.theme", mode);
    document.documentElement.className = mode;
    document.head.innerHTML = '<meta name="theme-color" content="#fdfdfe">';
    reloadAppearance();
    save();
    const painted = document.getElementById(PALETTE_STYLE_ID)?.textContent ?? "";
    const color = themeColorFor(mode);
    freshPage();
    document.head.innerHTML = '<meta name="theme-color" content="#fdfdfe">';
    document.documentElement.className = "";
    return { painted, color };
  }

  it("paints the saved theme before the app runs, as the app paints it", () => {
    systemDark(false);
    const { painted, color } = savedThenReloaded(() => setPalette("paper"), "dark");
    expect(painted).toContain("html:root.dark {");
    boot();
    expect(document.getElementById(PALETTE_STYLE_ID)?.textContent).toBe(painted);
    expect(document.querySelector('meta[name="theme-color"]')?.getAttribute("content")).toBe(color);
    expect(color).not.toBe(THEME_COLOR.dark);
  });

  it("adds custom CSS last in the body once the page is parsed", () => {
    systemDark(false);
    savedThenReloaded(() => setCustomCss("p { color: red; }"));
    boot();
    expect(document.getElementById(CUSTOM_CSS_STYLE_ID)).toBeNull();
    document.dispatchEvent(new Event("DOMContentLoaded"));
    const sheet = document.getElementById(CUSTOM_CSS_STYLE_ID);
    expect(sheet?.textContent).toBe("p { color: red; }");
    expect(sheet?.parentElement).toBe(document.body);
  });

  it("paints neither in safe mode", () => {
    systemDark(false);
    savedThenReloaded(() => {
      setPalette("contrast");
      setCustomCss("* { display: none; }");
    });
    boot(undefined, "?safe-mode=1");
    document.dispatchEvent(new Event("DOMContentLoaded"));
    expect(document.getElementById(PALETTE_STYLE_ID)).toBeNull();
    expect(document.getElementById(CUSTOM_CSS_STYLE_ID)).toBeNull();
    expect(document.querySelector('meta[name="theme-color"]')?.getAttribute("content")).toBe(
      THEME_COLOR.light,
    );
  });

  it("ignores an unreadable copy", () => {
    systemDark(false);
    window.localStorage.setItem(KEYS.boot, "{not json");
    boot();
    expect(document.getElementById(PALETTE_STYLE_ID)).toBeNull();
    expect(root().theme).toBe("light");
  });

  it("paints custom CSS only when it passed the app's current rules", () => {
    expect(SOURCE).toContain(`record.cssRules === ${CUSTOM_CSS_RULES}`);
    systemDark(false);
    // A copy written before the rules changed (no version) is left for the
    // app to check again.
    window.localStorage.setItem(
      KEYS.boot,
      JSON.stringify({
        v: 1,
        css: "",
        color: { light: "#fdfdfe", dark: "#131416" },
        customCss: "body { background: url(/x.png); }",
      }),
    );
    boot();
    document.dispatchEvent(new Event("DOMContentLoaded"));
    expect(document.getElementById(CUSTOM_CSS_STYLE_ID)).toBeNull();
  });
});

describe("a reset made in safe mode, then a normal start (ADR-150, council r1)", () => {
  /** A sheet that hides the page, saved; then a safe-mode window resets. */
  function resetInSafeMode() {
    window.localStorage.setItem("rein.theme", "light");
    document.documentElement.className = "light";
    window.history.replaceState(null, "", "/");
    reloadAppearance();
    setPalette("paper");
    setCustomCss("body { display: none; }");
    freshPage();
    window.history.replaceState(null, "", "/?safe-mode=1");
    reloadAppearance();
    resetAppearance();
    freshPage();
    document.documentElement.className = "";
  }

  it("paints nothing old when the boot step runs before the app", () => {
    systemDark(false);
    resetInSafeMode();
    boot();
    document.dispatchEvent(new Event("DOMContentLoaded"));
    expect(document.getElementById(CUSTOM_CSS_STYLE_ID)).toBeNull();
    expect(document.getElementById(PALETTE_STYLE_ID)).toBeNull();
    reloadAppearance();
    expect(document.getElementById(CUSTOM_CSS_STYLE_ID)).toBeNull();
    expect(document.getElementById(PALETTE_STYLE_ID)?.textContent).toBe("");
  });

  it("paints nothing old when the app runs before the boot step's late part", () => {
    systemDark(false);
    resetInSafeMode();
    boot();
    reloadAppearance();
    document.dispatchEvent(new Event("DOMContentLoaded"));
    expect(document.getElementById(CUSTOM_CSS_STYLE_ID)).toBeNull();
  });

  it("adds nothing the app took away, even from a stale copy", () => {
    systemDark(false);
    // A copy that still holds a sheet the app has since turned off.
    window.localStorage.setItem(
      KEYS.boot,
      JSON.stringify({
        v: 1,
        key: "quiet",
        css: "",
        color: { light: "#fdfdfe", dark: "#131416" },
        customCss: "body { display: none; }",
        cssRules: CUSTOM_CSS_RULES,
      }),
    );
    boot();
    // The app runs (module scripts run before DOMContentLoaded) with the
    // sheet off, and removes it.
    document.documentElement.className = "light";
    reloadAppearance();
    document.dispatchEvent(new Event("DOMContentLoaded"));
    expect(document.getElementById(CUSTOM_CSS_STYLE_ID)).toBeNull();
  });
});

describe("the outline before the first render (ADR-299)", () => {
  const html = document.documentElement;
  const outline = readFileSync(resolve(__dirname, "../../../index.html"), "utf8");
  const quiet = readFileSync(resolve(__dirname, "../../styles/quiet.css"), "utf8");

  afterEach(() => {
    for (const key of ["boot", "bootSide", "bootTabs"]) delete html.dataset[key];
    html.style.removeProperty("--boot-side");
    window.localStorage.clear();
    delete (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  });

  it("shares the rules of the parts it stands for, so nothing moves", () => {
    for (const [real, drawn] of [
      ["q-app", "q-boot"],
      ["q-side", "q-boot-side"],
      ["q-side-hd", "q-boot-hd"],
      ["q-side-top", "q-boot-top"],
      ["q-side-search", "q-boot-search"],
      ["q-side-ft", "q-boot-ft"],
      ["q-side-rail", "q-boot-rail"],
      ["q-ph-tabbar", "q-boot-tabs"],
    ]) {
      expect(outline, drawn).toContain(`class="${drawn}"`);
      expect(quiet, `${drawn} with ${real}`).toContain(`\n.${real},\n.${drawn} {`);
    }
    // Hidden from screen readers, and inside what React's first render replaces.
    expect(outline).toMatch(/<div id="root">[\s\S]*<div class="q-boot" aria-hidden="true">/);
  });

  it("takes the sidebar this device last had", () => {
    window.localStorage.setItem("rein.layout", JSON.stringify({ sidebarWidth: 330 }));
    boot();
    expect(html.style.getPropertyValue("--boot-side")).toBe("330px");
    expect(html.dataset.bootSide).toBeUndefined();
    window.localStorage.setItem(
      "/app/rein.layout",
      JSON.stringify({ sidebarOpen: false, sidebarWidth: 9_000 }),
    );
    html.style.removeProperty("--boot-side");
    boot("http://localhost/app/theme-boot.js");
    expect(html.dataset.bootSide).toBe("closed");
    // Out of the range the app allows: its default stands.
    expect(html.style.getPropertyValue("--boot-side")).toBe("");
  });

  it("is left out of the desktop and phone apps", () => {
    (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
    boot();
    expect(html.dataset.boot).toBe("off");
  });
});
