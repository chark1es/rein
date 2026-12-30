import { type RefObject, useLayoutEffect } from "react";
import { dropWithOwner, isRetired } from "@/lib/store/pageOwner";

/**
 * Where the reader was in a panel that unmounts when another tab or thread is
 * shown. The place is a direct child of the scroller that names itself with
 * `data-scroll-key` and how far into it the view starts, so content that
 * changed above it meanwhile moves nothing; without one it is a plain offset.
 */
type KeptPlace = {
  top: number;
  child: string | null;
  into: number;
  /** In a list of rows, the ones in view: the first that is still there holds the place. */
  rows?: ReadonlyArray<{ name: string; into: number }>;
};

const PLACES_MAX = 60;
const places = new Map<string, KeptPlace>();
// The place in what one computer holds goes with it; its key is an `ownedKey`.
dropWithOwner(places);
/** Enough rows that putting a few of them away still leaves one to land on. */
const ROWS_MAX = 12;
/** How long content that arrives late may still be waited for. */
const RESTORE_MS = 10_000;

/** What a reader does to scroll; a place still being restored then gives way. */
const READER_EVENTS = ["wheel", "touchmove", "pointerdown", "keydown"] as const;

function remember(key: string, place: KeptPlace): void {
  places.delete(key);
  if (place.top <= 0 || isRetired(key)) return;
  places.set(key, place);
  const oldest = places.keys().next().value;
  if (places.size > PLACES_MAX && oldest !== undefined) places.delete(oldest);
}

/** Forgets every place; tests share this module. */
export function forgetKeptScroll(): void {
  places.clear();
}

/**
 * The part that the place kept under `key` is in, by its `data-scroll-key`. Its own
 * height decides where the place is, so whoever loads parts as they near the view
 * loads this one first: until it is there, the view can be on another part.
 */
export function keptPart(key: string): string | null {
  return places.get(key)?.child ?? null;
}

/** A child's top edge in the scroller's content, in px. */
function topOf(scroller: HTMLElement, child: Element): number {
  return (
    child.getBoundingClientRect().top - scroller.getBoundingClientRect().top + scroller.scrollTop
  );
}

function placeOf(scroller: HTMLElement): KeptPlace {
  const top = scroller.scrollTop;
  let found: { child: string; into: number } | null = null;
  for (const child of scroller.children) {
    const name = child instanceof HTMLElement ? child.dataset.scrollKey : undefined;
    if (name === undefined) continue;
    const into = top - topOf(scroller, child);
    if (into < -1) break;
    found = { child: name, into };
  }
  return { top, child: found?.child ?? null, into: found?.into ?? 0 };
}

/** The place in a list whose rows, however deep, name themselves with `attribute`. */
function rowPlaceOf(scroller: HTMLElement, attribute: string): KeptPlace {
  const all = [...scroller.querySelectorAll(`[${attribute}]`)];
  const view = scroller.getBoundingClientRect().top;
  // Rows stand one under the other, so the first one in view is found by halving.
  let first = 0;
  for (let end = all.length; first < end; ) {
    const middle = (first + end) >> 1;
    if ((all[middle]?.getBoundingClientRect().bottom ?? 0) <= view) first = middle + 1;
    else end = middle;
  }
  const rows = all.slice(first, first + ROWS_MAX).map((row) => ({
    name: row.getAttribute(attribute) ?? "",
    into: view - row.getBoundingClientRect().top,
  }));
  return { top: scroller.scrollTop, child: null, into: 0, rows };
}

/** Where a list's place is now, or null while it has no rows yet. */
function rowOffsetOf(scroller: HTMLElement, place: KeptPlace, attribute: string): number | null {
  const now = new Map<string | null, Element>();
  for (const row of scroller.querySelectorAll(`[${attribute}]`)) {
    now.set(row.getAttribute(attribute), row);
  }
  if (now.size === 0) return null;
  for (const { name, into } of place.rows ?? []) {
    const row = now.get(name);
    if (row) return topOf(scroller, row) + into;
  }
  return place.top;
}

/** Where `place` is now, or null while the part it names is not there. */
function offsetOf(scroller: HTMLElement, place: KeptPlace): number | null {
  if (place.child === null) return place.top;
  for (const child of scroller.children) {
    if (child instanceof HTMLElement && child.dataset.scrollKey === place.child) {
      return topOf(scroller, child) + place.into;
    }
  }
  return null;
}

/**
 * Keeps the scroll place of `ref`'s element under `key`, for as long as the app
 * runs. It is put back before the first paint, and again while content that
 * loads late is still arriving. The moment the reader scrolls, that stops:
 * where they go wins over where they were. A null key keeps nothing.
 *
 * `rows` is for a list: the attribute that names each row, at any depth
 * (`"data-thread-id"`). Its rows come and go and change places, so its place is
 * read as it leaves the screen, and put back once, when its rows are there,
 * by the first row that was in view and still exists. After that nothing
 * moves it. Such a list keeps one key for as long as it is on screen.
 */
export function useKeptScroll(
  ref: RefObject<HTMLElement | null>,
  key: string | null,
  rows?: string,
): void {
  useLayoutEffect(() => {
    const scroller = ref.current;
    if (!scroller || key === null) return;
    let pending = places.get(key) ?? null;
    /** Where a restore put the view; a scroll event from there is not the reader's. */
    let put: number | null = null;
    let expiry: ReturnType<typeof setTimeout> | undefined;
    const sizes =
      typeof ResizeObserver === "undefined" ? null : new ResizeObserver(() => restore());
    const parts = new MutationObserver(() => {
      watchParts();
      restore();
    });
    const watchParts = () => {
      if (!pending || !sizes) return;
      sizes.disconnect();
      for (const child of scroller.children) sizes.observe(child);
    };
    const stop = () => {
      pending = null;
      sizes?.disconnect();
      parts.disconnect();
      clearTimeout(expiry);
      for (const event of READER_EVENTS) scroller.removeEventListener(event, stop);
    };
    const restore = () => {
      if (!pending) return;
      const to = rows ? rowOffsetOf(scroller, pending, rows) : offsetOf(scroller, pending);
      if (to === null) return;
      if (Math.abs(scroller.scrollTop - to) > 1) scroller.scrollTop = to;
      put = scroller.scrollTop;
      // A plain offset is done once reached. A named part is held a while
      // longer, since what is above it may still be loading.
      if (rows || (pending.child === null && put >= to - 1)) stop();
    };
    const onScroll = () => {
      if (put !== null && Math.abs(scroller.scrollTop - put) <= 1) return;
      put = null;
      // Before anything was put back, a new element only reports its top.
      if (pending && scroller.scrollTop <= 0) return;
      if (pending) stop();
      remember(key, placeOf(scroller));
    };
    if (pending) {
      for (const event of READER_EVENTS) {
        scroller.addEventListener(event, stop, { passive: true });
      }
      parts.observe(scroller, { childList: true });
      expiry = setTimeout(stop, RESTORE_MS);
      watchParts();
      restore();
    } else if (scroller.scrollTop > 0) {
      // The same element shows something else now, which starts at its top.
      scroller.scrollTop = 0;
    }
    if (!rows) scroller.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      // Still on its way back, or hidden (its offset then reads as 0): the
      // place kept before stands.
      if (rows && !pending && scroller.clientHeight > 0) {
        remember(key, rowPlaceOf(scroller, rows));
      }
      stop();
      scroller.removeEventListener("scroll", onScroll);
    };
  }, [ref, key, rows]);
}
