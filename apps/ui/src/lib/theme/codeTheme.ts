/**
 * Code-block highlighting (ADR-150). Shiki loads on demand; this module is
 * small so the thread can import it up front.
 */
import { CODE_TOKEN_COLORS, TOKEN_CODE_THEME } from "./themeIds";

type Shiki = typeof import("shiki");
type ShikiTheme = ReturnType<Shiki["createCssVariablesTheme"]>;

let tokenTheme: ShikiTheme | null = null;

/** What Shiki is given for `name`: a bundled theme's name, or rein's token theme. */
function themeFor(name: string, shiki: Shiki): string | ShikiTheme {
  if (name !== TOKEN_CODE_THEME) return name;
  tokenTheme ??= shiki.createCssVariablesTheme({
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
  const shiki = await import("shiki");
  return shiki.codeToHtml(code, { lang: language, theme: themeFor(name, shiki) });
}
