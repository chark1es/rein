/**
 * Keeps the app above the on-screen keyboard, on the phone app and in a
 * mobile browser.
 *
 * iOS and newer Android WebViews lay the page out behind the keyboard: only
 * the visual viewport shrinks, `100dvh` does not, and iOS pans the whole page
 * to show the field. So this measures what the keyboard covers and puts it on
 * `<html>` as `--rein-keyboard`, which the root and every fixed surface take
 * off their height. Where the window itself shrank (the Android app's own
 * inset handling in `MainActivity`), nothing is covered, the variable stays
 * unset, and nothing is taken off twice.
 *
 * `data-keyboard="open"` says a whole keyboard is up, either way: the tab bar
 * leaves and the bottom safe area collapses (quiet.css). `data-keyboard-tight`
 * says that little is left over it, as on a small or turned phone: only the box
 * being typed in stays. `data-typing` is on the field and everything around it,
 * for rules that ask where the typing is. They must not ask `:focus-within`:
 * iOS takes the focus off the field as a button is tapped, before the click,
 * and a button that moves or goes then never hears it.
 *
 * Inert on a desktop: no listener, no attribute, no variable.
 */

import { isTouchPrimary, KEYBOARD_THRESHOLD } from "@/lib/softwareKeyboard";

/** Told on `window` after the layout has made room, or taken it back. */
export const KEYBOARD_CHANGE_EVENT = "rein-keyboard-change";

/** Less than this is a browser bar moving, not a keyboard or its toolbar. */
const MIN_COVERED = 40;

/** Only sent by shells trialling docked keyboard motion (ADR-304). */
const KEYBOARD_WILL_CHANGE = "rein-keyboard-will-change";
const CURVES = ["ease-in-out", "ease-in", "ease-out", "linear"];
type Prediction = {
  inset: number;
  dock: HTMLElement;
  duration: number;
  easing: string;
};
/**
 * Less than this over the keyboard has no room for more than the box typed in.
 * A phone's layout stacks more over it: a wrapped title, larger controls.
 */
const TIGHT_ROOM = 320;
const TIGHT_ROOM_PHONE = 400;
/** Drawn over the page with room of its own, so the page under it need not give any. */
const POPUP = '[role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"]';
/** Up to this width the phone layout is shown (`useIsPhone`). */
const PHONE_MAX_WIDTH = 639;
/** Room kept around the focused field when it is scrolled into sight. */
const REVEAL_MARGIN = 12;
/** Pans undone in a row before leaving WebKit to it, so the two never fight. */
const MAX_PAN_UNDOS = 8;

export type KeyboardState = {
  /** CSS px of the layout the keyboard covers. */
  inset: number;
  /** A whole keyboard is up, whether it covers the layout or shrank it. */
  open: boolean;
};

export type KeyboardMetrics = {
  /** The focus is in something a person types in. */
  editing: boolean;
  /** `innerHeight`: what `100dvh` is. */
  height: number;
  /** `innerHeight` before the keyboard, at this width. */
  restHeight: number;
  viewport: { height: number; scale: number };
};

const CLOSED: KeyboardState = { inset: 0, open: false };

export function keyboardState(metrics: KeyboardMetrics, previous: KeyboardState): KeyboardState {
  const { editing, height, restHeight, viewport } = metrics;
  if (!editing || viewport.height <= 0) return CLOSED;
  // A pinch zoom shrinks the viewport too, and says nothing about the keyboard.
  if (Math.abs(viewport.scale - 1) > 0.01) return previous;
  const covered = Math.round(height - viewport.height);
  const inset = covered >= MIN_COVERED ? covered : 0;
  const shrunk = Math.max(0, restHeight - height);
  return { inset, open: inset + shrunk > KEYBOARD_THRESHOLD };
}

type Span = { top: number; bottom: number };

/** How far to scroll `area` down (negative: up) for `box` to show, moving as little as possible. */
export function revealDelta(box: Span, area: Span): number {
  const past = box.bottom + REVEAL_MARGIN - area.bottom;
  const above = box.top - REVEAL_MARGIN - area.top;
  // Never past its own top, when it is taller than the area.
  if (past > 0) return Math.max(0, Math.min(past, above));
  return Math.min(0, above);
}

const NO_KEYBOARD_INPUTS = new Set([
  "button",
  "checkbox",
  "color",
  "file",
  "image",
  "radio",
  "range",
  "reset",
  "submit",
]);

/** The focused element, when typing in it brings up a keyboard. */
function focusedField(doc: Document): HTMLElement | null {
  let active = doc.activeElement;
  while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
  if (active instanceof HTMLInputElement) {
    return NO_KEYBOARD_INPUTS.has(active.type) ? null : active;
  }
  if (active instanceof HTMLTextAreaElement || active instanceof HTMLIFrameElement) return active;
  return active instanceof HTMLElement && active.isContentEditable ? active : null;
}

/** The caret's line in a textarea, measured on a hidden copy of its text. */
function textareaCaret(field: HTMLTextAreaElement): Span {
  const computed = getComputedStyle(field);
  const copy = document.createElement("div");
  for (const property of [
    "font-family",
    "font-size",
    "font-style",
    "font-weight",
    "letter-spacing",
    "line-height",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
  ]) {
    copy.style.setProperty(property, computed.getPropertyValue(property));
  }
  Object.assign(copy.style, {
    position: "absolute",
    top: "0",
    left: "0",
    visibility: "hidden",
    boxSizing: "border-box",
    width: `${field.clientWidth}px`,
    whiteSpace: "pre-wrap",
    overflowWrap: "break-word",
  });
  const caret = field.selectionEnd;
  const rest = document.createElement("span");
  rest.textContent = field.value.slice(caret) || ".";
  copy.append(field.value.slice(0, caret), rest);
  document.body.append(copy);
  const offset = rest.offsetTop;
  copy.remove();
  const top = field.getBoundingClientRect().top + field.clientTop + offset - field.scrollTop;
  return { top, bottom: top + (Number.parseFloat(computed.lineHeight) || 20) };
}

/**
 * What must show: the field, with its composer's Send, or only the caret's line
 * when the field is taller than the room.
 */
function revealTarget(field: HTMLElement, room: number): Span | null {
  const composer = field.closest(".q-composer")?.getBoundingClientRect();
  if (composer && composer.height + 2 * REVEAL_MARGIN <= room) return composer;
  const box = field.getBoundingClientRect();
  if (box.height + 2 * REVEAL_MARGIN <= room) return box;
  if (field instanceof HTMLTextAreaElement) return textareaCaret(field);
  const selection = document.getSelection();
  if (!selection || selection.rangeCount === 0) return null;
  const caret = selection.getRangeAt(0).getBoundingClientRect();
  return caret.height > 0 ? caret : null;
}

/**
 * Scrolls the field into sight inside the scrollers that hold it. Not
 * `scrollIntoView`: that also scrolls the page and boxes that only clip.
 */
function revealField(field: HTMLElement, visibleBottom: number): void {
  if (field instanceof HTMLIFrameElement) return;
  // A box made shorter to fit keeps the line being typed on.
  if (field instanceof HTMLTextAreaElement && field.scrollHeight > field.clientHeight) {
    const box = field.getBoundingClientRect();
    const caret = textareaCaret(field);
    if (caret.bottom > box.bottom) field.scrollTop += caret.bottom - box.bottom;
    else if (caret.top < box.top) field.scrollTop -= box.top - caret.top;
  }
  for (let area = field.parentElement; area; area = area.parentElement) {
    // A sheet's own scroller is how it is dragged; UI SDK places the sheet.
    if (area === document.body || area.matches("[data-driver]")) return;
    if (area.scrollHeight <= area.clientHeight) continue;
    if (!/auto|scroll/.test(getComputedStyle(area).overflowY)) continue;
    const frame = area.getBoundingClientRect();
    const top = Math.max(0, frame.top);
    const bottom = Math.min(frame.bottom, visibleBottom);
    const target = bottom > top ? revealTarget(field, bottom - top) : null;
    if (!target) return;
    const delta = revealDelta(target, { top, bottom });
    if (delta !== 0) area.scrollTop += delta;
  }
}

/** CSS px of the window the keyboard covers now, for what is placed in script. */
export function keyboardCover(): number {
  const cover = document.documentElement.style.getPropertyValue("--rein-keyboard");
  return Number.parseFloat(cover) || 0;
}

/** Starts following the keyboard. Returns the undo, for tests. */
export function bootKeyboardInset(): () => void {
  const viewport = typeof window === "undefined" ? null : window.visualViewport;
  if (!viewport || !isTouchPrimary()) return () => undefined;
  const root = document.documentElement;
  let state = CLOSED;
  let rest = { width: window.innerWidth, height: window.innerHeight };
  let room = window.innerHeight;
  let field: HTMLElement | null = null;
  /** What carries `data-typing`: the field typed in and all it sits in. */
  let marked: Element[] = [];
  let resized = false;
  let touching = false;
  let panUndos = 0;
  let frame: number | null = null;
  let prediction: Prediction | null = null;
  let settle: number | undefined;
  let slides: Animation[] = [];

  const cancelMotion = () => {
    prediction = null;
    window.clearTimeout(settle);
    for (const slide of slides) slide.cancel();
    slides = [];
  };

  const apply = (next: KeyboardState) => {
    if (next.inset === state.inset && next.open === state.open) return;
    if (next.inset > 0) root.style.setProperty("--rein-keyboard", `${next.inset}px`);
    else root.style.removeProperty("--rein-keyboard");
    if (next.open) root.setAttribute("data-keyboard", "open");
    else root.removeAttribute("data-keyboard");
    state = next;
    panUndos = 0;
    window.dispatchEvent(new Event(KEYBOARD_CHANGE_EVENT));
  };

  const markTyping = (focused: HTMLElement | null) => {
    if (focused === (marked[0] ?? null)) return;
    for (const element of marked) element.removeAttribute("data-typing");
    marked = [];
    for (let at: Element | null = focused; at && at !== document.body; at = at.parentElement) {
      at.setAttribute("data-typing", "");
      marked.push(at);
    }
  };

  // The layout already ends above the keyboard, so the pan WebKit made to
  // show the field only pushes the header off the screen.
  const undoPan = () => {
    if (touching || state.inset === 0 || panUndos >= MAX_PAN_UNDOS) return;
    if (Math.abs(viewport.scale - 1) > 0.01 || viewport.pageTop < 1) return;
    panUndos += 1;
    window.scrollTo(0, 0);
  };

  const update = () => {
    frame = null;
    const focused = focusedField(document);
    const width = window.innerWidth;
    const height = window.innerHeight;
    // The window's own size, without a keyboard: the last one seen while
    // nothing was being typed in. A focus change alone never lowers it, since
    // the keyboard can still be up then.
    if (
      prediction &&
      (width !== rest.width ||
        Math.abs(viewport.scale - 1) > 0.01 ||
        !prediction.dock.isConnected ||
        (focused && !prediction.dock.contains(focused)) ||
        (!focused && prediction.inset > 0))
    ) {
      cancelMotion();
    }
    if (width !== rest.width) {
      // Turned while the keyboard keeps the Android app's window short: the
      // sides have swapped, so the full height is what the width was.
      const turned =
        focused !== null &&
        state.open &&
        state.inset === 0 &&
        Math.abs(width - rest.height) < KEYBOARD_THRESHOLD;
      rest = { width, height: turned ? Math.max(height, rest.width) : height };
    } else if ((resized && !focused) || height > rest.height) rest = { width, height };
    resized = false;

    const measured = keyboardState(
      {
        editing: focused !== null,
        height,
        restHeight: rest.height,
        viewport: { height: viewport.height, scale: viewport.scale },
      },
      state,
    );
    // WebKit can report the old or an intermediate viewport until the
    // keyboard settles. During the slide the dock has its final layout.
    const motion = prediction;
    const next = motion ? { inset: motion.inset, open: motion.inset > 0 } : measured;
    const delta = next.inset - state.inset;
    const needed = width <= PHONE_MAX_WIDTH ? TIGHT_ROOM_PHONE : TIGHT_ROOM;
    const tight = next.open && height - next.inset < needed && !focused?.closest(POPUP);
    root.toggleAttribute("data-keyboard-tight", tight);
    markTyping(focused);
    apply(next);
    undoPan();

    // Once per keyboard or focus change, never while typing.
    const left = height - state.inset;
    const up = state.open || state.inset > 0;
    if (focused && up && (left < room || focused !== field)) revealField(focused, left);
    room = left;
    field = focused;
    if (motion && delta !== 0) {
      const stream = motion.dock.parentElement?.querySelector<HTMLElement>(":scope > .q-stream");
      for (const element of [motion.dock, stream]) {
        if (!element) continue;
        slides.push(
          element.animate(
            [{ transform: `translateY(${delta}px)` }, { transform: "translateY(0)" }],
            { duration: motion.duration, easing: motion.easing },
          ),
        );
      }
    }
  };

  const schedule = () => {
    frame ??= requestAnimationFrame(update);
  };
  const onWillChange = (event: Event) => {
    cancelMotion();
    schedule();
    const detail = (event as CustomEvent).detail;
    if (!detail || touching || Math.abs(viewport.scale - 1) > 0.01) return;
    const { height, durationMs, curve } = detail;
    if (!Number.isFinite(durationMs) || durationMs <= 0 || durationMs > 1000) return;
    if (!Number.isFinite(height) || height >= window.innerHeight) return;
    if (height !== 0 && height <= KEYBOARD_THRESHOLD) return;
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const focused = focusedField(document);
    const dock = (focused ?? (height === 0 ? field : null))?.closest<HTMLElement>(".q-dock");
    if (!dock?.isConnected || typeof dock.animate !== "function") return;
    prediction = {
      inset: height,
      dock,
      duration: Math.min(200, durationMs),
      easing: (Number.isInteger(curve) && CURVES[curve]) || "ease-in-out",
    };
    // Even if a dismissal was cancelled or WebKit sent no final event,
    // return to the ordinary viewport measurement.
    settle = window.setTimeout(() => {
      cancelMotion();
      schedule();
    }, durationMs + 50);
  };
  const onResize = () => {
    resized = true;
    schedule();
  };
  const onTouchStart = () => {
    touching = true;
    if (prediction) {
      cancelMotion();
      schedule();
    }
  };
  const onTouchEnd = (event: TouchEvent) => {
    if (event.touches.length > 0) return;
    touching = false;
    panUndos = 0;
    if (state.inset > 0) schedule();
  };
  const passive = { capture: true, passive: true } as const;
  viewport.addEventListener("resize", schedule);
  viewport.addEventListener("scroll", schedule);
  window.addEventListener("resize", onResize);
  window.addEventListener(KEYBOARD_WILL_CHANGE, onWillChange);
  document.addEventListener("focusin", schedule);
  document.addEventListener("focusout", schedule);
  document.addEventListener("touchstart", onTouchStart, passive);
  document.addEventListener("touchend", onTouchEnd, passive);
  document.addEventListener("touchcancel", onTouchEnd, passive);
  return () => {
    viewport.removeEventListener("resize", schedule);
    viewport.removeEventListener("scroll", schedule);
    window.removeEventListener("resize", onResize);
    window.removeEventListener(KEYBOARD_WILL_CHANGE, onWillChange);
    cancelMotion();
    document.removeEventListener("focusin", schedule);
    document.removeEventListener("focusout", schedule);
    document.removeEventListener("touchstart", onTouchStart, passive);
    document.removeEventListener("touchend", onTouchEnd, passive);
    document.removeEventListener("touchcancel", onTouchEnd, passive);
    if (frame !== null) cancelAnimationFrame(frame);
    root.removeAttribute("data-keyboard-tight");
    markTyping(null);
    apply(CLOSED);
  };
}
