/**
 * Puts a transcript into a draft at the cursor (or over the selection), with
 * a space on either side where the words would otherwise run together.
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
  const lead = before.length > 0 && !/\s$/.test(before) ? " " : "";
  const trail = after.length > 0 && !/^\s/.test(after) ? " " : "";
  const inserted = `${lead}${words}${trail}`;
  return {
    value: `${before}${inserted}${after}`,
    caret: before.length + lead.length + words.length,
  };
}

function clamp(position: number, length: number): number {
  return Math.min(Math.max(0, position), length);
}
