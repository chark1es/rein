/**
 * Whether the thread view keeps its newest output in sight.
 *
 * The stream follows its end by measurement: any size change of the scroller
 * (the composer growing under it, the keyboard) or of its content (a reply
 * revealing, an image decoding, a highlighted block swapping in) pins it to
 * the end again while it follows. It stops following on the reader's intent
 * (a wheel or finger moving up, Page Up, Home, an upward scroll it did not
 * make), never on a pixel threshold, so a small scroll up is not undone by
 * the next token. Reaching the end again, End, or "Jump to latest" follows
 * again.
 */

/** How close to the end, in px, counts as at the end. */
export const AT_END_PX = 8;
/** How long after a pin its scroll events are taken as its own, in ms. */
export const PIN_SETTLE_MS = 250;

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
  private settleUntil = 0;
  private frame: number | null = null;
  private touchY: number | null = null;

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
    const onScroll = () => this.onScroll();
    const onWheel = (event: WheelEvent) => {
      if (event.deltaY < 0) this.leaveIfCanScrollUp(event.target);
    };
    const onTouchStart = (event: TouchEvent) => {
      this.touchY = event.touches[0]?.clientY ?? null;
    };
    const onTouchMove = (event: TouchEvent) => {
      const y = event.touches[0]?.clientY;
      if (y === undefined) return;
      // A finger moving down drags the content down: back up the thread.
      if (this.touchY !== null && y > this.touchY + 2) this.leaveIfCanScrollUp(event.target);
      this.touchY = y;
    };
    const onTouchEnd = () => {
      this.touchY = null;
    };
    const onKeyDown = (event: KeyboardEvent) => {
      const intent = keyIntent(event);
      if (intent === "leave") this.leaveIfCanScrollUp(event.target);
      else if (intent === "end") this.follow();
    };
    element.addEventListener("scroll", onScroll, { passive: true });
    element.addEventListener("wheel", onWheel, { passive: true });
    element.addEventListener("touchstart", onTouchStart, { passive: true });
    element.addEventListener("touchmove", onTouchMove, { passive: true });
    element.addEventListener("touchend", onTouchEnd, { passive: true });
    element.addEventListener("keydown", onKeyDown);
    const observer =
      typeof ResizeObserver === "undefined" ? null : new ResizeObserver(() => this.request());
    observer?.observe(element);
    for (const node of content) observer?.observe(node);
    return () => {
      element.removeEventListener("scroll", onScroll);
      element.removeEventListener("wheel", onWheel);
      element.removeEventListener("touchstart", onTouchStart);
      element.removeEventListener("touchmove", onTouchMove);
      element.removeEventListener("touchend", onTouchEnd);
      element.removeEventListener("keydown", onKeyDown);
      observer?.disconnect();
      if (this.frame !== null) cancelAnimationFrame(this.frame);
      this.frame = null;
      this.element = null;
    };
  }

  /** Pins to the end in the next frame, if following. One pin per frame. */
  request(): void {
    if (!this.following || this.frame !== null || this.element === null) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = null;
      if (this.following) this.pinNow();
    });
  }

  /** Follows the end again and goes there now (End, Jump to latest). */
  follow(): void {
    this.set(true);
    this.pinNow();
  }

  /**
   * Stops following. `cancel` also stops a pin still settling; a scroll the
   * app makes itself (find, a turn shortcut) leaves its own scroll running.
   */
  release({ cancel }: { cancel: boolean }): void {
    if (this.frame !== null) cancelAnimationFrame(this.frame);
    this.frame = null;
    if (cancel) this.options.cancel();
    this.set(false);
  }

  private pinNow(): void {
    this.settleUntil = this.now() + PIN_SETTLE_MS;
    this.options.pin();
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
    const fromEnd = element.scrollHeight - top - element.clientHeight;
    if (fromEnd <= AT_END_PX) this.set(true);
    // An upward scroll the stream did not make (a scrollbar drag, focus
    // moving to an earlier row, assistive technology) is the reader's.
    else if (top < this.lastTop - 1 && this.now() >= this.settleUntil) {
      this.release({ cancel: true });
    }
    this.lastTop = top;
  }
}
