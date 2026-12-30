import { type MouseEvent, type RefObject, useLayoutEffect } from "react";

import { focusAfterPress, focusThreadBox } from "@/features/composer/autofocus";
import { getState, togglePanel } from "@/lib/store/appStore";

/**
 * Where the keyboard was before it went into the right panel. Kept outside the
 * component: maximizing the panel mounts another one.
 */
let cameFrom: HTMLElement | null = null;

/** Puts the focus back once a panel that held it has closed. */
function giveFocusBack(): void {
  const { layout, previewExpanded } = getState().ui;
  // The panel only moved: maximized, or gone with a page it does not belong to.
  if (layout.panelOpen || previewExpanded) return;
  const back = cameFrom;
  cameFrom = null;
  // Something else took the focus meanwhile.
  if (document.activeElement !== null && document.activeElement !== document.body) return;
  if (back?.isConnected) back.focus({ preventScroll: true });
  if (document.activeElement !== document.body) return;
  // The place is gone. In a conversation the message box is the way on.
  focusThreadBox();
}

/**
 * Closing the panel by key or by its button removes the element that had the
 * focus, which would leave the keyboard nowhere. It goes back to where it was
 * before it entered the panel, or to the message box when that is gone.
 */
export function usePanelFocusReturn(panel: RefObject<HTMLElement | null>): void {
  useLayoutEffect(() => {
    const node = panel.current;
    if (!node) return;
    const onFocusIn = (event: FocusEvent) => {
      const from = event.relatedTarget;
      if (from instanceof HTMLElement && !node.contains(from)) cameFrom = from;
    };
    node.addEventListener("focusin", onFocusIn);
    return () => {
      node.removeEventListener("focusin", onFocusIn);
      // Still in the document here, and gone by the next microtask.
      if (node.contains(document.activeElement)) queueMicrotask(giveFocusBack);
    };
  }, [panel]);
}

/**
 * A press on a button that opens and closes the panel. Closed with the
 * pointer, a press leaves the focus on the button, or in WebKit nowhere: the
 * message box takes it, as when the thread was opened.
 */
export function pressPanelToggle(event: MouseEvent<HTMLElement>): void {
  togglePanel();
  if (!getState().ui.layout.panelOpen) focusAfterPress(event.currentTarget);
}
