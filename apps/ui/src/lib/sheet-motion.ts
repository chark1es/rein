const reducedMotion = () =>
  typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;

function finishSheetMotion(el: HTMLElement) {
  if (!el.hasAttribute("data-driver") || !el.getAnimations || !reducedMotion()) return;
  for (const animation of el.getAnimations()) {
    // Our own CSS transitions already honour reduced motion; only the SDK's script animations.
    if ("transitionProperty" in animation || "animationName" in animation) continue;
    animation.finish();
  }
}

/** The scroll offset of the first open snap point the scroll-snap driver laid out. */
function openSnapTop(host: HTMLElement): number | undefined {
  let open: number | undefined;
  for (const child of Array.from(host.children)) {
    if (!(child instanceof HTMLElement) || child.style.scrollSnapAlign !== "start") continue;
    const top = Number.parseFloat(child.style.top);
    if (top > 1 && (open === undefined || top < open)) open = top;
  }
  return open;
}

/**
 * Puts a sheet that opened but stayed at the closed snap position (scrolled
 * off the bottom of the screen) at its first open snap point, without motion.
 */
function revealStuckSheet(el: HTMLElement) {
  const host = el.parentElement;
  if (el.getAttribute("data-driver") !== "scroll-snap" || !host || !reducedMotion()) return;
  if (!el.hasAttribute("data-open") || el.hasAttribute("data-ending-style")) return;
  if (host.scrollTop > 1) return;
  const top = openSnapTop(host);
  if (top !== undefined) host.scrollTop = top;
}

// Frames after the open in which the driver's relayouts can still strand the sheet.
const REVEAL_FRAMES = 30;

/**
 * The viewport a sheet surface sits in, when it is one: the SDK's full-screen
 * host (`dialog-viewport`, `drawer-viewport`, `menu-viewport`,
 * `select-viewport`, ...). A popover presentation has no `data-driver` and its
 * parent may be anything, so it gets none.
 */
function sheetViewport(el: HTMLElement): HTMLElement | null {
  if (!el.hasAttribute("data-driver")) return null;
  const host = el.parentElement;
  return host?.getAttribute("data-slot")?.endsWith("-viewport") ? host : null;
}

type HeldStyle = { value: string; priority: string };
const released = new WeakMap<HTMLElement, HeldStyle>();

/**
 * Lets taps through a sheet's viewport from the moment the sheet starts to
 * leave. The SDK keeps that full-screen viewport hit-testable, with an inline
 * `pointer-events`, until its spring settles: about 0.35 s after the sheet is
 * out of sight, in which the next tap on the page did nothing.
 */
function releaseViewport(el: HTMLElement) {
  const host = sheetViewport(el);
  if (!host || released.has(host)) return;
  released.set(host, {
    value: host.style.getPropertyValue("pointer-events"),
    priority: host.style.getPropertyPriority("pointer-events"),
  });
  host.style.setProperty("pointer-events", "none", "important");
}

/** Gives a reopened sheet's viewport back whatever the SDK had set on it. */
function restoreViewport(el: HTMLElement) {
  const host = el.parentElement;
  const held = host ? released.get(host) : undefined;
  if (!host || !held) return;
  released.delete(host);
  if (held.value) host.style.setProperty("pointer-events", held.value, held.priority);
  else host.style.removeProperty("pointer-events");
}

/**
 * A ref for every UI SDK sheet surface (Dialog presented as a sheet, Sheet,
 * Menu and Select sheets). On every open and close it:
 *
 * - lets taps through the sheet's viewport as soon as it starts to close
 *   (`releaseViewport`), and restores it when the sheet opens again;
 * - with reduced motion, jumps the SDK's slide to its end and puts a sheet
 *   stranded off screen at its open snap point. On touch screens the
 *   scroll-snap driver slides sheets even with reduced motion on, and a sheet
 *   whose content resizes while it opens can stay scrolled off screen (see
 *   docs/upstream-ui-sdk.md).
 *
 * Popover presentations have no `data-driver` and are left alone.
 */
function sheetSurfaceRef(el: HTMLElement | null) {
  if (!el || typeof requestAnimationFrame !== "function") return;
  let frame = 0;
  const after = (count: number, run: () => void) => {
    frame = requestAnimationFrame(() => (count > 1 ? after(count - 1, run) : run()));
  };
  const reveal = (left: number) => {
    revealStuckSheet(el);
    if (left > 1) frame = requestAnimationFrame(() => reveal(left - 1));
  };
  const opened = () => {
    restoreViewport(el);
    cancelAnimationFrame(frame);
    // The SDK lays an opening sheet out over its first frames (the slide hides
    // that), so the open finishes after them.
    after(3, () => {
      finishSheetMotion(el);
      reveal(REVEAL_FRAMES);
    });
  };
  const closed = () => {
    releaseViewport(el);
    finishSheetMotion(el);
    cancelAnimationFrame(frame);
    after(1, () => finishSheetMotion(el));
  };
  let wasOpen = el.hasAttribute("data-open");
  if (wasOpen) opened();
  const observer = new MutationObserver(() => {
    const open = el.hasAttribute("data-open");
    if (el.hasAttribute("data-ending-style") || el.hasAttribute("data-closed")) closed();
    else if (open && !wasOpen) opened();
    wasOpen = open;
  });
  observer.observe(el, {
    attributes: true,
    attributeFilter: ["data-open", "data-closed", "data-ending-style"],
  });
  return () => {
    cancelAnimationFrame(frame);
    observer.disconnect();
  };
}

export { sheetSurfaceRef };
