/**
 * A reply's Markdown as text to read aloud (ADR-276): the words a person
 * would say. Code blocks, math and images are left out, a link is its text,
 * and marks (`#`, `*`, `|`) are not spoken.
 */

/** Longest piece spoken at once; Chrome stops a long one part-way. */
export const MAX_SPOKEN_CHARS = 220;

export function speakableText(markdown: string): string {
  return (
    markdown
      .replace(/\r\n?/g, "\n")
      // Code blocks, also one still open at the end; then display math.
      .replace(/^[ \t]*(`{3,}|~{3,})[^\n]*\n[\s\S]*?(?:^[ \t]*\1[`~]*[ \t]*$|(?![\s\S]))/gm, "\n")
      .replace(/\$\$[\s\S]*?\$\$/g, " ")
      .replace(/<!--[\s\S]*?-->/g, " ")
      .replace(/!\[[^\]]*\]\([^)]*\)/g, " ")
      .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
      .replace(/\[([^\]]+)\]\[[^\]]*\]/g, "$1")
      .replace(/^[ \t]*\[[^\]]+\]:[^\n]*$/gm, "")
      // A bare address is its site.
      .replace(/<?https?:\/\/(?:www\.)?([^\s/<>)]+)[^\s<>)]*>?/g, "$1")
      .replace(/<\/?[a-z][^<>\n]*>/gi, " ")
      // Table rules, rulers, then the marks that start a line.
      .replace(/^[ \t]*\|?[ \t]*:?-{2,}[-:| \t]*$/gm, "")
      .replace(/^[ \t]*(?:[-*_][ \t]*){3,}$/gm, "")
      .replace(/^[ \t]*(?:>[ \t]*)*(?:#{1,6}[ \t]+|[-*+][ \t]+(?:\[[ xX]\][ \t]+)?)?/gm, "")
      .replace(/^\|?(.*\|.*?)\|?[ \t]*$/gm, (_row, cells: string) =>
        cells
          .split("|")
          .map((cell) => cell.trim())
          .filter(Boolean)
          // i18n-ignore-next-line: a pause between spoken cells, never shown
          .join(", "),
      )
      .replace(/`+([^`]*)`+/g, "$1")
      .replace(/(\*{1,3}|~~)(?=\S)(.*?\S)\1/g, "$2")
      .replace(/(?<![\p{L}\p{N}])(_{1,3})(?=\S)(.*?\S)\1(?![\p{L}\p{N}])/gu, "$2")
      .replace(/[ \t]+/g, " ")
      .replace(/ *\n */g, "\n")
      .replace(/\n{2,}/g, "\n")
      .trim()
  );
}

/** The next place to cut `text` within `limit`: a space, else the limit. */
function cutAt(text: string, limit: number): number {
  const space = text.lastIndexOf(" ", limit);
  if (space > limit / 2) return space;
  // Never between the halves of one character.
  const code = text.charCodeAt(limit - 1);
  return code >= 0xd800 && code <= 0xdbff ? limit - 1 : limit;
}

/** `text` in pieces to speak one after another, cut between sentences. */
export function spokenPieces(text: string, limit = MAX_SPOKEN_CHARS): string[] {
  const pieces: string[] = [];
  for (const line of text.split("\n")) {
    let piece = "";
    // A sentence ends at a full stop before a space, or at one that takes none.
    for (const sentence of line.split(/(?<=[.!?…]["'”’)]*)\s+|(?<=[。！？])/u)) {
      let rest = sentence.trim();
      if (!rest) continue;
      if (piece && piece.length + 1 + rest.length > limit) {
        pieces.push(piece);
        piece = "";
      }
      while (rest.length > limit) {
        const at = cutAt(rest, limit);
        pieces.push(rest.slice(0, at).trim());
        rest = rest.slice(at).trim();
      }
      piece = piece ? `${piece} ${rest}` : rest;
    }
    if (piece) pieces.push(piece);
  }
  return pieces;
}

/** The language `text` is likely in: by its script, else the app's own. */
export function spokenLanguage(text: string, locale: string): string {
  if (/[\p{Script=Hiragana}\p{Script=Katakana}]/u.test(text)) return "ja";
  if (/\p{Script=Hangul}/u.test(text)) return "ko";
  if (/\p{Script=Han}/u.test(text)) return "zh-CN";
  return /^(ja|zh)/.test(locale) ? "en" : locale;
}
