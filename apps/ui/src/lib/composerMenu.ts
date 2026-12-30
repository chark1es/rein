/**
 * Composer trigger detection and ranking for the `@` mention picker (files,
 * threads, projects, models), the `/` command menu and the `#` pull request
 * picker.
 *
 * Everything here is pure so the rules (word boundary, first-character `/`,
 * path-aware fuzzy matching, quoting, range replacement) can be tested without
 * a DOM. The composer owns the textarea and the menu owns its own state.
 */
import { fold } from "@/lib/palette";

export type ComposerTrigger =
  | { kind: "file"; query: string; start: number; end: number }
  | { kind: "command"; query: string; start: number; end: number }
  | { kind: "pr"; query: string; start: number; end: number };

const WHITESPACE = /\s/;
/**
 * Characters that keep a mention inside a word (`me@example.com`, `foo@bar`).
 * Unicode letters, numbers and combining marks count, so `café@src` is a word
 * too, as is a decomposed `e` + U+0301.
 */
const IDENTIFIER = /[\p{L}\p{N}\p{M}_]/u;

function isWhitespace(char: string | undefined): boolean {
  return char !== undefined && WHITESPACE.test(char);
}

/** True when `@` at `index` starts a token rather than sitting inside a word. */
function isWordBoundary(value: string, index: number): boolean {
  if (index <= 0) return true;
  const before = value[index - 1];
  if (before === undefined) return true;
  return isWhitespace(before) || !IDENTIFIER.test(before);
}

/** End of the non-whitespace token that contains `caret`. */
function tokenEnd(value: string, caret: number): number {
  let index = caret;
  while (index < value.length && !isWhitespace(value[index])) index += 1;
  return index;
}

/** True when the quote at `index` is escaped (`\"`), as `fileReference` writes it. */
function isEscaped(value: string, index: number): boolean {
  let backslashes = 0;
  for (let cursor = index - 1; cursor >= 0 && value[cursor] === "\\"; cursor -= 1) {
    backslashes += 1;
  }
  return backslashes % 2 === 1;
}

/** End of the line that holds `index`; a quoted mention never spans lines. */
function lineEnd(value: string, index: number): number {
  const newline = value.indexOf("\n", index);
  return newline < 0 ? value.length : newline;
}

/**
 * The quoted mention (`@"…"`) around the caret, or `null`.
 *
 * A quoted mention is one token even though it contains spaces. While its
 * closing quote has not been typed the picker filters on the text inside the
 * quotes; once the quote is closed the text is a finished mention, so no
 * trigger fires anywhere inside it. Quotes never pair across a newline: an
 * unfinished `@"` on one line must not swallow the opening quote of a finished
 * mention on the next.
 */
function quotedTrigger(value: string, caret: number): ComposerTrigger | null | "complete" {
  let index = 0;
  while (index < value.length - 1) {
    if (value[index] !== "@" || value[index + 1] !== '"' || !isWordBoundary(value, index)) {
      index += 1;
      continue;
    }
    const end = lineEnd(value, index + 2);
    let close = -1;
    for (let cursor = index + 2; cursor < end; cursor += 1) {
      if (value[cursor] === '"' && !isEscaped(value, cursor)) {
        close = cursor;
        break;
      }
    }
    if (close >= 0) {
      // A closed mention is inert, even when the caret sits inside it or
      // directly after its closing quote.
      if (caret > index && caret <= close + 1) return "complete";
      index = close + 1;
      continue;
    }
    if (caret > index + 1 && caret <= end) {
      return { kind: "file", query: value.slice(index + 2, caret), start: index, end };
    }
    // This mention ends with the line. Keep scanning the lines that follow
    // rather than treating the rest of the prompt as part of it.
    index = end;
  }
  return null;
}

/**
 * Whether `index` sits in Markdown code: an open or closed `inline span` of its
 * line, or a fenced block. A backtick inside a word, or with a space after it,
 * opens nothing, so a stray one does not turn the menus off.
 */
function isInCode(value: string, index: number): boolean {
  const lineStart = index === 0 ? 0 : value.lastIndexOf("\n", index - 1) + 1;
  let open = 0;
  for (const run of value.slice(lineStart, index).matchAll(/`+/g)) {
    const at = lineStart + run.index;
    const length = run[0].length;
    if (open > 0) {
      if (length === open) open = 0;
      continue;
    }
    const inWord = at > lineStart && IDENTIFIER.test(value[at - 1] ?? "");
    if (!inWord && !isEscaped(value, at) && !isWhitespace(value[at + length])) open = length;
  }
  return open > 0 || isInFence(value, lineStart);
}

/** Whether the line that starts at `lineStart` is inside a fenced code block. */
function isInFence(value: string, lineStart: number): boolean {
  const before = value.slice(0, lineStart);
  if (!before.includes("```") && !before.includes("~~~")) return false;
  let fence: string | null = null;
  for (const line of before.split("\n")) {
    const match = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(line);
    const [, marks = "", rest = ""] = match ?? [];
    if (!match) continue;
    if (fence === null) {
      if (marks[0] === "~" || !rest.includes("`")) fence = marks;
    } else if (marks[0] === fence[0] && marks.length >= fence.length && rest.trim() === "") {
      fence = null;
    }
  }
  return fence !== null;
}

/**
 * A reference to a file's line, finished: `src/app.ts:42`, with whatever ends
 * the sentence after it. No file is found by it, so it is only text.
 */
const FINISHED_REFERENCE = /[./\\][\p{L}_][^\s:./\\]*:\d+(?:[:-]\d+)*[)\]}"'.,;!?]*$/u;

/**
 * The trigger the caret is inside, or `null`.
 *
 * `@` opens after any non-identifier character — start of input, whitespace,
 * `(`, `[`, `"`, `,`, and so on — but not inside a word, so `me@example.com`
 * is left alone. The query runs from the `@` to the caret, so path text may
 * contain `-` and `/`. `/` only opens as the first character of the composer;
 * a slash later in the prompt is path text, not a command, and so is a first
 * word with a second slash in it (`/tmp/build.sh`). In Markdown code nothing
 * opens.
 */
export function detectComposerTrigger(value: string, caretInput: number): ComposerTrigger | null {
  const caret = Math.max(0, Math.min(caretInput, value.length));

  // A quoted mention is one token: `@"src/with space.ts"` keeps the filter
  // reading the text inside the quotes, and a finished mention fires nothing.
  const quoted = quotedTrigger(value, caret);
  if (quoted === "complete") return null;
  if (quoted) return isInCode(value, quoted.start) ? null : quoted;

  const end = tokenEnd(value, caret);

  // The nearest `@` in the current token, provided nothing but the token
  // itself sits in front of it.
  let at = caret - 1;
  while (at >= 0 && !isWhitespace(value[at]) && value[at] !== "@") at -= 1;
  if (at >= 0 && value[at] === "@" && isWordBoundary(value, at)) {
    const query = value.slice(at + 1, caret);
    if (FINISHED_REFERENCE.test(query) || isInCode(value, at)) return null;
    return { kind: "file", query, start: at, end };
  }

  // `#` opens the pull request picker at the start of a word that follows
  // whitespace (or starts the prompt), so `a#b` and a Markdown `##` heading's
  // second mark are left alone.
  let hash = caret - 1;
  while (hash >= 0 && !isWhitespace(value[hash]) && value[hash] !== "#") hash -= 1;
  if (
    hash >= 0 &&
    value[hash] === "#" &&
    (hash === 0 || isWhitespace(value[hash - 1]) || value[hash - 1] === "(")
  ) {
    if (isInCode(value, hash)) return null;
    return { kind: "pr", query: value.slice(hash + 1, caret), start: hash, end };
  }

  if (value.startsWith("/") && caret > 0) {
    // Only the first token is a command: once whitespace ends it, the slash
    // text is part of the prompt.
    const firstTokenEnd = tokenEnd(value, 0);
    if (caret <= firstTokenEnd && !/[\\/]/.test(value.slice(1, firstTokenEnd))) {
      return { kind: "command", query: value.slice(1, caret), start: 0, end: firstTokenEnd };
    }
  }

  return null;
}

/**
 * The `@` mention `open` still being typed past a space, or `null`: the menu is
 * open, the caret is at the end of what was typed, and `goesOn` knows a name
 * with these words in it (`@docs/Release No` for `docs/Release Notes.md`). Any
 * other text after the space is the prompt's own.
 */
export function continueMention(
  value: string,
  caretInput: number,
  open: ComposerTrigger | null,
  goesOn: (query: string) => boolean,
): ComposerTrigger | null {
  if (open?.kind !== "file" || value[open.start] !== "@" || value[open.start + 1] === '"') {
    return null;
  }
  const caret = Math.max(0, Math.min(caretInput, value.length));
  if (caret < value.length && !isWhitespace(value[caret])) return null;
  const query = value.slice(open.start + 1, caret);
  if (!/^\S+[^\S\n]/.test(query) || query.includes("\n") || !goesOn(query)) return null;
  return { kind: "file", query, start: open.start, end: caret };
}

/** What a mention's query looks for: `./docs` is `docs`, as the paths are written. */
export function mentionQuery(query: string): string {
  return query.replace(/^(?:\.\/)+/, "");
}

/**
 * Where the caret-anchored popover should sit, relative to its positioned
 * parent. The caller measures the popover first: a width-agnostic guess
 * overflows the viewport for long paths.
 */
export type PopoverPlacement = {
  /** Distance from the parent's left edge. */
  left: number;
  /** Set when the popover sits above the caret line, measured from the parent's bottom. */
  bottom: number | null;
  /** Set when there is no room above and the popover flips below the caret line. */
  top: number | null;
  /** True when the popover had to move up or sideways to stay on screen. */
  flipped: boolean;
  /** Set over an on-screen keyboard: the popover is no larger, and its list scrolls. */
  maxHeight?: number;
  maxWidth?: number;
};

export function placePopover({
  anchor,
  size,
  parent,
  viewport,
  margin = 8,
  lineHeight = 21,
}: {
  anchor: { left: number; bottom: number };
  size: { width: number; height: number };
  parent: { left: number; top: number; width: number; height: number };
  viewport: { width: number; height: number };
  margin?: number;
  lineHeight?: number;
}): PopoverPlacement {
  const left = popoverLeft(
    anchor.left,
    size.width,
    margin - parent.left,
    viewport.width - margin - parent.left,
  );
  const caretTop = parent.top + parent.height - anchor.bottom + 6;
  const aboveTop = caretTop - size.height;
  if (aboveTop >= margin) {
    return { left, bottom: anchor.bottom, top: null, flipped: left !== anchor.left };
  }

  // No room above the caret (a tall menu near the top of the screen): open
  // downwards and pull it back up if even that would leave the viewport.
  const desiredTop = caretTop + lineHeight + 4 - parent.top;
  const maxTop = viewport.height - margin - size.height - parent.top;
  const top = Math.max(margin - parent.top, Math.min(desiredTop, maxTop));
  return { left, bottom: null, top, flipped: true };
}

/** `wanted`, kept between `start` and `end`; all from the parent's left edge. */
function popoverLeft(wanted: number, width: number, start: number, end: number): number {
  // A popover wider than the room keeps its left edge in it.
  return Math.max(start, Math.min(wanted, end - width));
}

/** A popover's padding and one row: less is no list. */
const POPOVER_MIN_HEIGHT = 48;

/**
 * Where the popover sits over an on-screen keyboard: on the side of the caret's
 * line with more room, and no taller than that room, so it hides neither the
 * line nor its own end. Its size is not asked for, since this decides it.
 */
export function fitPopover({
  anchor,
  width,
  parent,
  bounds,
  margin = 8,
  lineHeight = 21,
}: {
  anchor: { left: number; bottom: number };
  width: number;
  parent: { left: number; top: number; height: number };
  /** What shows of the pane the popover is drawn in, in viewport coordinates. */
  bounds: { left: number; right: number; top: number; bottom: number };
  margin?: number;
  lineHeight?: number;
}): PopoverPlacement {
  const maxWidth = bounds.right - bounds.left - 2 * margin;
  const left = popoverLeft(
    anchor.left,
    Math.min(width, maxWidth),
    bounds.left + margin - parent.left,
    bounds.right - margin - parent.left,
  );
  const caretTop = parent.top + parent.height - anchor.bottom + 6;
  const under = caretTop + lineHeight + 4;
  // `anchor.bottom` leaves 6 px between the popover and the line.
  const above = caretTop - 6 - margin - bounds.top;
  const below = bounds.bottom - margin - under;
  const maxHeight = Math.max(POPOVER_MIN_HEIGHT, above, below);
  return above >= below
    ? { left, bottom: anchor.bottom, top: null, flipped: left !== anchor.left, maxHeight, maxWidth }
    : { left, bottom: null, top: under - parent.top, flipped: true, maxHeight, maxWidth };
}

/** Stable identity for one trigger, used to keep Escape dismissed. */
export function triggerKey(trigger: ComposerTrigger): string {
  return `${trigger.kind}:${trigger.start}`;
}

/**
 * Geometry for the phone sheet, in the coordinates its containing block uses.
 *
 * The sheet grows upwards from the composer, but only inside what the person
 * can actually see: when the keyboard is open the composer can itself sit
 * below the visible viewport, and a sheet pinned to its top would put rows
 * under the keyboard. So its bottom edge is whichever is higher, the
 * composer's top or the visible viewport's bottom. When that leaves less room
 * than the header plus one row, the sheet covers the composer inside the
 * visible viewport instead of collapsing to nothing; it is a modal with Done.
 */
export type PhoneSheetGeometry = {
  /** Inline `bottom`, measured from the containing block's bottom edge. */
  bottom: number;
  /** Inline `max-height`. */
  maxHeight: number;
  /** True when the sheet covers the composer because nothing fits above it. */
  coversComposer: boolean;
};

/**
 * The smallest useful sheet: its header (about 36 px), one 44 px row and the
 * sheet's 16 px padding. Below this there is no room to open a list, so the
 * sheet covers the composer instead.
 */
export const PHONE_SHEET_MIN_HEIGHT = 96;
/** In a tight window the sheet is only its rows (quiet.css): one and its padding. */
export const PHONE_SHEET_TIGHT_HEIGHT = 64;

export function phoneSheetGeometry({
  composerTop,
  containerBottom,
  viewportTop = 0,
  viewportHeight,
  gap = 8,
  minHeight = PHONE_SHEET_MIN_HEIGHT,
}: {
  /** Top of the composer, in viewport coordinates. */
  composerTop: number;
  /** Bottom of the sheet's containing block, in viewport coordinates. */
  containerBottom: number;
  /** `visualViewport.offsetTop`. */
  viewportTop?: number;
  /** `visualViewport.height`. */
  viewportHeight: number;
  gap?: number;
  minHeight?: number;
}): PhoneSheetGeometry {
  const viewportBottom = viewportTop + viewportHeight;
  // End at the composer, or at the keyboard when the composer is under it.
  const edge = Math.min(composerTop, viewportBottom) - gap;
  const available = edge - viewportTop - gap;
  if (available < minHeight) {
    return {
      bottom: containerBottom - viewportBottom,
      maxHeight: viewportHeight,
      coversComposer: true,
    };
  }
  return { bottom: containerBottom - edge, maxHeight: available, coversComposer: false };
}

/**
 * Path-aware fuzzy score, or `null` when the query does not match in order.
 *
 * Exact substrings score highest, then characters that start a path segment,
 * then runs of adjacent characters. `src/comp` therefore finds
 * `apps/ui/src/components/...` even though the query skips `apps/ui/`.
 *
 * Both sides are folded (`palette.ts`): `デ` matches however its marks are
 * stored, and `resume` finds `résumé`.
 */
export function fuzzyScore(query: string, value: string): number | null {
  return scoreFolded(fold(query.trim()), fold(value));
}

function scoreFolded(needle: string, haystack: string): number | null {
  if (needle.length === 0) return 0;
  if (needle.length > haystack.length) return null;

  const exact = haystack.indexOf(needle);
  if (exact >= 0) {
    const boundary = exact === 0 || isBoundary(haystack[exact - 1]);
    const basename = haystack.lastIndexOf("/") + 1;
    let score = 1_000 - exact;
    if (boundary) score += 120;
    if (exact >= basename) score += 80;
    if (exact + needle.length === haystack.length) score += 40;
    return score;
  }

  let score = 0;
  let run = 0;
  let previous = -2;
  let first = -1;
  let cursor = 0;

  for (const char of needle) {
    const found = haystack.indexOf(char, cursor);
    if (found < 0) return null;
    if (first < 0) first = found;
    if (found === previous + 1) {
      run += 1;
    } else {
      run = 0;
    }
    score += 10 + Math.min(run, 6) * 4;
    if (found === 0 || isBoundary(haystack[found - 1])) score += 30;
    if (found === haystack.lastIndexOf("/") + 1) score += 24;
    previous = found;
    cursor = found + 1;
  }

  // Prefer a compact match over one scattered across the whole path.
  score -= Math.min(60, Math.max(0, previous - first - needle.length) * 2);
  return score;
}

function isBoundary(char: string | undefined): boolean {
  return char === "/" || char === "\\" || char === "." || char === "-" || char === "_";
}

/** The folded spelling of each path of a list, made once per list. */
const foldedLists = new WeakMap<readonly string[], string[]>();

function foldedPaths(paths: readonly string[]): string[] {
  const known = foldedLists.get(paths);
  if (known?.length === paths.length) return known;
  const folded = paths.map(fold);
  foldedLists.set(paths, folded);
  return folded;
}

/**
 * Rank workspace paths for a query and cap the list. `text` is what of a path
 * the query is matched with, when not the path as it is. Of two paths that
 * match alike, the one spelled as typed, accents and all, is first.
 */
export function rankFilePaths(
  paths: readonly string[],
  query: string,
  limit = 50,
  text?: (path: string) => string,
): string[] {
  const needle = fold(query.trim());
  const typed = query.trim().normalize("NFC").toLowerCase();
  const accented = typed !== needle;
  const folded = text ? paths.map((path) => fold(text(path))) : foldedPaths(paths);
  const scored: Array<{ path: string; score: number }> = [];
  paths.forEach((path, index) => {
    const score = scoreFolded(needle, folded[index] ?? "");
    if (score === null) return;
    const spelled = accented && path.normalize("NFC").toLowerCase().includes(typed);
    scored.push({ path, score: spelled ? score + 10 : score });
  });
  scored.sort(
    (left, right) =>
      right.score - left.score ||
      left.path.length - right.path.length ||
      left.path.localeCompare(right.path),
  );
  return scored.slice(0, limit).map((entry) => entry.path);
}

/**
 * The ranked files with the ones in `held` where they were, for a list that
 * grows while the person is choosing in it (ADR-325): what is new comes after.
 */
export function keepPlaces(
  held: readonly string[],
  ranked: readonly string[],
  limit: number,
): string[] {
  const kept = new Set(held);
  const room = Math.max(limit, held.length);
  return [...held, ...ranked.filter((path) => !kept.has(path))].slice(0, room);
}

/** The `@` reference for a path, quoting paths that contain spaces. */
export function fileReference(path: string): string {
  return /\s/.test(path) ? `@"${path.replace(/"/g, '\\"')}"` : `@${path}`;
}

/**
 * Insert the `@` the button adds, separated from the words on either side.
 *
 * A mention glued to the text before it never opens (it looks like an email
 * address), and one glued to the word after it leaves the following word
 * inside the query. Both sides get a space when they need one; the caret
 * stays directly after the `@` so the menu opens on an empty token.
 */
export function insertMentionToken(
  value: string,
  startInput: number,
  endInput: number = startInput,
): { value: string; caret: number } {
  const start = Math.max(0, Math.min(startInput, value.length));
  const end = Math.max(start, Math.min(endInput, value.length));
  const lead = start > 0 && !isWhitespace(value[start - 1]) ? " " : "";
  const trail = end < value.length && !isWhitespace(value[end]) ? " " : "";
  return {
    value: `${value.slice(0, start)}${lead}@${trail}${value.slice(end)}`,
    caret: start + lead.length + 1,
  };
}

/**
 * Replace the trigger token with a completion. A trailing space already after
 * the token is reused so completing before existing text does not double it.
 */
export function applyCompletion(
  value: string,
  range: { start: number; end: number },
  insertion: string,
): { value: string; caret: number } {
  const start = Math.max(0, Math.min(range.start, value.length));
  let end = Math.max(start, Math.min(range.end, value.length));
  const withSpace = insertion.length > 0 && !insertion.endsWith(" ");
  const replacement = withSpace ? `${insertion} ` : insertion;
  if (replacement.endsWith(" ") && value[end] === " ") end += 1;
  return {
    value: `${value.slice(0, start)}${replacement}${value.slice(end)}`,
    caret: start + replacement.length,
  };
}

/** Wrap the highlighted row in a menu with `count` rows. */
export function stepSelection(index: number, count: number, delta: 1 | -1): number {
  if (count <= 0) return 0;
  return (index + delta + count) % count;
}

export function splitPath(path: string): { directory: string; name: string } {
  const index = path.lastIndexOf("/");
  return index < 0
    ? { directory: "", name: path }
    : { directory: path.slice(0, index + 1), name: path.slice(index + 1) };
}

/** A command row the composer can rank without knowing what running it does. */
export type CommandSearchItem = {
  label: string;
  keywords?: string;
  hint?: string;
};

/**
 * How well a command matches a query: its label counts most, then its
 * keywords and hint. `null` when nothing matches.
 */
export function commandScore(item: CommandSearchItem, query: string): number | null {
  const needle = query.trim();
  if (needle.length === 0) return 0;
  const labelScore = fuzzyScore(needle, item.label);
  const keywordsScore = item.keywords ? fuzzyScore(needle, item.keywords) : null;
  const hintScore = item.hint ? fuzzyScore(needle, item.hint) : null;
  const best = Math.max(
    labelScore === null ? Number.NEGATIVE_INFINITY : labelScore + 40,
    keywordsScore ?? Number.NEGATIVE_INFINITY,
    hintScore ?? Number.NEGATIVE_INFINITY,
  );
  return best === Number.NEGATIVE_INFINITY ? null : best;
}

/** Rank commands by label, then keywords and hint. */
export function rankCommands<T extends CommandSearchItem>(
  commands: readonly T[],
  query: string,
): T[] {
  const needle = query.trim();
  if (needle.length === 0) return [...commands];
  const scored: Array<{ item: T; score: number }> = [];
  for (const item of commands) {
    const score = commandScore(item, needle);
    if (score !== null) scored.push({ item, score });
  }
  scored.sort((left, right) => right.score - left.score);
  return scored.map((entry) => entry.item);
}

/** Something the `@` menu can mention besides a file: a thread, project or model. */
export type EntitySearchItem = {
  label: string;
  /** Other words it is found by (its folder, harness, model id). */
  keywords?: string;
};

/**
 * Rank mentionable entities for a query, capped at `limit`.
 *
 * Unlike file paths, every word of the query must appear in the label or the
 * keywords: a loose subsequence match would put unrelated thread titles above
 * the file someone is typing a path for. An empty query keeps the given order
 * (most recent first, as the caller lists them).
 */
export function rankEntities<T extends EntitySearchItem>(
  items: readonly T[],
  query: string,
  limit: number,
): T[] {
  const terms = fold(query).split(/\s+/).filter(Boolean);
  if (terms.length === 0) return items.slice(0, limit);
  const scored: Array<{ item: T; score: number; index: number }> = [];
  items.forEach((item, index) => {
    const label = fold(item.label);
    const haystack = `${label} ${fold(item.keywords ?? "")}`;
    if (!terms.every((term) => haystack.includes(term))) return;
    // Label matches first, then earlier and word-start matches.
    let score = 0;
    for (const term of terms) {
      const at = label.indexOf(term);
      if (at < 0) continue;
      score += 100 - Math.min(at, 60);
      if (at === 0 || isBoundary(label[at - 1]) || label[at - 1] === " ") score += 40;
    }
    scored.push({ item, score, index });
  });
  scored.sort((left, right) => right.score - left.score || left.index - right.index);
  return scored.slice(0, limit).map((entry) => entry.item);
}
