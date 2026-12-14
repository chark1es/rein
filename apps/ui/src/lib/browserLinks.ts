/**
 * A `localhost` link in a thread's messages (ADR-148). It means the thread's
 * computer, so it opens inside rein rather than in the system browser:
 *
 * - the desktop app on macOS or Windows opens it in the Browser tab, which
 *   reaches another computer's server through the preview tunnel;
 * - the phone app, the hosted web app and Linux open the Preview tab's server
 *   list (ADR-158), where the phone opens the page on the device.
 *
 * Kept small and free of the browser's code, which loads with its tab.
 */

import { secretShell } from "@/lib/platform/secrets";
import { getState, setPanelTab, showServerList } from "@/lib/store/appStore";

/** Whether `href` is an `http(s)` address on this computer's loopback. */
export function isLocalLink(href: string | undefined): boolean {
  if (!href) return false;
  return /^https?:\/\/(localhost|127\.0\.0\.1|\[::1\])(:\d{1,5})?([/?#]|$)/i.test(href.trim());
}

/** Whether this app has the built-in browser (the desktop shell on macOS or Windows). */
export function hasBuiltInBrowser(): boolean {
  if (typeof navigator === "undefined" || secretShell() !== "desktop") return false;
  return !/Linux/i.test(navigator.userAgent);
}

type Pending = { threadId: string; url: string };
let pending: Pending | null = null;
const listeners = new Set<() => void>();

/** Opens a local link for the thread in front; false when there is none. */
export function openLocalLink(href: string): boolean {
  const route = getState().ui.route;
  if (route.kind !== "thread") return false;
  const threadId = route.threadId;
  if (hasBuiltInBrowser()) {
    pending = { threadId, url: href.trim() };
    setPanelTab("browser");
    for (const listener of [...listeners]) listener();
    return true;
  }
  // Whatever the Preview tab showed gives way to the thread's servers, and
  // the server the link names opens there, at the link's own page.
  const link = serverLink(href);
  serverPending = link ? { threadId, ...link, at: Date.now() } : null;
  showServerList(threadId);
  return true;
}

/** The port and the page (path, query, hash) a local link names. */
export function serverLink(href: string): { port: number; route: string } | null {
  try {
    const url = new URL(href.trim());
    const port = url.port ? Number(url.port) : url.protocol === "https:" ? 443 : 80;
    const route = `${url.pathname}${url.search}${url.hash}`;
    return { port, route: route === "/" ? "" : route };
  } catch {
    return null;
  }
}

type ServerPending = { threadId: string; port: number; route: string; at: number };

/** How long a clicked link waits for its server to be listed. */
const SERVER_LINK_WAIT_MS = 15_000;
let serverPending: ServerPending | null = null;

/**
 * The server page a clicked link asked the server list to open for
 * `threadId` on `port`, if any; it is used up.
 */
export function takeServerLink(threadId: string, port: number): { route: string } | null {
  if (serverPending && Date.now() - serverPending.at > SERVER_LINK_WAIT_MS) serverPending = null;
  if (serverPending?.threadId !== threadId || serverPending.port !== port) return null;
  const route = serverPending.route;
  serverPending = null;
  return { route };
}

/** The link waiting for `threadId`'s Browser tab, if any; it is used up. */
export function takeLocalLink(threadId: string): string | null {
  if (pending?.threadId !== threadId) return null;
  const url = pending.url;
  pending = null;
  return url;
}

export function onLocalLink(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
