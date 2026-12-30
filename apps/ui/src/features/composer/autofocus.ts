/**
 * When a message box may take the focus by itself (ADR-295): when a person
 * opens a thread or a side chat, and when they start typing with the focus
 * nowhere. The thread's box also takes it from a button that was only clicked,
 * once the window comes back to it or the press closed the panel (ADR-319).
 * It never takes it from something that uses the keyboard: a field, a terminal,
 * a dialog, a menu, an approval, an embedded page, or a control reached with
 * the keys.
 */
import { focusBack, isPressed } from "@/lib/focus";
import { isAltGraph } from "@/lib/keybindings";
import { OPEN_LAYER } from "@/lib/openLayer";

/** How long after a press or a key something that opens still answers it, in ms. */
export const PERSON_MS = 1_500;
/** How long an opened thread waits for the palette or menu it was picked in to close. */
const CLOSING_MS = 600;

/** What the person did last, and whether focus came to its place by a pointer. */
const person = { at: Number.NEGATIVE_INFINITY, pointer: false, focusedByPointer: false };

if (typeof document !== "undefined") {
  // What had the focus when the window lost it, until the person does something.
  let left: Element | null = null;
  const note = (pointer: boolean) => () => {
    person.at = performance.now();
    person.pointer = pointer;
    left = null;
  };
  const quiet = { capture: true, passive: true } as const;
  document.addEventListener("pointerdown", note(true), quiet);
  // A press on what has focus already moves none, and is the pointer's all the same.
  document.addEventListener(
    "pointerdown",
    (event) => {
      const active = document.activeElement;
      if (!nowhere(active) && event.target instanceof Node && active?.contains(event.target)) {
        person.focusedByPointer = true;
      }
    },
    quiet,
  );
  // A click is later than its press: a long press, or a drag that ended here.
  document.addEventListener("click", note(true), quiet);
  document.addEventListener("keydown", note(false), quiet);
  // The window that comes back focuses the same element again. That is nobody's
  // doing, and the last key was the one that left (Alt+Tab).
  window.addEventListener("blur", () => {
    left = document.activeElement;
  });
  document.addEventListener(
    "focusin",
    (event) => {
      const back = event.target === left && event.relatedTarget === null;
      left = null;
      if (!back) person.focusedByPointer = person.pointer;
    },
    quiet,
  );
}

/** An approval's card whose shortcuts work: it needs no caret beside it. */
const WAITS = "[data-approval-answerable]";
/** Whatever has focus in here is using it. */
const HOLDS =
  'input, textarea, select, [contenteditable=""], [contenteditable="true"], iframe, webview, .terminal-surface, [role="dialog"], [role="alertdialog"], [role="menu"], .q-ask';

/** Rows picked in the thread list: the keys act on them. */
const PICKED = ".q-row.picked";
/** A control that only presses: arrow keys do nothing on it, as they do on a tab or a row. */
const PRESSES = 'button:not([role]), a[href]:not([role]), [role="button"]';

function nowhere(element: Element | null): boolean {
  return element === null || element === document.body || !element.isConnected;
}

function holds(element: Element | null): boolean {
  return !nowhere(element) && (element?.closest(HOLDS) ?? null) !== null;
}

/** A desktop with a mouse: on touch, focus would open the keyboard over the thread. */
function finePointer(): boolean {
  return typeof window.matchMedia === "function" && window.matchMedia("(pointer: fine)").matches;
}

/** The focus rein took for a thread that opened, and what was there to be read then. */
let taken: { field: HTMLTextAreaElement; after: number; text: string } | null = null;

/**
 * Lets go of a box that has the focus only because rein put it there: nothing
 * was pressed since, and nothing written. An approval that arrives calls this,
 * so its shortcuts work for somebody who only opened the thread (ADR-310).
 */
export function giveFocusBack(): void {
  const mine = taken;
  taken = null;
  if (!mine || person.at !== mine.after || document.activeElement !== mine.field) return;
  if (mine.field.value === mine.text) mine.field.blur();
}

function take(field: HTMLTextAreaElement): void {
  if (field.disabled || document.activeElement === field) return;
  field.focus({ preventScroll: true });
  field.setSelectionRange(field.value.length, field.value.length);
}

/**
 * Focuses the box of a thread the person just opened. One opened any other
 * way (a restart, a link that waited for its computer) leaves focus alone.
 * Returns the undo.
 */
export function focusOnOpen(
  field: () => HTMLTextAreaElement | null,
  /** A box beside the thread's: it waits a frame, and gives way to the keys. */
  { beside = false }: { beside?: boolean } = {},
): () => void {
  const opened = performance.now();
  if (opened - person.at > PERSON_MS || !finePointer()) return () => undefined;
  const cause = person.at;
  let frame = 0;
  const attempt = () => {
    // They went on to something else while this waited.
    if (person.at !== cause) return;
    if (document.querySelector(OPEN_LAYER)) {
      if (performance.now() - opened < CLOSING_MS) frame = requestAnimationFrame(attempt);
      return;
    }
    const active = document.activeElement;
    const box = field();
    if (!box || holds(active)) return;
    if (beside && !nowhere(active) && !person.focusedByPointer) return;
    // The card may have come while this waited.
    if (!beside && document.querySelector(WAITS)) return;
    take(box);
    taken = { field: box, after: person.at, text: box.value };
  };
  if (beside) frame = requestAnimationFrame(attempt);
  else attempt();
  return () => cancelAnimationFrame(frame);
}

/** The box of the thread on screen, and whether that thread waits for an answer. */
type ThreadBox = { field: () => HTMLTextAreaElement | null; waits: () => boolean };
let threadBox: ThreadBox | null = null;

/**
 * Focuses the box of the thread on screen, where opening the thread would have:
 * not over an approval that waits, a dialog or a menu, nor over a selection.
 */
export function focusThreadBox(): void {
  const box = threadBox?.field();
  if (!box || !finePointer() || threadBox?.waits()) return;
  if (document.querySelector(`${OPEN_LAYER}, ${WAITS}, ${PICKED}`)) return;
  if (window.getSelection()?.isCollapsed === false) return;
  take(box);
  if (document.activeElement === box) taken = { field: box, after: person.at, text: box.value };
}

/**
 * Gives the focus back to `back` once what it went into has closed. Never to a
 * button, which may be Approve (ADR-322), and a field that is gone cannot take
 * it: then the message box is the way on, and where that may not have it (an
 * approval waits) the place the button is in.
 */
export function focusAgain(back: HTMLElement | null): void {
  if (!back?.isConnected || isPressed(back)) {
    const before = document.activeElement;
    focusThreadBox();
    if (document.activeElement !== before) return;
  }
  focusBack(back);
}

/** Runs `then` in the next frame, unless the person did something else by then. */
function nextFrame(then: () => void): number {
  const cause = person.at;
  return requestAnimationFrame(() => {
    if (person.at === cause) then();
  });
}

/**
 * For a press on `button` that closed what had the focus. A click leaves the
 * button focused, or in WebKit nothing at all, and what is pasted then goes
 * nowhere. Pressed with the keys, the button keeps the focus.
 */
export function focusAfterPress(button: Element): void {
  nextFrame(() => {
    const active = document.activeElement;
    if (nowhere(active) || (active === button && person.focusedByPointer)) focusThreadBox();
  });
}

/** Focuses `field` if the focus is nowhere: what held it went away. */
export function focusIfNowhere(field: HTMLTextAreaElement | null): void {
  if (field && finePointer() && nowhere(document.activeElement)) take(field);
}

/** Whether a key press writes a character. Space scrolls, so it does not count. */
function writes(event: KeyboardEvent): boolean {
  if (event.isComposing || event.keyCode === 229 || event.key === " ") return false;
  if (!isAltGraph(event) && (event.ctrlKey || event.metaKey || event.altKey)) return false;
  return [...event.key].length === 1;
}

/**
 * Makes `field` the box of the thread on screen: what the person types while
 * nothing else holds focus goes there. The box takes it before the character
 * lands, so the browser writes it there. A button in the thread that a click
 * left focused holds nothing; nor does any other, once the window comes back.
 * Returns the undo.
 */
export function typeInto(
  field: () => HTMLTextAreaElement | null,
  waits: () => boolean = () => false,
): () => void {
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.defaultPrevented || !writes(event) || !finePointer()) return;
    const box = field();
    if (!box) return;
    const active = document.activeElement;
    if (!nowhere(active)) {
      const clicked = person.focusedByPointer && box.closest("main")?.contains(active);
      if (!clicked || holds(active)) return;
    }
    if (document.querySelector(OPEN_LAYER)) return;
    take(box);
  };
  let frame = 0;
  const onReturn = () => {
    cancelAnimationFrame(frame);
    // A click that brought the window back decides itself where the focus goes.
    frame = nextFrame(() => {
      const active = document.activeElement;
      if (nowhere(active) || holds(active) || !person.focusedByPointer) return;
      if (active?.matches(PRESSES)) focusThreadBox();
    });
  };
  const mine: ThreadBox = { field, waits };
  threadBox = mine;
  window.addEventListener("keydown", onKeyDown);
  window.addEventListener("focus", onReturn);
  return () => {
    cancelAnimationFrame(frame);
    if (threadBox === mine) threadBox = null;
    window.removeEventListener("keydown", onKeyDown);
    window.removeEventListener("focus", onReturn);
  };
}
