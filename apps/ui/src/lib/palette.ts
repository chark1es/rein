/** Text with no accent to drop and nothing to compose, as most of a thread's is. */
const PLAIN = /^\p{ASCII}*$/u;

/**
 * Lowercase, with accents dropped from Latin letters, so "configuracion"
 * finds "Configuración". Other scripts keep their marks: Japanese voiced
 * kana (が) must not match their plain form (か). A phone types ’ where code
 * and older text have ', so the two are one.
 */
export function fold(text: string): string {
  if (PLAIN.test(text)) return text.toLowerCase();
  return text
    .toLowerCase()
    .normalize("NFD")
    .replace(/(?<=\p{Script=Latin})\p{M}+/gu, "")
    .replace(/[\u2018\u2019]/g, "'")
    .replace(/ς/g, "σ")
    .normalize("NFC");
}

/**
 * Ranks palette items against what was typed; the query is read once for them
 * all. The palette hides items that score 0 and sorts the rest by score, so a
 * prefix or a word start outranks letters that merely appear in order ("deny"
 * must not lead with "Audit dependency").
 */
export function paletteScorer(search: string): (value: string, keywords?: string[]) => number {
  const needle = fold(search.trim());
  if (!needle) return () => 1;
  const phrase = needle.split(/\s+/).filter(Boolean);
  // By code point, so an astral character (a CJK Extension B ideograph or an
  // emoji) counts once.
  const letters = [...needle];
  return (value, keywords) => {
    const haystack = fold([value, ...(keywords ?? [])].join(" "));
    if (haystack.startsWith(needle)) return 1;
    // Words in any script: "Mostrar «En curso»" and "显示“进行中”" split on their
    // spaces and punctuation, not only on ASCII.
    const words = haystack.split(/[^\p{L}\p{N}]+/u).filter(Boolean);
    if (words.some((word) => word.startsWith(needle))) return 0.8;
    if (phrase.length > 1 && phrase.every((part) => words.some((word) => word.startsWith(part)))) {
      return 0.7;
    }
    if (haystack.includes(needle)) return 0.5;
    // Letters in order are a last resort, and only for a few characters in
    // one word, so a short query cannot match a long, unrelated title.
    if (letters.length >= 3 && words.some((word) => isSubsequence(letters, word))) return 0.1;
    return 0;
  };
}

function isSubsequence(letters: readonly string[], word: string): boolean {
  let index = 0;
  for (const char of word) {
    if (char === letters[index]) index += 1;
    if (index === letters.length) return true;
  }
  return false;
}
