import { fold } from "@/lib/palette";
import { accountMark, signedOutElsewhere } from "@/lib/store/cache/instance";

/**
 * The recent thread searches, kept on this device for the account. Apart from the search itself, which loads
 * with the palette: signing out forgets them whether or not it was ever opened (ADR-321).
 *
 * They are stored with the sign-out they came after (`accountMark`). A window left open across one made in
 * another shows none of the next account's, adds none, and what it had written late is not theirs to read.
 */

const HISTORY_KEY = "rein.threadSearchHistory";
export const HISTORY_LIMIT = 8;

/** Puts `query` first, without repeats (ignoring case and spacing), keeping `limit`. */
export function rememberQuery(
  history: readonly string[],
  query: string,
  limit = HISTORY_LIMIT,
): string[] {
  const value = query.replace(/\s+/g, " ").trim();
  if (!value) return [...history];
  const key = fold(value);
  return [value, ...history.filter((entry) => fold(entry) !== key)].slice(0, limit);
}

const NONE: string[] = [];
let historyCache: string[] | null = null;
const historyListeners = new Set<() => void>();

export function readSearchHistory(): string[] {
  if (signedOutElsewhere()) return NONE;
  if (historyCache) return historyCache;
  try {
    const parsed: unknown = JSON.parse(window.localStorage.getItem(HISTORY_KEY) ?? "null");
    historyCache = ownSearches(parsed)
      .filter((entry): entry is string => typeof entry === "string")
      .slice(0, HISTORY_LIMIT);
  } catch {
    historyCache = NONE;
  }
  return historyCache;
}

/**
 * What is stored, if it is this account's. An older build's bare list does not say
 * whose it is, and an account may have signed out there without a trace: it goes.
 */
function ownSearches(stored: unknown): unknown[] {
  if (Array.isArray(stored)) window.localStorage.removeItem(HISTORY_KEY);
  const { after, searches } = (stored ?? {}) as { after?: unknown; searches?: unknown };
  return Array.isArray(searches) && after === accountMark() ? searches : [];
}

function writeSearchHistory(next: string[]): void {
  historyCache = next;
  try {
    const stored = { after: accountMark(), searches: next };
    window.localStorage.setItem(HISTORY_KEY, JSON.stringify(stored));
  } catch {
    // Private windows and full storage keep the list for this session only.
  }
  for (const listener of historyListeners) listener();
}

/** Remembers a search the person used (they opened one of its results). */
export function rememberSearch(query: string): void {
  // The person is signed out, or somebody else is signed in: this window has not been loaded since.
  if (signedOutElsewhere()) return;
  const next = rememberQuery(readSearchHistory(), query);
  if (next.join("\u0000") !== readSearchHistory().join("\u0000")) writeSearchHistory(next);
}

/**
 * Forgets them all: they are the person's words, and go with the account. Not the
 * stored ones once another window signed out: those are the next account's.
 */
export function clearSearchHistory(): void {
  historyCache = null;
  try {
    if (!signedOutElsewhere()) window.localStorage.removeItem(HISTORY_KEY);
  } catch {
    // Storage that refuses this refused to keep them, too.
    historyCache = NONE;
  }
  for (const listener of historyListeners) listener();
}

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  // Another window searched, or signed out: never written back from memory here.
  window.addEventListener("storage", ({ key }) => {
    if (key !== null && key !== HISTORY_KEY) return;
    historyCache = null;
    for (const listener of historyListeners) listener();
  });
}

export function subscribeSearchHistory(listener: () => void): () => void {
  historyListeners.add(listener);
  return () => historyListeners.delete(listener);
}

/** For tests: forget the cached list so the next read goes to storage. */
export function resetSearchHistoryCache(): void {
  historyCache = null;
}
