/**
 * When the approve and deny shortcuts may answer (ADR-310). The one place that
 * decides it: no field guards itself against them.
 *
 * They never act while the focus is in a text field, empty or not: there the
 * same keys send and delete words. They act on the approval whose card is on
 * screen and takes an answer now, with nothing open over its thread.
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

/** The card of the open thread's approval that takes an answer now, if it can be seen. */
function answerableCard(approvalId: string): boolean {
  return [...document.querySelectorAll<HTMLElement>("[data-approval-answerable]")].some(
    (card) =>
      card.dataset.approvalAnswerable === approvalId &&
      !card.closest("[inert], [hidden]") &&
      (typeof card.checkVisibility !== "function" ||
        card.checkVisibility({ checkVisibilityCSS: true })),
  );
}

/** Whether a dialog, a sheet or a menu is open over the page, the palette included. */
export function layerOpen(): boolean {
  const { ui } = getState();
  return ui.paletteOpen || ui.shortcutsOpen || document.querySelector(OPEN_LAYER) !== null;
}

/** The message box's own list of files, commands and pull requests. */
const SUGGESTIONS = ".q-comp-menu, .q-comp-sheet";

/** Whether something lies over the thread: a draft, a layer, the find bar, the suggestions. */
function covered(threadId: string): boolean {
  const find = getThreadFind();
  return (
    getState().ui.newThreadOpen ||
    (find.open && find.threadId === threadId) ||
    document.querySelector(SUGGESTIONS) !== null ||
    layerOpen()
  );
}

/** What asks something of its own, or floats over the page: its buttons keep their keys. */
const ASKS = ".q-ask, .q-notice-float, [data-sonner-toaster]";

/** Whether the focus is in a request, a notice or a toast that is not `approvalId`'s card. */
function answersAnother(approvalId: string): boolean {
  const asks = focused()?.closest<HTMLElement>(ASKS);
  return asks != null && asks.dataset.approvalAnswerable !== approvalId;
}

/**
 * The approval of `threadId` whose card the person can see and answer now, or
 * null. For a command that is chosen in a layer over it, read before that opens.
 */
export function approvalOnScreen(threadId: string): string | null {
  const approvalId = answerableApprovalIn(getState().logs[threadId]);
  if (!approvalId || getState().ui.newThreadOpen || !answerableCard(approvalId)) return null;
  return approvalId;
}

/** The approval in `threadId` the shortcuts may answer right now, and how; or null. */
export function approvalForShortcut(
  threadId: string,
): { approvalId: string; answer: (decision: "approve" | "deny") => void } | null {
  const approvalId = answerableApprovalIn(getState().logs[threadId]);
  if (!approvalId || inTextField() || answersAnother(approvalId)) return null;
  if (covered(threadId) || !answerableCard(approvalId)) return null;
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
