/**
 * Whether the thread view keeps its newest output in sight.
 *
 * The stream follows its end by measurement: any size change of the scroller
 * (the composer growing under it, the keyboard) or of its content (a reply
 * revealing, an image decoding, a highlighted block swapping in) pins it to
 * the end again while it follows. It stops following on the reader's intent
 * (a wheel or finger moving up, Page Up, Home, an upward scroll it did not
 * make), never on a pixel threshold, so a small scroll up is not undone by
 * the next token. Going back to the end, End, or "Jump to latest" follows
 * again; standing near it does not, or a small scroll up would end nothing.
 *
 * A row the reader opens is growth they asked for, so it is not followed:
 * the row stays under the pointer (ADR-295).
 */

/** How close to the end, in px, counts as at the end. */
export const AT_END_PX = 8;
/** How long after a pin its scroll events are taken as its own, in ms. */
export const PIN_SETTLE_MS = 250;

/**
 * The least step of a scrollbar, in pixels of the screen. What a browser rounds a
 * place by is at most half of one.
 */
const NUDGE_SCREEN_PX = 0.75;
/** How soon a second such step has to follow, in ms. */
const NUDGE_MS = 1_000;

/** How far one drag scrolls back, in px, before the phone's keyboard closes. */
export const KEYBOARD_CLOSE_PX = 16;

/** What a key press means for following: leave the end, go to it, or neither. */
export type FollowKeyIntent = "leave" | "end" | null;

/** Whether keys pressed in this element type text instead of scrolling. */
function isEditable(target: EventTarget | null): boolean {
  if (typeof HTMLElement === "undefined" || !(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  const tag = target.tagName;
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT";
}

/** What a key pressed inside the stream means for following its end. */
export function keyIntent(
  event: Pick<KeyboardEvent, "key" | "shiftKey" | "target">,
): FollowKeyIntent {
  if (isEditable(event.target)) return null;
  switch (event.key) {
    case "PageUp":
    case "Home":
    case "ArrowUp":
      return "leave";
    case " ":
      return event.shiftKey ? "leave" : null;
    case "End":
      return "end";
    default:
      return null;
  }
}

const SCROLL_KEYS = new Set(["PageUp", "PageDown", "Home", "End", "ArrowUp", "ArrowDown", " "]);

/** Whether a key pressed inside the stream scrolls it. */
export function scrollsByKey(event: Pick<KeyboardEvent, "key" | "target">): boolean {
  return SCROLL_KEYS.has(event.key) && !isEditable(event.target);
}

/**
 * The control in `root` that opens or closes something in place, and whether
 * this press opens it. A button that opens a menu grows nothing.
 */
function disclosure(target: EventTarget | null, root: Element): { opens: boolean } | null {
  if (typeof Element === "undefined" || !(target instanceof Element)) return null;
  const control = target.closest("[aria-expanded], summary");
  if (!control || !root.contains(control) || control.hasAttribute("aria-haspopup")) return null;
  const parent = control.parentElement;
  const open =
    control.getAttribute("aria-expanded") === "true" ||
    (control.tagName === "SUMMARY" && (parent?.hasAttribute("open") ?? false));
  return { opens: !open };
}

/** Closes the phone's keyboard, wherever the caret is. */
function closeKeyboard(): void {
  if (document.documentElement.dataset.keyboard !== "open") return;
  const field = document.activeElement;
  if (field instanceof HTMLElement && isEditable(field)) field.blur();
}

type FollowOptions = {
  /** Scrolls to the end. */
  pin: () => void;
  /** Stops a pin still settling, so it does not pull against the reader. */
  cancel: () => void;
  /** Told when following starts or stops. */
  onChange: (following: boolean) => void;
  now?: () => number;
};

/** The follow state of one mounted stream. */
export class StreamFollow {
  following: boolean;
  private readonly options: FollowOptions;
  private element: HTMLElement | null = null;
  private lastTop = 0;
  /** How far the end was below the reader at the last scroll. */
  private lastToEnd = 0;
  private settleUntil = 0;
  /** Where the last pin left the scroller, and where its end was. */
  private pinned: { top: number; end: number } | null = null;
  /** The last step up of about a pixel, and the pin it went up from. */
  private nudged: { pin: object; at: number } | null = null;
  private frame: number | null = null;
  private touchY: number | null = null;
  /** Where this drag began, until it has closed the keyboard. */
  private dragTop: number | null = null;
  /** A row was just opened: nothing pins until its growth is laid out. */
  private opening: number | null = null;

  constructor(following: boolean, options: FollowOptions) {
    this.following = following;
    this.options = options;
  }

  private now(): number {
    return this.options.now?.() ?? performance.now();
  }

  /**
   * Listens to the scroller and watches the sizes that move its end: the
   * scroller itself and each element in `content`. Returns the undo.
   */
  attach(element: HTMLElement, content: readonly Element[]): () => void {
    this.element = element;
    this.lastTop = element.scrollTop;
    this.lastToEnd = element.scrollHeight - element.clientHeight - element.scrollTop;
    // In the capture phase, before the virtualizer hears of the scroll and
    // measures the rows it brought in: their sizes must find the reader gone.
    // A scroller inside the thread is caught there too, and is not this one.
    const onScroll = (event: Event) => {
      if (event.target === element) this.onScroll();
    };
    const onWheel = (event: WheelEvent) => {
      if (event.deltaY < 0) this.leaveIfCanScrollUp(event.target);
    };
    const onTouchStart = (event: TouchEvent) => {
      this.touchY = event.touches[0]?.clientY ?? null;
      // A drag in a field moves its text or its selection.
      this.dragTop = isEditable(event.target) ? null : element.scrollTop;
    };
    const onTouchMove = (event: TouchEvent) => {
      const y = event.touches[0]?.clientY;
      if (y === undefined) return;
      // A finger moving down drags the content down: back up the thread. Measured
      // from the highest place it had, so a slow one counts as well.
      if (this.touchY !== null && y > this.touchY + 2) {
        this.leaveIfCanScrollUp(event.target);
        this.touchY = y;
      } else this.touchY = Math.min(y, this.touchY ?? y);
      // Reading back: the keyboard would keep half of a phone's screen.
      if (this.dragTop !== null && this.dragTop - element.scrollTop > KEYBOARD_CLOSE_PX) {
        this.dragTop = null;
        closeKeyboard();
      }
    };
    const onTouchEnd = () => {
      this.touchY = null;
      this.dragTop = null;
    };
    // Enter and Space on a button arrive as a click too. In the capture phase,
    // so it is known before the row grows.
    const onClick = (event: MouseEvent) => {
      const row = disclosure(event.target, element);
      if (row) this.rowToggled(row.opens);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      const intent = keyIntent(event);
      if (intent === "leave") this.leaveIfCanScrollUp(event.target);
      else if (intent === "end") this.follow();
    };
    element.addEventListener("scroll", onScroll, { passive: true, capture: true });
    element.addEventListener("wheel", onWheel, { passive: true });
    element.addEventListener("touchstart", onTouchStart, { passive: true });
    element.addEventListener("touchmove", onTouchMove, { passive: true });
    element.addEventListener("touchend", onTouchEnd, { passive: true });
    element.addEventListener("keydown", onKeyDown);
    element.addEventListener("click", onClick, true);
    const observer =
      typeof ResizeObserver === "undefined" ? null : new ResizeObserver(() => this.resized());
    observer?.observe(element);
    for (const node of content) observer?.observe(node);
    return () => {
      element.removeEventListener("scroll", onScroll, { capture: true });
      element.removeEventListener("wheel", onWheel);
      element.removeEventListener("touchstart", onTouchStart);
      element.removeEventListener("touchmove", onTouchMove);
      element.removeEventListener("touchend", onTouchEnd);
      element.removeEventListener("keydown", onKeyDown);
      element.removeEventListener("click", onClick, true);
      observer?.disconnect();
      if (this.frame !== null) cancelAnimationFrame(this.frame);
      this.frame = null;
      if (this.opening !== null) cancelAnimationFrame(this.opening);
      this.opening = null;
      this.element = null;
    };
  }

  /** Pins to the end in the next frame, if following. One pin per frame. */
  request(): void {
    if (!this.following || this.frame !== null || this.element === null) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = null;
      if (this.following && this.opening === null) this.pinNow();
    });
  }

  /**
   * Something changed size, and this is still the frame that shows it: pins
   * now, so the end is never painted out of sight first. A size that left the
   * end where the last pin put it (a report of the same growth) needs none.
   */
  resized(): void {
    const element = this.element;
    if (!this.following || element === null || this.opening !== null) return;
    const top = element.scrollTop;
    const end = element.scrollHeight - element.clientHeight;
    if (this.pinned && this.pinned.top === top && this.pinned.end === end) return;
    this.pinNow();
  }

  /**
   * The reader opened or closed a row. Following stops for a row that pushed
   * the end out of sight, and starts again for one that brought it back.
   * Decided once the change is laid out: the frame after next.
   */
  private rowToggled(opens: boolean): void {
    if (this.opening !== null) cancelAnimationFrame(this.opening);
    if (opens && this.following) {
      if (this.frame !== null) cancelAnimationFrame(this.frame);
      this.frame = null;
      this.options.cancel();
    }
    const decide = () => {
      this.opening = null;
      const element = this.element;
      if (!element) return;
      const fromEnd = element.scrollHeight - element.scrollTop - element.clientHeight;
      if (fromEnd <= AT_END_PX) this.set(true);
      else if (opens) this.set(false);
      else if (this.following) this.pinNow();
    };
    this.opening = requestAnimationFrame(() => {
      this.opening = requestAnimationFrame(decide);
    });
  }

  /** Follows the end again and goes there now (End, Jump to latest, a send). */
  follow(): void {
    if (this.opening !== null) cancelAnimationFrame(this.opening);
    this.opening = null;
    this.set(true);
    this.pinNow();
  }

  /**
   * Stops following. `cancel` also stops a pin still settling; a scroll the
   * app makes itself (find, a turn shortcut) leaves its own scroll running.
   */
  release({ cancel }: { cancel: boolean }): void {
    // With nothing to scroll, a jump the app makes leaves the end where it is.
    if (!cancel && this.element && this.element.scrollHeight <= this.element.clientHeight) return;
    if (this.frame !== null) cancelAnimationFrame(this.frame);
    this.frame = null;
    if (cancel) this.options.cancel();
    this.set(false);
  }

  private pinNow(): void {
    this.settleUntil = this.now() + PIN_SETTLE_MS;
    this.options.pin();
    const element = this.element;
    if (!element) return;
    this.pinned = {
      top: element.scrollTop,
      end: element.scrollHeight - element.clientHeight,
    };
  }

  private set(following: boolean): void {
    if (following === this.following) return;
    this.following = following;
    this.options.onChange(following);
  }

  /** A wheel, finger or key moving up leaves the end, when there is room above. */
  private leaveIfCanScrollUp(target: EventTarget | null): void {
    if ((this.element?.scrollTop ?? 0) <= 0) return;
    // Scrolling an answer or a plan is independent of reading earlier chat.
    // At the inner top, respect panels that prevent scroll chaining.
    let node = typeof Element !== "undefined" && target instanceof Element ? target : null;
    while (node && node !== this.element) {
      if (node.scrollHeight > node.clientHeight) {
        const style = getComputedStyle(node);
        if (
          (style.overflowY === "auto" || style.overflowY === "scroll") &&
          (node.scrollTop > 0 ||
            style.overscrollBehaviorY === "contain" ||
            style.overscrollBehaviorY === "none")
        ) {
          return;
        }
      }
      node = node.parentElement;
    }
    this.release({ cancel: true });
  }

  private onScroll(): void {
    const element = this.element;
    if (!element) return;
    const top = element.scrollTop;
    const end = element.scrollHeight - element.clientHeight;
    // The end moved up past the last pin (content that shrank): where that pin
    // left the scroller says nothing any more.
    if (this.pinned && end < this.pinned.top - 1) this.pinned = null;
    const toEnd = end - top;
    // Only a way down that brought the end nearer is the reader going back to
    // it. Rows measured above move both alike, and content that shrank moves
    // the reader up. Where nothing is left to scroll there is no way down.
    const nearer = top > this.lastTop && (toEnd < this.lastToEnd || toEnd <= 1);
    // An upward scroll the stream did not make (a scrollbar drag, focus
    // moving to an earlier row, assistive technology) is the reader's. A slow
    // drag moves a pixel at a time, so its place counts and not its step, also
    // while it is still near the end.
    const isBack = nearer && toEnd <= AT_END_PX;
    const isLeaving =
      this.following && !isBack && (this.abovePin(top, end) || this.nudgedAgain(top, end));
    if (isLeaving) this.release({ cancel: true });
    else if (toEnd <= AT_END_PX) {
      if (isBack || end <= 0) this.set(true);
    } else if (top < this.lastTop - 1 && this.now() >= this.settleUntil) {
      this.release({ cancel: true });
    }
    this.lastTop = top;
    this.lastToEnd = toEnd;
  }

  /**
   * Whether this is a second step up of about a pixel, each from a pin of its own:
   * a scrollbar moved so slowly that a token pinned again in between. One alone may
   * be the page's own doing. What the end moved up by explains as much of it.
   */
  private nudgedAgain(top: number, end: number): boolean {
    const { pinned, nudged } = this;
    if (!pinned || nudged?.pin === pinned) return false;
    const up = pinned.top - top - Math.max(0, pinned.end - end);
    if (up * (window.devicePixelRatio || 1) < NUDGE_SCREEN_PX) return false;
    const at = this.now();
    this.nudged = { pin: pinned, at };
    return nudged !== null && at - nudged.at < NUDGE_MS;
  }

  /**
   * Whether `top` is a place only the reader can have scrolled to: above the
   * last pin while the end has not moved up. A streaming reply pins more often
   * than a pin settles, so without this a scrollbar drag was undone each time.
   */
  private abovePin(top: number, end: number): boolean {
    return this.pinned !== null && top < this.pinned.top - 1 && end > this.pinned.top - 1;
  }
}
