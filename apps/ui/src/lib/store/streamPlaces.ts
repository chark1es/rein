import type { VirtualItem } from "@tanstack/react-virtual";

/**
 * Where the reader left each thread's stream, so going back lands there
 * (ADR-114). A place is kept per host and thread, and the whole set is
 * forgotten when the app switches computers or forgets what it showed: a
 * thread id alone is not unique across machines.
 *
 * A place is anchored to a row, not to a pixel offset. The log under it can
 * change between visits (dropped from memory and read again, rebuilt after a
 * gap, cut by an edit), so a bare offset could land on another turn, or past
 * the end. Restoring finds the anchor row again and puts the same part of it
 * at the top; a place whose row is gone opens the thread at its end.
 */

export type StreamPlace = {
  atBottom: boolean;
  /** The row at the top of the viewport. */
  anchorKey: string;
  /** How far into that row the viewport starts, in px. */
  anchorDelta: number;
  /** The turn Previous and Next Turn step from. */
  focusTurn: number;
  /** Rows measured on the last visit, so they draw at their real height. */
  measurements: VirtualItem[];
};

/** How many threads' places are kept; the oldest is forgotten first. */
const PLACES_MAX = 40;
const places = new Map<string, StreamPlace>();
/** Bumped by each forget: a stream mounted before it must not save into the new set. */
let generation = 0;

/** The set's generation now; a stream reads it when it mounts. */
export function placesGeneration(): number {
  return generation;
}

function placeKey(host: string, threadId: string): string {
  return `${host}\u0000${threadId}`;
}

export function rememberPlace(
  host: string,
  threadId: string,
  place: StreamPlace,
  /** The generation the stream mounted in; a place from before a forget is dropped. */
  mountedIn: number = generation,
): void {
  if (mountedIn !== generation) return;
  const key = placeKey(host, threadId);
  places.delete(key);
  places.set(key, place);
  if (places.size > PLACES_MAX) {
    const oldest = places.keys().next().value;
    if (oldest !== undefined) places.delete(oldest);
  }
}

export function recallPlace(host: string, threadId: string): StreamPlace | undefined {
  return places.get(placeKey(host, threadId));
}

/** Forgets every place: another computer's threads are about to show. */
export function forgetStreamPlaces(): void {
  places.clear();
  generation += 1;
}

/**
 * The scroll offset that puts `place`'s anchor back at the top of `keys`
 * (the stream's rows in order), or null when the anchor row is gone or the
 * reader was at the end. Row heights come from the saved measurements where
 * the row is still there, else `estimate`, as the virtualizer lays them out.
 * The result never passes the end of the rows.
 */
export function restoredOffset(
  keys: readonly string[],
  place: StreamPlace | undefined,
  layout: { paddingStart: number; paddingEnd: number; estimate: number },
): number | null {
  if (!place || place.atBottom) return null;
  const anchor = keys.indexOf(place.anchorKey);
  if (anchor < 0) return null;
  const sizes = new Map<string, number>();
  for (const row of place.measurements) sizes.set(String(row.key), row.size);
  let start = layout.paddingStart;
  let total = layout.paddingStart + layout.paddingEnd;
  keys.forEach((key, index) => {
    const size = sizes.get(key) ?? layout.estimate;
    if (index < anchor) start += size;
    total += size;
  });
  const anchorSize = sizes.get(place.anchorKey) ?? layout.estimate;
  const offset = start + Math.min(Math.max(0, place.anchorDelta), anchorSize);
  return Math.max(0, Math.min(offset, total));
}
