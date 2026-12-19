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

// Footnotes, an HTML block (which may run past a blank line), and link
// definitions (which apply document-wide, also inside quotes and list items).
const DOCUMENT_WIDE =
  /\[\^|^ {0,3}<[A-Za-z!?/]|^[ \t]*(?:(?:>|[-*+](?=[ \t])|\d{1,9}[.)](?=[ \t]))[ \t]*)*\[[^\]\n]+\]:/m;
// A backtick fence's info string cannot hold a backtick.
const FENCE = /^ {0,3}(`{3,}(?![^`\n]*`)|~{3,})/;
const BLANK = /^[ \t]*$/;
// After a blank line, these still belong to the block before: indented
// content (a list item's next paragraph, indented code) or another list item.
const CONTINUES = /^(?:[ \t]|(?:[-*+]|\d{1,9}[.)])(?:[ \t]|$))/;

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
  /** A line left of an indented fence ended cutting: the rest is one block. */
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
  const tail = from === 0 ? text : text.slice(from);
  if (
    tail.includes("\r") ||
    (from === 0 && text.startsWith("\uFEFF")) ||
    DOCUMENT_WIDE.test(tail)
  ) {
    return null;
  }
  const blocks = base ? base.blocks.slice() : [];
  let blockStart = base?.blockStart ?? 0;
  let fence = base?.fence ?? null;
  let fenceIndent = base?.fenceIndent ?? 0;
  let afterBlank = base?.afterBlank ?? false;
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
        stopped,
      };
    }
    const line = text.slice(lineStart, newline < 0 ? text.length : newline);
    linesRead += 1;
    const opener = FENCE.exec(line)?.[1];
    if (fence !== null) {
      // A line left of an indented fence may close the list item holding it,
      // which this does not follow: leave the rest whole.
      if (/\S/.test(line.slice(0, fenceIndent))) {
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
        blocks.push(text.slice(blockStart, lineStart));
        blockStart = lineStart;
      }
      afterBlank = false;
      fence = opener ?? null;
      if (opener) fenceIndent = line.indexOf(opener);
    }
    if (newline < 0) break;
    lineStart = newline + 1;
  }
  if (stopped) {
    // Nothing more is cut, whatever comes later.
    checkpoint = {
      prefix: text.slice(0, text.lastIndexOf("\n") + 1),
      blocks: blocks.slice(),
      blockStart,
      fence,
      fenceIndent,
      afterBlank,
      stopped,
    };
  }
  if (checkpoint) remember(checkpoint);
  blocks.push(text.slice(blockStart));
  return blocks;
}

/** A block longer than this is never parsed: its text shows as it is. */
export const PLAIN_BLOCK_CHARS = 200_000;
/** The open block of a streaming reply is parsed on every flush up to this. */
export const PLAIN_OPEN_BLOCK_CHARS = 32_000;
/**
 * Brackets in one block past which it is shown as text. Each `]` makes the
 * Markdown parser look back for its `[`, so thousands of them (minified
 * JSON or logs pasted as prose) cost far more than their length.
 */
export const PLAIN_BLOCK_BRACKETS = 4_000;

/** Whether a block should show as plain text instead of being parsed. */
export function plainBlock(text: string, open: boolean): boolean {
  if (text.length > PLAIN_BLOCK_CHARS) return true;
  if (open && text.length > PLAIN_OPEN_BLOCK_CHARS) return true;
  // Code in a fence is not parsed for links.
  if (text.length <= PLAIN_BLOCK_BRACKETS || FENCE.test(text)) return false;
  let brackets = 0;
  for (let index = 0; index < text.length; index += 1) {
    const code = text.charCodeAt(index);
    if (code === 91 || code === 93) {
      brackets += 1;
      if (brackets > PLAIN_BLOCK_BRACKETS) return true;
    }
  }
  return false;
}
