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
 *   Markdown token that is not text: a link's destination and title, a
 *   reference link's label, an autolink, a bare URL (GFM), an HTML tag or a
 *   link reference definition stay as written, so the parser never sees
 *   (and percent-encodes) a placeholder there. These ranges are found
 *   before any delimiter is matched, and a formula may not reach into one
 *   or across a link's opening bracket: `$a [b](/x/$c$)` keeps its link.
 * - A ```` ```math ```` fence is display math whose source is the fence as
 *   written. One inside a list item or a quote counts too: its source is
 *   the fence without the item's or the quote's own markers, and its
 *   placeholder stays in the item or quote. Code fences there are found
 *   the same way, so nothing inside them is read as math.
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

/**
 * The label of every link reference definition in `text`, also inside a
 * quote or a list item, normalised as CommonMark matches them.
 */
const DEFINITION_LABEL =
  /^[ \t]*(?:(?:>|[-*+](?=[ \t])|\d{1,9}[.)](?=[ \t]))[ \t]*){0,16}\[([^\]\n]{1,999})\]:[ \t]*\S/gm;

/** A reference label as CommonMark compares them: case and spacing aside. */
function normaliseLabel(label: string): string {
  return label.trim().replace(/\s+/g, " ").toLowerCase();
}

/** The labels `text` defines links for. */
function definedLabels(text: string): Set<string> {
  const labels = new Set<string>();
  for (const match of text.matchAll(DEFINITION_LABEL)) {
    labels.add(normaliseLabel(match[1] as string));
  }
  return labels;
}

/**
 * A bare URL GFM links by itself (`https://…`, `www.…`) starting at `index`:
 * its length, or 0. It must start the text or follow a space or one of
 * `*_~(`, runs to a space or `<`, and drops trailing punctuation and an
 * unbalanced `)`, as GFM's autolink literals do.
 */
function bareUrlLength(text: string, index: number): number {
  const before = index === 0 ? "" : (text[index - 1] as string);
  if (before !== "" && !/[\s*_~(]/.test(before)) return 0;
  const match = /^(?:https?:\/\/|www\.)[^\s<]+/i.exec(text.slice(index, index + 4096));
  if (!match) return 0;
  let url = match[0];
  for (;;) {
    if (/[?!.,:*_~'"]$/.test(url)) {
      url = url.slice(0, -1);
      continue;
    }
    if (url.endsWith(")") && url.split("(").length < url.split(")").length) {
      url = url.slice(0, -1);
      continue;
    }
    break;
  }
  return /^(?:https?:\/\/|www\.)./i.test(url) ? url.length : 0;
}

/** Ranges (start, end) of `text` that hold no math and stay as written. */
type Ranges = [number, number][];

/**
 * Every range of one stretch that is Markdown syntax rather than text,
 * found before any delimiter is matched (so an earlier `$` cannot consume
 * a link): link destinations and titles, reference labels, the opening `[`
 * of each of those links, autolinks, HTML tags, bare URLs and reference
 * definitions. Code spans are skipped; `scan` keeps them whole.
 *
 * A reference link (`[text][label]`, `[label][]`, `[label]`) is one only
 * when `labels` (the message's definitions) holds its label: otherwise its
 * brackets are text, as in `$A[i][j]$`, and math may cross them.
 */
function protectedRanges(text: string, labels: Set<string>): Ranges {
  const ranges: Ranges = [];
  const openers: number[] = [];
  let at = 0;
  while (at < text.length) {
    const char = text[at] as string;
    if (at === 0 || text[at - 1] === "\n") {
      const lineEnd = text.indexOf("\n", at);
      const definition = REFERENCE_DEFINITION.exec(
        text.slice(at, lineEnd === -1 ? text.length : lineEnd),
      );
      if (definition) {
        ranges.push([at, at + definition[0].length]);
        at += definition[0].length;
        continue;
      }
    }
    if (char === "\\") {
      at += 2;
      continue;
    }
    if (char === "`") {
      const end = codeSpanEnd(text, at);
      if (end !== -1) {
        at = end;
        continue;
      }
      while (text[at] === "`") at += 1;
      continue;
    }
    if (char === "<") {
      const length = angleTokenLength(text, at);
      if (length > 0) {
        ranges.push([at, at + length]);
        at += length;
        continue;
      }
    }
    if (char === "[") {
      openers.push(at);
      at += 1;
      continue;
    }
    if (char === "]") {
      const open = openers.pop();
      const inner = open === undefined ? "" : text.slice(open + 1, at);
      const defined = (label: string) =>
        label.trim() !== "" && !/[[\]]/.test(label) && labels.has(normaliseLabel(label));
      let end = -1;
      // The bracketed text is the label too (`[label][]`, `[label]`): it
      // stays as written, or it would no longer match its definition.
      let labelled = false;
      if (text[at + 1] === "(") {
        end = linkDestinationEnd(text, at);
      } else if (text[at + 1] === "[") {
        const close = text.indexOf("]", at + 2);
        const label = close === -1 ? "" : text.slice(at + 2, close);
        // `[text][label]`, or `[label][]` naming itself.
        if (close !== -1 && !/[[\n]/.test(label) && defined(label === "" ? inner : label)) {
          end = close + 1;
          labelled = label === "";
        }
      } else if (open !== undefined && defined(inner)) {
        // A shortcut reference: `[label]` alone.
        end = at + 1;
        labelled = true;
      }
      if (end !== -1) {
        if (open !== undefined) ranges.push(labelled ? [open, at] : [open, open + 1]);
        ranges.push([at, end]);
        at = end;
        continue;
      }
      at += 1;
      continue;
    }
    const url = bareUrlLength(text, at);
    if (url > 0) {
      ranges.push([at, at + url]);
      at += url;
      continue;
    }
    at += 1;
  }
  return ranges.sort((left, right) => left[0] - right[0]);
}

/** Whether `[start, end)` reaches into any protected range. */
function overlaps(ranges: Ranges, start: number, end: number): boolean {
  return ranges.some(([from, to]) => from < end && to > start);
}

/** A block that is all indented code (four spaces or a tab on every line). */
function indentedCode(block: string): boolean {
  const lines = block.split("\n").filter((line) => line.trim() !== "");
  return lines.length > 0 && lines.every((line) => /^(?: {4}|\t)/.test(line));
}

/**
 * A fence line: what comes before the fence (indentation, quote markers and
 * list markers, as in `- ```` or `> 1. ~~~`), the fence itself and its info
 * string. Quantifiers are bounded, so a long line cannot make it slow.
 */
const FENCE =
  /^((?:[ \t]{0,16}(?:>[ \t]?|[-*+][ \t]{1,4}|\d{1,9}[.)][ \t]{1,4}))*[ \t]{0,16})(`{3,}|~{3,})(.*)$/;

type FenceLine = { prefix: string; marker: string; info: string };

/** Whether a line opens or closes a fence, and with what. */
function fenceOf(line: string): FenceLine | null {
  const match = FENCE.exec(line);
  if (!match) return null;
  const [, prefix = "", marker = "", info = ""] = match;
  // A backtick fence's info string never holds a backtick.
  if (marker[0] === "`" && info.includes("`")) return null;
  return { prefix, marker, info };
}

/**
 * Takes a fence's container markers off one of its lines: the quote markers
 * its opening line had, then up to as many spaces as its list markers took.
 */
function dedent(line: string, prefix: string): string {
  const quotes = (prefix.match(/>/g) ?? []).length;
  let rest = line;
  for (let quote = 0; quote < quotes; quote += 1) rest = rest.replace(/^[ \t]{0,3}>[ \t]?/, "");
  const width = prefix.replace(/^(?:[ \t]{0,3}>[ \t]?)*/, "").length;
  const spaces = /^ */.exec(rest)?.[0].length ?? 0;
  return rest.slice(Math.min(spaces, width));
}

/** Scans one stretch of non-fenced text. */
function scan(text: string, formulas: Formula[], labels: Set<string>): string {
  const ranges = protectedRanges(text, labels);
  const verbatim = new Map(ranges);
  /** A formula over `[start, end)` unless it reaches into Markdown syntax. */
  const fits = (found: [number, string] | null, start: number) =>
    found && !overlaps(ranges, start, found[0]) ? found : null;
  let out = "";
  let at = 0;
  while (at < text.length) {
    const char = text[at] as string;
    const keep = verbatim.get(at);
    if (keep !== undefined) {
      out += text.slice(at, keep);
      at = keep;
      continue;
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
        const found = fits(delimited(text, at + 2, next === "(" ? "\\)" : "\\]"), at);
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
        const found = fits(delimited(text, at + 2, "$$"), at);
        if (found) {
          const [end, tex] = found;
          formulas.push({ tex, source: text.slice(at, end), display: true });
          out += placeholder(formulas.length - 1);
          at = end;
          continue;
        }
      } else if (run === 1) {
        const found = fits(inlineDollar(text, at), at);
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
  // Definitions apply to the whole message, which the splitter keeps whole
  // when it has any (markdownBlocks.ts).
  const labels = definedLabels(block);
  const lines = block.split("\n");
  let fence: FenceLine | null = null;
  // A ```math fence being collected: its lines as written.
  let mathFence: string[] | null = null;
  let pending: string[] = [];
  const parts: string[] = [];
  const flush = () => {
    if (pending.length > 0) parts.push(scan(pending.join("\n"), formulas, labels));
    pending = [];
  };
  /** A closing fence: only whitespace, quote markers and the fence. */
  const closes = (line: string, open: FenceLine) => {
    const match = /^[ \t>]*(`{3,}|~{3,})[ \t]*$/.exec(line);
    const marker = match?.[1];
    return (
      marker !== undefined && marker[0] === open.marker[0] && marker.length >= open.marker.length
    );
  };
  for (const line of lines) {
    if (fence !== null) {
      if (mathFence) {
        mathFence.push(line);
        if (closes(line, fence)) {
          // The fence as its author wrote it, without the list item's or
          // the quote's markers; the placeholder stays inside them.
          const written = [
            (mathFence[0] as string).slice(fence.prefix.length),
            ...mathFence.slice(1).map((inner) => dedent(inner, fence?.prefix ?? "")),
          ];
          const source = written.join("\n");
          const tex = written.slice(1, -1).join("\n");
          formulas.push({ tex, source, display: true });
          parts.push(fence.prefix + placeholder(formulas.length - 1));
          mathFence = null;
          fence = null;
        }
        continue;
      }
      parts.push(line);
      if (closes(line, fence)) fence = null;
      continue;
    }
    const opened = fenceOf(line);
    if (opened) {
      flush();
      fence = opened;
      if (fences && /^[ \t]*math[ \t]*$/.test(opened.info)) {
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
