/**
 * Undo that outlives the message box (ADR-310). The browser drops a box's undo
 * history when the box goes away (another page, a reload of the pane) and when
 * rein puts text in it. This keeps the edits of each draft in memory, for the
 * undo that finds the browser's own history empty.
 *
 * Nothing here is stored: a restart forgets it, as it always did. Leaving the
 * account forgets it too, and removing a computer forgets its drafts' edits:
 * they hold words that were deleted, which no saved draft shows. While a
 * computer refuses this device they are kept and out of reach, as its drafts
 * are (`refusals.ts`).
 */
import { threadTrayKey } from "@/features/attachments/persistence";
import { setBounded } from "@/lib/boundedMap";
import { onThreadDraftDiscarded, onThreadDraftMoved } from "@/lib/drafts";
import { onThreadsForgotten } from "@/lib/store/cache/forgotten";
import { signedOutElsewhere } from "@/lib/store/cache/instance";
import type { MachineKey } from "@/lib/store/machines";
import { hostRefused, keptDataTarget } from "@/lib/store/refusals";

/** The text after an edit, and where the caret was. */
export type DraftStep = { text: string; caret: number };

/** A draft whose edits are remembered, and whose it is. */
export type UndoDraft = {
  /** Names the draft: a thread's tray key, or anything of its own. */
  key: string;
  /** The host it is kept under. */
  host: string;
  computer: MachineKey;
};

type History = {
  /** What its computer's data is kept under. */
  target: string;
  steps: DraftStep[];
  /** The step the box shows. */
  at: number;
  /** When the newest step was last typed in, and where it started. */
  typedAt: number;
  from: number;
};

/** Drafts remembered; the one edited longest ago goes first. */
const MAX_DRAFTS = 20;
/** Steps and characters kept of one draft; the oldest go first. */
export const MAX_STEPS = 100;
export const MAX_CHARS = 200_000;
/** Typing without a longer pause than this, in ms, is one step… */
const PAUSE_MS = 1_000;
/** …of at most this many characters. */
const STEP_CHARS = 40;

const histories = new Map<string, History>();

/**
 * Keeps a history within its limits, from the end farthest from what the box
 * shows: the oldest step, or once they are used up the last one to redo.
 */
function trim(key: string, history: History): void {
  const { steps } = history;
  let chars = steps.reduce((sum, step) => sum + step.text.length, 0);
  while (steps.length > MAX_STEPS || chars > MAX_CHARS) {
    // A draft too large by itself has no history.
    if (steps.length <= 1) {
      histories.delete(key);
      return;
    }
    const dropped = history.at > 0 ? steps.shift() : steps.pop();
    if (history.at > 0) history.at -= 1;
    chars -= dropped?.text.length ?? 0;
  }
}

/** Forgets the edits of the drafts of each computer `gone` picks; of all without it. */
export function forgetDraftEdits(gone: (target: string) => boolean = () => true): void {
  for (const [key, { target }] of [...histories]) if (gone(target)) histories.delete(key);
}
onThreadsForgotten(forgetDraftEdits);

/** Whether nothing may use or change a draft's edits now. */
const outOfReach = ({ host }: UndoDraft) => hostRefused(host) || signedOutElsewhere();

/** The part of a thread's key: its draft's, or a queued message's in it. */
const ofThread = (key: string, tray: string) =>
  key === tray || key.startsWith(JSON.stringify([tray]).slice(0, -1));

// A thread that never came to be leaves nothing; one that got its real id
// keeps its edits under it.
onThreadDraftDiscarded((host, threadId) => {
  const tray = threadTrayKey(host, threadId);
  for (const key of [...histories.keys()]) if (ofThread(key, tray)) histories.delete(key);
});
onThreadDraftMoved((host, from, to) => {
  const history = histories.get(threadTrayKey(host, from));
  if (!history) return;
  histories.delete(threadTrayKey(host, from));
  histories.set(threadTrayKey(host, to), history);
});

/**
 * Remembers that `before` became `after`. A draft that is not where its history
 * left it (sent, stashed, written in another window) starts a new one.
 */
export function recordEdit(
  draft: UndoDraft,
  before: DraftStep,
  after: DraftStep,
  now: number = Date.now(),
): void {
  if (before.text === after.text || outOfReach(draft)) return;
  const { key } = draft;
  let history = histories.get(key);
  if (!history || history.steps[history.at]?.text !== before.text) {
    history = {
      target: keptDataTarget(draft.computer),
      steps: [before],
      at: 0,
      typedAt: Number.NEGATIVE_INFINITY,
      from: 0,
    };
  }
  setBounded(histories, key, history, MAX_DRAFTS);
  const change = after.text.length - before.text.length;
  const goesOn =
    history.at > 0 &&
    history.at === history.steps.length - 1 &&
    now - history.typedAt <= PAUSE_MS &&
    Math.abs(change) === 1 &&
    Math.abs(after.text.length - history.from) <= STEP_CHARS &&
    // Deleting after typing is a step of its own.
    Math.sign(before.text.length - history.from) !== -Math.sign(change);
  history.steps.length = history.at + 1;
  if (goesOn) {
    history.steps[history.at] = after;
  } else {
    history.steps.push(after);
    history.at += 1;
    history.from = before.text.length;
  }
  history.typedAt = Math.abs(change) === 1 ? now : Number.NEGATIVE_INFINITY;
  trim(key, history);
}

/**
 * Follows an undo or redo the browser made itself. Its steps are its own: a
 * text between two of ours becomes one, so nothing is lost either way.
 */
export function followNative(
  draft: UndoDraft,
  before: string,
  after: DraftStep,
  direction: "undo" | "redo",
): void {
  const { key } = draft;
  const history = outOfReach(draft) ? undefined : histories.get(key);
  if (!history || history.steps[history.at]?.text !== before) return;
  history.typedAt = Number.NEGATIVE_INFINITY;
  const step = direction === "undo" ? -1 : 1;
  for (let at = history.at + step; at >= 0 && at < history.steps.length; at += step) {
    if (history.steps[at]?.text !== after.text) continue;
    history.at = at;
    return;
  }
  if (direction === "redo") history.at += 1;
  history.steps.splice(history.at, 0, after);
  trim(key, history);
}

/** The step before or after `shown`, or null when there is none or `shown` is not this draft's. */
export function stepEdit(
  draft: UndoDraft,
  shown: string,
  direction: "undo" | "redo",
): DraftStep | null {
  const history = outOfReach(draft) ? undefined : histories.get(draft.key);
  if (!history || history.steps[history.at]?.text !== shown) return null;
  const at = history.at + (direction === "undo" ? -1 : 1);
  const step = history.steps[at];
  if (!step) return null;
  history.at = at;
  history.typedAt = Number.NEGATIVE_INFINITY;
  return step;
}
