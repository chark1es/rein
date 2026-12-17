/**
 * The phone thread composer's layout rule, after T3 Code mobile's
 * (ADR-165): one row while the text fits on one line, and the text on top
 * of a toolbar row once it wraps. The rule follows the text's measured
 * height, never focus, and keeps the expanded layout until the text would
 * fit the one-row slot again, so it does not flip back and forth at the
 * edge.
 */

/** The phone box grows to this many lines, then scrolls. */
export const PHONE_BOX_LINES = 4;

/**
 * How much narrower than the one-row slot the text must be before the row
 * collapses again: measuring unwrapped text and wrapping it can differ by a
 * few pixels, and the gap keeps the two layouts from trading places.
 */
export const COLLAPSE_SLACK = 8;

/** The line height the phone box falls back to when the style can't say. */
const FALLBACK_LINE = 22;

export type PhoneRowMeasure = {
  /**
   * The box holds text, or offers a suggestion in its place (as in T3, an
   * offered suggestion is laid out like the text it would become). An empty
   * box with a plain placeholder always stays one row.
   */
  hasText: boolean;
  /** Whether the row is expanded now. */
  expanded: boolean;
  lineHeight: number;
  /** The text's (or the suggestion's) height at the box's width, without padding. */
  contentHeight: number;
  /** The text's width laid out on one line, without padding (0 when unknown). */
  naturalWidth: number;
  /** The text's width in the one-row slot, without padding (0 until measured). */
  compactWidth: number;
};

/** More than a line and a half: the text wraps (or holds a line break). */
export function wrapsByHeight(contentHeight: number, lineHeight: number): boolean {
  return contentHeight > lineHeight * 1.5;
}

/** Whether the phone composer shows the text above a toolbar row. */
export function phoneRowExpanded(measure: PhoneRowMeasure): boolean {
  if (!measure.hasText) return false;
  if (wrapsByHeight(measure.contentHeight, measure.lineHeight)) return true;
  // One line at the full width: stay expanded while it would still wrap in
  // the one-row slot, so collapsing never makes it wrap and expand again.
  return (
    measure.expanded &&
    measure.compactWidth > 0 &&
    measure.naturalWidth > measure.compactWidth - COLLAPSE_SLACK
  );
}

/** The box's width in one of the two layouts. */
export type PhoneBoxWidth = { width: number; expanded: boolean };

/**
 * What a change in the box's width means for the one-row slot's measured
 * width: `null` when nothing needs measuring again (no change, or the layout
 * itself switched, which measures on its own), and otherwise the slot's
 * width to measure with. Under wrapped text the slot is out of sight, but
 * the one-row controls keep their size, so the slot grows and shrinks with
 * the row by the same amount; in the one row it is measured afresh.
 */
export function resizedCompactWidth(
  previous: PhoneBoxWidth | null,
  current: PhoneBoxWidth,
  compactWidth: number,
): number | null {
  if (!previous || previous.expanded !== current.expanded) return null;
  if (Math.abs(previous.width - current.width) < 0.5) return null;
  if (!current.expanded || compactWidth <= 0) return compactWidth;
  return Math.max(0, compactWidth + current.width - previous.width);
}

/** A computed style's pixel length, or `fallback` when it has none (jsdom). */
function px(value: string, fallback = 0): number {
  const parsed = Number.parseFloat(value);
  return Number.isFinite(parsed) ? parsed : fallback;
}

/** The box's line height and its padding, read from its computed style. */
export function boxMetrics(element: HTMLTextAreaElement): {
  lineHeight: number;
  padX: number;
  padY: number;
} {
  const style = getComputedStyle(element);
  return {
    lineHeight: px(style.lineHeight, FALLBACK_LINE) || FALLBACK_LINE,
    padX: px(style.paddingLeft) + px(style.paddingRight),
    padY: px(style.paddingTop) + px(style.paddingBottom),
  };
}

/** One line and the box's padding: an empty phone box's height. */
export function phoneBoxLine(element: HTMLTextAreaElement): number {
  const { lineHeight, padY } = boxMetrics(element);
  return lineHeight + padY;
}

/** The tallest the phone box grows: four lines and its padding. */
export function phoneBoxCap(element: HTMLTextAreaElement): number {
  const { lineHeight, padY } = boxMetrics(element);
  return lineHeight * PHONE_BOX_LINES + padY;
}

/**
 * The width the box's text takes on one line: for a moment the box is
 * unwrapped and has no width or padding of its own, so its scroll width is
 * the text's. (A textarea's scroll width leaves out its end padding, so the
 * padding can't simply be subtracted.)
 */
export function unwrappedWidth(element: HTMLTextAreaElement): number {
  const { whiteSpace, width, minWidth, paddingInline } = element.style;
  // Squeezing the box to no width scrolls it back to its first line; the
  // person's place (the caret's line after a long paste) comes back after.
  const { scrollTop } = element;
  element.style.whiteSpace = "pre";
  element.style.width = "0px";
  element.style.minWidth = "0px";
  element.style.paddingInline = "0px";
  const measured = element.scrollWidth;
  element.style.whiteSpace = whiteSpace;
  element.style.width = width;
  element.style.minWidth = minWidth;
  element.style.paddingInline = paddingInline;
  element.scrollTop = scrollTop;
  return measured;
}
