/**
 * Code-block highlighting (ADR-150). Loaded with Shiki, on the first code
 * block, so none of it is in the startup bundle.
 */
import { codeToHtml, createCssVariablesTheme } from "shiki";

import { TOKEN_CODE_THEME } from "./themeIds";

/**
 * The token each of Shiki's CSS-variable colours falls back to in
 * TOKEN_CODE_THEME. Each is one palette.ts checks on `bg-sunk`.
 */
export const CODE_TOKEN_COLORS = {
  foreground: "fg",
  background: "bg-sunk",
  "token-keyword": "syn-kw",
  "token-string": "syn-str",
  "token-string-expression": "syn-str",
  "token-function": "syn-fn",
  "token-constant": "syn-fn",
  "token-comment": "syn-cm",
  "token-parameter": "fg",
  "token-punctuation": "fg-2",
  "token-link": "syn-str",
  "token-inserted": "syn-str",
  "token-deleted": "danger",
  "token-changed": "syn-fn",
  "ansi-black": "fg",
  "ansi-red": "danger",
  "ansi-green": "syn-str",
  "ansi-yellow": "fg",
  "ansi-blue": "syn-fn",
  "ansi-magenta": "syn-kw",
  "ansi-cyan": "syn-str",
  "ansi-white": "fg",
  "ansi-bright-black": "fg-2",
  "ansi-bright-red": "danger",
  "ansi-bright-green": "syn-str",
  "ansi-bright-yellow": "fg",
  "ansi-bright-blue": "syn-fn",
  "ansi-bright-magenta": "syn-kw",
  "ansi-bright-cyan": "syn-str",
  "ansi-bright-white": "fg",
} as const;

type ShikiTheme = ReturnType<typeof createCssVariablesTheme>;

let tokenTheme: ShikiTheme | null = null;

/** What Shiki is given for `name`: a bundled theme's name, or rein's token theme. */
function themeFor(name: string): string | ShikiTheme {
  if (name !== TOKEN_CODE_THEME) return name;
  tokenTheme ??= createCssVariablesTheme({
    name: TOKEN_CODE_THEME,
    variableDefaults: Object.fromEntries(
      Object.entries(CODE_TOKEN_COLORS).map(([key, token]) => [key, `var(--${token})`]),
    ),
    fontStyle: true,
  });
  return tokenTheme;
}

/** `code` highlighted as `language` in the Shiki theme `name`. */
export async function highlightCode(code: string, language: string, name: string) {
  return codeToHtml(code, { lang: language, theme: themeFor(name) });
}
