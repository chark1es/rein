import type { ITheme } from "@xterm/xterm";

import { lift, parseColor, toHex } from "@/lib/theme/color";

/**
 * Maps the Quiet native palette onto xterm's ANSI slots.
 *
 * The terminal follows the app theme: the light theme uses the sunk surface
 * with dark ink, and the dark theme uses the dark sunk surface. ANSI hues
 * mirror the semantic palette so command output stays legible in both.
 */
export function terminalTheme(dark: boolean): ITheme {
  if (dark) {
    return {
      background: "#0f1012",
      foreground: "#ecedef",
      cursor: "#80b3fd",
      cursorAccent: "#0f1012",
      selectionBackground: "rgba(128, 179, 253, 0.26)",
      black: "#2b2d31",
      red: "#f87e77",
      green: "#76cf8a",
      yellow: "#f0be67",
      blue: "#80b3fd",
      magenta: "#d5a6e6",
      cyan: "#7fd1cf",
      white: "#c8cacd",
      brightBlack: "#8a8c90",
      brightRed: "#ffa39c",
      brightGreen: "#9ce0aa",
      brightYellow: "#f7d392",
      brightBlue: "#a8c9ff",
      brightMagenta: "#e5c0f2",
      brightCyan: "#a2e2e0",
      brightWhite: "#f7f8f9",
    };
  }
  return {
    background: "#f7f8f9",
    foreground: "#17181b",
    cursor: "#145ec1",
    cursorAccent: "#f7f8f9",
    selectionBackground: "rgba(20, 94, 193, 0.18)",
    black: "#17181b",
    red: "#be2323",
    green: "#1d7339",
    yellow: "#8f520d",
    blue: "#145ec1",
    magenta: "#8b3f9e",
    cyan: "#1c6a72",
    white: "#505356",
    brightBlack: "#64666a",
    brightRed: "#d13a34",
    brightGreen: "#2a8a48",
    brightYellow: "#a86510",
    brightBlue: "#2f72d6",
    brightMagenta: "#a052b4",
    brightCyan: "#2a7f88",
    brightWhite: "#17181b",
  };
}

/** Resolves the active theme without depending on a React render. */
export function isDarkTheme(): boolean {
  const root = document.documentElement;
  if (root.getAttribute("data-terminal-theme") === "dark") return true;
  if (root.classList.contains("dark")) return true;
  if (root.classList.contains("light")) return false;
  return window.matchMedia?.("(prefers-color-scheme: dark)").matches ?? false;
}

/** xterm's sixteen ANSI text colours. */
const ANSI_SLOTS = [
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
] as const;

/** Terminal text clears the same 4.5:1 as the rest of the page's text. */
const ANSI_FLOOR = 4.5;

/** `#rrggbb` as `rgba()` at `alpha`. */
function withAlpha(hex: string, alpha: number): string {
  const n = Number.parseInt(hex.slice(1), 16);
  return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, ${alpha})`;
}

/**
 * The terminal's palette for the page as it is now. Quiet keeps the
 * hand-tuned palette above; any other theme (ADR-150) gives the terminal its
 * sunk surface, text, dim text and accent, so the drawer matches the page,
 * and moves each ANSI colour in lightness until it reads 4.5:1 on that
 * surface: the hand-tuned hues assume Quiet's background, and a custom page
 * can sit anywhere. A terminal pinned dark keeps the dark palette whatever
 * the theme.
 */
export function currentTerminalTheme(): ITheme {
  const dark = isDarkTheme();
  const base = terminalTheme(dark);
  const root = document.documentElement;
  if (root.getAttribute("data-terminal-theme") === "dark") return base;
  const palette = root.getAttribute("data-palette");
  if (!palette || palette === "quiet") return base;
  const style = getComputedStyle(root);
  const read = (name: string): string | null => {
    const color = parseColor(style.getPropertyValue(name));
    return color ? toHex(color) : null;
  };
  const background = read("--bg-sunk");
  const foreground = read("--fg");
  const cursor = read("--accent-tx");
  const dim = read("--fg-3");
  const theme: ITheme = {
    ...base,
    ...(background ? { background, cursorAccent: background } : {}),
    ...(foreground ? { foreground } : {}),
    ...(cursor ? { cursor, selectionBackground: withAlpha(cursor, dark ? 0.26 : 0.18) } : {}),
    ...(dim ? { brightBlack: dim } : {}),
  };
  const surface = parseColor(theme.background ?? "");
  if (!surface) return theme;
  for (const slot of ANSI_SLOTS) {
    const color = parseColor(theme[slot] ?? "");
    if (color) theme[slot] = toHex(lift(color, [surface], ANSI_FLOOR, surface.l < 0.5));
  }
  return theme;
}
