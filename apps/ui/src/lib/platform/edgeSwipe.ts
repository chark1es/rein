/**
 * The iPhone's swipe back from the left edge (ADR-260), drawn by the page.
 *
 * WebKit's own (`allowsBackForwardNavigationGestures`) knows only the history,
 * so it would leave a thread from under an open sheet. This one calls the same
 * `goBack()` as every other way back, and a chevron follows the finger to say
 * so.
 *
 * Every listener is passive, so none of them holds up scrolling, and all are
 * there from the start: WebKit decides at the first touch whether the page
 * hears the rest. When a scroller under the finger takes the drag instead,
 * WebKit sends `touchcancel` and the swipe ends.
 */

import { haptic } from "./haptic";

/** How far from the left edge a swipe may begin. */
export const EDGE_PX = 24;
/** How far a finger moves before its direction is judged. */
const INTENT_PX = 10;
/** A finger still for this long is pressing: a selection, or a row to drag. */
const HOLD_MS = 400;
/** Let go this far in, it goes back. */
export const COMMIT_PX = 80;
/** A flick goes back sooner: this far, at this many px per ms. */
const FLICK_PX = 32;
const FLICK_SPEED = 0.35;
/** The last stretch of the drag that its speed is read from. */
const SPEED_WINDOW_MS = 100;

/** What a drag from the edge is. Mostly sideways and inwards is a swipe back. */
export function swipeIntent(dx: number, dy: number): "unsure" | "back" | "other" {
  if (Math.hypot(dx, dy) < INTENT_PX) return "unsure";
  return dx > Math.abs(dy) * 1.2 ? "back" : "other";
}

/** Whether letting go here goes back. `speed` is px per ms, inwards positive. */
export function swipeCommits(dx: number, speed: number): boolean {
  // The finger was on its way back to the edge: the person changed their mind.
  if (speed < -0.1) return false;
  return dx >= COMMIT_PX || (dx >= FLICK_PX && speed >= FLICK_SPEED);
}

type Point = { x: number; time: number };

type Swipe = {
  id: number;
  x: number;
  y: number;
  time: number;
  /** The latest points, oldest first, no older than the speed window. */
  trail: Point[];
  /** Drawn once the drag is known to be a swipe back. */
  chevron: HTMLElement | null;
  signalled: boolean;
  /** Stops listening on the element the finger went down on. */
  release: () => void;
};

const SVG = "http://www.w3.org/2000/svg";
const SIZE_PX = 36;

function showChevron(y: number): HTMLElement {
  const chevron = document.createElement("div");
  chevron.dataset.slot = "edge-swipe";
  chevron.setAttribute("aria-hidden", "true");
  Object.assign(chevron.style, {
    position: "fixed",
    inset: "auto",
    left: "0",
    top: `${Math.round(y - SIZE_PX / 2)}px`,
    width: `${SIZE_PX}px`,
    height: `${SIZE_PX}px`,
    margin: "0",
    padding: "0",
    border: "0",
    display: "grid",
    placeItems: "center",
    borderRadius: "50%",
    background: "var(--bg-raised)",
    boxShadow: "var(--shadow-popup)",
    pointerEvents: "none",
    zIndex: "2147483647",
  });
  const svg = document.createElementNS(SVG, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("width", "20");
  svg.setAttribute("height", "20");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "1.75");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  const path = document.createElementNS(SVG, "path");
  path.setAttribute("d", "m15 18-6-6 6-6");
  svg.append(path);
  chevron.append(svg);
  // An open sheet is in the browser's top layer, over any z-index.
  chevron.setAttribute("popover", "manual");
  document.body.append(chevron);
  try {
    chevron.showPopover();
  } catch {
    // Before iOS 17 there is no popover: it shows under an open sheet.
  }
  return chevron;
}

function reducedMotion(): boolean {
  return window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
}

function drawChevron(chevron: HTMLElement, dx: number): void {
  const far = Math.min(1, Math.max(0, dx / COMMIT_PX));
  const ready = far === 1;
  // With reduced motion it stands still and only says whether letting go counts.
  const x = reducedMotion() ? 8 : Math.round((SIZE_PX + 8) * far - SIZE_PX);
  chevron.style.transform = `translate3d(${x}px, 0, 0)`;
  chevron.style.color = ready ? "var(--fg)" : "var(--fg-3)";
}

function touchOf(list: TouchList, id: number): Touch | undefined {
  return Array.from(list).find((touch) => touch.identifier === id);
}

/** Adds one more point and drops the ones too old to say how fast the finger is. */
function follow(trail: Point[], point: Point): void {
  trail.push(point);
  while (trail.length > 2 && point.time - (trail[0]?.time ?? 0) > SPEED_WINDOW_MS) trail.shift();
}

function speedOf(trail: Point[], now: number): number {
  const first = trail[0];
  const last = trail.at(-1);
  if (!first || !last) return 0;
  // Up to now, not to the last move: a finger that stopped has no speed left.
  return (last.x - first.x) / Math.max(1, now - first.time);
}

/**
 * Whether a sideways drag here already means something: a surface that says so
 * (`data-own-drag`: the image viewer, a mirrored device or browser), or a
 * scroller with more to show on the left.
 */
function dragIsTaken(target: EventTarget | null): boolean {
  let at = target instanceof Element ? target : null;
  if (at?.closest("[data-own-drag]")) return true;
  for (; at; at = at.parentElement) if (at.scrollLeft > 0) return true;
  return false;
}

/** Starts listening; returns how to stop. */
export function installEdgeSwipe({
  canGoBack,
  goBack,
}: {
  canGoBack: () => boolean;
  goBack: () => boolean;
}): () => void {
  let swipe: Swipe | null = null;
  /** The event just handled: it also reaches the element the finger is on. */
  let seen: Event | null = null;

  const stop = () => {
    swipe?.chevron?.remove();
    swipe?.release();
    swipe = null;
  };

  const onStart = (event: TouchEvent) => {
    // Whatever was going on, another finger makes it something else.
    stop();
    const touch = event.touches[0];
    if (!touch || event.touches.length > 1 || touch.clientX > EDGE_PX) return;
    if (dragIsTaken(touch.target) || !canGoBack()) return;
    // A thread that streams can replace the element under the finger, and the
    // rest of a touch goes only to the element it began on, in the page or not.
    const target = touch.target;
    target.addEventListener("touchmove", onMove as EventListener, { passive: true });
    target.addEventListener("touchend", onEnd as EventListener, { passive: true });
    target.addEventListener("touchcancel", stop, { passive: true });
    swipe = {
      id: touch.identifier,
      x: touch.clientX,
      y: touch.clientY,
      time: event.timeStamp,
      trail: [{ x: touch.clientX, time: event.timeStamp }],
      chevron: null,
      signalled: false,
      release: () => {
        target.removeEventListener("touchmove", onMove as EventListener);
        target.removeEventListener("touchend", onEnd as EventListener);
        target.removeEventListener("touchcancel", stop);
      },
    };
  };

  const onMove = (event: TouchEvent) => {
    if (!swipe || event === seen) return;
    seen = event;
    const touch = touchOf(event.touches, swipe.id);
    if (!touch || event.touches.length > 1) {
      stop();
      return;
    }
    const dx = touch.clientX - swipe.x;
    if (!swipe.chevron) {
      const intent = swipeIntent(dx, touch.clientY - swipe.y);
      if (intent === "other" || event.timeStamp - swipe.time > HOLD_MS) {
        stop();
        return;
      }
      if (intent === "unsure") return;
      swipe.chevron = showChevron(swipe.y);
    }
    follow(swipe.trail, { x: touch.clientX, time: event.timeStamp });
    drawChevron(swipe.chevron, dx);
    if (dx >= COMMIT_PX && !swipe.signalled) {
      swipe.signalled = true;
      haptic("selection");
    }
  };

  const onEnd = (event: TouchEvent) => {
    if (!swipe || event === seen) return;
    seen = event;
    const touch = touchOf(event.changedTouches, swipe.id);
    if (!touch) return;
    const { chevron, x, trail } = swipe;
    stop();
    if (chevron && swipeCommits(touch.clientX - x, speedOf(trail, event.timeStamp))) goBack();
  };

  const options = { passive: true, capture: true } as const;
  window.addEventListener("touchstart", onStart, options);
  window.addEventListener("touchmove", onMove, options);
  window.addEventListener("touchend", onEnd, options);
  window.addEventListener("touchcancel", stop, options);
  return () => {
    stop();
    window.removeEventListener("touchstart", onStart, options);
    window.removeEventListener("touchmove", onMove, options);
    window.removeEventListener("touchend", onEnd, options);
    window.removeEventListener("touchcancel", stop, options);
  };
}
