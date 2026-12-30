/** Boxes somebody was in, or whose caret was placed: it is where it was left. */
const visited = new WeakSet<Element>();

if (typeof document !== "undefined") {
  const note = ({ target }: Event) => {
    if (target instanceof HTMLTextAreaElement) visited.add(target);
  };
  for (const type of ["focusin", "select"]) {
    document.addEventListener(type, note, { capture: true, passive: true });
  }
}

/**
 * Where words that come without the keyboard go in `box`: at its caret or over
 * its selection, or at the end of a box nobody was in yet. A browser says 0 for
 * that one, in front of the draft it opened with.
 */
export function insertionPoint(box: HTMLTextAreaElement): { start: number; end: number } {
  const { length } = box.value;
  if (!visited.has(box) && document.activeElement !== box) return { start: length, end: length };
  const start = box.selectionStart ?? length;
  return { start, end: box.selectionEnd ?? start };
}
