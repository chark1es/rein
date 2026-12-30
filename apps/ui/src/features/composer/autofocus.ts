/**
 * When a message box may take the focus by itself (ADR-295): when a person
 * opens a thread or a side chat, and when they start typing with the focus
 * nowhere. It never takes it from something that uses the keyboard: a field,
 * a terminal, a dialog, a menu, an approval, an embedded page, or a control
 * reached with the keys.
 */
import { isAltGraph } from "@/lib/keybindings";

/** How long after a press or a key something that opens still answers it, in ms. */
export const PERSON_MS = 1_500;
/** How long an opened thread waits for the palette or menu it was picked in to close. */
const CLOSING_MS = 600;

/** What the person did last, and whether focus came to its place by a pointer. */
const person = { at: Number.NEGATIVE_INFINITY, pointer: false, focusedByPointer: false };

if (typeof document !== "undefined") {
  const note = (pointer: boolean) => () => {
    person.at = performance.now();
    person.pointer = pointer;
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
  document.addEventListener(
    "focusin",
    () => {
      person.focusedByPointer = person.pointer;
    },
    quiet,
  );
}

/** A dialog, menu or list open over the page. */
export const OPEN_LAYER =
  '[aria-modal="true"], :is([role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"])[data-open]';
/** An approval's card whose shortcuts work: it needs no caret beside it. */
const WAITS = "[data-approval-answerable]";
/** Whatever has focus in here is using it. */
const HOLDS =
  'input, textarea, select, [contenteditable=""], [contenteditable="true"], iframe, webview, .terminal-surface, [role="dialog"], [role="alertdialog"], [role="menu"], .q-ask';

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
 * Sends what the person types to `field` while nothing else holds focus: the
 * box takes it before the character lands, so the browser writes it there.
 * A button in the thread that a click left focused holds nothing. Returns the
 * undo.
 */
export function typeInto(field: () => HTMLTextAreaElement | null): () => void {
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
  window.addEventListener("keydown", onKeyDown);
  return () => window.removeEventListener("keydown", onKeyDown);
}
