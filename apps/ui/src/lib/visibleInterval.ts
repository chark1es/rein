/**
 * Polls that only matter while someone can see the page (a settings page's
 * list, a latency figure, a clock) stop while it is hidden or minimised and
 * catch up the moment it is shown again.
 */

function pageHidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

/**
 * Runs `tick` every `ms` while the page is visible. While it is hidden no
 * timer runs; on return `tick` runs at once and the interval starts again.
 * Returns the stop function.
 */
export function visibleInterval(tick: () => void, ms: number): () => void {
  let timer: ReturnType<typeof setInterval> | null = null;
  const run = () => {
    if (timer === null) timer = setInterval(tick, ms);
  };
  const pause = () => {
    if (timer !== null) clearInterval(timer);
    timer = null;
  };
  const onVisibility = () => {
    if (pageHidden()) {
      pause();
      return;
    }
    if (timer !== null) return;
    tick();
    run();
  };
  if (!pageHidden()) run();
  const canListen = typeof document !== "undefined" && "addEventListener" in document;
  if (canListen) document.addEventListener("visibilitychange", onVisibility);
  return () => {
    pause();
    if (canListen) document.removeEventListener("visibilitychange", onVisibility);
  };
}
