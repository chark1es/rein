/**
 * Back, the same from every way in (ADR-260): Android's button or gesture
 * (`window.__reinBack()`), the iPhone's edge swipe (`edgeSwipe.ts`) and the
 * back controls on screen.
 *
 * Back closes what is open, then returns to the screen before, then goes one
 * level up when an alert or a link opened this one and nothing is behind it.
 * It never walks out of rein's own history entries, which `router.ts` counts.
 *
 * The page walks the history itself rather than leave it to Android's
 * `WebView.goBack()`, which skips entries added without a touch.
 */
import {
  entryBehind,
  forgetBehind,
  parentRoute,
  type Route,
  readRoute,
  stepsBackTo,
} from "@/lib/router";
import { navigate } from "@/lib/store/appStore";
import { backHeld, closeTopLayer, hasOpenLayer } from "./backStack";
import { isConversationWindow } from "./conversationWindow";
import { tauriInternals } from "./tauri";

type BackWindow = Window & { __reinBack?: () => boolean };

/** How long a walk back may take before it counts as having gone nowhere. */
const WALK_TIMEOUT_MS = 1_000;

/**
 * A walk back is on its way. The browser moves a moment after it is asked, so
 * a second press before then would be judged by the entry being left, and
 * could walk out of the app.
 */
let walking = false;

function walkBack(steps: number): void {
  const entry: unknown = window.history.state;
  const arrived = () => {
    walking = false;
    window.clearTimeout(timer);
    window.removeEventListener("popstate", arrived);
  };
  const timer = window.setTimeout(() => {
    arrived();
    // The browser keeps only the newest few dozen entries, so after a long
    // visit the count can promise one that is gone: go up instead.
    if (window.history.state !== entry) return;
    forgetBehind();
    leavePage();
  }, WALK_TIMEOUT_MS);
  walking = true;
  window.addEventListener("popstate", arrived);
  if (steps === 1) window.history.back();
  else window.history.go(-steps);
}

function onPhone(): boolean {
  return window.matchMedia?.("(max-width: 639px)").matches ?? false;
}

/** The screen above the one shown. A window for one conversation has none. */
function screenAbove(): Route | null {
  return isConversationWindow() ? null : parentRoute(readRoute(), onPhone());
}

/**
 * Leaves the screen for the one it was opened from, or the one above it.
 * False on the root with nothing behind.
 */
export function leavePage(): boolean {
  if (walking) return true;
  const behind = entryBehind();
  if (behind) {
    walkBack(behind.steps);
    return true;
  }
  const above = screenAbove();
  if (!above) return false;
  navigate(above, { replace: true });
  return true;
}

/**
 * What a back control that names its screen does ("‹ Inbox"). It returns to
 * that screen when it is the one before; otherwise it takes this one's place,
 * so Back never reopens what was just left and the history does not grow.
 */
export function goUp(parent: Route): void {
  if (walking) return;
  const steps = stepsBackTo(parent);
  if (steps !== null) walkBack(steps);
  else navigate(parent, { replace: true });
}

/** Back. False only when there is nothing to close and nowhere to go. */
export function goBack(): boolean {
  if (walking) return true;
  if (closeTopLayer()) return true;
  return backHeld() ? false : leavePage();
}

/** Whether {@link goBack} would do something. Changes nothing. */
export function canGoBack(): boolean {
  if (walking) return false;
  if (hasOpenLayer()) return true;
  return !backHeld() && (entryBehind() !== null || screenAbove() !== null);
}

/** The iPhone or iPad app. An iPad may name itself a Mac, which has no touch screen. */
function isIosApp(): boolean {
  if (!tauriInternals()) return false;
  const { userAgent, maxTouchPoints } = window.navigator;
  return /iPhone|iPad|iPod/.test(userAgent) || (/Macintosh/.test(userAgent) && maxTouchPoints > 1);
}

/**
 * Gives the phone its way back. Android's shell asks the page on each press
 * and leaves the app on false. An iPhone's web view has no gesture of its own
 * that would close an open layer first, so the page draws one. A browser
 * keeps its own Back.
 */
export function bootBackButton(): void {
  (window as BackWindow).__reinBack = goBack;
  if (!isIosApp()) return;
  void import("./edgeSwipe")
    .then((module) => module?.installEdgeSwipe({ canGoBack, goBack }))
    .catch(() => undefined);
}
