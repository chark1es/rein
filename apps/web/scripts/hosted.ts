/**
 * The parts of the hosted web app's build that are plain data (ADR-098): the
 * web app manifest and the `<head>` tags that make `/app/` installable the
 * way T3 Code's web app is. There is no service worker: browsers install a
 * page with a manifest without one, and the app has nothing it may cache.
 */

/** Where the relay serves the hosted app. */
export const APP_BASE = "/app/";

/** `--bg` from apps/ui/src/styles/tokens.css, light and dark, as hex. */
export const THEME = { light: "#fdfdfe", dark: "#131416" } as const;

/** The brand icons copied next to the build (apps/web/static). */
export const ICONS = [
  { src: "icons/icon-256.png", sizes: "256x256", type: "image/png" },
  { src: "icons/icon-512.png", sizes: "512x512", type: "image/png" },
  { src: "icons/icon.svg", sizes: "any", type: "image/svg+xml" },
] as const;

export function manifest(base = APP_BASE): Record<string, unknown> {
  return {
    id: base,
    name: "rein",
    short_name: "rein",
    description: "Your coding agents on your own computers, from any browser.",
    start_url: base,
    scope: base,
    display: "standalone",
    background_color: THEME.dark,
    theme_color: THEME.dark,
    icons: ICONS.map((icon) => ({ ...icon, src: `${base}${icon.src}`, purpose: "any" })),
  };
}

/** The tags the hosted page adds to the shared `index.html`'s `<head>`. */
export function headTags(base = APP_BASE): string {
  return [
    `<link rel="manifest" href="${base}manifest.webmanifest" />`,
    `<link rel="apple-touch-icon" href="${base}icons/icon-256.png" />`,
    `<meta name="theme-color" media="(prefers-color-scheme: light)" content="${THEME.light}" />`,
    `<meta name="theme-color" media="(prefers-color-scheme: dark)" content="${THEME.dark}" />`,
    `<meta name="mobile-web-app-capable" content="yes" />`,
    `<meta name="apple-mobile-web-app-title" content="rein" />`,
    `<meta name="description" content="Your coding agents on your own computers, from any browser." />`,
    `<meta name="referrer" content="no-referrer" />`,
  ].join("\n    ");
}

/**
 * The built `index.html` with the hosted tags. The shared page's single
 * `theme-color` is replaced by the light and dark pair.
 */
export function hostedIndex(html: string, base = APP_BASE): string {
  const withoutTheme = html.replace(/\s*<meta name="theme-color"[^>]*>/, "");
  if (!withoutTheme.includes("</head>")) throw new Error("index.html has no </head>");
  return withoutTheme.replace(/\s*<\/head>/, `\n    ${headTags(base)}\n  </head>`);
}
