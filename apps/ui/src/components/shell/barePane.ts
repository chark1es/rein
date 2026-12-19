import { type RefObject, useLayoutEffect } from "react";

/** The panes with no header of their own (Settings, Welcome, the start screen, no computer). */
const BARE = ".q-page, .q-center-empty, .q-home-empty";

/** Whether the main pane in `host` (AppShell's `.q-pane-host`) starts without a header. */
export function isBarePane(host: Element | null): boolean {
  const first = host?.querySelector(":scope > .q-main")?.firstElementChild;
  return first ? first.matches(BARE) : false;
}

/**
 * Marks `ref`'s element with `data-bare-pane` while the desktop's main pane
 * starts without a header, kept current as the pane changes. The attribute is
 * written straight from the observer, before the next paint, so it never lags
 * the pane by a frame the way a React state update would. It watches only the
 * pane host's and the pane's own child lists, so a streamed reply deep inside
 * the pane never wakes it. The CSS equivalent, a `:has()` on `.q-app`, made
 * every insertion in the thread restyle much of the app (WP32).
 */
export function useBarePane(ref: RefObject<Element | null>): void {
  useLayoutEffect(() => {
    const host = document.querySelector(".q-app .q-pane-host");
    if (!host) return;
    let pane: Element | null = null;
    const paneChildren = new MutationObserver(() => check());
    function check() {
      const next = host?.querySelector(":scope > .q-main") ?? null;
      if (next !== pane) {
        paneChildren.disconnect();
        pane = next;
        if (pane) paneChildren.observe(pane, { childList: true });
      }
      ref.current?.toggleAttribute("data-bare-pane", isBarePane(host));
    }
    const hostChildren = new MutationObserver(check);
    hostChildren.observe(host, { childList: true });
    check();
    return () => {
      hostChildren.disconnect();
      paneChildren.disconnect();
    };
  }, [ref]);
}
