/** Scripts written without spaces between words, and their punctuation. */
const UNSPACED =
  /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}\p{Script=Lao}\p{Script=Khmer}\p{Script=Myanmar}\u3000-\u303f\u30fc\uff00-\uffef]/u;
/** Marks that stand against the word before them, or the one after. */
const CLOSES = /[,.;:!?…)\]}»”%]/u;
const OPENS = /[([{«“¿¡]/u;

/** Whether text ending in `left` and text starting with `right` need a space between them. */
function needSpace(left: string | undefined, right: string | undefined): boolean {
  if (!left || !right || /\s/.test(left) || /\s/.test(right)) return false;
  if (UNSPACED.test(left) || UNSPACED.test(right)) return false;
  return !CLOSES.test(right) && !OPENS.test(left);
}

/**
 * Puts a transcript into a draft at the cursor (or over the selection), with
 * a space on either side where the words would otherwise run together: not in
 * Japanese or Chinese, nor before a comma that is already there.
 * Returns the new text and where the cursor goes: just after the transcript.
 */
export function insertTranscript(
  value: string,
  selectionStart: number | null | undefined,
  selectionEnd: number | null | undefined,
  transcript: string,
): { value: string; caret: number } {
  const words = transcript.trim();
  const start = clamp(selectionStart ?? value.length, value.length);
  const end = Math.max(start, clamp(selectionEnd ?? start, value.length));
  if (!words) return { value, caret: end };
  const before = value.slice(0, start);
  const after = value.slice(end);
  const spoken = [...words];
  // By code point: an ideograph may take two units.
  const lead = needSpace([...before.slice(-2)].at(-1), spoken[0]) ? " " : "";
  const trail = needSpace(spoken.at(-1), [...after.slice(0, 2)][0]) ? " " : "";
  const inserted = `${lead}${words}${trail}`;
  return {
    value: `${before}${inserted}${after}`,
    caret: before.length + lead.length + words.length,
  };
}

function clamp(position: number, length: number): number {
  return Math.min(Math.max(0, position), length);
}
