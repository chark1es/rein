/** How far a finger moves before it scrolls rather than taps, in CSS pixels. */
const TAP_SLOP = 8;

/**
 * Turns vertical drags on `element` into lines scrolled; xterm has no touch
 * scrolling of its own. A tap is left alone, so xterm still takes focus and
 * opens links.
 *
 * `scroll` gets the lines to move by, negative towards older output (the text
 * follows the finger), and where the finger is.
 */
export function bindTouchScroll(
  element: HTMLElement,
  lineHeight: () => number,
  scroll: (lines: number, at: { clientX: number; clientY: number }) => void,
): () => void {
  let drag: { id: number; startY: number; lastY: number; moved: boolean; rest: number } | null =
    null;

  const start = (event: TouchEvent) => {
    const touch = event.touches[0];
    // A second finger is not a scroll.
    drag =
      touch && event.touches.length === 1
        ? {
            id: touch.identifier,
            startY: touch.clientY,
            lastY: touch.clientY,
            moved: false,
            rest: 0,
          }
        : null;
  };
  const move = (event: TouchEvent) => {
    if (!drag) return;
    const id = drag.id;
    const touch = Array.from(event.touches).find((each) => each.identifier === id);
    if (!touch) return;
    if (!drag.moved && Math.abs(touch.clientY - drag.startY) < TAP_SLOP) return;
    drag.moved = true;
    // Also keeps the browser from sending the mouse events of a tap.
    event.preventDefault();
    const height = lineHeight();
    if (height <= 0) return;
    drag.rest += (drag.lastY - touch.clientY) / height;
    drag.lastY = touch.clientY;
    const lines = Math.trunc(drag.rest);
    if (lines === 0) return;
    drag.rest -= lines;
    scroll(lines, { clientX: touch.clientX, clientY: touch.clientY });
  };
  const end = () => {
    drag = null;
  };

  element.addEventListener("touchstart", start, { passive: true });
  element.addEventListener("touchmove", move, { passive: false });
  element.addEventListener("touchend", end);
  element.addEventListener("touchcancel", end);
  return () => {
    element.removeEventListener("touchstart", start);
    element.removeEventListener("touchmove", move);
    element.removeEventListener("touchend", end);
    element.removeEventListener("touchcancel", end);
  };
}
