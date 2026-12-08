/**
 * The image viewer's geometry (ADR-118), kept free of the DOM so the gestures
 * can be tested without a browser.
 *
 * A view is a scale and an offset of the image's centre from the frame's
 * centre, in CSS pixels. At scale 1 the image is fitted into the frame and
 * centred; every point is measured from the frame's centre.
 */

export type View = { scale: number; x: number; y: number };
export type Size = { width: number; height: number };
export type Point = { x: number; y: number };

export const IDENTITY: View = { scale: 1, x: 0, y: 0 };
/** How far in a pinch may go. */
export const MAX_SCALE = 5;
/** A double tap zooms this far, about the tapped point. */
export const DOUBLE_TAP_SCALE = 2.5;
/** A pinch may overshoot below 1 while the fingers are down, then settles back. */
const MIN_LIVE_SCALE = 0.75;

/** The image's size when fitted into the frame (never enlarged past its own size). */
export function fitSize(natural: Size, frame: Size): Size {
  if (natural.width <= 0 || natural.height <= 0 || frame.width <= 0 || frame.height <= 0) {
    return { width: 0, height: 0 };
  }
  const ratio = Math.min(frame.width / natural.width, frame.height / natural.height, 1);
  return { width: natural.width * ratio, height: natural.height * ratio };
}

function clamp(value: number, low: number, high: number): number {
  return Math.min(high, Math.max(low, value));
}

/**
 * Keeps a settled view inside its limits: scale between 1 and {@link MAX_SCALE},
 * and no gap between the image's edge and the frame's on an axis where the
 * zoomed image is larger than the frame (centred where it is smaller).
 */
export function clampView(view: View, fitted: Size, frame: Size): View {
  const scale = clamp(view.scale, 1, MAX_SCALE);
  const spanX = Math.max(0, (fitted.width * scale - frame.width) / 2);
  const spanY = Math.max(0, (fitted.height * scale - frame.height) / 2);
  return { scale, x: clamp(view.x, -spanX, spanX), y: clamp(view.y, -spanY, spanY) };
}

/** Zooms to `scale` keeping `at` (relative to the frame's centre) under the finger. */
export function zoomAt(view: View, scale: number, at: Point): View {
  const ratio = scale / view.scale;
  return { scale, x: at.x - (at.x - view.x) * ratio, y: at.y - (at.y - view.y) * ratio };
}

function distance(a: Point, b: Point): number {
  return Math.hypot(a.x - b.x, a.y - b.y);
}

function middle(a: Point, b: Point): Point {
  return { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
}

/**
 * The view while two fingers are down: scaled by how far they spread since
 * they landed, about where they landed, then moved with their midpoint.
 */
export function pinchView(start: View, from: [Point, Point], to: [Point, Point]): View {
  const before = distance(from[0], from[1]);
  if (before === 0) return start;
  const scale = clamp(
    (start.scale * distance(to[0], to[1])) / before,
    MIN_LIVE_SCALE,
    MAX_SCALE * 1.25,
  );
  const anchor = middle(from[0], from[1]);
  const now = middle(to[0], to[1]);
  const zoomed = zoomAt(start, scale, anchor);
  return { scale, x: zoomed.x + now.x - anchor.x, y: zoomed.y + now.y - anchor.y };
}

/** A double tap: in to {@link DOUBLE_TAP_SCALE} about the point, or back out to fit. */
export function doubleTapView(view: View, at: Point, fitted: Size, frame: Size): View {
  if (view.scale > 1.01) return IDENTITY;
  return clampView(zoomAt(IDENTITY, DOUBLE_TAP_SCALE, at), fitted, frame);
}

/** Zooms by a wheel or trackpad pinch delta (negative zooms in). */
export function wheelView(view: View, deltaY: number, at: Point, fitted: Size, frame: Size): View {
  const scale = clamp(view.scale * Math.exp(-deltaY / 200), 1, MAX_SCALE);
  return clampView(zoomAt(view, scale, at), fitted, frame);
}

/** Which way a one-finger drag at fitted scale is going, once it has gone far enough. */
export type DragAxis = "page" | "dismiss" | null;

/** Movement before a drag picks an axis, so a tap's jitter is not a swipe. */
export const DRAG_SLOP = 8;

export function dragAxis(dx: number, dy: number): DragAxis {
  if (Math.hypot(dx, dy) < DRAG_SLOP) return null;
  return Math.abs(dx) > Math.abs(dy) ? "page" : "dismiss";
}

/**
 * Where a sideways swipe lands: -1 for the previous image, 1 for the next,
 * 0 to stay. It turns when it went a quarter of the way or was flicked;
 * there is nothing past the first or the last image.
 */
export function settlePage(
  dx: number,
  velocity: number,
  width: number,
  index: number,
  count: number,
): -1 | 0 | 1 {
  const far = Math.abs(dx) > width / 4;
  const flick = Math.abs(velocity) > 0.45 && Math.abs(dx) > DRAG_SLOP * 2;
  if (!far && !flick) return 0;
  const step = dx < 0 ? 1 : -1;
  const next = index + step;
  return next < 0 || next >= count ? 0 : step;
}

/** A drag past the first or last image moves at a third of the finger's speed. */
export function resistPage(dx: number, index: number, count: number): number {
  const pastStart = index === 0 && dx > 0;
  const pastEnd = index === count - 1 && dx < 0;
  return pastStart || pastEnd ? dx / 3 : dx;
}

/** Whether a vertical drag at fitted scale closes the viewer. */
export function settleDismiss(dy: number, velocity: number, height: number): boolean {
  return Math.abs(dy) > Math.min(140, height / 5) || Math.abs(velocity) > 0.6;
}

/** How opaque the ground stays while the image is dragged away (1 at rest). */
export function dismissOpacity(dy: number, height: number): number {
  if (height <= 0) return 1;
  return clamp(1 - Math.abs(dy) / (height * 0.6), 0.25, 1);
}

/** Two taps this close in time and place are one double tap. */
export function isDoubleTap(
  previous: { at: number; point: Point } | null,
  at: number,
  point: Point,
): boolean {
  return previous !== null && at - previous.at < 300 && distance(previous.point, point) < 28;
}
