/**
 * When the approve and deny shortcuts may answer (ADR-310). The one place that
 * decides it: no field guards itself against them.
 *
 * They never act while the focus is in a text field, empty or not: there the
 * same keys send and delete words. They act on the approval whose card is on
 * screen and takes an answer now, with nothing open over its thread.
 */
import { OPEN_LAYER } from "@/features/composer/autofocus";
import { getThreadFind } from "@/features/threadFind/store";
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

/** Whether something lies over the thread: a draft, a dialog, a sheet, a menu, the find bar. */
function covered(threadId: string): boolean {
  const { ui } = getState();
  const find = getThreadFind();
  return (
    ui.newThreadOpen ||
    ui.paletteOpen ||
    ui.shortcutsOpen ||
    (find.open && find.threadId === threadId) ||
    document.querySelector(OPEN_LAYER) !== null
  );
}

/** The approval in `threadId` the shortcuts may answer right now, or null. */
export function approvalForShortcut(threadId: string): string | null {
  const approvalId = answerableApprovalIn(getState().logs[threadId]);
  if (!approvalId || inTextField() || covered(threadId) || !answerableCard(approvalId)) return null;
  return approvalId;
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
