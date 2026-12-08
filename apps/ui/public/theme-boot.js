// Applies the saved light/dark theme before the first paint, so a reader
// whose theme differs from the system's never sees the other one flash while
// the app's script loads. index.html loads it as a blocking script in <head>;
// it is a file, not inline, because the app's CSP allows only 'self' scripts.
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
    // The page colour (tokens.css --bg), in hex because not every browser
    // reads oklch in a theme-color meta. The hosted build's light/dark pair
    // comes later in <head>; `applyTheme` sets those once the app runs.
    for (const meta of document.querySelectorAll('meta[name="theme-color"]')) {
      meta.setAttribute("content", dark ? "#131416" : "#fdfdfe");
    }
  } catch {
    // Never block the app over a theme.
  }
})();
