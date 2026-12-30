/**
 * The first `max` UTF-16 units of `text` or fewer, cut between characters as
 * people see them: an emoji, a flag or an accented letter is several units, and
 * half of one draws as a broken box.
 */
export function cutText(text: string, max: number): string {
  if (text.length <= max) return text;
  let end = 0;
  for (const part of characters(text)) {
    if (end + part.length > max) break;
    end += part.length;
  }
  return text.slice(0, end);
}

function* characters(text: string): Iterable<string> {
  if (typeof Intl !== "undefined" && "Segmenter" in Intl) {
    for (const { segment } of new Intl.Segmenter().segment(text)) yield segment;
    return;
  }
  // An older webview: whole code points at least, so no surrogate is halved.
  yield* text;
}
