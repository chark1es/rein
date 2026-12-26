import type { PreferredSpelling } from "@/gen";

/**
 * A project's preferred spellings, applied to a transcript (ADR-276).
 *
 * Every whole-word match of a word, or of a way it is heard, is written the
 * preferred way, whatever its capitals and whether its parts are joined,
 * hyphenated or apart: "type script" and "Type-Script" become "TypeScript".
 */

const UNSPACED = "[\\p{Script=Han}\\p{Script=Hiragana}\\p{Script=Katakana}]";
/** A letter or digit of a script that puts spaces between words. */
const WORD_CHAR = `(?!${UNSPACED})[\\p{L}\\p{N}_]`;
const wordChar = new RegExp(`^${WORD_CHAR}`, "u");

/** `TypeScript` as it is spoken: `Type Script`. */
function spoken(word: string): string {
  return word.replace(/([\p{Ll}\p{N}])(\p{Lu})/gu, "$1 $2");
}

function normal(value: string): string {
  return value
    .toLowerCase()
    .split(/[\s-]+/)
    .filter(Boolean)
    .join(" ");
}

function patternOf(value: string): string {
  const parts = value.split(" ").map((part) => part.replace(/[\\^$.*+?()[\]{}|/]/g, "\\$&"));
  // Not inside a longer word, a path or an address.
  const before = wordChar.test(value) ? `(?<!${WORD_CHAR})(?<![/@\\\\])(?<!\\w\\.)` : "";
  const last = [...value].at(-1) ?? "";
  const after = wordChar.test(last) ? `(?!${WORD_CHAR})(?![/@\\\\])(?!\\.\\w)` : "";
  return `${before}${parts.join("[\\s-]+")}${after}`;
}

export function applySpellings(text: string, spellings: readonly PreferredSpelling[]): string {
  const written = new Map<string, string>();
  for (const { word, heard } of spellings) {
    for (const value of [word, spoken(word), ...heard]) {
      const key = normal(value);
      // The first spelling that claims a sound keeps it.
      if (key && !written.has(key)) written.set(key, word);
    }
  }
  if (written.size === 0) return text;
  // Longest first, in one pass, so a replacement is never replaced again.
  const pattern = [...written.keys()]
    .sort((a, b) => b.length - a.length)
    .map(patternOf)
    .join("|");
  return text.replace(new RegExp(pattern, "giu"), (match) => written.get(normal(match)) ?? match);
}

/** The editor's lines, `Word = heard as, heard as`, as spellings. */
export function parseSpellings(lines: string): PreferredSpelling[] {
  const spellings: PreferredSpelling[] = [];
  for (const line of lines.split("\n")) {
    const at = line.indexOf("=");
    const word = (at < 0 ? line : line.slice(0, at)).trim();
    if (!word) continue;
    const heard = at < 0 ? [] : line.slice(at + 1).split(/[,，、]/);
    spellings.push({ word, heard: heard.map((value) => value.trim()).filter(Boolean) });
  }
  return spellings;
}

/** Spellings as the editor's lines. */
export function formatSpellings(spellings: readonly PreferredSpelling[]): string {
  return (
    spellings
      // i18n-ignore-next-line: the editable field's own syntax, read back by parseSpellings
      .map(({ word, heard }) => (heard.length > 0 ? `${word} = ${heard.join(", ")}` : word))
      .join("\n")
  );
}
