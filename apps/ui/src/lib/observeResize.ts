import { flushSync } from "react-dom";

/**
 * Runs `measure` whenever one of `elements` gets another size, and draws what it
 * changes in the same frame (ADR-318).
 *
 * A browser reports a new size between layout and paint. React draws a state
 * set there only after that paint, so for one frame the old answer stands at the
 * new size: while a window is dragged wider, a pane given as a share of it
 * wobbles. `flushSync` draws it before the paint instead.
 *
 * Use it where that frame can be seen. It is not free: React draws on every size
 * the browser reports. A measure that only tells something outside the page (an
 * app in a frame, a native view), or whose element changes size only together
 * with the whole screen, is as well off with a plain observer.
 *
 * It does not measure at the start: call `measure` in the layout effect first,
 * where a state set is drawn before the paint anyway.
 */
export function observeResize(
  elements: Element | readonly Element[],
  measure: () => void,
): () => void {
  if (typeof ResizeObserver === "undefined") return () => undefined;
  const observer = new ResizeObserver(() => flushSync(measure));
  for (const element of elements instanceof Element ? [elements] : elements) {
    observer.observe(element);
  }
  return () => observer.disconnect();
}
