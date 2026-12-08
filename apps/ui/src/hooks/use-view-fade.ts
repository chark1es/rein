import { type RefObject, useEffect, useLayoutEffect, useRef } from "react";

function popupDuration(): number {
  const value = getComputedStyle(document.documentElement).getPropertyValue("--duration-popup");
  const ms = Number.parseFloat(value);
  return Number.isFinite(ms) ? ms : 180;
}

/**
 * Marks a view's own chrome (a thread's header) that stays put while the rest
 * of the view fades in: the screen always shows where the person is.
 */
export const VIEW_KEEP = "data-view-keep";

/**
 * What a fade animates: the view itself, or, when it has chrome marked
 * {@link VIEW_KEEP}, every other child of it.
 */
function fadeTargets(view: HTMLElement): HTMLElement[] {
  const children = [...view.children].filter(
    (child): child is HTMLElement => child instanceof HTMLElement,
  );
  if (!children.some((child) => child.hasAttribute(VIEW_KEEP))) return [view];
  return children.filter((child) => !child.hasAttribute(VIEW_KEEP));
}

/**
 * Fades the container's first child in whenever `view` changes: a short
 * opacity-only crossfade between views (thread and IDE, settings sections,
 * inbox and thread). Nothing remounts and nothing moves; reduced motion skips it.
 *
 * The fade never holds a view hidden. It sets no lasting style (no `fill`),
 * a view's marked header is never faded, and a fade still running when the
 * view changes again (a second open, Back mid-transition) is cancelled, so
 * two never stack and none is left part-way.
 */
export function useViewFade(ref: RefObject<HTMLElement | null>, view: string) {
  const shown = useRef(view);
  const running = useRef<Animation[]>([]);
  useLayoutEffect(() => {
    if (shown.current === view) return;
    shown.current = view;
    for (const animation of running.current) animation.cancel();
    running.current = [];
    const node = ref.current?.firstElementChild;
    if (!(node instanceof HTMLElement) || typeof node.animate !== "function") return;
    if (window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) return;
    const duration = popupDuration();
    for (const target of fadeTargets(node)) {
      const animation = target.animate([{ opacity: 0 }, { opacity: 1 }], {
        duration,
        easing: "cubic-bezier(0.2, 0, 0, 1)",
      });
      // A test double may return nothing.
      if (animation) running.current.push(animation);
    }
  }, [ref, view]);
  useEffect(
    () => () => {
      for (const animation of running.current) animation.cancel();
      running.current = [];
    },
    [],
  );
}

/** The view a route shows, coarse enough that in-page selections don't fade. */
export function viewKey(
  route: { kind: string; threadId?: string; surface?: string; path?: string },
  mode: string,
): string {
  if (route.kind === "thread") return `${mode}:thread:${route.threadId}`;
  if (route.kind !== "placeholder") return `${mode}:${route.kind}`;
  const depth = route.surface === "settings" || route.surface === "library" ? 3 : 2;
  return `${mode}:${(route.path ?? "").split("/").slice(0, depth).join("/")}`;
}
