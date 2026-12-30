/**
 * What a person wrote for a computer and did not send, besides its replies, its
 * drafts and the work in its files: for offering it once that computer is out of
 * reach (`HiddenComputers.tsx`, ADR-321). Every kind of kept words that belongs
 * to a computer is listed here or there.
 */
import { formHostAt, type IsAsked, type KeptSlot, parseKeptKey, storedHost } from "./keptHost";
import { dropStash, onStashes, stashesOf } from "./promptStash";
import { approvalDrafts, type FormDraft, formDrafts, isSaidBy, queuedEdits } from "./sideDrafts";

export type UnsentWords = {
  id: string;
  kind: "answer" | "queued" | "stash" | "side" | "form";
  text: string;
  discard: () => void;
};

/** The forms a side chat's words are in (`formDrafts`); the others are about its git work. */
const SIDE_FORMS = new Set(["side-question", "side-reply"]);

const joined = (texts: readonly string[]): string =>
  texts.filter((text) => text.trim() !== "").join("\n\n");

/** A branch to merge into and where an issue goes are picked, not written; a sent issue is only marked. */
const NOT_WORDS = new Set(["base", "asked", "to", "toName"]);
const wordsIn = (form: FormDraft): string =>
  joined(Object.entries(form).flatMap(([field, text]) => (NOT_WORDS.has(field) ? [] : [text])));

/** The key of an entry as it is stored, with its host at `at`. */
const stored = (parts: readonly string[], at: number): string[] =>
  parts.map((part, index) => (index === at ? storedHost(part) : part));

/** What an entry is about, with its host at `at` and its thread next. */
const about = (parts: readonly string[], at: number): KeptSlot => ({
  scope: "thread",
  host: parts[at] ?? "",
  target: parts[at + 1] ?? "",
});

/** Everything of it that `isAsked` says yes to. */
export function unsentWordsOf(isAsked: IsAsked): UnsentWords[] {
  const answers = approvalDrafts
    .all()
    .filter(({ parts, updatedAt }) => isAsked(about(parts, 0), updatedAt))
    .map(({ parts, value }): UnsentWords => {
      const { answers, feedback, left } = value;
      return {
        id: `answer ${parts.join(" ")}`,
        kind: "answer",
        // An approved plan took its words along.
        text: left ? "" : joined([...answers.map(({ text }) => text), feedback]),
        discard: () => approvalDrafts.write(stored(parts, 0), null),
      };
    });
  const edits = queuedEdits
    .all()
    .filter(({ parts, updatedAt }) => isAsked(about(parts, 0), updatedAt))
    .map(
      ({ parts, value }): UnsentWords => ({
        id: `queued ${parts.join(" ")}`,
        kind: "queued",
        text: isSaidBy(value, undefined) ? "" : value.text,
        discard: () => queuedEdits.write(stored(parts, 0), null),
      }),
    );
  const forms = formDrafts
    .all()
    .filter(({ parts, updatedAt }) => {
      const at = formHostAt(parts);
      return at !== null && isAsked(about(parts, at), updatedAt);
    })
    .map(
      ({ parts, value }): UnsentWords => ({
        id: `form ${parts.join(" ")}`,
        kind: SIDE_FORMS.has(parts[0] ?? "") ? "side" : "form",
        text: wordsIn(value),
        discard: () => formDrafts.write(stored(parts, formHostAt(parts) ?? -1), null),
      }),
    );
  const stashed = stashesOf(isAsked).map(
    ({ key, stash }, index): UnsentWords => ({
      id: `stash ${key} ${stash.at} ${index}`,
      kind: "stash",
      text: stash.text,
      discard: () => dropStash(key, stash),
    }),
  );
  return [...answers, ...edits, ...forms, ...stashed].filter(({ text }) => text.trim() !== "");
}

/** Told the host of what changed, in this window or another. A form about no thread has none. */
export function onUnsentWords(listener: (host: string) => void): () => void {
  const first = ([host = ""]: readonly string[]) => listener(host);
  const stops = [
    approvalDrafts.subscribe(first),
    queuedEdits.subscribe(first),
    formDrafts.subscribe((parts) => {
      const at = formHostAt(parts);
      if (at !== null) listener(parts[at] ?? "");
    }),
    onStashes((key) => listener(parseKeptKey(key)?.host ?? "")),
  ];
  return () => {
    for (const stop of stops) stop();
  };
}
