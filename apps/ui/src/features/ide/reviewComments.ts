import { useCallback, useLayoutEffect, useSyncExternalStore } from "react";

import type { ThreadId } from "@/gen";
import type { DraftRevision } from "@/lib/drafts";
import {
  type Claimed,
  createKeptWork,
  type Elsewhere,
  onWorkForgotten,
  onWorkOwner,
  takesOver,
  type WorkOwner,
} from "@/lib/store/cache/keptWork";
import { mayHoldSecret } from "@/lib/store/cache/secretWork";
import type { MachineKey } from "@/lib/store/machines";
import { textPrint } from "@/lib/textPrint";
import { leaveGuard } from "./leaveGuard";
import { DIFF_SOURCES, type DiffSource, sourceDescription } from "./sources";

/**
 * Review comments live with a thread, not with the file or scope that was open
 * when they were written, so moving between files, commits and diff modes never
 * loses one. They are kept on this device until they are sent or deleted, and
 * so is what is being typed (ADR-309): a reload or a restart brings them back.
 * Sending only appends text to the thread's composer draft; nothing leaves the
 * client until the person presses Send.
 */
export type ReviewSide = "old" | "new";

export type QuotedLine = {
  /** The line number on the selected side, when that line exists there. */
  number: number | null;
  /** `+` for an added line, `-` for a removed one, a space for context. */
  sign: "+" | "-" | " ";
  text: string;
};

export type ReviewComment = {
  id: string;
  /** The id it was first shown by, when it goes on under another one ({@link goneElsewhere}). */
  shownAs?: string;
  /**
   * The computer the thread is on, as {@link useKeptReviewComments} names it:
   * a thread's id is only unique on its own computer. Null where there is one.
   */
  computer?: string | null;
  threadId: ThreadId;
  path: string;
  side: ReviewSide;
  startLine: number;
  endLine: number;
  lines: QuotedLine[];
  text: string;
  /**
   * The exact diff this was written on (`diffScopeKey` of its `against`):
   * `head`, `turn:<thread>:<turn>`, `base:<resolved base>` or `commit:<sha>`.
   *
   * Inline placement and the "other source" list match on this, so two turns
   * whose labels collide still keep their comments apart, and a branch
   * comparison keeps one key whichever way its base was chosen.
   */
  scope: string;
  /** The diff source the comment was written in. */
  source: DiffSource;
  /**
   * The daemon's label for that diff ("vs main", "Commit 1a2b3c4"), or null.
   * With `source` it names the diff for people: `describeSource` on screen,
   * `sourceDescription` in the draft block.
   */
  sourceLabel: string | null;
  /** Its file may hold a secret, so nothing of the comment is written to this device. */
  secret?: boolean;
  createdAt: number;
};

/** The lines a comment is about: where they were, and what they said. */
export type ReviewQuote = Pick<ReviewComment, "side" | "startLine" | "endLine" | "lines">;

export type ReviewCommentInput = Omit<ReviewComment, "id" | "createdAt">;

export type SelectableLine = {
  kind: "context" | "added" | "removed";
  text: string;
  oldLine: number | null;
  newLine: number | null;
};

/**
 * A comment being written. It holds the lines it quotes, not their place in
 * the pane, so a diff that is read again underneath moves it with its lines.
 */
export type ReviewDraft = { quote: ReviewQuote; text: string; secret?: boolean };

/** The diff a comment is written on: its thread, file and scope (`ReviewComment.scope`). */
export type ReviewPlace = {
  computer?: string | null;
  threadId: ThreadId | null;
  path: string | null;
  scope: string;
};

const EMPTY: ReviewComment[] = [];
/** A thread on its computer: what every comment is filed under. */
const threadKey = (computer: string | null | undefined, threadId: string): string =>
  JSON.stringify([computer ?? null, threadId]);
const parseThread = (key: string) => JSON.parse(key) as [computer: string | null, threadId: string];
/** By {@link threadKey}. */
const byThread = new Map<string, ReviewComment[]>();
/**
 * What is typed and not saved yet: a new comment by its diff, and a saved
 * comment's edit by its id. Kept for the same time as the comments, so another
 * file, scope or tab, or leaving the IDE, loses neither.
 */
const drafts = new Map<string, ReviewDraft>();
const NO_EDITS: Readonly<Record<string, string>> = {};
let edits = NO_EDITS;
const listeners = new Set<() => void>();
/** Comments with words that were added or saved in this window and are not stored yet, by id. */
const savedHere = new Set<string>();
/** Open edits with words that were typed in this window and are not stored yet, by comment. */
const editedHere = new Set<string>();
/** What each comment said when its edit was opened, or last followed it. */
const editedFrom = new Map<string, string>();
/** New comments with words of this window that are not stored yet, by their place. */
const typedHere = new Set<string>();
/** Comments that go on under another id, by the one they had. */
const became = new Map<string, string>();
/** Comments keep the order they were written in, also two in one millisecond. */
let lastCreatedAt = 0;

function emit(): void {
  for (const listener of [...listeners]) listener();
  askBeforeLeaving(holdsWork());
}

// ---------------------------------------------------------------------------
// Kept on this device
// ---------------------------------------------------------------------------

/** Characters of kept comments with the lines they quote, over all computers. */
const MAX_KEPT_REVIEW_CHARS = 2_000_000;

/** What is kept, by thread: comments and their edits by id, new ones by place. */
type KeptReview =
  | { kind: "comment"; comment: ReviewComment }
  | { kind: "draft"; draft: ReviewDraft }
  | { kind: "edit"; text: string; path: string };

const isText = (value: unknown): value is string => typeof value === "string";

function isQuote(value: unknown): value is ReviewQuote {
  const quote = value as Partial<ReviewQuote> | null | undefined;
  return (
    (quote?.side === "old" || quote?.side === "new") &&
    Number.isInteger(quote.startLine) &&
    Number.isInteger(quote.endLine) &&
    Array.isArray(quote.lines) &&
    quote.lines.every(
      (line) =>
        (line?.number === null || Number.isInteger(line?.number)) &&
        ["+", "-", " "].includes(line.sign) &&
        isText(line.text),
    )
  );
}

function isComment(value: unknown): value is ReviewComment {
  const comment = value as Partial<ReviewComment> | null | undefined;
  return (
    !!comment &&
    isQuote(value) &&
    [comment.id, comment.threadId, comment.path, comment.text, comment.scope].every(isText) &&
    DIFF_SOURCES.includes(comment.source as DiffSource) &&
    (comment.sourceLabel === null || isText(comment.sourceLabel)) &&
    typeof comment.createdAt === "number"
  );
}

/** A quote without its text, which came from the computer. */
const bare = <T extends ReviewQuote>(quote: T): T => ({
  ...quote,
  lines: quote.lines.map((line) => ({ ...line, text: "" })),
});

const textsOf = (quote: ReviewQuote): string[] => quote.lines.map((line) => line.text);

function withTexts(quote: unknown, origin: unknown): unknown {
  if (!Array.isArray(origin) || !isQuote(quote)) return quote;
  return { ...quote, lines: quote.lines.map((line, at) => ({ ...line, text: origin[at] ?? "" })) };
}

const kept = createKeptWork<KeptReview>("ide-review", {
  maxChars: MAX_KEPT_REVIEW_CHARS,
  sizeOf: (value) => JSON.stringify(value).length,
  onElsewhere: changedElsewhere,
  onDiscard: (hostKey, parts) => void changedElsewhere(hostKey, parts, null, { isDiscarded: true }),
  // Without its comment an edit could not come back.
  partOf: ([threadId = "", part, id = ""]) => (part === "edit" ? [threadId, "comment", id] : null),
  // A comment can wait for a new place in its file alone, which is found again.
  hasOwnWords: ([, , id = ""]) => savedHere.has(id),
  // Saved in two windows, it is still one comment, with the words of both.
  onConflict(hostKey, [threadId = "", kind, id = ""], theirs) {
    const thread = threadKey(hostKey, threadId);
    const comments = byThread.get(thread) ?? [];
    const mine = comments.find((comment) => comment.id === id);
    if (kind !== "comment" || theirs.kind !== "comment" || !mine || !savedHere.has(id)) {
      return false;
    }
    const joined = { ...mine, text: bothWords(theirs.comment.text, mine.text) };
    byThread.set(
      thread,
      comments.map((comment) => (comment.id === id ? joined : comment)),
    );
    keepComment(joined);
    emit();
    return true;
  },
  // Words that are stored are not only this window's any more: whoever ends the comment
  // has seen them, or leaves it as it is.
  onStored(hostKey, [threadId = "", , id = "", scope = ""], value) {
    if (value.kind === "draft") {
      const place = { computer: hostKey, threadId: threadId as ThreadId, path: id || null, scope };
      if (drafts.get(placeKey(place)) === value.draft) typedHere.delete(placeKey(place));
    }
    if (value.kind === "edit" && edits[id] === value.text) editedHere.delete(id);
    if (value.kind === "comment") {
      const [now] = commentsNow([{ id }]);
      if (now?.text === value.comment.text) savedHere.delete(id);
    }
  },
  onReleased(hostKey, [threadId = ""]) {
    const owner = owners.get(threadKey(hostKey, threadId));
    if (owner) void readBack(owner, threadId as ThreadId);
  },
  split(value, [, , at = ""]) {
    if (value.kind === "comment") {
      const { text, path } = value.comment;
      const more = { kind: value.kind, comment: { ...bare(value.comment), text: "" } };
      return { about: path, text, more, origin: textsOf(value.comment) };
    }
    if (value.kind === "edit") {
      const { kind, path, text } = value;
      return { about: path, text, more: { kind, path }, origin: null };
    }
    const { quote, text } = value.draft;
    const more = { kind: value.kind, quote: bare(quote) };
    return { about: at, text, more, origin: textsOf(quote) };
  },
  join({ text, more, origin }) {
    const entry = more as Partial<Record<string, unknown>> | null;
    if (entry?.kind === "edit" && isText(entry.path)) {
      return { kind: "edit", text, path: entry.path };
    }
    if (entry?.kind === "comment") {
      const comment = withTexts({ ...(entry.comment as object), text }, origin);
      return isComment(comment) ? { kind: "comment", comment } : null;
    }
    const quote = withTexts(entry?.quote, origin);
    return entry?.kind === "draft" && isQuote(quote)
      ? { kind: "draft", draft: { quote, text } }
      : null;
  },
});

/** Whose each thread is, by {@link threadKey}, once the connection said so. */
const owners = new Map<string, WorkOwner>();
/**
 * Comments that went to the composer, and what a reload has to find of each
 * until the draft that has them is stored.
 */
const leaving = new Map<string, Work[]>();
/** Comments being asked for ({@link claimReviewComments}): a second press sends none twice. */
const claiming = new Set<string>();

/** Keeps one entry of a thread, or stops keeping it (null). */
function keep(thread: string | null, parts: readonly string[], value: KeptReview | null): void {
  const owner = thread === null ? undefined : owners.get(thread);
  if (!owner || thread === null) return;
  const [, threadId] = parseThread(thread);
  if (value) kept.write(owner, [threadId, ...parts], value);
  else kept.remove(owner, [threadId, ...parts]);
}

/**
 * Two versions of one comment, one below the other. Only the very same text is one: "merge
 * it" is in "never merge it" as well.
 */
const bothWords = (theirs: string, mine: string): string =>
  theirs === mine ? mine : `${theirs}\n\n${mine}`;

/** The words and the lines they quote: both can show a secret. */
const says = (text: string, quote: ReviewQuote) =>
  [text, ...quote.lines.map((line) => line.text)].join("\n");

function keepComment(comment: ReviewComment): void {
  const { computer, threadId, id, path, secret, text } = comment;
  const mayKeep = !secret && !mayHoldSecret([path], [says(text, comment)]);
  keep(
    threadKey(computer, threadId),
    ["comment", id],
    mayKeep ? { kind: "comment", comment } : null,
  );
}

/** The thread a comment is filed under. */
const threadOf = (id: string): string | null =>
  [...byThread].find(([, comments]) => comments.some((comment) => comment.id === id))?.[0] ?? null;

type PlaceParts = [string | null, string | null, string | null, string];
const parsePlace = (key: string) => {
  const [computer, threadId, path, scope] = JSON.parse(key) as PlaceParts;
  const thread = threadId === null ? null : threadKey(computer, threadId);
  return { thread, path, scope };
};

/** A new comment's box with nothing typed in it is not work to keep. */
function keepDraft(key: string): void {
  const { thread, path, scope } = parsePlace(key);
  const draft = drafts.get(key);
  const mayKeep =
    draft &&
    draft.text.trim().length > 0 &&
    !draft.secret &&
    !mayHoldSecret([path], [says(draft.text, draft.quote)]);
  keep(thread, ["draft", path ?? "", scope], mayKeep ? { kind: "draft", draft } : null);
}

type Work = { thread: string | null; parts: string[]; again: () => void };

/** Everything of the threads that a reload has to find again. */
function work(): Work[] {
  return [
    ...[...leaving.values()].flat(),
    ...[...byThread].flatMap(([thread, comments]) =>
      comments.flatMap((comment) => {
        const edit = edits[comment.id];
        return [
          { thread, parts: ["comment", comment.id], again: () => keepComment(comment) },
          ...(edit === undefined || edit === comment.text
            ? []
            : [{ thread, parts: ["edit", comment.id], again: () => keepEdit(comment.id) }]),
        ];
      }),
    ),
    ...[...drafts].flatMap(([key, draft]) => {
      const { thread, path, scope } = parsePlace(key);
      if (!draft.text.trim()) return [];
      return [{ thread, parts: ["draft", path ?? "", scope], again: () => keepDraft(key) }];
    }),
  ];
}

function isKept({ thread, parts }: Pick<Work, "thread" | "parts">): boolean {
  const owner = thread === null ? undefined : owners.get(thread);
  if (!owner || thread === null) return false;
  return kept.holds(owner, [parseThread(thread)[1], ...parts]);
}

function keepEdit(id: string): void {
  const text = edits[id];
  const thread = threadOf(id);
  const comment = byThread.get(thread ?? "")?.find((other) => other.id === id);
  // What may not be kept of the comment may not be kept of its edit: its words
  // are about the same lines, and nothing could bring them back without it.
  // Opened and not typed in, it says nothing of its own. Stored, it would stand in the way
  // of another window that hands the comment on.
  const mayKeep =
    text !== undefined &&
    comment !== undefined &&
    text !== comment.text &&
    !comment.secret &&
    !mayHoldSecret([comment.path], [text, says(comment.text, comment)]);
  // An edit renews its comment (`partOf`). One that ran out while the edit was open
  // is not there to be renewed, and is stored again.
  if (mayKeep && !isKept({ thread, parts: ["comment", id] })) keepComment(comment);
  keep(thread, ["edit", id], mayKeep ? { kind: "edit", text, path: comment.path } : null);
}

function holdsWork(): boolean {
  return (
    leaving.size > 0 ||
    [...byThread.values()].some((comments) => comments.length > 0) ||
    [...drafts.values()].some((draft) => draft.text.trim().length > 0)
  );
}

const askBeforeLeaving = leaveGuard(() => {
  const missing = work().filter((entry) => !isKept(entry));
  for (const entry of missing) entry.again();
  void kept.flush();
  return missing.length > 0;
});

/** Files what was written before the computer's hello under the daemon it named. */
function moveThread(from: string, to: string): void {
  if (from === to) return;
  const [computer] = parseThread(to);
  const comments = (byThread.get(from) ?? []).map((comment) => ({ ...comment, computer }));
  byThread.delete(from);
  if (comments.length > 0) byThread.set(to, [...(byThread.get(to) ?? []), ...comments]);
  for (const [key, draft] of [...drafts]) {
    const { thread, path, scope } = parsePlace(key);
    if (thread !== from) continue;
    const moved = JSON.stringify([computer, parseThread(to)[1], path, scope]);
    drafts.delete(key);
    drafts.set(moved, draft);
    if (typedHere.delete(key)) typedHere.add(moved);
  }
}

/**
 * Keeps a thread's comments for `owner` from now on, and brings back the ones
 * kept before. What is in this page already is newer, and stays.
 */
export async function restoreReviewComments(owner: WorkOwner, threadId: ThreadId): Promise<void> {
  const thread = threadKey(owner.hostKey, threadId);
  const reading = owners.get(thread) === owner ? null : readBack(owner, threadId);
  owners.set(thread, owner);
  for (const entry of work()) if (entry.thread === thread && !isKept(entry)) entry.again();
  await reading;
}

/**
 * Brings back what is stored of a thread and not in this page: when its view opens,
 * and when another window's claim on a comment ran out. A comment that is being sent
 * is not among it, nor is its edit.
 */
async function readBack(owner: WorkOwner, threadId: ThreadId): Promise<void> {
  const thread = threadKey(owner.hostKey, threadId);
  const entries = await kept.list(owner, [threadId]);
  if (owners.get(thread) !== owner) return;
  const here = new Set((byThread.get(thread) ?? []).map((comment) => comment.id));
  const back: ReviewComment[] = [];
  for (const { rest, value, take } of entries) {
    const [, id = ""] = rest;
    if (value.kind === "comment" && !here.has(id) && !leaving.has(id) && take()) {
      back.push({ ...value.comment, computer: owner.hostKey, threadId });
    } else if (value.kind === "draft") {
      const [, path = "", scope = ""] = rest;
      const key = placeKey({ computer: owner.hostKey, threadId, path: path || null, scope });
      if (!drafts.get(key)?.text.trim() && take()) drafts.set(key, value.draft);
    }
  }
  if (back.length > 0) {
    const all = [...(byThread.get(thread) ?? []), ...back];
    byThread.set(
      thread,
      all.sort((a, b) => a.createdAt - b.createdAt),
    );
  }
  // An edit opens with its comment. One that another window has open on a comment
  // shown here is that window's.
  const isBack = new Map(back.map(({ id, text }) => [id, text]));
  for (const { rest, value, take } of entries) {
    const [, id = ""] = rest;
    const from = isBack.get(id);
    if (value.kind !== "edit" || from === undefined || id in edits || !take()) continue;
    edits = { ...edits, [id]: value.text };
    editedFrom.set(id, from);
  }
  emit();
}

/**
 * Brings back and keeps a thread's comments while a view of it is open.
 * Returns what names its computer here: the daemon, once a hello named one.
 */
export function useKeptReviewComments(
  key: MachineKey | null,
  owner: WorkOwner | null,
  threadId: ThreadId | null,
): string | null {
  const computer = owner?.hostKey ?? key;
  // Before the pane is drawn, so what was written until now does not blink.
  useLayoutEffect(() => {
    if (!owner || !threadId) return;
    moveThread(threadKey(key, threadId), threadKey(owner.hostKey, threadId));
    emit();
    void restoreReviewComments(owner, threadId);
  }, [key, owner, threadId]);
  return computer;
}

function dropThread(thread: string): void {
  for (const comment of byThread.get(thread) ?? []) {
    const { [comment.id]: _gone, ...rest } = edits;
    edits = rest;
  }
  byThread.delete(thread);
  for (const key of [...drafts.keys()]) if (parsePlace(key).thread === thread) drafts.delete(key);
}

onWorkForgotten((how, which) => {
  for (const [thread, owner] of [...owners]) {
    if (!which(owner)) continue;
    // The lines they quote go from memory once the words are safe on disk.
    if (how === "stripped" && work().some((entry) => entry.thread === thread && !isKept(entry))) {
      continue;
    }
    owners.delete(thread);
    dropThread(thread);
    for (const [id, [entry]] of [...leaving]) if (entry?.thread === thread) leaving.delete(id);
  }
  emit();
});

// The same daemon again after a sign-out, which deleted what was stored: every thread's
// comments that this page still has are stored again, also without a view of it.
onWorkOwner((owner) => {
  for (const [thread, before] of [...owners]) {
    if (takesOver(owner, before)) void restoreReviewComments(owner, parseThread(thread)[1]);
  }
});

/**
 * Two windows on one thread show the same comments: one sent or deleted in the
 * other must not be sent from here again. `discarded` in this one by the person,
 * it goes whatever is open.
 */
function changedElsewhere(
  hostKey: string,
  parts: string[],
  value: KeptReview | null,
  { isDiscarded: discarded = false, isRemoved, over }: Elsewhere & { isDiscarded?: boolean },
): boolean {
  const [threadId = "", kind, id = ""] = parts;
  const thread = threadKey(hostKey, threadId);
  if (!owners.has(thread)) return false;
  if (kind === "comment" && over !== undefined) {
    if (!leaving.has(id)) goneElsewhere(id, over);
    return false;
  }
  // Saved or given up in the window that has it, too: kept here, it would go in place of
  // the comment's newer words. Words typed here since stay.
  if (kind === "edit" && (discarded || (!value && isRemoved && !editedHere.has(id)))) {
    const { [id]: _edit, ...rest } = edits;
    edits = rest;
    emit();
  }
  // Typed on in that window, a copy that nobody changed here goes on with it.
  if (kind === "edit" && value?.kind === "edit" && id in edits && !editedHere.has(id)) {
    // One that was only opened here is not a copy.
    if (edits[id] === commentsNow([{ id }])[0]?.text) return false;
    edits = { ...edits, [id]: value.text };
    emit();
    return true;
  }
  if (kind === "draft" && !value) {
    const [, , path = "", scope = ""] = parts;
    const place = { computer: hostKey, threadId: threadId as ThreadId, path: path || null, scope };
    // Added or given up in the window it was typed in, or in the one that took it over:
    // it would be added twice from here. Words typed here stay.
    if (discarded || (isRemoved && !typedHere.has(placeKey(place)))) {
      drafts.delete(placeKey(place));
      emit();
    }
  }
  if (kind !== "comment") return false;
  if (leaving.has(id) || (value && value.kind !== "comment")) return false;
  // Saved here and not stored: these words are nowhere else.
  if (savedHere.has(id) && !discarded) return false;
  const comments = byThread.get(thread) ?? [];
  if (!value) {
    // Open for editing here: the words typed are not the other window's to drop.
    if (id in edits && !discarded) return false;
    byThread.set(
      thread,
      comments.filter((comment) => comment.id !== id),
    );
  } else {
    const comment = { ...value.comment, computer: hostKey, threadId: threadId as ThreadId };
    const known = comments.find((other) => other.id === id);
    // An edit that nobody typed in goes on from the new words.
    if (known && edits[id] === known.text) {
      edits = { ...edits, [id]: comment.text };
      editedFrom.set(id, comment.text);
    }
    byThread.set(
      thread,
      known ? comments.map((other) => (other.id === id ? comment : other)) : [...comments, comment],
    );
  }
  emit();
  return true;
}

/**
 * A comment came to its end in another window: it is in a draft, or was deleted, and
 * said the words that `over` is a print of. It goes from here as well. Words of this
 * window's own that are other ones were not part of that, and go on as a comment of
 * their own, in the same place and with the box as it is.
 */
function goneElsewhere(id: string, over: string): void {
  const thread = threadOf(id);
  const comment = byThread.get(thread ?? "")?.find((other) => other.id === id);
  if (thread === null || !comment) return;
  const { [id]: edit, ...rest } = edits;
  const isOther = (words: string) => words.trim() !== "" && textPrint(words.trim()) !== over;
  const isSaved = savedHere.delete(id) && isOther(comment.text);
  const typed = editedHere.delete(id) && edit !== undefined && isOther(edit) ? edit : null;
  const isOwn = isSaved || typed !== null;
  const text = isSaved || typed === null ? comment.text : typed.trim();
  const own = { ...comment, id: newId(), shownAs: comment.shownAs ?? id, text };
  edits = typed === null ? rest : { ...rest, [own.id]: typed };
  byThread.set(
    thread,
    (byThread.get(thread) ?? []).flatMap((other) =>
      other.id === id ? (isOwn ? [own] : []) : [other],
    ),
  );
  if (isOwn) {
    savedHere.add(own.id);
    if (typed !== null && typed !== text) editedHere.add(own.id);
    became.set(id, own.id);
    keepComment(own);
    if (typed !== null) keepEdit(own.id);
  }
  emit();
}

/** Two windows can write one in the same millisecond. */
const newId = () => `review-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;

export function listReviewComments(
  threadId: ThreadId | null,
  computer: string | null = null,
): ReviewComment[] {
  if (!threadId) return EMPTY;
  return byThread.get(threadKey(computer, threadId)) ?? EMPTY;
}

export function subscribeReviewComments(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function addReviewComment(input: ReviewCommentInput): ReviewComment {
  lastCreatedAt = Math.max(Date.now(), lastCreatedAt + 1);
  const comment: ReviewComment = {
    ...input,
    text: input.text.trim(),
    id: newId(),
    createdAt: lastCreatedAt,
  };
  const thread = threadKey(comment.computer, comment.threadId);
  byThread.set(thread, [...(byThread.get(thread) ?? []), comment]);
  savedHere.add(comment.id);
  keepComment(comment);
  emit();
  return comment;
}

export function updateReviewComment(id: string, text: string): void {
  for (const [threadId, comments] of byThread) {
    const index = comments.findIndex((comment) => comment.id === id);
    if (index < 0) continue;
    const next = [...comments];
    const current = next[index];
    if (!current) return;
    // Another window saved it while it was open here: neither text goes over the other.
    const from = editedFrom.get(id) ?? current.text;
    // Saved as it was opened, it changes nothing, and says nothing beside their words.
    if (text.trim() === from) return;
    const words = current.text === from ? text.trim() : bothWords(current.text, text.trim());
    const changed = { ...current, text: words };
    next[index] = changed;
    savedHere.add(id);
    byThread.set(threadId, next);
    keepComment(changed);
    emit();
    return;
  }
}

/** Stores the new line numbers of comments whose lines moved in their file. */
export function moveReviewComments(moved: readonly ReviewComment[]): void {
  if (moved.length === 0) return;
  const byId = new Map(moved.map((comment) => [comment.id, comment]));
  for (const [threadId, comments] of byThread) {
    if (!comments.some((comment) => byId.has(comment.id))) continue;
    byThread.set(
      threadId,
      comments.map((comment) => {
        const to = byId.get(comment.id);
        if (!to) return comment;
        const { startLine, endLine, lines } = to;
        const there = { ...comment, startLine, endLine, lines };
        keepComment(there);
        return there;
      }),
    );
  }
  emit();
}

function placeKey({ computer, threadId, path, scope }: ReviewPlace): string {
  return JSON.stringify([computer ?? null, threadId, path, scope]);
}

/** The comment being written on one diff, as it is now. */
export function readReviewDraft(place: ReviewPlace): ReviewDraft | null {
  return drafts.get(placeKey(place)) ?? null;
}

/** The text of the comment being written, for the box it is typed in alone. */
export function useReviewDraftText(place: ReviewPlace): string {
  const key = placeKey(place);
  const read = () => drafts.get(key)?.text ?? "";
  return useSyncExternalStore(subscribeReviewComments, read, read);
}

/**
 * The lines the comment being written on one diff is about, and how to change
 * the comment. Not its text: a letter typed must not draw the whole diff again
 * (`useReviewDraftText`).
 */
export function useReviewDraft(
  place: ReviewPlace,
): [ReviewQuote | null, (change: (draft: ReviewDraft | null) => ReviewDraft | null) => void] {
  const key = placeKey(place);
  const read = () => drafts.get(key)?.quote ?? null;
  const quote = useSyncExternalStore(subscribeReviewComments, read, read);
  const change = useCallback(
    (next: (draft: ReviewDraft | null) => ReviewDraft | null) => {
      const before = drafts.get(key) ?? null;
      const after = next(before);
      if (after === before) return;
      if (after) typedHere.add(key);
      else typedHere.delete(key);
      if (after) drafts.set(key, after);
      else drafts.delete(key);
      keepDraft(key);
      emit();
    },
    [key],
  );
  return [quote, change];
}

/** The text of a saved comment open for editing, or undefined while it is not. */
export function useReviewEdit(id: string): string | undefined {
  return useSyncExternalStore(
    subscribeReviewComments,
    () => edits[id],
    () => undefined,
  );
}

/** Changes the text of a comment's edit; null ends the edit. */
export function editReviewComment(id: string, text: string | null): void {
  const { [id]: _before, ...rest } = edits;
  const [comment] = commentsNow([{ id }]);
  if (text === null) editedFrom.delete(id);
  else if (!(id in edits) && comment) editedFrom.set(id, comment.text);
  edits = text === null ? rest : { ...rest, [id]: text };
  // Closed, or as the comment is, it has no words of its own.
  if (text === null || text === comment?.text) editedHere.delete(id);
  else editedHere.add(id);
  keepEdit(id);
  emit();
}

/**
 * Takes a comment out of the pane. Its kept copy goes with it, or `once` its
 * text is safe elsewhere: until then a restart brings the comment back, and
 * the page asks before it is left when it could not. Only this comment's copy
 * goes, however late that is.
 */
export function deleteReviewComment(id: string, once?: Promise<unknown>): void {
  const thread = threadOf(id);
  const comment = byThread.get(thread ?? "")?.find((other) => other.id === id);
  if (thread === null || !comment) return;
  const words = (edits[id]?.trim() || comment.text).trim();
  const forget = () => {
    leaving.delete(id);
    keep(thread, ["edit", id], null);
    const owner = owners.get(thread);
    if (owner) kept.end(owner, [comment.threadId, "comment", id], words);
    askBeforeLeaving(holdsWork());
  };
  if (once) {
    leaving.set(
      id,
      work().filter((entry) => entry.parts[0] !== "draft" && entry.parts[1] === id),
    );
    void once.then(forget, () => undefined);
  } else forget();
  const { [id]: _edit, ...rest } = edits;
  edits = rest;
  savedHere.delete(id);
  editedHere.delete(id);
  editedFrom.delete(id);
  byThread.set(
    thread,
    (byThread.get(thread) ?? []).filter((other) => other.id !== id),
  );
  emit();
}

/** The ones of these comments that are still there, as they are now. */
export function commentsNow(asked: readonly Pick<ReviewComment, "id">[]): ReviewComment[] {
  const ids = new Set(asked.map(({ id }) => became.get(id) ?? id));
  return [...byThread.values()].flat().filter((comment) => ids.has(comment.id));
}

/**
 * What came of asking for comments.
 *
 * - `mine`: this window may send them.
 * - `unsure`: it could not claim them, though another window can have them. They stay
 *   in the pane, to be asked for again, or added at the person's word.
 * - How many are in another window's draft, deleted there or on their way there
 *   (`elsewhere`), and how many it changed (`changed`): those show their new words.
 */
export type ClaimedComments = {
  mine: ReviewComment[];
  unsure: ReviewComment[];
  elsewhere: number;
  changed: number;
};

/**
 * The ones of a thread's comments this window may send: another window on the
 * same thread may be sending them, or have sent them already. Those go from the
 * pane. Answers at once where no other window can know them.
 */
export function claimReviewComments(
  comments: readonly ReviewComment[],
): ClaimedComments | Promise<ClaimedComments> {
  const asked = comments.filter((comment) => !claiming.has(comment.id));
  const [first] = asked;
  const thread = first ? threadKey(first.computer, first.threadId) : "";
  const owner = owners.get(thread);
  if (!first || !owner) return { mine: asked, unsure: [], elsewhere: 0, changed: 0 };
  for (const { id } of asked) claiming.add(id);
  return kept
    .claim(
      owner,
      asked.map(({ id }) => [first.threadId, "comment", id]),
    )
    .then(async (answers) => {
      for (const { id } of asked) claiming.delete(id);
      const answered = (answer: Claimed) => asked.filter((_, place) => answers[place] === answer);
      // Words saved here and not stored stay, for when the other window is done with it.
      const stays = (id: string) => id in edits || savedHere.has(id);
      const taken = new Set(answered("taken").flatMap(({ id }) => (stays(id) ? [] : [id])));
      if (taken.size > 0) {
        const left = (byThread.get(thread) ?? []).filter(({ id }) => !taken.has(id));
        byThread.set(thread, left);
        emit();
      }
      const mine = commentsNow(answered("mine"));
      const unsure = commentsNow(answered("unsure"));
      const changed = answered("changed").length;
      // Words of this window's own go on under an id of their own, and were pressed for
      // as well. Those are claimed like any other: they are stored by now.
      const own = commentsNow(answered("gone"));
      const elsewhere = answered("taken").length + answered("gone").length - own.length;
      if (own.length === 0) return { mine, unsure, elsewhere, changed };
      const more = await claimReviewComments(own);
      return {
        mine: [...mine, ...more.mine],
        unsure: [...unsure, ...more.unsure],
        elsewhere: elsewhere + more.elsewhere,
        changed: changed + more.changed,
      };
    });
}

/** Tests share this module; clear it between cases. What is kept stays, as after a reload. */
export function resetReviewComments(): void {
  void kept.flush();
  owners.clear();
  leaving.clear();
  claiming.clear();
  savedHere.clear();
  editedHere.clear();
  editedFrom.clear();
  typedHere.clear();
  became.clear();
  byThread.clear();
  drafts.clear();
  edits = NO_EDITS;
  emit();
}

/** Subscribes a component to one thread's pending comments. */
export function useReviewComments(
  threadId: ThreadId | null,
  computer: string | null = null,
): ReviewComment[] {
  return useSyncExternalStore(
    subscribeReviewComments,
    () => listReviewComments(threadId, computer),
    () => EMPTY,
  );
}

/**
 * The side and line range a drag or shift-selection covers.
 *
 * The new side wins when the range touches a line that exists in the new file;
 * a range of only removed lines reports the old side. Line numbers are the
 * first and last on that side, not the display positions.
 */
export function commentRange(
  lines: SelectableLine[],
  startIndex: number,
  endIndex: number,
): ReviewQuote | null {
  if (lines.length === 0) return null;
  const start = Math.max(0, Math.min(startIndex, endIndex));
  const end = Math.min(lines.length - 1, Math.max(startIndex, endIndex));
  if (start > end) return null;
  const selected = lines.slice(start, end + 1);
  if (selected.length === 0) return null;
  const side: ReviewSide = selected.some((line) => line.newLine !== null) ? "new" : "old";
  const numbers = selected
    .map((line) => (side === "new" ? line.newLine : line.oldLine))
    .filter((value): value is number => value !== null);
  if (numbers.length === 0) return null;
  return {
    side,
    startLine: numbers[0] ?? 0,
    endLine: numbers[numbers.length - 1] ?? 0,
    lines: selected.map((line) => ({
      number: side === "new" ? line.newLine : line.oldLine,
      sign: line.kind === "added" ? "+" : line.kind === "removed" ? "-" : " ",
      text: line.text,
    })),
  };
}

/**
 * Where a quote's lines are in a newer version of its side (`lines`, one
 * entry per line).
 *
 * The quote itself when the lines still read the same at their numbers, a copy
 * with new numbers when they moved (the nearest identical run), or `null` when
 * they are gone: a comment is never put under lines it does not describe. A
 * quote of only blank lines or punctuation has twins all over a file, so it
 * keeps its place or none.
 */
export function followQuote<T extends ReviewQuote>(quote: T, lines: readonly string[]): T | null {
  const quoted = quote.lines.flatMap(({ number, text }) =>
    number === null ? [] : [{ number, text }],
  );
  const matches = (shift: number) =>
    quoted.every(({ number, text }) => lines[number + shift - 1] === text);
  if (matches(0)) return quote;
  if (!quoted.some(({ text }) => /[\p{L}\p{N}]/u.test(text))) return null;
  for (let distance = 1; distance < lines.length + quote.endLine; distance += 1) {
    for (const shift of [distance, -distance]) {
      if (!matches(shift)) continue;
      return {
        ...quote,
        startLine: quote.startLine + shift,
        endLine: quote.endLine + shift,
        lines: quote.lines.map((line) =>
          line.number === null ? line : { ...line, number: line.number + shift },
        ),
      };
    }
  }
  return null;
}

/** The index of a side's line among the drawn ones, or -1 when it is not drawn. */
export function lineIndex(lines: SelectableLine[], side: ReviewSide, number: number): number {
  return lines.findIndex((line) => (side === "new" ? line.newLine : line.oldLine) === number);
}

function lineLabel(comment: Pick<ReviewComment, "startLine" | "endLine">): string {
  return comment.startLine === comment.endLine
    ? `line ${comment.startLine}`
    : `lines ${comment.startLine}–${comment.endLine}`;
}

/**
 * One context block for the composer: path, side, range, quoted lines, text.
 *
 * The block is addressed to the agent, so its framing stays English in every
 * language; the person's own comment text is quoted as written.
 */
export function reviewCommentBlock(comment: ReviewComment): string {
  const source = sourceDescription(comment.source, comment.sourceLabel);
  const header = `Review comment · ${comment.path} · ${comment.side} side, ${lineLabel(comment)} · ${source}`;
  const quoted = comment.lines
    .map((line) => `> ${line.number ?? ""} ${line.sign} ${line.text}`.trimEnd())
    .join("\n");
  return `${header}\n${quoted}\nComment: ${comment.text}`;
}

/**
 * Appends one block per comment to the composer draft.
 *
 * Plain quoted text is the existing mechanism the composer already understands
 * (its draft store). No message is sent here.
 */
export function appendReviewBlocks(existing: string, comments: ReviewComment[]): string {
  if (comments.length === 0) return existing;
  const blocks = comments.map(reviewCommentBlock).join("\n\n");
  const base = existing.trimEnd();
  return base.length === 0 ? blocks : `${base}\n\n${blocks}`;
}

/**
 * Appends the comments to the thread's composer draft and clears them from the
 * pane. It only touches draft storage; there is no send call anywhere in this
 * path, so nothing reaches the agent until the person presses Send. A comment
 * whose edit is still open goes with the edited text, which is what it shows.
 *
 * With `stored`, which settles once the draft is on this device, the comments'
 * kept copies go only then: between the two a restart has them in one place or
 * the other, never in neither.
 */
export function sendCommentsToDraft(input: {
  host: string;
  threadId: ThreadId;
  comments: ReviewComment[];
  read: (host: string, threadId: ThreadId) => string;
  // biome-ignore lint/suspicious/noConfusingVoidType: a write that says nothing is one that is done
  write: (host: string, threadId: ThreadId, text: string) => DraftRevision | null | void;
  stored?: (host: string, threadId: ThreadId, revision: DraftRevision) => Promise<void>;
  remove: (id: string, once?: Promise<void>) => void;
}): string {
  const comments = input.comments.map((comment) => {
    const edited = edits[comment.id]?.trim();
    return edited ? { ...comment, text: edited } : comment;
  });
  const text = appendReviewBlocks(input.read(input.host, input.threadId), comments);
  const revision = input.write(input.host, input.threadId, text);
  const once = revision ? input.stored?.(input.host, input.threadId, revision) : undefined;
  for (const comment of input.comments) input.remove(comment.id, once);
  return text;
}
