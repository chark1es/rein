/**
 * When the Welcome page opens by itself, and where the phone app comes from
 * (ADR-116).
 */
import type { Route } from "@/lib/router";

export const WELCOME_ROUTE: Route = { kind: "placeholder", surface: "welcome", path: "/welcome" };

/**
 * Where the phone app is published today. There is no store listing yet
 * (docs/mobile.md: the App Store upload needs the owner's account, and Play
 * has no public listing), so Android links the latest release, which carries
 * `app-release.apk`. Never a store URL that does not exist.
 */
export const PHONE_RELEASES_URL = "https://github.com/chark1es/rein/releases/latest";

const SEEN_KEY = "rein.welcome.seen";

/** Whether the Welcome page already opened by itself on this device. */
export function welcomeSeen(): boolean {
  try {
    return window.localStorage.getItem(SEEN_KEY) === "1";
  } catch {
    // Storage blocked: never open it by itself rather than on every start.
    return true;
  }
}

export function markWelcomeSeen(): void {
  try {
    window.localStorage.setItem(SEEN_KEY, "1");
  } catch {
    // Nothing to keep; the page is still in Settings → General.
  }
}

export type FirstRunFacts = {
  /** The desktop app talking to its own computer's daemon. */
  attachedLocally: boolean;
  seen: boolean;
  /** The thread list has been read at least once. */
  synced: boolean;
  loadingThreads: boolean;
  threadCount: number;
  /** The person is on the inbox, not somewhere they chose. */
  onInbox: boolean;
};

/**
 * The page opens by itself once, on a fresh local install: the desktop app on
 * its own computer, with no thread yet. A person who already has threads (an
 * upgrade) or who navigated elsewhere is left alone; it stays reachable from
 * Settings → General.
 */
export function shouldOpenWelcome(facts: FirstRunFacts): boolean {
  return (
    facts.attachedLocally &&
    !facts.seen &&
    facts.synced &&
    !facts.loadingThreads &&
    facts.threadCount === 0 &&
    facts.onInbox
  );
}

/** The browser app on the relay this device signs in to (ADR-098). */
export function webAppUrl(connectUrl: string): string | null {
  try {
    const url = new URL("/app/", connectUrl);
    return url.protocol === "https:" || url.protocol === "http:" ? url.toString() : null;
  } catch {
    return null;
  }
}
