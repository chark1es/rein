import { createElement, type ReactNode, useEffect, useState } from "react";

/**
 * Syntax colour for diff lines, from the same grammar the editor loads.
 *
 * Each side of a diff is parsed whole, so a string or a comment that spans
 * lines is coloured on every line it covers, and a language that is not
 * TypeScript (Rust's `'a` lifetimes, Python's `#` comments, an apostrophe in
 * Markdown prose) is read by its own grammar. A file the editor has no grammar
 * for stays plain text; nothing guesses.
 *
 * The grammars and the parser (CodeMirror, Lezer) load with the first diff,
 * not at startup (`highlightGrammar.ts`, ADR-114).
 */

/** One coloured run within a line: `[from, to)` in the line's text. */
export type Token = { from: number; to: number; className: string };
/** The tokens of every line of one side, in line order. */
export type SideTokens = Token[][];
export type DiffTokens = { before: SideTokens | null; after: SideTokens | null };

/**
 * Tokens for both sides of the diff on screen, or `null` per side until the
 * grammar has loaded (or when there is none). The plain text shows first, so
 * a slow grammar never delays the diff itself.
 */
export function useDiffTokens(
  path: string | null,
  before: string | null,
  after: string | null,
): DiffTokens {
  const [tokens, setTokens] = useState<DiffTokens & { key: unknown[] }>({
    before: null,
    after: null,
    key: [],
  });
  useEffect(() => {
    if (!path) return;
    let cancelled = false;
    import("./highlightGrammar")
      .then(({ tokenizeDiff }) => tokenizeDiff(path, before, after))
      .then(
        (result) => {
          if (cancelled || result === null) return;
          setTokens({ ...result, key: [path, before, after] });
        },
        () => {
          // A missing grammar is not a diff failure: plain text works.
        },
      );
    return () => {
      cancelled = true;
    };
  }, [path, before, after]);
  // Tokens computed for another file or another version are never applied to
  // this one's lines.
  const current = tokens.key[0] === path && tokens.key[1] === before && tokens.key[2] === after;
  return current ? tokens : { before: null, after: null };
}

/**
 * A line's text with its tokens as coloured spans.
 *
 * A CR that is not part of a CRLF ending (a bare one at the end of a file) is
 * text, and it is drawn as `␍` so a line that differs only by it does not read
 * as two identical lines. The symbol is one code unit, so token offsets hold.
 */
export function renderTokens(raw: string, tokens: Token[] | undefined): ReactNode[] | string {
  const text = raw.includes("\r") ? raw.replaceAll("\r", "\u240d") : raw;
  if (!tokens || tokens.length === 0) return text;
  const nodes: ReactNode[] = [];
  let last = 0;
  for (const token of tokens) {
    if (token.from >= text.length) break;
    if (token.from > last) nodes.push(text.slice(last, token.from));
    const to = Math.min(token.to, text.length);
    nodes.push(
      createElement(
        "span",
        { key: token.from, className: token.className },
        text.slice(token.from, to),
      ),
    );
    last = to;
  }
  if (last < text.length) nodes.push(text.slice(last));
  return nodes;
}
