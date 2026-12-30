// Applies the saved light/dark theme, and the theme and custom CSS
// (ADR-150), before the first paint, so a reader
// whose theme differs from the system's never sees the other one flash while
// the app's script loads. index.html loads it as a blocking script in <head>;
// it is a file, not inline, because the app's CSP allows only 'self' scripts.
// It also shapes the outline index.html draws until the app's first render.
// `applyTheme` in src/lib/store/appStore.ts takes over once the app runs and
// must set the same classes, attribute and colours.
(() => {
  try {
    const root = document.documentElement;
    // A build under a sub-path keeps its keys under that path (ADR-098), so
    // `/app/theme-boot.js` reads `/app/rein.theme`.
    const src = document.currentScript?.src ?? "";
    const dir = src ? new URL(".", src).pathname : "/";
    const namespace = dir === "/" ? "" : dir;
    const valid = (value) => value === "light" || value === "dark" || value === "system";
    const query = new URLSearchParams(window.location.search).get("theme");
    let theme = valid(query) ? query : null;
    if (!theme) {
      try {
        const stored = window.localStorage.getItem(`${namespace}rein.theme`);
        theme = valid(stored) ? stored : "system";
      } catch {
        // Storage can be refused (a sandboxed demo); the system theme stands.
        theme = "system";
      }
    }
    const dark =
      theme === "dark" ||
      (theme === "system" && window.matchMedia?.("(prefers-color-scheme: dark)").matches === true);
    root.classList.toggle("dark", dark);
    root.classList.toggle("light", !dark);
    root.dataset.theme = dark ? "dark" : "light";
    // The theme and custom CSS (ADR-150), as src/lib/theme/appearance.ts
    // last put them on the page, unless the URL asks for safe mode.
    let record = null;
    const safe = new URLSearchParams(window.location.search).get("safe-mode");
    if (safe === null || safe === "0" || safe === "false") {
      try {
        const parsed = JSON.parse(
          window.localStorage.getItem(`${namespace}rein.themeBoot`) ?? "null",
        );
        if (parsed && parsed.v === 1) record = parsed;
      } catch {
        // No copy, or an unreadable one: Quiet stands.
      }
    }
    if (record && typeof record.css === "string" && record.css) {
      const style = document.createElement("style");
      style.id = "rein-palette";
      style.textContent = record.css;
      document.head.appendChild(style);
    }
    // Custom CSS only when it passed the app's current rules
    // (CUSTOM_CSS_RULES in src/lib/theme/customCss.ts): a sheet saved under
    // older rules waits for the app to check it again.
    if (
      record &&
      record.cssRules === 3 &&
      typeof record.customCss === "string" &&
      record.customCss
    ) {
      // Last in <body>, after every app sheet, as the app keeps it.
      const css = record.customCss;
      document.addEventListener(
        "DOMContentLoaded",
        () => {
          // The app ran first (module scripts run before this event) and
          // decided what is on the page: a sheet it took away stays away.
          if (root.dataset.paletteRev) return;
          if (document.getElementById("rein-custom-css")) return;
          const style = document.createElement("style");
          style.id = "rein-custom-css";
          style.textContent = css;
          document.body.appendChild(style);
        },
        { once: true },
      );
    }
    // The page colour (tokens.css --bg, or the theme's), in hex because not
    // every browser reads oklch in a theme-color meta. The hosted build's
    // light/dark pair comes later in <head>; `applyTheme` sets those once the
    // app runs.
    const hex = (value) => typeof value === "string" && /^#[0-9a-f]{6}$/i.test(value);
    const color = dark
      ? hex(record?.color?.dark)
        ? record.color.dark
        : "#131416"
      : hex(record?.color?.light)
        ? record.color.light
        : "#fdfdfe";
    for (const meta of document.querySelectorAll('meta[name="theme-color"]')) {
      meta.setAttribute("content", color);
    }
  } catch {
    // Never block the app over a theme.
  }
})();

// The outline of the shell (index.html, `.q-boot`): the sidebar as this device
// last had it (`rein.layout`, appStore.ts), and the phone's tab bar on the
// screens that have one. The desktop and phone apps load from the device in one
// go and lay their top row out for the system's window buttons, so they skip it.
(() => {
  try {
    const root = document.documentElement;
    if ("__TAURI_INTERNALS__" in window) {
      root.dataset.boot = "off";
      return;
    }
    const src = document.currentScript?.src ?? "";
    const dir = src ? new URL(".", src).pathname : "/";
    const namespace = dir === "/" ? "" : dir;
    let path = window.location.pathname;
    if (path.startsWith(dir)) path = `/${path.slice(dir.length)}`;
    // Pushed screens carry their own back button instead of the tabs.
    if (!/^\/(?:t|ide|pairing|add|approve)(?:\/|$)/.test(path)) root.dataset.bootTabs = "";
    let layout = null;
    try {
      layout = JSON.parse(window.localStorage.getItem(`${namespace}rein.layout`) ?? "null");
    } catch {
      // Storage refused, or unreadable: the app starts from its defaults too.
    }
    if (layout?.sidebarOpen === false) root.dataset.bootSide = "closed";
    const width = Number(layout?.sidebarWidth);
    if (width >= 240 && width <= 420) root.style.setProperty("--boot-side", `${width}px`);
  } catch {
    // Never block the app over an outline.
  }
})();

// The web app's own script, or a file it cannot start without, may not arrive: a
// deploy renamed it, or the connection dropped. The page is then loaded again,
// once per build in a tab, and after that it says so with a Retry. What loads
// later has lib/platform/staleChunks.ts. The desktop and phone apps start from
// the device, and a dev server says itself what is wrong.
(() => {
  try {
    if ("__TAURI_INTERNALS__" in window) return;
    const src = document.currentScript?.src ?? "";
    const dir = src ? new URL(".", src).pathname : "/";
    const namespace = dir === "/" ? "" : dir;
    const key = `${namespace}rein.startReloadedFor`;
    // No catalogue is there yet, so the few words are kept here.
    const WORDS = {
      en: ["rein could not load. Check your connection.", "Retry"],
      es: ["rein no se pudo cargar. Comprueba tu conexión.", "Reintentar"],
      ja: ["rein を読み込めませんでした。接続を確認してください。", "再試行"],
      zh: ["rein 无法加载。请检查网络连接。", "重试"],
    };
    const words = () => {
      let saved = null;
      try {
        saved = window.localStorage.getItem(`${namespace}rein.locale`);
      } catch {
        // Storage refused: the browser's languages decide.
      }
      for (const language of [saved, ...(window.navigator.languages ?? [])]) {
        const known = WORDS[String(language ?? "").slice(0, 2)];
        if (known) return known;
      }
      return WORDS.en;
    };
    const sayFailed = () => {
      const root = document.getElementById("root");
      if (!root) return;
      const [message, retry] = words();
      const box = document.createElement("div");
      box.setAttribute("role", "alert");
      box.style.cssText =
        "min-height:100dvh;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:12px;padding:16px;text-align:center";
      const text = document.createElement("p");
      text.textContent = message;
      const button = document.createElement("button");
      button.type = "button";
      button.className = "q-btn secondary";
      button.textContent = retry;
      button.addEventListener("click", () => window.location.reload());
      box.append(text, button);
      root.replaceChildren(box);
    };
    /** Whether this build may be loaded again, noting that it was. */
    const mayReload = (build) => {
      try {
        if (window.sessionStorage.getItem(key) === build) return false;
        window.sessionStorage.setItem(key, build);
        return window.sessionStorage.getItem(key) === build;
      } catch {
        // It could not remember, so it might never stop.
        return false;
      }
    };
    // A file that does not load reports to its own element, and a module's
    // imports to the module's: only capturing sees it here.
    window.addEventListener(
      "error",
      (event) => {
        const failed = event.target;
        if (failed?.tagName !== "SCRIPT" || failed.type !== "module") return;
        if (!failed.src.includes("/assets/")) return;
        if (mayReload(failed.src)) window.location.reload();
        else sayFailed();
      },
      true,
    );
  } catch {
    // Without the guard the app starts as it did.
  }
})();
