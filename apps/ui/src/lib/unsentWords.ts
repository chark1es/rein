/**
 * What a person wrote for a computer and did not send, besides its replies, its
 * drafts and the work in its files: for offering it once that computer is out of
 * reach (`HiddenComputers.tsx`, ADR-321). Every kind of kept words that belongs
 * to a computer is listed here or there.
 */
import { dropStash, onStashes, stashesOf } from "./promptStash";
import { approvalDrafts, type FormDraft, formDrafts, queuedEdits } from "./sideDrafts";

export type UnsentWords = {
  id: string;
  kind: "answer" | "queued" | "stash" | "side" | "form";
  text: string;
  discard: () => void;
};

/** The forms about a thread, and where in their key its host stands (`formDrafts`). */
const FORMS: readonly [form: string, kind: "side" | "form", hostAt: number][] = [
  ["side-question", "side", 0],
  ["side-reply", "side", 0],
  ["pull-request", "form", 0],
  ["open-pr", "form", 1],
  ["link-pr", "form", 0],
  ["new-branch", "form", 0],
];

const joined = (texts: readonly string[]): string =>
  texts.filter((text) => text.trim() !== "").join("\n\n");

/** A branch to merge into is picked, not written. */
const wordsIn = (form: FormDraft): string =>
  joined(Object.entries(form).flatMap(([field, text]) => (field === "base" ? [] : [text])));

/** Everything of it kept for the computer whose daemon goes by `host`. */
export function unsentWordsOf(host: string): UnsentWords[] {
  const answers = approvalDrafts.list([host]).map(({ rest, value }): UnsentWords => {
    const { answers, feedback, left } = value;
    return {
      id: `answer ${rest.join(" ")}`,
      kind: "answer",
      // An approved plan took its words along.
      text: left ? "" : joined([...answers.map(({ text }) => text), feedback]),
      discard: () => approvalDrafts.write([host, ...rest], null),
    };
  });
  const edits = queuedEdits.list([host]).map(
    ({ rest, value }): UnsentWords => ({
      id: `queued ${rest.join(" ")}`,
      kind: "queued",
      text: value.text === value.originalText ? "" : value.text,
      discard: () => queuedEdits.write([host, ...rest], null),
    }),
  );
  const forms = FORMS.flatMap(([form, kind, hostAt]) =>
    formDrafts
      .list([form])
      .filter(({ rest }) => rest[hostAt] === host)
      .map(
        ({ rest, value }): UnsentWords => ({
          id: `${form} ${rest.join(" ")}`,
          kind,
          text: wordsIn(value),
          discard: () => formDrafts.write([form, ...rest], null),
        }),
      ),
  );
  const stashed = stashesOf(host).map(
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
