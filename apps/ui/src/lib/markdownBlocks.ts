/**
 * Cutting a streamed reply into Markdown blocks that render on their own
 * (ADR-114).
 *
 * A reply is drawn again on every flush while it streams. Parsing the whole
 * text each time costs O(length) per token, so a long reply gets slower as it
 * grows. Cut at the blank lines that close every open block, each finished
 * block renders once and only the open tail is parsed again. The idea follows
 * T3 Code's `markdownStreamBlocks.ts`; this version is narrower because rein
 * renders agent Markdown without raw HTML or heading ids.
 *
 * The rule is "only cut where the pieces render exactly as the whole does".
 * When the text uses syntax that ties distant blocks together, it is not cut.
 */

// An HTML block (which may run past a blank line), and the definition of a
// link or a footnote (which applies document-wide, also inside quotes and list
// items). A footnote's mark alone does nothing: with no definition it is text.
const DOCUMENT_WIDE =
  /^ {0,3}<[A-Za-z!?/]|^[ \t]*(?:(?:>|[-*+](?=[ \t])|\d{1,9}[.)](?=[ \t]))[ \t]*)*\[[^\]\n]+\]:/m;
// A backtick fence's info string cannot hold a backtick.
const FENCE = /^ {0,3}(`{3,}(?![^`\n]*`)|~{3,})/;
// A fence line wherever it may sit: behind list markers, or as deep as a nested
// item's content.
const ANY_FENCE = /^([ \t]*(?:(?:[-*+]|\d{1,9}[.)])[ \t]+)*)(`{3,}(?![^`\n]*`)|~{3,})/;
const BLANK = /^[ \t]*$/;
// After a blank line, these still belong to the block before: indented
// content (a list item's next paragraph, indented code) or another list item.
const CONTINUES = /^(?:[ \t]|(?:[-*+]|\d{1,9}[.)])(?:[ \t]|$))/;

/**
 * A fence in a list item that `FENCE` does not see: its marks and the column
 * they stand at. `"unclear"` once a line came that may have ended it or not,
 * which depends on the list around it and is not followed.
 */
type NestedFence = { mark: string; column: number } | "unclear";

/** The nested fence `line` opens, if any. `interrupts`: it follows text directly. */
function opensNested(line: string, interrupts: boolean): NestedFence | null {
  const [, prefix = "", mark] = ANY_FENCE.exec(line) ?? [];
  if (mark === undefined) return null;
  // In the middle of a paragraph only a list that starts at 1 is one.
  const number = /^ *(\d+)/.exec(prefix)?.[1];
  if (prefix.includes("\t") || (interrupts && number !== undefined && Number(number) !== 1)) {
    return "unclear";
  }
  return { mark, column: prefix.length };
}

/** The nested fence after `line`, null once it closed. */
function afterNestedLine(open: NestedFence, line: string): NestedFence | null {
  if (open === "unclear") return open;
  const indent = /^[ \t]*/.exec(line)?.[0] ?? "";
  // Left of the fence, the line may have ended the item and the fence with it.
  if (indent.includes("\t") || indent.length < open.column) return "unclear";
  const mark = /^(`{3,}|~{3,})[ \t]*$/.exec(line.slice(indent.length))?.[1];
  if (!mark || mark[0] !== open.mark[0] || mark.length < open.mark.length) return open;
  return indent.length === open.column ? null : "unclear";
}

/**
 * Where a scan stood after the last complete line of a text it cut. Each line
 * is read once, in order, and what it does depends only on the lines before
 * it, so a longer text that starts with `prefix` resumes from here and gets
 * exactly the blocks a full scan would (T3 Code #55625).
 */
type Checkpoint = {
  /** The text up to and including its last newline. */
  prefix: string;
  /** Blocks finished before `blockStart`. */
  blocks: string[];
  blockStart: number;
  fence: string | null;
  fenceIndent: number;
  afterBlank: boolean;
  nested: NestedFence | null;
  /** A fence that could not be followed ended cutting: the rest is one block. */
  stopped: boolean;
};

/** Streams remembered at once, and the characters their prefixes may hold. */
const CHECKPOINTS_MAX = 8;
const CHECKPOINT_CHARS_MAX = 512_000;
const checkpoints: Checkpoint[] = [];
let checkpointChars = 0;
/** Lines read since the last reset, so tests can see a resumed scan's cost. */
let linesRead = 0;

function remember(checkpoint: Checkpoint): void {
  if (checkpoint.prefix.length === 0 || checkpoint.prefix.length > CHECKPOINT_CHARS_MAX) return;
  while (
    checkpoints.length >= CHECKPOINTS_MAX ||
    checkpointChars + checkpoint.prefix.length > CHECKPOINT_CHARS_MAX
  ) {
    checkpointChars -= checkpoints.shift()?.prefix.length ?? 0;
  }
  checkpoints.push(checkpoint);
  checkpointChars += checkpoint.prefix.length;
}

/** The longest remembered prefix of `text`, taken out of the list. */
function takeCheckpoint(text: string): Checkpoint | null {
  let best = -1;
  for (let index = checkpoints.length - 1; index >= 0; index -= 1) {
    const { prefix } = checkpoints[index] as Checkpoint;
    if (
      prefix.length <= text.length &&
      (best < 0 || prefix.length > (checkpoints[best] as Checkpoint).prefix.length) &&
      text.startsWith(prefix)
    ) {
      best = index;
    }
  }
  if (best < 0) return null;
  const [found] = checkpoints.splice(best, 1);
  checkpointChars -= found?.prefix.length ?? 0;
  return found ?? null;
}

/** Forget every checkpoint. For tests. */
export function resetMarkdownBlockCheckpoints(): void {
  checkpoints.length = 0;
  checkpointChars = 0;
  linesRead = 0;
}

/** Lines read since the last reset. For tests. */
export function markdownLinesRead(): number {
  return linesRead;
}

/**
 * The text cut into blocks that join back to it exactly, or `null` when it
 * must be rendered whole.
 *
 * A streamed reply calls this with a longer text each time. It resumes from
 * the last complete line it saw, so a delta costs the new lines rather than
 * the whole reply.
 */
export function splitMarkdownBlocks(text: string): string[] | null {
  return scan(text, takeCheckpoint(text));
}

/** The same cut, always from the start. For tests. */
export function splitMarkdownBlocksFresh(text: string): string[] | null {
  return scan(text, null);
}

function scan(text: string, base: Checkpoint | null): string[] | null {
  const from = base?.prefix.length ?? 0;
  // Every rule below reads one line at a time, and the checkpoint ends on a
  // line break, so testing the new lines alone matches testing all of them.
  if (text.indexOf("\r", from) >= 0 || (from === 0 && text.startsWith("\uFEFF"))) return null;
  const blocks = base ? base.blocks.slice() : [];
  let blockStart = base?.blockStart ?? 0;
  let fence = base?.fence ?? null;
  let fenceIndent = base?.fenceIndent ?? 0;
  let afterBlank = base?.afterBlank ?? false;
  let nested = base?.nested ?? null;
  let stopped = base?.stopped ?? false;
  let lineStart = from;
  let checkpoint: Checkpoint | null = null;
  while (!stopped) {
    const newline = text.indexOf("\n", lineStart);
    if (newline < 0) {
      // The last line may still grow, so it is not part of the checkpoint.
      checkpoint = {
        prefix: text.slice(0, lineStart),
        blocks: blocks.slice(),
        blockStart,
        fence,
        fenceIndent,
        afterBlank,
        nested,
        stopped,
      };
    }
    const line = text.slice(lineStart, newline < 0 ? text.length : newline);
    linesRead += 1;
    // Not in a fence, where HTML, JSX and `[a]:` are only code.
    if (fence === null && DOCUMENT_WIDE.test(line)) return null;
    const opener = FENCE.exec(line)?.[1];
    if (fence !== null) {
      // A line left of an indented fence may close the list item holding it,
      // and a fence line deeper than this looks may close the fence. Neither
      // is followed: leave the rest whole.
      if (
        /\S/.test(line.slice(0, fenceIndent)) ||
        (fenceIndent > 0 && !opener && ANY_FENCE.test(line))
      ) {
        stopped = true;
        break;
      }
      if (
        opener &&
        opener[0] === fence[0] &&
        opener.length >= fence.length &&
        BLANK.test(line.slice(line.indexOf(opener) + opener.length))
      ) {
        fence = null;
      }
    } else if (BLANK.test(line)) {
      afterBlank = true;
    } else {
      if (afterBlank && lineStart > blockStart && !CONTINUES.test(line)) {
        // This line ends the list, and with it a fence still open in there.
        // Cut off from it, that fence would take the blank lines for code.
        if (nested) {
          stopped = true;
          break;
        }
        blocks.push(text.slice(blockStart, lineStart));
        blockStart = lineStart;
      }
      if (nested) {
        nested = afterNestedLine(nested, line);
        // Opener or the end of the nested one: taken for the wrong one, code
        // and text would trade places from here on.
        if (nested === "unclear" && opener) {
          stopped = true;
          break;
        }
      } else if (opener) {
        fence = opener;
        fenceIndent = line.indexOf(opener);
      } else {
        nested = opensNested(line, lineStart > 0 && !afterBlank);
      }
      afterBlank = false;
    }
    if (newline < 0) break;
    lineStart = newline + 1;
  }
  if (stopped) {
    // The rest may be code or not, which is not followed: any of it that would
    // reach back into the blocks already cut keeps the text whole.
    if (DOCUMENT_WIDE.test(text.slice(lineStart))) return null;
    // Nothing more is cut, whatever comes later. Remembered once the line that
    // stopped it is complete: a fence's info string may still turn it into text.
    checkpoint ??= {
      prefix: text.slice(0, text.lastIndexOf("\n") + 1),
      blocks: blocks.slice(),
      blockStart,
      fence,
      fenceIndent,
      afterBlank,
      nested,
      stopped,
    };
  }
  if (checkpoint) remember(checkpoint);
  blocks.push(text.slice(blockStart));
  return blocks;
}

/** A block longer than this is never parsed: it shows as text and code wells. */
export const PLAIN_BLOCK_CHARS = 200_000;
/** The open block of a streaming reply is parsed on every flush up to this. */
export const PLAIN_OPEN_BLOCK_CHARS = 32_000;
/**
 * Brackets outside code in the open block past which it shows as text until
 * it finishes. Each `]` makes the Markdown parser look back for its `[`; the
 * micromark patch keeps that linear, but thousands of them (minified JSON or
 * logs pasted as prose) still cost a parse on every flush. A finished block
 * is parsed once and kept, so it is never held back for its brackets.
 */
export const PLAIN_BLOCK_BRACKETS = 4_000;

/**
 * A fence line, also inside a list item or a quote. Looser than CommonMark
 * (any indent): it only decides which text is code for the plain view and the
 * bracket count, never how a block is parsed.
 */
const LOOSE_FENCE = /^([ \t>]*(?:(?:[-*+]|\d{1,9}[.)])[ \t]+)*)(`{3,}|~{3,})(.*)$/;

/** The fence a line closes, given the one that is open. */
function closesFence(line: string, open: string): boolean {
  const match = LOOSE_FENCE.exec(line);
  return (
    !!match &&
    match[2]?.[0] === open[0] &&
    (match[2]?.length ?? 0) >= open.length &&
    (match[3] ?? "").trim() === ""
  );
}

/** A line's opening fence and its info string, or null. */
function opensFence(line: string): { prefix: string; fence: string; info: string } | null {
  const match = LOOSE_FENCE.exec(line);
  if (!match) return null;
  const fence = match[2] ?? "";
  const info = (match[3] ?? "").trim();
  // A backtick fence's info string cannot hold a backtick.
  if (fence[0] === "`" && info.includes("`")) return null;
  return { prefix: match[1] ?? "", fence, info };
}

/** `[` and `]` in one line, leaving out inline code spans. */
function lineBrackets(line: string): number {
  let count = 0;
  let index = 0;
  while (index < line.length) {
    const code = line.charCodeAt(index);
    if (code === 96) {
      let run = 1;
      while (line.charCodeAt(index + run) === 96) run += 1;
      const ticks = "`".repeat(run);
      // The span ends at the next run of exactly as many backticks.
      let close = line.indexOf(ticks, index + run);
      while (close >= 0 && line.charCodeAt(close + run) === 96) {
        let end = close;
        while (line.charCodeAt(end) === 96) end += 1;
        close = line.indexOf(ticks, end);
      }
      index = close >= 0 ? close + run : index + run;
      continue;
    }
    if (code === 91 || code === 93) count += 1;
    index += 1;
  }
  return count;
}

/** Whether a block should show as plain text instead of being parsed. */
export function plainBlock(text: string, open: boolean): boolean {
  if (text.length > PLAIN_BLOCK_CHARS) return true;
  // A finished block is parsed once and memoised; the micromark patch keeps
  // even a long run of brackets linear.
  if (!open) return false;
  if (text.length > PLAIN_OPEN_BLOCK_CHARS) return true;
  if (text.length <= PLAIN_BLOCK_BRACKETS) return false;
  // Code in a fence or a code span is not parsed for links.
  let brackets = 0;
  let fence: string | null = null;
  for (const line of text.split("\n")) {
    if (fence !== null) {
      if (closesFence(line, fence)) fence = null;
      continue;
    }
    const opened = opensFence(line);
    if (opened) {
      fence = opened.fence;
      continue;
    }
    brackets += lineBrackets(line);
    if (brackets > PLAIN_BLOCK_BRACKETS) return true;
  }
  return false;
}

/** A piece of a block shown without parsing: prose, or the code of a fence. */
export type PlainSegment =
  | { kind: "text"; text: string }
  | { kind: "code"; text: string; language: string | null };

/**
 * A block that is not parsed, cut into its prose and its fenced code, so the
 * code still reads as a code well with its language rather than as text with
 * ``` markers. A fence still open at the end runs to the end.
 */
export function plainSegments(text: string): PlainSegment[] {
  const segments: PlainSegment[] = [];
  const lines = text.split("\n");
  let prose: string[] = [];
  let code: string[] = [];
  let fence: { prefix: string; fence: string; language: string | null } | null = null;
  const flushProse = () => {
    if (prose.length > 0 && prose.some((line) => line.trim() !== "")) {
      segments.push({ kind: "text", text: prose.join("\n") });
    }
    prose = [];
  };
  for (const line of lines) {
    if (fence !== null) {
      if (closesFence(line, fence.fence)) {
        segments.push({ kind: "code", text: code.join("\n"), language: fence.language });
        fence = null;
        code = [];
      } else {
        // Code inside a list item or a quote loses the prefix its fence had.
        const indent = fence.prefix.length;
        const strip = /^[ \t>]*/.exec(line)?.[0].length ?? 0;
        code.push(line.slice(Math.min(indent, strip)));
      }
      continue;
    }
    const opened = opensFence(line);
    if (opened) {
      flushProse();
      fence = {
        prefix: opened.prefix.replace(/[^ \t>]/g, " "),
        fence: opened.fence,
        language: /^[\w+-]+/.exec(opened.info)?.[0] ?? null,
      };
      continue;
    }
    prose.push(line);
  }
  if (fence !== null) {
    // The newline a streaming fence's last line ended with is not code yet.
    if (code.length > 1 && code[code.length - 1] === "") code.pop();
    segments.push({ kind: "code", text: code.join("\n"), language: fence.language });
  }
  flushProse();
  return segments;
}
