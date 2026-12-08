/**
 * Keyboard focus between the window's areas (ADR-110), after T3 Code's F6
 * model (`keyboard-focus.md`): the sidebar, the conversation, the composer
 * and the right panel, in that order, skipping any that is not on screen.
 * rein's chords-only rule makes it Cmd/Ctrl+F6, and F7 the other way.
 */

export type FocusArea = "sidebar" | "conversation" | "composer" | "panel";

export const FOCUS_AREAS: readonly FocusArea[] = ["sidebar", "conversation", "composer", "panel"];

/** Each area's root on screen. */
const ROOTS: Record<FocusArea, string> = {
  sidebar: "nav.q-side",
  conversation: ".q-stream",
  composer: ".q-dock",
  panel: "aside.q-rp",
};

const FOCUSABLE =
  'button:not([disabled]), [href], input:not([disabled]), textarea:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])';

function root(area: FocusArea, doc: Document): HTMLElement | null {
  return doc.querySelector<HTMLElement>(ROOTS[area]);
}

/** The element focus lands on in an area: its current row, field or tab. */
function target(area: FocusArea, element: HTMLElement): HTMLElement | null {
  switch (area) {
    case "sidebar":
      return (
        element.querySelector<HTMLElement>('[role="option"][aria-selected="true"]') ??
        element.querySelector<HTMLElement>('[role="option"]') ??
        element.querySelector<HTMLElement>(FOCUSABLE)
      );
    case "conversation":
      // The transcript itself, so arrow keys and Page Down scroll it.
      if (!element.hasAttribute("tabindex")) element.setAttribute("tabindex", "-1");
      return element;
    case "composer":
      return element.querySelector<HTMLElement>("textarea:not([disabled])");
    case "panel":
      return (
        element.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]') ??
        element.querySelector<HTMLElement>(FOCUSABLE)
      );
  }
}

/** The area holding focus now, if any. */
export function currentArea(doc: Document = document): FocusArea | null {
  const active = doc.activeElement;
  if (!(active instanceof HTMLElement)) return null;
  for (const area of FOCUS_AREAS) {
    if (root(area, doc)?.contains(active)) return area;
  }
  return null;
}

/**
 * Moves focus to the next (1) or previous (-1) area that is on screen and has
 * something to focus. False when focus cannot move: a dialog is open, or no
 * other area is there.
 */
export function cycleFocus(direction: 1 | -1, doc: Document = document): boolean {
  if (doc.querySelector('[aria-modal="true"]')) return false;
  const from = currentArea(doc);
  const start = from ? FOCUS_AREAS.indexOf(from) : direction === 1 ? -1 : 0;
  for (let step = 1; step <= FOCUS_AREAS.length; step += 1) {
    const index = (start + direction * step + FOCUS_AREAS.length * 2) % FOCUS_AREAS.length;
    const area = FOCUS_AREAS[index] as FocusArea;
    if (area === from) continue;
    const element = root(area, doc);
    const focusTarget = element ? target(area, element) : null;
    if (!focusTarget) continue;
    focusTarget.focus();
    if (doc.activeElement === focusTarget) return true;
  }
  return false;
}

/**
 * Arrow keys in a list of rows (`role="option"`): Up and Down move focus to
 * the row above or below without opening it, Home and End to the ends.
 * Returns whether the key moved focus.
 */
export function moveRowFocus(from: HTMLElement, key: string): boolean {
  const list = from.closest<HTMLElement>("nav, main, [data-row-list]") ?? from.ownerDocument.body;
  const rows = Array.from(list.querySelectorAll<HTMLElement>('[role="option"][data-thread-id]'));
  const at = rows.indexOf(from);
  if (at < 0) return false;
  const next =
    key === "ArrowDown"
      ? rows[at + 1]
      : key === "ArrowUp"
        ? rows[at - 1]
        : key === "Home"
          ? rows[0]
          : key === "End"
            ? rows.at(-1)
            : undefined;
  if (!next || next === from) return false;
  next.focus();
  next.scrollIntoView?.({ block: "nearest" });
  return true;
}
