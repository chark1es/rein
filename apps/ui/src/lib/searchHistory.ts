import { fold } from "@/lib/palette";
import { changeKey, readKey, recordIn } from "@/lib/sharedKey";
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
  const stored = readKey(HISTORY_KEY);
  // Asked again the next time, rather than taken for none.
  if (stored === undefined) return NONE;
  historyCache = ownSearches(stored);
  return historyCache;
}

/**
 * What is stored, if it is this account's. An older build's bare list does not say
 * whose it is, and an account may have signed out there without a trace: it goes.
 */
function ownSearches(stored: string | null): string[] {
  if (stored?.startsWith("[")) changeKey(HISTORY_KEY, () => null);
  const { after, searches } = recordIn(stored);
  if (!Array.isArray(searches) || after !== accountMark()) return NONE;
  return searches.filter((entry) => typeof entry === "string").slice(0, HISTORY_LIMIT);
}

/** Remembers a search the person used (they opened one of its results). */
export function rememberSearch(query: string): void {
  // The person is signed out, or somebody else is signed in: this window has not been loaded since.
  if (signedOutElsewhere()) return;
  const next = rememberQuery(readSearchHistory(), query);
  if (next.join("\u0000") === readSearchHistory().join("\u0000")) return;
  const isStored = changeKey(HISTORY_KEY, (stored) =>
    JSON.stringify({ after: accountMark(), searches: rememberQuery(ownSearches(stored), query) }),
  );
  // Private windows and full storage keep the list for this session only.
  historyCache = isStored ? null : next;
  for (const listener of historyListeners) listener();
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
