/**
 * A long thread's timeline: which turns it marks, what each is about, and
 * where Previous and Next go from where the reader is.
 *
 * A turn is one an agent ran (`isRealTurn`), the same stops the Previous turn
 * and Next turn shortcuts make. Rows are the stream's own indices, so a jump
 * goes straight to `scrollToIndex`.
 */
import { isRealTurn, type StreamTurn } from "@/lib/store/projection";

/** Fewer turns than this fit in a glance; the timeline stays away. */
export const TIMELINE_MIN_TURNS = 5;

/** Longest prompt text a mark shows, in characters. */
const PROMPT_CHARS = 120;
/** How much of a prompt is read for it: a pasted log can be megabytes. */
const PROMPT_READ = 600;

export type TimelineEntry = {
  id: string;
  /** The turn's row in the stream. */
  row: number;
  /** The turn's number among those loaded, from 1. */
  number: number;
  /** The start of the message that began it, on one line; "" when it has none. */
  prompt: string;
};

/** One line on the minimap: a turn, or a few neighbours when there are many. */
export type TimelineMark = { first: TimelineEntry; last: TimelineEntry };

/** Where the reader is, as the stream measures it. */
export type TimelinePlace = {
  /** The row at the top of the view. */
  row: number;
  /** That row starts above the view, so its own start is a step back. */
  inside: boolean;
  /** The end of the thread is in view. */
  atEnd: boolean;
};

function promptOf(turn: StreamTurn): string {
  for (const item of turn.items) {
    if (item.kind !== "message" || item.role !== "user") continue;
    const text = item.text.slice(0, PROMPT_READ).replace(/\s+/g, " ").trim();
    if (text === "") continue;
    const chars = [...text];
    return chars.length > PROMPT_CHARS ? `${chars.slice(0, PROMPT_CHARS - 1).join("")}…` : text;
  }
  return "";
}

/**
 * The turns to mark. The person's message is often a row of its own just
 * before the turn it began, so each turn takes the last one since the turn
 * before it.
 */
export function timelineEntries(turns: readonly StreamTurn[]): TimelineEntry[] {
  const entries: TimelineEntry[] = [];
  let asked = "";
  turns.forEach((turn, row) => {
    const own = turn.divider ? "" : promptOf(turn);
    if (!isRealTurn(turn)) {
      if (own !== "") asked = own;
      return;
    }
    entries.push({ id: turn.id, row, number: entries.length + 1, prompt: own || asked });
    asked = "";
  });
  return entries;
}

function sameEntries(left: readonly TimelineEntry[], right: readonly TimelineEntry[]): boolean {
  return (
    left.length === right.length &&
    left.every((entry, index) => {
      const other = right[index];
      return (
        other !== undefined &&
        entry.id === other.id &&
        entry.row === other.row &&
        entry.prompt === other.prompt
      );
    })
  );
}

/**
 * `timelineEntries`, answering the same array while nothing it shows changed:
 * a reply streams many times a second and the timeline need not draw again.
 */
export class TimelineReader {
  private entries: TimelineEntry[] = [];

  read(turns: readonly StreamTurn[]): readonly TimelineEntry[] {
    const next = timelineEntries(turns);
    if (!sameEntries(this.entries, next)) this.entries = next;
    return this.entries;
  }
}

/** At most `limit` marks, sharing the turns out evenly when there are more. */
export function timelineMarks(entries: readonly TimelineEntry[], limit: number): TimelineMark[] {
  const count = Math.min(entries.length, Math.max(0, Math.floor(limit)));
  const marks: TimelineMark[] = [];
  for (let index = 0; index < count; index += 1) {
    const first = entries[Math.floor((index * entries.length) / count)];
    const last = entries[Math.floor(((index + 1) * entries.length) / count) - 1];
    if (first && last) marks.push({ first, last });
  }
  return marks;
}

/** The turn being read: the one at the top, or the last with the end in view. */
export function currentEntry(
  entries: readonly TimelineEntry[],
  place: TimelinePlace,
): TimelineEntry | null {
  const last = entries.at(-1) ?? null;
  if (place.atEnd) return last;
  // A message's own row belongs to the turn right after it.
  return entries.find((entry) => entry.row >= place.row) ?? last;
}

/**
 * Where a step goes, or null when there is nowhere further. Back from partway
 * through a turn is that turn's start, then the turn before.
 */
export function stepFrom(
  entries: readonly TimelineEntry[],
  place: TimelinePlace,
  direction: -1 | 1,
): TimelineEntry | null {
  if (direction === 1) {
    return place.atEnd ? null : (entries.find((entry) => entry.row > place.row) ?? null);
  }
  for (let index = entries.length - 1; index >= 0; index -= 1) {
    const entry = entries[index];
    if (!entry) continue;
    if (entry.row < place.row || (entry.row === place.row && place.inside)) return entry;
  }
  return null;
}
