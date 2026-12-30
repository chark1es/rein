/**
 * Find in thread (ADR-110), after T3 Code's `threadFind.ts`.
 *
 * Matches come from the thread's data, not the page: the transcript is
 * virtualized and tool output is folded, so most of a long thread is not in
 * the DOM at any moment. Each match names the row the stream must scroll to
 * and the item inside it, and which occurrence within that item it is, so the
 * view can highlight the exact place once the row is rendered.
 */
import { inputFields, toolLabel, toolSummary } from "@/components/thread/toolPresentation";
import type { ToolCall } from "@/gen";
import { plainOutput } from "@/lib/ansiOutput";
import { fold } from "@/lib/palette";
import type { StreamTurn, TurnItem } from "@/lib/store/projection";

export type FindMatch = {
  /** The stream row (turn index) to scroll to. */
  row: number;
  /** The turn on that row: an agent may name its messages alike in every turn. */
  turn: string;
  /** The `data-find-item` key of the element holding the match. */
  key: string;
  /** Which occurrence within that element (0-based). */
  occurrence: number;
  /** Set when the match is in a tool call, which may be folded or hidden. */
  toolCallId?: string;
};

/** The DOM key of a tool call's row. */
export function toolFindKey(toolCallId: string): string {
  return `tool:${toolCallId}`;
}

/** Everything a tool call's row and detail can show, as one text. */
export function toolText(call: ToolCall): string {
  const input = inputFields(call.input);
  const inputText = input
    ? input.kind === "fields"
      ? input.fields.map(([key, value]) => `${key} ${value}`).join("\n")
      : input.text
    : "";
  // The text the detail shows, not the colour codes and redrawn frames around it.
  const output = plainOutput(call.output ?? "");
  return [toolLabel(call.name), call.name, toolSummary(call) ?? "", inputText, output]
    .filter(Boolean)
    .join("\n");
}

/** Non-overlapping occurrences of an already folded needle in `text`. */
export function countOccurrences(text: string, needle: string): number {
  return countFolded(fold(text), needle);
}

function countFolded(haystack: string, needle: string): number {
  if (!needle) return 0;
  let count = 0;
  let at = haystack.indexOf(needle);
  while (at >= 0) {
    count += 1;
    at = haystack.indexOf(needle, at + needle.length);
  }
  return count;
}

/**
 * The folded text of each item searched. The projection keeps an item's
 * identity until an event touches it, so a flush of a running reply folds that
 * reply again and not the thread. Kept only as long as its search is open.
 */
export type FoldedItems = WeakMap<TurnItem, string>;

/** What find searches in an item, or "" for one it leaves out. */
function itemText(item: TurnItem): string {
  switch (item.kind) {
    case "message":
      return item.text;
    case "plan":
      return item.entries.map((entry) => entry.content).join("\n");
    case "tool":
      return toolText(item.toolCall);
    default:
      return "";
  }
}

/**
 * Every occurrence of `query` in the thread, in reading order: messages
 * (the person's and the agent's), plans and tool calls. Case and accents on
 * Latin letters are ignored, as in the palette.
 */
export function findMatches(
  turns: readonly StreamTurn[],
  query: string,
  folded: FoldedItems = new WeakMap(),
): FindMatch[] {
  const needle = fold(query.trim());
  if (!needle) return [];
  const matches: FindMatch[] = [];
  turns.forEach((turn, row) => {
    for (const item of turn.items) {
      let text = folded.get(item);
      if (text === undefined) {
        text = fold(itemText(item));
        folded.set(item, text);
      }
      const count = countFolded(text, needle);
      if (count === 0) continue;
      const toolCallId = item.kind === "tool" ? item.toolCall.tool_call_id : null;
      const key = toolCallId === null ? item.itemId : toolFindKey(toolCallId);
      for (let occurrence = 0; occurrence < count; occurrence += 1) {
        const match = { row, turn: turn.id, key, occurrence };
        matches.push(toolCallId ? { ...match, toolCallId } : match);
      }
    }
  });
  return matches;
}

/**
 * Names a match whatever row and number it has now: both move as older turns
 * join above it.
 */
export function matchId(match: FindMatch): string {
  return `${match.turn}\u0000${match.key}\u0000${match.occurrence}`;
}

/** The message a search result quoted, which Find opens on (ADR-314). */
export type FindTarget = {
  turnId: string;
  itemId: string;
  /** The daemon's excerpt, which holds the occurrence the person chose. */
  quote: string;
  /** Folded texts to look for in that message, the best first. */
  terms: readonly string[];
};

/**
 * Where the quoted message is among `turns`, or null while it is not there.
 * Never another message with the same words. A person's message has a row of
 * its own that names its turn, except one queued behind another turn: only its
 * item says which one it is.
 */
export function findTarget(
  turns: readonly StreamTurn[],
  target: FindTarget,
): { row: number; text: string } | null {
  for (let row = turns.length - 1; row >= 0; row -= 1) {
    const turn = turns[row] as StreamTurn;
    const cue = turn.id.startsWith("cue:");
    const named = cue
      ? turn.forkTurnId === undefined || turn.forkTurnId === target.turnId
      : turn.id === target.turnId;
    if (!named) continue;
    const item = turn.items.find(
      (candidate) => candidate.kind === "message" && candidate.itemId === target.itemId,
    );
    if (item?.kind === "message") return { row, text: item.text };
  }
  return null;
}

/**
 * Which occurrence of `needle` (folded) in `text` the daemon's `quote` holds:
 * the first at or after where the quote starts. The quote has its white space
 * run together and an ellipsis where it was cut.
 */
export function quotedOccurrence(text: string, needle: string, quote: string): number {
  if (!needle) return 0;
  const folded = fold(text);
  const quoted = fold(quote).replace(/^…|…$/g, "").replace(/\s+/g, " ").trim();
  const from = folded.replace(/\s+/g, " ").trimStart().indexOf(quoted);
  if (from <= 0) return 0;
  // Back from the text with its white space run together to the text itself.
  let start = folded.length - folded.trimStart().length;
  for (let passed = 0; passed < from; passed += 1) {
    start += Math.max(1, spaceAt(folded, start));
  }
  let occurrence = 0;
  let at = folded.indexOf(needle);
  while (at >= 0 && at < start) {
    occurrence += 1;
    at = folded.indexOf(needle, at + needle.length);
  }
  return at < 0 ? 0 : occurrence;
}

/** How many white space characters stand together at `at`. */
function spaceAt(text: string, at: number): number {
  let end = at;
  while (end < text.length && /\s/.test(text[end] as string)) end += 1;
  return end - at;
}

/** The match after (1) or before (-1) `index`, wrapping around. */
export function stepMatch(index: number, total: number, direction: 1 | -1): number {
  if (total <= 0) return -1;
  if (index < 0) return direction === 1 ? 0 : total - 1;
  return (index + direction + total) % total;
}

/** Blocks whose inline children read as one text. */
const TEXT_BLOCKS = new Set(
  "P LI H1 H2 H3 H4 H5 H6 PRE TD TH DT DD BLOCKQUOTE SUMMARY CAPTION FIGCAPTION".split(" "),
);
/** Elements that only mark up the text they sit in; any other starts a new text. */
const INLINE = new Set(
  "SPAN A CODE EM STRONG B I U S DEL INS SUB SUP MARK SMALL KBD ABBR BUTTON".split(" "),
);
/** A character with its accents, or Hangul letters that fold into one syllable. */
const CLUSTER = /[\u1100-\u11ff\ua960-\ua97f\ud7b0-\ud7ff]+|\P{M}\p{M}*|\p{M}+/gu;

/**
 * `text` folded, with where each folded character came from: `start` and `end`
 * are offsets in `text`. Folding can drop accents, so the two may differ.
 */
function foldWithOffsets(text: string): {
  folded: string;
  start: (at: number) => number;
  end: (at: number) => number;
} {
  const folded = fold(text);
  if (folded.length === text.length) return { folded, start: (at) => at, end: (at) => at };
  const starts: number[] = [];
  const ends: number[] = [];
  let mapped = "";
  for (const match of text.matchAll(CLUSTER)) {
    const part = fold(match[0]);
    mapped += part;
    for (let unit = 0; unit < part.length; unit += 1) {
      starts.push(match.index);
      ends.push(match.index + match[0].length);
    }
  }
  return {
    folded: mapped,
    start: (at) => starts[at] ?? text.length,
    end: (at) => ends[at - 1] ?? text.length,
  };
}

/**
 * Text ranges of `needle` (folded) inside `root`, in order. The inline
 * elements of a paragraph, cell or code block are searched as one text, so a
 * match may cross the spans a highlighter puts around each token; it never
 * crosses from one block into the next.
 *
 * `findMatches` counts in the Markdown source, so a match inside a link's
 * address or split by `**` can still be counted and not marked, or the reverse.
 */
export function rangesIn(root: Node, needle: string): Range[] {
  const ranges: Range[] = [];
  if (!needle) return ranges;
  const doc = root.ownerDocument ?? (root as Document);
  let nodes: Text[] = [];
  let starts: number[] = [];
  let text = "";

  /** Points `set` at the text node holding `offset`: the last starting at or before `from`. */
  const place = (from: number, offset: number, set: (node: Text, at: number) => void) => {
    let low = 0;
    let high = starts.length - 1;
    while (low < high) {
      const middle = (low + high + 1) >> 1;
      if ((starts[middle] ?? 0) <= from) low = middle;
      else high = middle - 1;
    }
    const node = nodes[low];
    if (node) set(node, offset - (starts[low] ?? 0));
  };
  const flush = () => {
    if (text) {
      const { folded, start, end } = foldWithOffsets(text);
      let at = folded.indexOf(needle);
      while (at >= 0) {
        const range = doc.createRange();
        const from = start(at);
        const to = end(at + needle.length);
        place(from, from, (node, offset) => range.setStart(node, offset));
        // The end belongs to the node of the last character, not the next one.
        place(to - 1, to, (node, offset) => range.setEnd(node, offset));
        ranges.push(range);
        at = folded.indexOf(needle, at + needle.length);
      }
    }
    nodes = [];
    starts = [];
    text = "";
  };
  const visit = (parent: Node, joins: boolean) => {
    for (let child = parent.firstChild; child; child = child.nextSibling) {
      if (child.nodeType === 3) {
        const value = child.nodeValue ?? "";
        if (value) {
          nodes.push(child as Text);
          starts.push(text.length);
          text += value;
        }
        if (!joins) flush();
      } else if ((child as Element).hasAttribute?.("data-find-skip")) {
        // A control's own words (Copy on a code block), not the thread's.
        flush();
      } else if (INLINE.has(child.nodeName)) {
        visit(child, joins);
      } else {
        flush();
        visit(child, TEXT_BLOCKS.has(child.nodeName));
        flush();
      }
    }
  };
  visit(root, TEXT_BLOCKS.has(root.nodeName));
  flush();
  return ranges;
}
