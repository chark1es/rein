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
 * only to where the dialog fell back to), focus moves to the control that now follows the row in tab order, or else
 * the one before. The neighbours are looked up again after the update, since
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
    nextAfterRow(before, after)?.focus();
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
/** What a control belongs to: focus lost in one is given back inside it, or not at all. */
const AREA = `${DIALOG}, main, nav, aside`;
const TYPED_IN =
  'input:not([type="button"], [type="checkbox"], [type="radio"], [type="submit"], [type="reset"]), textarea, select, [contenteditable=""], [contenteditable="true"]';
/** How long a control may stay busy and still get the focus back. */
const BUSY_MS = 30_000;

/** The first control after `before` inside `root`, else the last one ahead of it. */
function controlNear(root: Element, before: Node | null): HTMLElement | undefined {
  // Never a field: a phone would raise its keyboard, and typing would land in it.
  const all = tabbables(root).filter((el) => !el.matches(TYPED_IN));
  if (!before) return all[0];
  const after = all.find(
    (el) =>
      !before.contains(el) &&
      (before.compareDocumentPosition(el) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0,
  );
  return after ?? all.at(-1);
}

/**
 * Keeps the keyboard's place when the control that has the focus goes busy or
 * away (ADR-299): Save disables itself, Cancel takes its form with it, and the
 * browser drops the focus on the page, where Escape no longer reaches the
 * dialog and Tab starts over. One watcher for the whole app; new code that can
 * stay focusable while busy should still prefer `aria-disabled`.
 *
 * - A control that was disabled gets the focus back once it works again. In a
 *   dialog the dialog holds it meanwhile, so Escape works.
 * - A control that went away after the person used it hands the focus to the one
 *   now in its place, or the nearest in the same dialog, page or panel; with
 *   none, a dialog takes it itself.
 *
 * It never takes focus the person, or the screen's own code, put somewhere: any
 * focus or press since the loss ends it. Nor does it act while Enter or Space is
 * held, or the key's repeat would press the next control.
 */
export function keepFocus(): () => void {
  let last: HTMLElement | null = null;
  /** The last control's dialog, page or panel, and whether it is a menu's. */
  let area: Element | null = null;
  let inMenu = false;
  /** The person pressed it (or Escape in it) since it got the focus. */
  let used = false;
  let held = false;
  let frame = 0;
  /** What to do once nothing is held, for the loss being handled. */
  let pending: (() => void) | null = null;
  /** The control waiting to work again, and where the focus waits with it. */
  let busy: { el: HTMLElement; at: Element | null; since: number } | null = null;
  let placing = false;

  const lost = () => {
    const active = document.activeElement;
    return focusLost() || (active === last && last?.matches(":disabled") === true);
  };
  const place = (el: HTMLElement) => {
    placing = true;
    el.focus({ preventScroll: true });
    placing = false;
  };
  const holdInDialog = (): Element | null => {
    const dialog = area?.isConnected && area.matches(DIALOG) ? (area as HTMLElement) : null;
    if (!dialog) return null;
    if (!dialog.hasAttribute("tabindex")) dialog.tabIndex = -1;
    place(dialog);
    return dialog;
  };
  const settle = () => {
    if (held || !pending) return;
    const run = pending;
    pending = null;
    run();
  };
  const soon = (run: () => void) => {
    pending = run;
    cancelAnimationFrame(frame);
    // A frame: the screen's own code puts the focus where it wants it first.
    frame = requestAnimationFrame(settle);
  };

  /** The control works again: give it the focus back, if it is still nobody's. */
  const back = () => {
    const now = busy;
    if (!now || now.el.matches(":disabled")) return;
    busy = null;
    const unclaimed = lost() || document.activeElement === now.at;
    const coarse = now.el.matches(TYPED_IN) && window.matchMedia?.("(pointer: coarse)").matches;
    if (!now.el.isConnected || !unclaimed || coarse || Date.now() - now.since > BUSY_MS) return;
    // Watched again from here, as any control that takes the focus is.
    now.el.focus({ preventScroll: true });
  };

  const observer = new MutationObserver((records) => {
    if (busy && !busy.el.isConnected) busy = null;
    if (busy) {
      if (!busy.el.matches(":disabled")) soon(back);
      return;
    }
    const el = last;
    if (!el || inMenu) return;
    if (el.isConnected) {
      if (!el.matches(":disabled") || !lost()) return;
      soon(() => {
        if (el !== last || !el.isConnected || !lost()) return;
        // Busy for less than a frame: it works again already.
        if (!el.matches(":disabled")) return place(el);
        busy = { el, at: null, since: Date.now() };
        busy.at = holdInDialog();
      });
      return;
    }
    if (!used || !lost()) return;
    const gone = records.find((record) =>
      Array.from(record.removedNodes).some((node) => node.contains(el)),
    );
    if (!gone) return;
    const { target, previousSibling } = gone;
    soon(() => {
      if (el !== last || !lost()) return;
      last = null;
      if (!area?.isConnected || !(target instanceof Element)) return;
      let near: HTMLElement | undefined;
      let before: Node | null = previousSibling?.isConnected ? previousSibling : null;
      // From where it stood outwards, never out of its dialog, page or panel.
      for (let at: Element | null = target; at && area.contains(at); at = at.parentElement) {
        if (at.isConnected) near = controlNear(at, before);
        if (near) break;
        before = at;
      }
      if (near) near.focus({ preventScroll: true });
      else holdInDialog();
    });
  });

  const onFocusIn = (event: FocusEvent) => {
    const target = event.target;
    if (placing || !(target instanceof HTMLElement) || target === document.body) return;
    pending = null;
    busy = null;
    last = target;
    used = false;
    area = target.closest(AREA);
    inMenu = target.closest(MENU) !== null;
    observer.disconnect();
    observer.observe(target, { attributes: true, attributeFilter: ["disabled"] });
    // Its ancestors' own children only: a reply streaming beside it says nothing.
    for (let at = target.parentElement; at; at = at.parentElement) {
      observer.observe(at, { childList: true, attributes: true, attributeFilter: ["disabled"] });
    }
  };
  const inLast = (target: EventTarget | null) =>
    last !== null && target instanceof Node && last.contains(target);
  const onPointerDown = (event: Event) => {
    if (inLast(event.target)) return;
    // Pressed somewhere else, even on nothing: the person has moved on.
    pending = null;
    busy = null;
    last = null;
  };
  const onClick = (event: Event) => {
    if (inLast(event.target)) used = true;
  };
  const onKeyDown = (event: KeyboardEvent) => {
    const presses = event.key === "Enter" || event.key === " ";
    if (presses) held = true;
    if ((presses || event.key === "Escape") && inLast(event.target)) used = true;
  };
  const release = () => {
    held = false;
    settle();
  };

  document.addEventListener("focusin", onFocusIn, true);
  document.addEventListener("pointerdown", onPointerDown, true);
  document.addEventListener("click", onClick, true);
  document.addEventListener("keydown", onKeyDown, true);
  document.addEventListener("keyup", release, true);
  window.addEventListener("blur", release);
  return () => {
    cancelAnimationFrame(frame);
    observer.disconnect();
    document.removeEventListener("focusin", onFocusIn, true);
    document.removeEventListener("pointerdown", onPointerDown, true);
    document.removeEventListener("click", onClick, true);
    document.removeEventListener("keydown", onKeyDown, true);
    document.removeEventListener("keyup", release, true);
    window.removeEventListener("blur", release);
  };
}
