const TABBABLE =
  'a[href], button, input, select, textarea, summary, [contenteditable=""], [contenteditable="true"], [tabindex]';

/** The elements Tab visits inside `root`, in document order. */
export function tabbables(root: ParentNode): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(TABBABLE)).filter(
    (el) =>
      el.tabIndex >= 0 &&
      !el.matches(":disabled") &&
      !el.closest("[inert], [hidden]") &&
      (typeof el.checkVisibility !== "function" || el.checkVisibility()),
  );
}

function focusLost(): boolean {
  const active = document.activeElement;
  return !active || active === document.body || !active.isConnected;
}

const DIALOG = "[role='dialog'], [role='alertdialog']";
let stopWatching: (() => void) | undefined;

/**
 * Notes the first element focus lands on outside a dialog from now on: where
 * a closing dialog put it when its trigger could not take focus back. Only
 * the latest call watches.
 */
function watchFallback() {
  stopWatching?.();
  let fallback: Element | null = null;
  const onFocusIn = (event: FocusEvent) => {
    const target = event.target;
    if (fallback || !(target instanceof Element) || target.closest(DIALOG)) return;
    fallback = target;
  };
  document.addEventListener("focusin", onFocusIn, true);
  const stop = () => {
    document.removeEventListener("focusin", onFocusIn, true);
    if (stopWatching === stop) stopWatching = undefined;
  };
  stopWatching = stop;
  return {
    /** Focus is nowhere, or still where the dialog's fallback put it. */
    unclaimed: () => focusLost() || document.activeElement === fallback,
    stop,
  };
}

/**
 * Remembers where `trigger` sits in tab order before an action that may remove
 * it (and the row around it). Call the result once the action has finished.
 * If the trigger is still there (the action failed or kept the row), focus
 * goes back to it: it was disabled while the action ran, so the dialog closing
 * put focus somewhere else. That only happens while focus is still nowhere or
 * where the dialog fell back to, never after the person moved it. If the trigger is gone and focus went with it (or
 * only to where the dialog fell back to), focus moves to the place of the control that now follows the row in tab order, or else
 * the one before (`focusPlace`: never onto that control). The neighbours are looked up again after the update, since
 * it may have replaced them.
 */
export function rememberNeighbours(trigger: HTMLElement): () => Promise<void> {
  const row = trigger.closest<HTMLElement>("tr, li, [role='row']") ?? trigger;
  const all = tabbables(document.body);
  const at = all.indexOf(trigger);
  const outsideRow = (el: HTMLElement) => !row.contains(el);
  const after = at === -1 ? [] : all.slice(at + 1).filter(outsideRow);
  const before = at === -1 ? [] : all.slice(0, at).filter(outsideRow).reverse();
  const focus = watchFallback();
  return async () => {
    await new Promise((resolve) => requestAnimationFrame(resolve));
    focus.stop();
    if (trigger.isConnected) {
      // A busy flag can clear a render after the action settles; wait a few frames for it.
      for (let frame = 0; frame < 5 && trigger.matches(":disabled"); frame++) {
        await new Promise((resolve) => requestAnimationFrame(resolve));
      }
      if (!trigger.isConnected || trigger.matches(":disabled")) return;
      // Leave focus alone if the person moved it while the action ran.
      if (focus.unclaimed()) trigger.focus();
      return;
    }
    if (!focus.unclaimed()) return;
    const near = nextAfterRow(before, after);
    // The row or group it is in, not the control: in a list of devices that is
    // the next one's Revoke. Tab goes on to it.
    focusPlace(near?.closest("tr, li, [role='row']") ?? near ?? null);
  };
}

/**
 * The control now following the removed row: the first tabbable after the
 * nearest earlier control that survived, else an original later control that
 * survived, else that earlier control itself.
 */
function nextAfterRow(before: HTMLElement[], after: HTMLElement[]): HTMLElement | undefined {
  const now = tabbables(document.body);
  const anchor = before.find((el) => now.includes(el));
  const next = anchor ? now[now.indexOf(anchor) + 1] : undefined;
  return next ?? after.find((el) => now.includes(el)) ?? anchor;
}

const MENU = "[role='menu'], [role='listbox']";
/** What a control belongs to: focus lost in one is kept inside it, or not at all. */
const AREA = `${DIALOG}, main, nav, aside`;
/** Anything Enter or Space could act on. */
const CONTROL =
  "a[href], button, summary, input, select, textarea, [tabindex]:not([tabindex='-1']), [role='button'], [role='link'], [role='option'], [role='tab']";
const TYPED_IN =
  'input:not([type="button"], [type="checkbox"], [type="image"], [type="radio"], [type="submit"], [type="reset"]), textarea, select, [contenteditable=""], [contenteditable="true"]';
/**
 * The only controls that get the focus back: fields, and switches that show what
 * they set. Never a button. It may approve, deny, send, merge, delete or revert,
 * and it may by then belong to another request than the one the person was on.
 */
const GIVEN_BACK = `${TYPED_IN}, input[type="checkbox"], input[type="radio"], [role="switch"], [role="checkbox"]`;
/** How long a field may stay busy and still get the focus back. */
const BUSY_MS = 30_000;

/**
 * Puts the focus on the place `from` is in, never on a control: the nearest
 * element around it that Enter and Space do nothing to. Tab goes on from there
 * and Escape still reaches the dialog. Returns it, or null when there is none.
 */
export function focusPlace(from: Element | null, within?: Element | null): HTMLElement | null {
  let at = from;
  for (let control = at?.closest(CONTROL); control; control = at?.closest(CONTROL)) {
    at = control.parentElement;
  }
  if (within && (!at || !within.contains(at))) at = within;
  if (!(at instanceof HTMLElement) || at === document.body || !at.isConnected) return null;
  const place = at;
  if (!place.hasAttribute("tabindex")) {
    place.tabIndex = -1;
    // No ring around half a page (globals.css): the place is not a control.
    place.dataset.focusPlace = "";
    const leave = () => {
      // The window went to the back; the focus is still here.
      if (document.activeElement === place) return;
      place.removeEventListener("blur", leave);
      place.removeAttribute("tabindex");
      delete place.dataset.focusPlace;
    };
    place.addEventListener("blur", leave);
  }
  place.focus({ preventScroll: true });
  return place;
}

/** What Enter or Space presses, and so could answer, send or delete something. */
const PRESSED =
  'a[href], summary, [role="button"], [role="link"], button:not([role="switch"], [role="checkbox"], [role="radio"], [role="tab"]), input:is([type="button"], [type="submit"], [type="reset"], [type="image"])';

/** Whether `el` is a button or a link: the focus is not given back to one. */
export function isPressed(el: Element): boolean {
  return el.matches(PRESSED);
}

/**
 * Gives the focus back to whatever had it, for code that cannot know what that
 * was. Never to a button, which may be an answer (ADR-322): then its place gets
 * the focus. Returns what has it, or null when `el` is gone.
 */
export function focusBack(el: HTMLElement | null): HTMLElement | null {
  if (!el?.isConnected) return null;
  if (isPressed(el)) return focusPlace(el);
  el.focus({ preventScroll: true });
  return el;
}

/**
 * Gives the focus back to the control that opened a dialog, as every dialog
 * does; but from a request's card not to one of its answers.
 */
export function focusOpener(opener: HTMLElement): void {
  if (opener.closest(".q-ask")) focusBack(opener);
  else opener.focus({ preventScroll: true });
}

/** What tells a field from another one drawn in the same element. */
function identity(el: HTMLElement): string {
  return [el.getAttribute("aria-label"), el.id, el.getAttribute("name")].join("\u0000");
}

/**
 * Keeps the keyboard's place when the control that has the focus goes busy or
 * away (ADR-299): Save disables itself, Cancel takes its form with it, and the
 * browser drops the focus on the page, where Escape no longer reaches the
 * dialog and Tab starts over. One watcher for the whole app; new code that can
 * stay focusable while busy should still prefer `aria-disabled`.
 *
 * The focus goes to the place the control was in (`focusPlace`), so Tab goes on
 * from there and nothing is pressed by accident. A field or a switch that was
 * only busy gets it back once it works again; a button never does, nor does any
 * other control take its turn.
 *
 * It never takes focus the person, or the screen's own code, put somewhere: any
 * focus or press since the loss ends it. Nor does it give anything back while
 * Enter or Space is held, or the key's repeat would press it. For the focus that
 * dialogs and menus give back themselves it holds the repeats off instead.
 */
export function keepFocus(): () => void {
  let last: HTMLElement | null = null;
  /** `last` is a place this put the focus on, not a control. */
  let placed = false;
  /** The last control's dialog, page or panel, and whether it is a menu's. */
  let area: Element | null = null;
  let inMenu = false;
  /** The person pressed it (or Escape in it) since it got the focus. */
  let used = false;
  /** The Enter and Space keys now down, by their own code, and whether Cmd was with them. */
  const held = new Map<string, boolean>();
  /** Where each of them was pressed: its repeats are for nothing else. */
  const pressedOn = new Map<string, EventTarget | null>();
  let frame = 0;
  /** The field waiting to work again, and the place that has the focus meanwhile. */
  let waiting: { el: HTMLElement; at: Element; name: string; since: number } | null = null;
  let placing = false;

  const lost = () => {
    const active = document.activeElement;
    return focusLost() || (active === last && last?.matches(":disabled") === true);
  };
  const next = (run: () => void) => {
    cancelAnimationFrame(frame);
    // A frame: the screen's own code puts the focus where it wants it first.
    frame = requestAnimationFrame(run);
  };

  /** The field works again: give it the focus back, if it is still nobody's. */
  const giveBack = () => {
    const now = waiting;
    if (!now || held.size > 0 || now.el.matches(":disabled")) return;
    waiting = null;
    if (!now.el.isConnected || !(lost() || document.activeElement === now.at)) return;
    if (identity(now.el) !== now.name || Date.now() - now.since > BUSY_MS) return;
    // Typing it again would raise a phone's keyboard once more.
    const coarse = window.matchMedia?.("(pointer: coarse)").matches === true;
    if (coarse && now.el.matches(TYPED_IN)) return;
    // Watched again from here, as any control that takes the focus is.
    now.el.focus({ preventScroll: true });
  };

  /** `from` is where the control is, or was. */
  const holdPlace = (control: HTMLElement, from: Element | null) =>
    next(() => {
      if (control !== last || !lost() || !area?.isConnected) return;
      placing = true;
      const at = focusPlace(from?.isConnected ? from : null, area);
      placing = false;
      if (!at) return;
      const busy = control.isConnected && control.matches(GIVEN_BACK);
      waiting = busy ? { el: control, at, name: identity(control), since: Date.now() } : null;
      last = at;
      placed = true;
      used = true;
      watch(busy ? control : at);
      // Busy for less than a frame: it works again already.
      if (busy && !control.matches(":disabled")) next(giveBack);
    });

  const observer = new MutationObserver((records) => {
    if (waiting && !waiting.el.isConnected) waiting = null;
    if (waiting && !waiting.el.matches(":disabled")) return next(giveBack);
    const el = last;
    if (!el || inMenu) return;
    if (el.isConnected) {
      if (el.matches(":disabled") && lost()) holdPlace(el, el.parentElement);
      return;
    }
    if (!used || !lost()) return;
    const gone = records.find((record) =>
      Array.from(record.removedNodes).some((node) => node.contains(el)),
    );
    if (gone?.target instanceof Element) holdPlace(el, gone.target);
  });
  const watch = (el: HTMLElement) => {
    observer.disconnect();
    observer.observe(el, { attributes: true, attributeFilter: ["disabled"] });
    // Its ancestors' own children only: a reply streaming beside it says nothing.
    for (let at = el.parentElement; at; at = at.parentElement) {
      observer.observe(at, { childList: true, attributes: true, attributeFilter: ["disabled"] });
    }
  };

  const forget = () => {
    cancelAnimationFrame(frame);
    waiting = null;
  };
  const onFocusIn = (event: FocusEvent) => {
    const target = event.target;
    if (placing || !(target instanceof HTMLElement) || target === document.body) return;
    forget();
    last = target;
    placed = false;
    used = false;
    area = target.closest(AREA);
    inMenu = target.closest(MENU) !== null;
    watch(target);
  };
  const inLast = (target: EventTarget | null) =>
    last !== null && target instanceof Node && last.contains(target);
  const onPointerDown = (event: Event) => {
    if (!placed && inLast(event.target)) return;
    // Pressed somewhere else, even on nothing: the person has moved on.
    forget();
    last = null;
  };
  const onClick = (event: Event) => {
    if (inLast(event.target)) used = true;
  };
  const presses = (event: KeyboardEvent) => event.key === "Enter" || event.key === " ";
  const onKeyDown = (event: KeyboardEvent) => {
    if (presses(event)) {
      const code = event.code || event.key;
      if (!event.repeat) pressedOn.set(code, event.target);
      else if (pressedOn.get(code) !== event.target) {
        // Held down while the focus came here (a dialog, a menu or a bar closed):
        // it was pressed for something else, and presses nothing here (ADR-322).
        event.preventDefault();
        event.stopImmediatePropagation();
        return;
      }
      held.set(code, event.metaKey);
    }
    if (event.key === "Meta") for (const code of held.keys()) held.set(code, true);
    if ((presses(event) || event.key === "Escape") && inLast(event.target)) used = true;
  };
  const onKeyUp = (event: KeyboardEvent) => {
    // Only the key itself ends its hold: a tap on Shift says nothing about Enter.
    if (presses(event)) pressedOn.delete(event.code || event.key);
    if (presses(event) && held.delete(event.code || event.key)) {
      if (waiting) next(giveBack);
      return;
    }
    // macOS never reports the release of a key let go while Cmd is down.
    if (event.key !== "Meta") return;
    for (const [code, withMeta] of held) if (withMeta) held.delete(code);
  };
  // A release in another window is never reported here.
  const onBlur = () => {
    held.clear();
    pressedOn.clear();
  };

  document.addEventListener("focusin", onFocusIn, true);
  document.addEventListener("pointerdown", onPointerDown, true);
  document.addEventListener("click", onClick, true);
  document.addEventListener("keydown", onKeyDown, true);
  document.addEventListener("keyup", onKeyUp, true);
  window.addEventListener("blur", onBlur);
  return () => {
    cancelAnimationFrame(frame);
    observer.disconnect();
    document.removeEventListener("focusin", onFocusIn, true);
    document.removeEventListener("pointerdown", onPointerDown, true);
    document.removeEventListener("click", onClick, true);
    document.removeEventListener("keydown", onKeyDown, true);
    document.removeEventListener("keyup", onKeyUp, true);
    window.removeEventListener("blur", onBlur);
  };
}
