/**
 * Finds the formulas in one block of a reply (ADR-149).
 *
 * Markdown and TeX disagree about backslashes: a Markdown parser turns `\{`
 * into `{` and `\(` into `(`, so a formula has to come out of the source
 * before the parser sees it. Each formula is swapped for a placeholder of
 * private-use characters, which Markdown treats as plain text, and a rehype
 * step puts an element for the formula back where its placeholder landed.
 * The formula's own source is kept, so copying gives back the TeX.
 *
 * The rules follow T3 Code's (`micromark-extension-llm-math` plus its patch):
 *
 * - `$…$` is one line; its opener is not followed by a space, tab or comma,
 *   its closer is not preceded by a space and not followed by a digit, and
 *   nothing between them is a backtick or `://`. So `$5 and $10` and
 *   `$5-$10` stay text; `\$` is a literal dollar.
 * - `$$…$$`, `\[…\]` and `\(…\)` may span lines (within the block).
 *   `$$` and `\[` are display math.
 * - `\[…\]` needs something besides digits, commas and spaces, so a
 *   citation such as `\[1\]` or `\[2, 3\]` stays text.
 * - Nothing inside code (spans or fences) is math, and nothing inside a
 *   Markdown token that is not text: a link's destination and title, an
 *   autolink, an HTML tag or a link reference definition stay as written,
 *   so the parser never sees (and percent-encodes) a placeholder there.
 * - A top-level ```` ```math ```` fence is display math whose source is the
 *   fence as written.
 *
 * This module is loaded only for a block that `mayContainMath` let through.
 */

export type Formula = {
  /** The TeX to typeset. */
  tex: string;
  /** What the author wrote, delimiters included, for copying. */
  source: string;
  /** Display (block) math rather than inline. */
  display: boolean;
};

export type ExtractedMath = {
  /** The block with every formula replaced by its placeholder. */
  text: string;
  formulas: Formula[];
};

const OPEN = "";
const CLOSE = "";
/** A placeholder as it appears in the parsed text. */
export const PLACEHOLDER = /(\d+)/g;

function placeholder(index: number): string {
  return `${OPEN}${index}${CLOSE}`;
}

/** Number of backslashes immediately before `index`. */
function slashesBefore(text: string, index: number): number {
  let count = 0;
  for (let at = index - 1; at >= 0 && text[at] === "\\"; at -= 1) count += 1;
  return count;
}

/** Where the code span opened by the backtick run at `index` ends, or -1. */
function codeSpanEnd(text: string, index: number): number {
  let run = 0;
  while (text[index + run] === "`") run += 1;
  let at = index + run;
  while (at < text.length) {
    const next = text.indexOf("`", at);
    if (next === -1) return -1;
    let closing = 0;
    while (text[next + closing] === "`") closing += 1;
    if (closing === run) return next + closing;
    at = next + closing;
  }
  return -1;
}

/**
 * The inline `$` formula whose opener is at `index`, as [end, tex], or null
 * when the dollar is plain text. Only the first later `$` can close it: if
 * that one fails the rules, the opener is text (as micromark does).
 */
function inlineDollar(text: string, index: number): [number, string] | null {
  const first = text[index + 1];
  if (first === undefined || first === " " || first === "\t" || first === ",") return null;
  if (first === "\n" || first === "\r" || first === "$") return null;
  for (let at = index + 1; at < text.length; at += 1) {
    const char = text[at];
    if (char === "\n" || char === "\r" || char === "`") return null;
    if (char === "/" && text[at - 1] === "/" && text[at - 2] === ":") return null;
    if (char !== "$") continue;
    if (slashesBefore(text, at) % 2 === 1) continue;
    const before = text[at - 1];
    const after = text[at + 1];
    if (before === " " || before === "\t") return null;
    if (after !== undefined && after >= "0" && after <= "9") return null;
    if (after === "$") return null;
    if (before === "," && after !== undefined && !/[\s.,;:)\]}]/.test(after)) return null;
    const tex = text.slice(index + 1, at);
    return tex.trim() === "" ? null : [at + 1, tex];
  }
  return null;
}

/** The `closer`-delimited formula whose content starts at `from`, or null. */
function delimited(text: string, from: number, closer: string): [number, string] | null {
  let at = from;
  while (at < text.length) {
    const next = text.indexOf(closer, at);
    if (next === -1) return null;
    const between = text.slice(from, next);
    if (between.includes("`")) return null;
    // `\)` and `\]` must be the closer's own backslash, not an escaped one.
    const escaped = closer.startsWith("\\") ? slashesBefore(text, next) % 2 === 1 : false;
    const dollarEscaped = closer === "$$" && slashesBefore(text, next) % 2 === 1;
    if (!escaped && !dollarEscaped) {
      return between.trim() === "" ? null : [next + closer.length, between];
    }
    at = next + closer.length;
  }
  return null;
}

/** Whether `tex` is only a citation's digits, commas and spaces (`1, 2`). */
function citationOnly(tex: string): boolean {
  return /^[\d\s,\\]*$/.test(tex);
}

/**
 * Where a link destination (and title) that starts at `index` with `](`
 * ends, after its closing `)`, or -1. Parentheses nest and backslash escapes
 * count, as CommonMark reads them; a destination never spans a blank line.
 */
function linkDestinationEnd(text: string, index: number): number {
  let depth = 0;
  for (let at = index + 2; at < text.length; at += 1) {
    const char = text[at];
    if (char === "\\") {
      at += 1;
      continue;
    }
    if (char === "\n" && text[at + 1] === "\n") return -1;
    if (char === "(") depth += 1;
    else if (char === ")") {
      if (depth === 0) return at + 1;
      depth -= 1;
    }
  }
  return -1;
}

/** An autolink (`<https://…>`) or an HTML tag at `index`: its length, or 0. */
function angleTokenLength(text: string, index: number): number {
  const rest = text.slice(index, index + 2048);
  const match =
    /^<[A-Za-z][A-Za-z0-9+.-]{1,31}:[^\s<>]*>/.exec(rest) ??
    /^<\/?[A-Za-z][A-Za-z0-9-]*(?:\s[^<>\n]*)?\/?>/.exec(rest);
  return match ? match[0].length : 0;
}

/** A link reference definition (`[id]: url "title"`) starting a line. */
const REFERENCE_DEFINITION = /^[ \t]{0,3}\[[^\]\n]+\]:[ \t]*\S[^\n]*/;

/** A block that is all indented code (four spaces or a tab on every line). */
function indentedCode(block: string): boolean {
  const lines = block.split("\n").filter((line) => line.trim() !== "");
  return lines.length > 0 && lines.every((line) => /^(?: {4}|\t)/.test(line));
}

/** Whether a line opens or closes a fence, and with what. */
function fenceOf(line: string): string | null {
  const match = /^[ \t]{0,3}(?:>[ \t]?)*[ \t]*(`{3,}|~{3,})/.exec(line);
  return match?.[1] ?? null;
}

/** Scans one stretch of non-fenced text. */
function scan(text: string, formulas: Formula[]): string {
  let out = "";
  let at = 0;
  while (at < text.length) {
    const char = text[at] as string;
    if (at === 0 || text[at - 1] === "\n") {
      const lineEnd = text.indexOf("\n", at);
      const definition = REFERENCE_DEFINITION.exec(
        text.slice(at, lineEnd === -1 ? text.length : lineEnd),
      );
      if (definition) {
        out += definition[0];
        at += definition[0].length;
        continue;
      }
    }
    if (char === "]" && text[at + 1] === "(" && slashesBefore(text, at) % 2 === 0) {
      const end = linkDestinationEnd(text, at);
      if (end !== -1) {
        out += text.slice(at, end);
        at = end;
        continue;
      }
    }
    if (char === "<") {
      const length = angleTokenLength(text, at);
      if (length > 0) {
        out += text.slice(at, at + length);
        at += length;
        continue;
      }
    }
    if (char === "`") {
      const end = codeSpanEnd(text, at);
      if (end === -1) {
        let run = 0;
        while (text[at + run] === "`") run += 1;
        out += text.slice(at, at + run);
        at += run;
      } else {
        out += text.slice(at, end);
        at = end;
      }
      continue;
    }
    if (char === "\\") {
      const next = text[at + 1];
      const unescaped = slashesBefore(text, at) % 2 === 0;
      if (unescaped && (next === "(" || next === "[")) {
        const found = delimited(text, at + 2, next === "(" ? "\\)" : "\\]");
        if (found && !(next === "[" && citationOnly(found[1]))) {
          const [end, tex] = found;
          formulas.push({ tex, source: text.slice(at, end), display: next === "[" });
          out += placeholder(formulas.length - 1);
          at = end;
          continue;
        }
      }
      // `\$` and `\\` stay as written; Markdown unescapes them.
      out += next === undefined ? char : char + next;
      at += next === undefined ? 1 : 2;
      continue;
    }
    if (char === "$") {
      let run = 0;
      while (text[at + run] === "$") run += 1;
      if (run === 2) {
        const found = delimited(text, at + 2, "$$");
        if (found) {
          const [end, tex] = found;
          formulas.push({ tex, source: text.slice(at, end), display: true });
          out += placeholder(formulas.length - 1);
          at = end;
          continue;
        }
      } else if (run === 1) {
        const found = inlineDollar(text, at);
        if (found) {
          const [end, tex] = found;
          formulas.push({ tex, source: text.slice(at, end), display: false });
          out += placeholder(formulas.length - 1);
          at = end;
          continue;
        }
      }
      out += text.slice(at, at + run);
      at += run;
      continue;
    }
    out += char;
    at += 1;
  }
  return out;
}

/**
 * Takes the formulas out of one block of Markdown. With `fences: false` a
 * ```` ```math ```` fence stays a code block (math turned off).
 */
export function extractMath(block: string, { fences = true } = {}): ExtractedMath {
  const formulas: Formula[] = [];
  // A block that already holds the placeholder characters is left alone
  // rather than risk mixing its text up with a formula.
  if (block.includes(OPEN) || block.includes(CLOSE) || indentedCode(block)) {
    return { text: block, formulas };
  }
  const lines = block.split("\n");
  let fence: string | null = null;
  // A top-level ```math fence being collected: its lines as written.
  let mathFence: string[] | null = null;
  let pending: string[] = [];
  const parts: string[] = [];
  const flush = () => {
    if (pending.length > 0) parts.push(scan(pending.join("\n"), formulas));
    pending = [];
  };
  const closes = (line: string, open: string) => {
    const marker = fenceOf(line);
    return (
      marker !== null &&
      marker[0] === open[0] &&
      marker.length >= open.length &&
      /^[ \t]{0,3}(?:>[ \t]?)*[ \t]*(?:`{3,}|~{3,})[ \t]*$/.test(line)
    );
  };
  for (const line of lines) {
    const marker = fenceOf(line);
    if (fence !== null) {
      if (mathFence) {
        mathFence.push(line);
        if (closes(line, fence)) {
          const source = mathFence.join("\n");
          const tex = mathFence.slice(1, -1).join("\n");
          formulas.push({ tex, source, display: true });
          parts.push(placeholder(formulas.length - 1));
          mathFence = null;
          fence = null;
        }
        continue;
      }
      parts.push(line);
      if (closes(line, fence)) fence = null;
      continue;
    }
    if (marker) {
      flush();
      fence = marker;
      if (fences && /^ {0,3}(`{3,}|~{3,})[ \t]*math[ \t]*$/.test(line)) {
        mathFence = [line];
        continue;
      }
      parts.push(line);
      continue;
    }
    pending.push(line);
  }
  // An unclosed ```math fence stays a code block, as Markdown reads it.
  if (mathFence) parts.push(...mathFence);
  flush();
  // Each part is one fence line or one scanned stretch of lines, so joining
  // them with newlines gives back the block's own line breaks.
  return { text: parts.join("\n"), formulas };
}

type HastNode = {
  type: string;
  tagName?: string;
  value?: string;
  properties?: Record<string, unknown>;
  children?: HastNode[];
};

/** The element a placeholder becomes; `MathMarkdownBlock` renders it. */
function formulaElement(index: number, formula: Formula): HastNode {
  return {
    type: "element",
    tagName: "span",
    properties: {
      className: ["rein-math"],
      dataMath: String(index),
      dataDisplay: formula.display ? "true" : undefined,
    },
    children: [],
  };
}

/**
 * The rehype step that puts each formula back where its placeholder is. A
 * placeholder the parser moved into an attribute (a link title, say) stays
 * there as its source text.
 */
export function rehypeFormulas(formulas: Formula[]) {
  const walk = (node: HastNode) => {
    if (node.type === "element" && node.properties) {
      for (const [key, value] of Object.entries(node.properties)) {
        if (typeof value === "string" && value.includes(OPEN)) {
          node.properties[key] = restore(value, formulas);
        }
      }
    }
    const children = node.children;
    if (!children) return;
    for (let index = 0; index < children.length; index += 1) {
      const child = children[index] as HastNode;
      if (child.type === "text" && child.value?.includes(OPEN)) {
        const pieces: HastNode[] = [];
        let last = 0;
        for (const match of child.value.matchAll(PLACEHOLDER)) {
          const at = match.index ?? 0;
          const formula = formulas[Number(match[1])];
          if (!formula) continue;
          if (at > last) pieces.push({ type: "text", value: child.value.slice(last, at) });
          pieces.push(formulaElement(Number(match[1]), formula));
          last = at + match[0].length;
        }
        if (last < child.value.length)
          pieces.push({ type: "text", value: child.value.slice(last) });
        children.splice(index, 1, ...pieces);
        index += pieces.length - 1;
        continue;
      }
      // Code keeps what the author wrote.
      if (child.type === "element" && (child.tagName === "code" || child.tagName === "pre")) {
        restoreText(child, formulas);
        continue;
      }
      walk(child);
    }
  };
  return () => (tree: HastNode) => walk(tree);
}

/** Puts formulas' sources back into a string. */
export function restore(value: string, formulas: Formula[]): string {
  return value.replace(
    PLACEHOLDER,
    (whole, index: string) => formulas[Number(index)]?.source ?? whole,
  );
}

function restoreText(node: HastNode, formulas: Formula[]) {
  if (node.type === "text" && node.value) node.value = restore(node.value, formulas);
  for (const child of node.children ?? []) restoreText(child, formulas);
}

/**
 * The rehype step for math turned off: each placeholder becomes its formula's
 * source again, delimiters included, as plain text. No KaTeX is loaded.
 */
export function rehypeFormulaSources(formulas: Formula[]) {
  const walk = (node: HastNode) => {
    if (node.type === "text" && node.value?.includes(OPEN)) {
      node.value = restore(node.value, formulas);
    }
    if (node.type === "element" && node.properties) {
      for (const [key, value] of Object.entries(node.properties)) {
        if (typeof value === "string" && value.includes(OPEN)) {
          node.properties[key] = restore(value, formulas);
        }
      }
    }
    for (const child of node.children ?? []) walk(child);
  };
  return () => (tree: HastNode) => walk(tree);
}
