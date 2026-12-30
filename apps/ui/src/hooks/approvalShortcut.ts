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
 * Where only requests and notices are: whatever stands over the message box, or
 * floats over the page. A new kind of card is covered by being there.
 */
const ASKS = ".q-dock-above > *, .q-ask, .q-notice-float, [data-sonner-toaster]";
/** What a card anywhere else is made of. */
const CARD = "section, article, form";

/**
 * Whether the focus is in a request, a card or a notice that is not `approvalId`'s
 * own. Its keys are for that one, whatever kind it is. Elsewhere (the transcript,
 * the panel) a part of the page is one when it has a primary button of its own.
 */
function inAnotherRequest(approvalId: string): boolean {
  const at = focused();
  const isOwn = (card: HTMLElement) => card.dataset.approvalAnswerable === approvalId;
  const own = at?.closest<HTMLElement>("[data-approval-answerable]");
  if (!at || (own && isOwn(own))) return false;
  if (at.closest(ASKS)) return true;
  const card = at.closest(CARD);
  if (!card?.querySelector(".q-btn.primary")) return false;
  return ![...card.querySelectorAll<HTMLElement>("[data-approval-answerable]")].some(isOwn);
}

/**
 * The approval of `threadId` whose card the person can see and answer now, or
 * null. For a command that is chosen in the palette, read as that is asked for.
 */
export function approvalOnScreen(threadId: string): string | null {
  const approvalId = answerableApprovalIn(getState().logs[threadId]);
  return approvalId && !beneath(threadId) && answerableCard(approvalId) ? approvalId : null;
}

/** The approval in `threadId` the shortcuts may answer right now, and how; or null. */
export function approvalForShortcut(
  threadId: string,
): { approvalId: string; answer: (decision: "approve" | "deny") => void } | null {
  const approvalId = answerableApprovalIn(getState().logs[threadId]);
  if (!approvalId || inTextField() || inAnotherRequest(approvalId)) return null;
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
