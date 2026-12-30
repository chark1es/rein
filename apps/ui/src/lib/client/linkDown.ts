import type { ConnectionSnapshot } from "./types";

/**
 * How long the open thread, its composer and its approvals go on as if the
 * link were up (ADR-297). Most drops heal within a second or two, and what is
 * pressed meanwhile waits for the reconnect anyway.
 */
export const LINK_GRACE_MS = 3_000;

/** What decides it; a partial store in a test may leave the date out. */
type LinkState = Pick<ConnectionSnapshot, "status" | "downSince">;

/** When the page was last shown again: a drop nobody saw starts counting then. */
let shownAt = 0;
const listeners = new Set<() => void>();
let watching = false;

function onShown(): void {
  if (document.visibilityState !== "visible") return;
  shownAt = Date.now();
  for (const listener of [...listeners]) listener();
}

/** Hears the page being shown again, which starts the wait over. */
export function onPageShown(listener: () => void): () => void {
  if (!watching && typeof document !== "undefined") {
    watching = true;
    document.addEventListener("visibilitychange", onShown);
  }
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** The value `onPageShown` announces, for `useSyncExternalStore`. */
export function pageShownAt(): number {
  return shownAt;
}

/**
 * When a link counts as lost, for one that is given `graceMs` to come back:
 * null while it is up, 0 for one that is lost already (the client gave up, or
 * a drop with no date), and `Infinity` for a first connect that has not failed
 * yet, which nothing should call lost.
 */
export function linkDownAt(link: LinkState | undefined, graceMs = LINK_GRACE_MS): number | null {
  if (link?.status === "online") return null;
  if (link === undefined || link.status === "offline") return 0;
  const since = link.downSince ?? null;
  if (since === null) return link.status === "connecting" ? Number.POSITIVE_INFINITY : 0;
  return Math.max(since, shownAt) + graceMs;
}
