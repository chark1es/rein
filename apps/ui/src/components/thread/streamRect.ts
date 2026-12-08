/** A scroller's size, as the stream's virtualizer reads it. */
export type StreamRect = { width: number; height: number };

/**
 * The size the stream lays its rows out for.
 *
 * The virtualizer draws no rows at all for a scroller that measures 0 tall,
 * so a stream that mounts before it has a size (a WebView mid-transition, or
 * resized by the keyboard) would show nothing until a later resize. Such a
 * scroller is laid out for the viewport's height instead: at worst a few rows
 * are drawn that nobody can see yet.
 */
export function measuredOrViewport(rect: StreamRect, viewportHeight: number): StreamRect {
  return rect.height > 0 ? rect : { width: rect.width, height: Math.max(0, viewportHeight) };
}
