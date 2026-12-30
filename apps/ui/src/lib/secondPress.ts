/**
 * How long nobody may press before the next press counts by itself. Longer than
 * a double click or a double tap; every press inside it starts it again.
 */
export const SECOND_PRESS_MS = 600;
/** How far apart the two presses of a double click or a double tap may be, in px. */
export const SAME_PLACE_PX = 24;
/**
 * The least time in which somebody can see what came under the pointer and press
 * for it. A click sooner than this was decided before that was there.
 */
const SEEN_MS = 300;

/** Stops waiting for the second click after the last first one. */
let stopWaiting: (() => void) | null = null;
/** When a run of quick clicks, whose second one was held back, last went on. */
let runAt = Number.NEGATIVE_INFINITY;

/**
 * For a button that takes its row out of a list, where the next one moves up under
 * the pointer: the second click of a double click is for nobody, whatever stands
 * there by then. `first` is the click that was acted on, `row` its own row.
 *
 * Clicking quickly down the list has to stay as fast as it is, so only what
 * nobody can have meant is held back: one click, in the same place, within
 * {@link SEEN_MS} of the first. A third one that soon is no double click but a
 * person clicking on, and from there every click counts until they stop.
 *
 * By the events' own times and with no timer: on a busy page both clicks may be
 * delivered late. A key or a screen reader clicks without a count (`detail` 0).
 */
export function holdSecondClick(first: MouseEvent, row: Element | null): void {
  stopWaiting?.();
  if (first.detail === 0) return;
  if (first.timeStamp - runAt < SEEN_MS) {
    runAt = first.timeStamp;
    return;
  }
  const onClick = (second: MouseEvent) => {
    stopWaiting?.();
    const isDouble =
      second.detail > 0 &&
      second.timeStamp - first.timeStamp < SEEN_MS &&
      Math.hypot(second.clientX - first.clientX, second.clientY - first.clientY) <= SAME_PLACE_PX;
    // Its own row has not gone: the click is where it was aimed.
    const isOwn = row?.isConnected === true && row.contains(second.target as Node | null);
    if (!isDouble || isOwn) return;
    second.preventDefault();
    second.stopPropagation();
    runAt = second.timeStamp;
  };
  window.addEventListener("click", onClick, true);
  stopWaiting = () => {
    window.removeEventListener("click", onClick, true);
    stopWaiting = null;
  };
}
