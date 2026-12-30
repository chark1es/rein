/**
 * What a person wrote for a computer and did not send, besides its replies, its
 * drafts and the work in its files: for offering it once that computer is out of
 * reach (`HiddenComputers.tsx`, ADR-321). Every kind of kept words that belongs
 * to a computer is listed here or there.
 */
import { formHostAt, storedHost } from "./keptHost";
import { dropStash, onStashes, stashesOf } from "./promptStash";
import { approvalDrafts, type FormDraft, formDrafts, queuedEdits } from "./sideDrafts";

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

/** A branch to merge into is picked, not written. */
const wordsIn = (form: FormDraft): string =>
  joined(Object.entries(form).flatMap(([field, text]) => (field === "base" ? [] : [text])));

/** The key of an entry as it is stored, with its host at `at`. */
const stored = (parts: readonly string[], at: number): string[] =>
  parts.map((part, index) => (index === at ? storedHost(part) : part));

/** Everything of it kept under the hosts `isAsked` says yes to. */
export function unsentWordsOf(isAsked: (host: string) => boolean): UnsentWords[] {
  const answers = approvalDrafts
    .all()
    .filter(({ parts: [host = ""] }) => isAsked(host))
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
    .filter(({ parts: [host = ""] }) => isAsked(host))
    .map(
      ({ parts, value }): UnsentWords => ({
        id: `queued ${parts.join(" ")}`,
        kind: "queued",
        text: value.text === value.originalText ? "" : value.text,
        discard: () => queuedEdits.write(stored(parts, 0), null),
      }),
    );
  const forms = formDrafts
    .all()
    .filter(({ parts }) => {
      const at = formHostAt(parts);
      return at !== null && isAsked(parts[at] ?? "");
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

/** Told when any of it changes, in this window or another. */
export function onUnsentWords(listener: () => void): () => void {
  const stops = [
    approvalDrafts.subscribe(listener),
    queuedEdits.subscribe(listener),
    formDrafts.subscribe(listener),
    onStashes(listener),
  ];
  return () => {
    for (const stop of stops) stop();
  };
}
