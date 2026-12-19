/**
 * Code-block highlighting (ADR-150). Loaded with Shiki, on the first code
 * block, so none of it is in the startup bundle.
 */
import {
  codeToHtml,
  createCssVariablesTheme,
  type GrammarState,
  getSingletonHighlighter,
  hastToHtml,
} from "shiki";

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

/**
 * Lines highlighted in one go. A longer block is coloured a batch at a time,
 * each in its own idle moment, carrying the grammar's state from one batch to
 * the next (T3 Code #11196), so a 1,500-line file is never one long task.
 */
export const HIGHLIGHT_BATCH_LINES = 300;

/** Waits for a moment the main thread is free; Safari has no idle callback. */
function idle(): Promise<void> {
  return new Promise((resolve) => {
    const request = (
      globalThis as {
        requestIdleCallback?: (callback: () => void, options?: { timeout: number }) => number;
      }
    ).requestIdleCallback;
    if (typeof request === "function") request(() => resolve(), { timeout: 500 });
    else setTimeout(resolve, 0);
  });
}

type Root = ReturnType<Awaited<ReturnType<typeof getSingletonHighlighter>>["codeToHast"]>;
type Node = Root["children"][number];
type Element = Extract<Node, { type: "element" }>;

/** The `<code>` element of a highlighted block. */
function codeOf(root: Root): Element | null {
  const pre = root.children.find((node): node is Element => node.type === "element");
  const code = pre?.children.find((node) => node.type === "element");
  return code?.type === "element" ? code : null;
}

/**
 * `code` highlighted as `language` in the Shiki theme `name`. A long block is
 * done in batches between idle moments and gives up, with `null`, once
 * `cancelled` says its block no longer needs it.
 */
export async function highlightCode(
  code: string,
  language: string,
  name: string,
  cancelled: () => boolean = () => false,
): Promise<string | null> {
  const lines = code.split("\n");
  if (lines.length <= HIGHLIGHT_BATCH_LINES) {
    return codeToHtml(code, { lang: language, theme: themeFor(name) });
  }
  const theme = themeFor(name);
  const highlighter = await getSingletonHighlighter({ langs: [language], themes: [theme] });
  const themeName = typeof theme === "string" ? theme : (theme.name ?? name);
  let whole: Root | null = null;
  let state: GrammarState | undefined;
  for (let from = 0; from < lines.length; from += HIGHLIGHT_BATCH_LINES) {
    await idle();
    if (cancelled()) return null;
    const batch = lines.slice(from, from + HIGHLIGHT_BATCH_LINES).join("\n");
    const part = highlighter.codeToHast(batch, {
      lang: language,
      theme: themeName,
      ...(state ? { grammarState: state } : {}),
    });
    state = highlighter.getLastGrammarState(part);
    if (whole === null) {
      whole = part;
      continue;
    }
    // Lines are siblings in one `<code>`, a newline between each two.
    const into = codeOf(whole);
    const added = codeOf(part)?.children ?? [];
    if (!into) return null;
    into.children.push({ type: "text", value: "\n" }, ...added);
  }
  return whole ? hastToHtml(whole) : null;
}
