/**
 * One clock for every thinking orb on screen.
 *
 * `thinking-orbs`' own component repaints its canvas on every animation
 * frame, each orb on its own loop: 60–120 repaints a second for a 14 px icon,
 * once for the thread header and once per working subagent line. Here every
 * visible orb repaints from one timer at `ORB_FPS` (T3 Code #18191 stepped its
 * shimmer the same way), and the timer stops while no orb is visible or the
 * page is hidden.
 */

/** Repaints a second: smooth enough for a small glyph. */
export const ORB_FPS = 24;

type Orb = {
  /** Paints the orb at `seconds` on the page's clock. */
  draw: (seconds: number) => void;
  visible: boolean;
};

const orbs = new Set<Orb>();
const byCanvas = new WeakMap<Element, Orb>();
let timer: ReturnType<typeof setTimeout> | null = null;
let observer: IntersectionObserver | null = null;
let listening = false;

function pageHidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

function seconds(): number {
  return performance.now() / 1_000;
}

function stop(): void {
  if (timer !== null) clearTimeout(timer);
  timer = null;
}

function schedule(): void {
  if (timer !== null || pageHidden()) return;
  for (const orb of orbs) {
    if (orb.visible) {
      timer = setTimeout(tick, 1_000 / ORB_FPS);
      return;
    }
  }
}

function tick(): void {
  timer = null;
  const now = seconds();
  for (const orb of orbs) if (orb.visible) orb.draw(now);
  schedule();
}

function onVisibility(): void {
  if (pageHidden()) stop();
  else schedule();
}

function visibilityObserver(): IntersectionObserver | null {
  if (observer || typeof IntersectionObserver === "undefined") return observer;
  observer = new IntersectionObserver((entries) => {
    for (const entry of entries) {
      const orb = byCanvas.get(entry.target);
      if (orb) orb.visible = entry.isIntersecting;
    }
    schedule();
  });
  return observer;
}

/**
 * Keeps `canvas` repainting with `draw` while it is on screen. Paints once at
 * once; returns the function that stops it.
 */
export function animateOrb(canvas: HTMLCanvasElement, draw: (seconds: number) => void): () => void {
  const orb: Orb = { draw, visible: true };
  orbs.add(orb);
  byCanvas.set(canvas, orb);
  visibilityObserver()?.observe(canvas);
  if (!listening && typeof document !== "undefined") {
    document.addEventListener("visibilitychange", onVisibility);
    listening = true;
  }
  draw(seconds());
  schedule();
  return () => {
    orbs.delete(orb);
    byCanvas.delete(canvas);
    observer?.unobserve(canvas);
    if (orbs.size === 0) {
      stop();
      observer?.disconnect();
      observer = null;
      if (listening) document.removeEventListener("visibilitychange", onVisibility);
      listening = false;
    }
  };
}

/** Orbs animating now. For tests. */
export function animatedOrbCount(): number {
  return orbs.size;
}

/**
 * Whether an orb draws light ink, as `thinking-orbs` decides it: the nearest
 * `data-theme` or `dark`/`light` class above it, else the system scheme.
 */
export function orbIsDark(element: Element | null): boolean {
  for (let node = element; node; node = node.parentElement) {
    const theme = node.getAttribute("data-theme");
    if (theme === "dark") return true;
    if (theme === "light") return false;
    if (node.classList.contains("dark")) return true;
    if (node.classList.contains("light")) return false;
  }
  return typeof matchMedia === "undefined" || matchMedia("(prefers-color-scheme: dark)").matches;
}

const themeListeners = new Set<() => void>();
let themeObserver: MutationObserver | null = null;
let schemeQuery: MediaQueryList | null = null;

function themeChanged(): void {
  for (const listener of themeListeners) listener();
}

/**
 * Calls `listener` when a theme attribute or the system scheme changes. One
 * observer serves every orb, where each used to watch the whole document.
 */
export function onOrbThemeChange(listener: () => void): () => void {
  themeListeners.add(listener);
  if (themeListeners.size === 1) {
    if (typeof MutationObserver !== "undefined" && typeof document !== "undefined") {
      themeObserver = new MutationObserver(themeChanged);
      themeObserver.observe(document.documentElement, {
        attributes: true,
        attributeFilter: ["class", "data-theme"],
        subtree: true,
      });
    }
    if (typeof matchMedia !== "undefined") {
      schemeQuery = matchMedia("(prefers-color-scheme: dark)");
      schemeQuery.addEventListener?.("change", themeChanged);
    }
  }
  return () => {
    themeListeners.delete(listener);
    if (themeListeners.size > 0) return;
    themeObserver?.disconnect();
    themeObserver = null;
    schemeQuery?.removeEventListener?.("change", themeChanged);
    schemeQuery = null;
  };
}
