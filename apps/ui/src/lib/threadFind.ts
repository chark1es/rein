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
import { fold } from "@/lib/palette";
import type { StreamTurn } from "@/lib/store/projection";

export type FindMatch = {
  /** The stream row (turn index) to scroll to. */
  row: number;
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
  return [toolLabel(call.name), call.name, toolSummary(call) ?? "", inputText, call.output ?? ""]
    .filter(Boolean)
    .join("\n");
}

/** Non-overlapping occurrences of an already folded needle in `text`. */
export function countOccurrences(text: string, needle: string): number {
  if (!needle) return 0;
  const haystack = fold(text);
  let count = 0;
  let at = haystack.indexOf(needle);
  while (at >= 0) {
    count += 1;
    at = haystack.indexOf(needle, at + needle.length);
  }
  return count;
}

/**
 * Every occurrence of `query` in the thread, in reading order: messages
 * (the person's and the agent's), plans and tool calls. Case and accents on
 * Latin letters are ignored, as in the palette.
 */
export function findMatches(turns: readonly StreamTurn[], query: string): FindMatch[] {
  const needle = fold(query.trim());
  if (!needle) return [];
  const matches: FindMatch[] = [];
  const add = (row: number, key: string, text: string, toolCallId?: string) => {
    const count = countOccurrences(text, needle);
    for (let occurrence = 0; occurrence < count; occurrence += 1) {
      matches.push(toolCallId ? { row, key, occurrence, toolCallId } : { row, key, occurrence });
    }
  };
  turns.forEach((turn, row) => {
    for (const item of turn.items) {
      switch (item.kind) {
        case "message":
          if (item.text.trim()) add(row, item.itemId, item.text);
          break;
        case "plan":
          add(row, item.itemId, item.entries.map((entry) => entry.content).join("\n"));
          break;
        case "tool":
          add(
            row,
            toolFindKey(item.toolCall.tool_call_id),
            toolText(item.toolCall),
            item.toolCall.tool_call_id,
          );
          break;
        default:
          break;
      }
    }
  });
  return matches;
}

/** The match after (1) or before (-1) `index`, wrapping around. */
export function stepMatch(index: number, total: number, direction: 1 | -1): number {
  if (total <= 0) return -1;
  if (index < 0) return direction === 1 ? 0 : total - 1;
  return (index + direction + total) % total;
}

/**
 * Text ranges of `needle` (folded) inside `root`'s text nodes, in order.
 * A match that spans two text nodes (a word split by markup) is skipped:
 * the count still includes it, the highlight does not.
 */
export function rangesIn(root: Node, needle: string): Range[] {
  const doc = root.ownerDocument ?? (root as Document);
  const walker = doc.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const ranges: Range[] = [];
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const text = node.nodeValue ?? "";
    // Folding can change length (NFD of some letters), so only nodes whose
    // folded form keeps the length are mapped character for character.
    const folded = fold(text);
    if (folded.length !== text.length) continue;
    let at = folded.indexOf(needle);
    while (at >= 0) {
      const range = doc.createRange();
      range.setStart(node, at);
      range.setEnd(node, at + needle.length);
      ranges.push(range);
      at = folded.indexOf(needle, at + needle.length);
    }
  }
  return ranges;
}
