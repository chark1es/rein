/**
 * KaTeX for formulas in replies (ADR-149). Plain TypeScript with no React, so
 * its chunk (KaTeX, its stylesheet and fonts) adds no shared chunk to the
 * startup bundle; only a block with math on loads it.
 */
import "katex/dist/katex.min.css";
import katex from "katex";

/** Typeset formulas, so a block that re-renders while streaming reuses them. */
const typeset = new Map<string, string>();
const TYPESET_MAX = 500;

export function renderTex(tex: string, display: boolean): string {
  const key = `${display ? "D" : "I"}${tex}`;
  const cached = typeset.get(key);
  if (cached !== undefined) return cached;
  const html = katex.renderToString(tex, {
    displayMode: display,
    // A formula KaTeX cannot read shows its source, marked, instead of
    // breaking the reply.
    throwOnError: false,
    errorColor: "var(--danger)",
    output: "htmlAndMathml",
    strict: "ignore",
    // No \href, \url, \includegraphics or \htmlClass: a reply cannot add
    // links or markup through a formula.
    trust: false,
    maxSize: 50,
    maxExpand: 500,
  });
  if (typeset.size >= TYPESET_MAX) {
    const oldest = typeset.keys().next().value;
    if (oldest !== undefined) typeset.delete(oldest);
  }
  typeset.set(key, html);
  return html;
}

/** Test seam: how many typeset formulas are cached. */
export function typesetCount(): number {
  return typeset.size;
}
