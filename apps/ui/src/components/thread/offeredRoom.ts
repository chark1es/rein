/**
 * How much taller the composer is for the suggested prompt it offers, in px.
 *
 * A suggestion comes by itself, a moment after a reply ended. On a phone it
 * takes two more rows, on a desktop a line when it wraps. The thread follows
 * its end, so that growth used to push the words being read up. The composer
 * says how much of its height is the offer's, and the thread leaves that much
 * of its end (the receipt and the space above it) under the composer instead
 * (ADR-295).
 */
let measure: (() => number) | null = null;

/** The room the offer on screen takes, or 0 with none. */
export function offeredRoom(): number {
  return measure?.() ?? 0;
}

/**
 * Watches the composer's root, which carries `data-offered` while it offers a
 * suggestion. One it had when its thread opened takes no room: nothing was
 * there to move. Returns the undo.
 */
export function watchOfferedRoom(root: HTMLElement): () => void {
  if (typeof ResizeObserver === "undefined") return () => undefined;
  /** The composer's height just before the offer. */
  let before: number | null = null;
  const offered = () => root.dataset.offered !== undefined;
  const observer = new ResizeObserver(() => {
    if (!offered()) before = root.offsetHeight;
  });
  observer.observe(root);
  const mine = () => (offered() && before !== null ? Math.max(0, root.offsetHeight - before) : 0);
  measure = mine;
  return () => {
    observer.disconnect();
    if (measure === mine) measure = null;
  };
}
