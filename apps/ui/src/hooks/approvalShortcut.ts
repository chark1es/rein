/**
 * When the approve and deny shortcuts may answer (ADR-310). The one place that
 * decides it: no field guards itself against them.
 *
 * They never act while the focus is in a text field, empty or not: there the
 * same keys send and delete words, nor on any control that could have a use for
 * them. They act on the approval whose card can be read and takes an answer now,
 * with nothing open over its thread.
 */

import { getThreadFind } from "@/features/threadFind/store";
import { OPEN_LAYER } from "@/lib/openLayer";
import { answerableApprovalIn, getState } from "@/lib/store/appStore";

/** What a person writes in. A page or a terminal has fields of its own, out of sight from here. */
const TEXT_FIELD =
  'input, textarea, select, [contenteditable]:not([contenteditable="false"]), [role="textbox"], [role="searchbox"], [role="combobox"], iframe, webview, .terminal-surface';

/** The element with the focus, inside whatever shadow root it is. */
function focused(): Element | null {
  let active = document.activeElement;
  while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
  return active;
}

export function inTextField(): boolean {
  return focused()?.closest(TEXT_FIELD) != null;
}

/** How the card of each approval that takes an answer now answers it. */
const answers = new Map<string, (decision: "approve" | "deny") => void>();

/**
 * A card says how it is answered, for as long as it can be. The shortcuts load
 * with the app, and what an answer takes comes with the card: with no card
 * there is nothing to press for, so no press comes too early.
 */
export function offerAnswer(
  approvalId: string,
  answer: (decision: "approve" | "deny") => void,
): () => void {
  answers.set(approvalId, answer);
  return () => {
    if (answers.get(approvalId) === answer) answers.delete(approvalId);
  };
}

/** How much of what is asked has to show: about two lines. */
const SEEN_PX = 40;

/** The part of `asks` that is not scrolled or cut away, and its whole box. */
function partInView(asks: HTMLElement) {
  const whole = asks.getBoundingClientRect();
  let { left, top, right, bottom } = whole;
  const cut = (box: { left: number; top: number; right: number; bottom: number }) => {
    left = Math.max(left, box.left);
    top = Math.max(top, box.top);
    right = Math.min(right, box.right);
    bottom = Math.min(bottom, box.bottom);
  };
  cut({ left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight });
  for (let at = asks.parentElement; at; at = at.parentElement) {
    if (/auto|scroll|hidden|clip/.test(getComputedStyle(at).overflow))
      cut(at.getBoundingClientRect());
  }
  return { left, top, right, bottom, whole };
}

/**
 * How far each request's text has been scrolled through, in its own pixels: the
 * parts that were in view. A long command goes on below its box's edge.
 */
const reads = new WeakMap<
  Element,
  { text: string; height: number; parts: [number, number][]; all: boolean }
>();

/** Counts what of `asks` is in view as read; whether all of it has been by now. */
function readToEnd(asks: HTMLElement): boolean {
  const { top, bottom, whole } = partInView(asks);
  const text = asks.textContent ?? "";
  const height = asks.scrollHeight;
  let read = reads.get(asks);
  // Other words, or the same ones on other lines: what was read is not known.
  if (read?.text !== text || (!read.all && read.height !== height)) {
    // It starts at its top, and this may be the first scroll away from there.
    read = { text, height, parts: [[0, Math.max(0, bottom - top)]], all: false };
    reads.set(asks, read);
  }
  if (read.all) return true;
  const from = asks.scrollTop + top - whole.top;
  if (bottom > top) read.parts.push([from, from + bottom - top]);
  read.parts.sort((a, b) => a[0] - b[0]);
  const joined: [number, number][] = [];
  for (const [start, end] of read.parts) {
    const last = joined.at(-1);
    // Pixels are not whole ones on every screen.
    if (last && start <= last[1] + 1) last[1] = Math.max(last[1], end);
    else joined.push([start, end]);
  }
  read.parts = joined;
  read.all = (joined[0]?.[1] ?? 0) >= height - 2;
  return read.all;
}

if (typeof window !== "undefined") {
  // The text's own box scrolls, or its card around it.
  const onScroll = ({ target }: Event) => {
    // Every scroll of the app comes by here; mostly nothing waits for an answer.
    if (answers.size === 0 || !(target instanceof HTMLElement)) return;
    const asks = target.matches("[data-approval-asks]")
      ? target
      : target.querySelector<HTMLElement>(":scope > [data-approval-asks]");
    if (asks) readToEnd(asks);
  };
  window.addEventListener("scroll", onScroll, { capture: true, passive: true });
}

/**
 * Whether what `card` asks can be read where it is: the points of the part that
 * is not scrolled or cut away belong to it, and to nothing that lies over it. It
 * asks the browser what is there, not which kinds of notices there are (ADR-322).
 * A browser that cannot say makes it unseen; the card's own buttons still work.
 */
function canBeRead(card: HTMLElement): boolean {
  const asks = card.querySelector<HTMLElement>("[data-approval-asks]");
  if (!asks || typeof document.elementFromPoint !== "function") return false;
  const { left, top, right, bottom, whole } = partInView(asks);
  const height = whole.bottom - whole.top;
  if (right - left < 1 || bottom - top < Math.max(1, Math.min(height, SEEN_PX))) return false;
  // Inside the rounded corners.
  const [inX, inY] = [Math.min(8, (right - left) / 4), Math.min(6, (bottom - top) / 4)];
  const [xs, ys] = [
    [left + inX, (left + right) / 2, right - inX],
    [top + inY, (top + bottom) / 2, bottom - inY],
  ];
  return ys.every((y) => xs.every((x) => asks.contains(document.elementFromPoint(x, y))));
}

/** The card of the open thread's approval that takes an answer now, if it can be read. */
function answerableCard(approvalId: string): HTMLElement | null {
  const cards = [...document.querySelectorAll<HTMLElement>("[data-approval-answerable]")];
  return (
    cards.find(
      (card) =>
        card.dataset.approvalAnswerable === approvalId &&
        !card.closest("[inert], [hidden]") &&
        (typeof card.checkVisibility !== "function" ||
          card.checkVisibility({ checkVisibilityCSS: true })) &&
        canBeRead(card),
    ) ?? null
  );
}

/** Whether a dialog, a sheet or a menu is open over the page, the palette included. */
export function layerOpen(): boolean {
  const { ui } = getState();
  return ui.paletteOpen || ui.shortcutsOpen || document.querySelector(OPEN_LAYER) !== null;
}

/** The message box's own list of files, commands and pull requests. */
const SUGGESTIONS = ".q-comp-menu, .q-comp-sheet";

/** Whether something other than the palette lies over the thread. */
function beneath(threadId: string): boolean {
  const { ui } = getState();
  const find = getThreadFind();
  return (
    ui.newThreadOpen ||
    ui.shortcutsOpen ||
    (find.open && find.threadId === threadId) ||
    document.querySelector(`${SUGGESTIONS}, ${OPEN_LAYER}`) !== null
  );
}

/** Whether something lies over the thread: a draft, a layer, the find bar, the suggestions. */
function covered(threadId: string): boolean {
  return getState().ui.paletteOpen || beneath(threadId);
}

/**
 * Where the focus may rest while a chord is for the approval, besides its card
 * and the page itself: controls that only show more of what is there, so that
 * the chord can mean nothing to them. Add one only when that is true of it. Every
 * other button may send, answer or approve something of its own, and nobody can
 * list those (ADR-322).
 */
const RESTS =
  '.q-stream [aria-expanded]:not([aria-haspopup]), .q-stream .q-tool-detail, [role="tab"]';

/** Whether a chord pressed now can only be meant for the approval on `card`. */
function meansCard(card: HTMLElement): boolean {
  const at = focused();
  // `contains` both ways: in the card, or on a part of the page that has it.
  return (
    at === null ||
    at === document.body ||
    card.contains(at) ||
    at.contains(card) ||
    at.matches(RESTS)
  );
}

/** Whether none of what `card` asks is still below an edge, never scrolled into view. */
function wasRead(card: HTMLElement): boolean {
  const asks = card.querySelector<HTMLElement>("[data-approval-asks]");
  return asks !== null && readToEnd(asks);
}

/**
 * The approval of `threadId` whose card the person can see and answer now, or
 * null, and whether they can have read all it asks: Approve is for that only. For
 * a command that is chosen in the palette, read as that is asked for.
 */
export function approvalOnScreen(threadId: string): { id: string; read: boolean } | null {
  const approvalId = answerableApprovalIn(getState().logs[threadId]);
  if (!approvalId || beneath(threadId)) return null;
  const card = answerableCard(approvalId);
  return card && { id: approvalId, read: wasRead(card) };
}

/**
 * The approval in `threadId` the shortcuts may answer right now, and how; or null.
 * One with lines nobody has scrolled to can be denied by key, not approved.
 */
export function approvalForShortcut(
  threadId: string,
  decision: "approve" | "deny",
): { approvalId: string; answer: (decision: "approve" | "deny") => void } | null {
  const approvalId = answerableApprovalIn(getState().logs[threadId]);
  if (!approvalId || inTextField() || covered(threadId)) return null;
  const card = answerableCard(approvalId);
  if (!card || !meansCard(card) || (decision === "approve" && !wasRead(card))) return null;
  const answer = answers.get(approvalId);
  return answer ? { approvalId, answer } : null;
}

/**
 * Whether Escape, pressed in the open thread's message box or in a field of its
 * approval, hands the keyboard to that approval: its shortcuts work from then
 * on. With no approval waiting the key stays the field's.
 */
export function leaveFieldForApproval(threadId: string): boolean {
  const field = focused();
  if (!(field instanceof HTMLElement) || !field.matches(TEXT_FIELD)) return false;
  if (!field.closest("[data-composer-thread], [data-approval-answerable]")) return false;
  const approvalId = answerableApprovalIn(getState().logs[threadId]);
  if (!approvalId || covered(threadId) || !answerableCard(approvalId)) return false;
  field.blur();
  return true;
}
