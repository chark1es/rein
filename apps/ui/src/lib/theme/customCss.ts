/**
 * The check custom CSS passes before it is saved or painted (ADR-150).
 * Anything that loads from elsewhere is refused (like T3 Code): `@import`,
 * `image-set()`, `src()` and a `url()` other than `data:` or `#id`, so a
 * style sheet can never send what is on screen to a server.
 */

/** Largest custom CSS kept, in characters. */
export const CUSTOM_CSS_MAX = 32_000;

/**
 * The version of these rules. A sheet saved for theme-boot.js under other
 * rules is not painted at boot; the app checks it again first. Bump it
 * whenever the rules change, and the number theme-boot.js reads with it.
 */
export const CUSTOM_CSS_RULES = 3;

export type CustomCssProblem = "tooLong" | "import" | "url" | "imageSet";

/**
 * The CSS without its comments, read as the browser reads it: a `/*` inside
 * a quoted string, after a backslash or inside an unquoted `url(…)` is text,
 * not the start of a comment (CSS Syntax §4.3).
 */
export function withoutComments(css: string): string {
  let out = "";
  let i = 0;
  while (i < css.length) {
    const ch = css[i] as string;
    if (ch === "/" && css[i + 1] === "*") {
      const end = css.indexOf("*/", i + 2);
      i = end === -1 ? css.length : end + 2;
      continue;
    }
    if (ch === "\\") {
      out += css.slice(i, i + 2);
      i += 2;
      continue;
    }
    let end = -1;
    if (ch === '"' || ch === "'") {
      // A string runs to its closing quote, or to a newline (a bad string).
      end = i + 1;
      while (end < css.length && css[end] !== ch && css[end] !== "\n") {
        end += css[end] === "\\" ? 2 : 1;
      }
    } else if (/^url\(\s*[^\s'")]/i.test(css.slice(i, i + 64))) {
      // An unquoted url( runs to its ")", comment markers and all.
      end = css.indexOf(")", i);
      if (end === -1) end = css.length;
    }
    if (end >= 0) {
      out += css.slice(i, end + 1);
      i = end + 1;
      continue;
    }
    out += ch;
    i += 1;
  }
  return out;
}

/**
 * CSS's own whitespace (CSS Syntax §4.2): space, tab and the newlines. A
 * no-break space or any other Unicode space is part of a URL, not padding
 * around it, so it is never trimmed (JavaScript's `\s` and `trim()` would).
 */
const CSS_SPACE = "[ \\t\\n\\r\\f]";
const LEADING_SPACE = new RegExp(`^${CSS_SPACE}+`);

/** CSS with its escapes decoded, so `\75rl(` reads as `url(`. */
function unescapeCss(css: string): string {
  return css
    .replace(new RegExp(`\\\\([0-9a-f]{1,6})${CSS_SPACE}?`, "gi"), (_, hex: string) => {
      const code = Number.parseInt(hex, 16);
      return code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : "";
    })
    .replace(/\\([^\n])/g, "$1");
}

function problemIn(css: string): CustomCssProblem | null {
  const text = unescapeCss(css).toLowerCase();
  if (text.includes("@import")) return "import";
  if (/image-set\s*\(|(^|[^a-z-])src\s*\(/.test(text)) return "imageSet";
  const urls = new RegExp(`url\\s*\\(${CSS_SPACE}*(['"]?)([^)'"]*)`, "g");
  for (const match of text.matchAll(urls)) {
    // Only CSS whitespace is padding; the URL parser drops it too.
    const target = (match[2] ?? "").replace(LEADING_SPACE, "");
    if (!target.startsWith("data:") && !target.startsWith("#")) return "url";
  }
  return null;
}

/**
 * Why custom CSS is refused, or `null` when it is fine. The text is checked
 * twice, as written and with its comments taken out, and refused if either
 * reading finds something: a commented-out `url()` is refused too, which
 * costs nothing, while no comment trick can hide a live one.
 */
export function customCssProblem(css: string): CustomCssProblem | null {
  if (css.length > CUSTOM_CSS_MAX) return "tooLong";
  return problemIn(css) ?? problemIn(withoutComments(css));
}
