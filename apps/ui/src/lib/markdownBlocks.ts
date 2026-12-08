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
 * The text cut into blocks that join back to it exactly, or `null` when it
 * must be rendered whole.
 */
export function splitMarkdownBlocks(text: string): string[] | null {
  if (text.includes("\r") || text.startsWith("﻿") || DOCUMENT_WIDE.test(text)) return null;
  const blocks: string[] = [];
  let blockStart = 0;
  let lineStart = 0;
  let fence: string | null = null;
  let fenceIndent = 0;
  let afterBlank = false;
  for (const line of text.split("\n")) {
    const opener = FENCE.exec(line)?.[1];
    if (fence !== null) {
      // A line left of an indented fence may close the list item holding it,
      // which this does not follow: leave the rest whole.
      if (/\S/.test(line.slice(0, fenceIndent))) break;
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
    lineStart += line.length + 1;
  }
  blocks.push(text.slice(blockStart));
  return blocks;
}
