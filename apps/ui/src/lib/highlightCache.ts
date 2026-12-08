/**
 * Highlighted code kept across renders (ADR-114).
 *
 * Shiki is asynchronous, so a code block that mounts again (a row scrolled
 * back into the virtualized stream, a thread opened again) would show plain
 * text for a moment and then swap. With the result kept here a remount paints
 * highlighted at once. Least recently used entries go first, bounded by count
 * and by the characters held.
 */
const MAX_ENTRIES = 400;
const MAX_CHARS = 8 * 1024 * 1024;

const entries = new Map<string, string>();
let chars = 0;

function keyOf(code: string, language: string, theme: string): string {
  return `${theme}\u0000${language}\u0000${code}`;
}

export function cachedHighlight(code: string, language: string, theme: string): string | null {
  const key = keyOf(code, language, theme);
  const html = entries.get(key);
  if (html === undefined) return null;
  // Most recently used last.
  entries.delete(key);
  entries.set(key, html);
  return html;
}

export function rememberHighlight(
  code: string,
  language: string,
  theme: string,
  html: string,
): void {
  const key = keyOf(code, language, theme);
  const previous = entries.get(key);
  if (previous !== undefined) {
    chars -= key.length + previous.length;
    entries.delete(key);
  }
  const size = key.length + html.length;
  // One block larger than the whole budget is not kept.
  if (size > MAX_CHARS) return;
  entries.set(key, html);
  chars += size;
  for (const [oldest, value] of entries) {
    if (entries.size <= MAX_ENTRIES && chars <= MAX_CHARS) break;
    entries.delete(oldest);
    chars -= oldest.length + value.length;
  }
}

/** For tests. */
export function clearHighlightCache(): void {
  entries.clear();
  chars = 0;
}

export function highlightCacheSize(): { entries: number; chars: number } {
  return { entries: entries.size, chars };
}
