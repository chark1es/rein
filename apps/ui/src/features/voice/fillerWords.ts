import { useSyncExternalStore } from "react";

import { storedSetting } from "@/lib/storedSetting";

/**
 * Drops filler sounds ("um", "uh", "えーと") from a transcript (ADR-276),
 * whichever engine heard it. No model is involved.
 *
 * Only sounds go, never words that may mean something ("like", "well"). A
 * filler in one language is a word in another ("um" is "at" in German and
 * "one" in Portuguese), so each language has its own list and only sounds
 * that are no word anywhere go when the language is unknown.
 */

/** Sounds that are no word in any language dictation is likely to hear. */
const ANYWHERE = ["[Uu]+h+m+", "[Uu]m{2,}", "[Uu]h{2,}", "[Ee]r+m+", "[ÄäÖö]+h+m*", "[Ee]uh+"];
/** The same for writing without spaces, where a sound has no edges to check. */
const ANYWHERE_UNSPACED = ["え[ーっ]+と[ー〜]*(?!思)"];

const SPACED: Record<string, readonly string[]> = {
  // Lower case or capitalised only: "UM" and "UH" are names.
  en: ["[Uu]m+", "[Uu]h+", "[Hh]m{2,}"],
  de: ["[ÄäÖö]h*m+", "[Hh]m{2,}"],
  es: ["[Ee]h*m+", "[Ee]{2,}h*"],
  fr: ["[Hh]eu+", "[Hh]m{2,}"],
};
const UNSPACED: Record<string, readonly string[]> = {
  ja: ["(?<!\\p{L})あの[ー〜]+", "(?<!\\p{L})え[ー〜]+(?=[、，…\\s]|$)"],
  zh: ["呃+(?!逆)"],
};

/** Marks where the next word starts a sentence the filler used to start. */
const CAPITAL = "\uE000";
const EDGE = "[\\p{L}\\p{N}_'’-]";
const PAUSE = "(?:[,，、…]|\\.{3})";

const patterns = new Map<string, RegExp>();

function patternFor(language: string): RegExp {
  let pattern = patterns.get(language);
  if (pattern) return pattern;
  const spaced = [...ANYWHERE, ...(SPACED[language] ?? [])].join("|");
  const unspaced = [...ANYWHERE_UNSPACED, ...(UNSPACED[language] ?? [])].join("|");
  const one = `(?:(?<!${EDGE})(?:${spaced})(?!${EDGE})|${unspaced})`;
  pattern = new RegExp(
    `([,，、]?)[ \\t]*(${one}(?:(?:\\s|${PAUSE})*${one})*)(?:[ \\t]*(${PAUSE}+|[.!?。！？]+(?=\\s|$)))?`,
    "gu",
  );
  patterns.set(language, pattern);
  return pattern;
}

/**
 * `text` without filler sounds. `language` is the spoken language's tag, or
 * `null` when nobody said which it is.
 */
export function removeFillers(text: string, language: string | null): string {
  const primary = language?.toLowerCase().split(/[-_]/)[0] ?? "";
  const without = text.replace(
    patternFor(primary),
    (_match, comma: string, fillers: string, after = "", offset: number, whole: string) => {
      const before = whole.slice(0, offset);
      const starts = !comma && (!before.trim() || /[.!?。！？\n]["'”’）)]*\s*$/.test(before));
      if (starts) return /^\p{Lu}/u.test(fillers) ? CAPITAL : "";
      // The sentence still ends where it ended; a pause keeps one comma.
      return /[!?。！？]|^\.(?!\.\.)/.test(after) ? after : comma;
    },
  );
  return without
    .replace(/\uE000(\s*)(\p{Ll}+)(?!\p{L})/gu, (_match, space: string, word: string) => {
      const [first = "", ...rest] = word;
      return `${space}${first.toUpperCase()}${rest.join("")}`;
    })
    .replaceAll(CAPITAL, "")
    .trim();
}

const KEY = "rein.voice.fillers";
const listeners = new Set<() => void>();

const setting = storedSetting<boolean>({
  key: KEY,
  read: () => {
    try {
      return window.localStorage.getItem(KEY) !== "keep";
    } catch {
      return true;
    }
  },
  write: (remove) => window.localStorage.setItem(KEY, remove ? "remove" : "keep"),
  onChange: () => {
    for (const listener of listeners) listener();
  },
});

/** Whether this device drops filler sounds; on unless the person turned it off. */
export function fillersRemoved(): boolean {
  return setting.get();
}

export function setFillersRemoved(remove: boolean): void {
  setting.update(() => remove);
}

export function useFillersRemoved(): boolean {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    fillersRemoved,
    fillersRemoved,
  );
}
