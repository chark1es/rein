import { fold } from "@/lib/palette";

/**
 * The recent thread searches, kept on this device for the account. Apart from the search itself, which loads
 * with the palette: signing out forgets them whether or not it was ever opened (ADR-321).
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

let historyCache: string[] | null = null;
const historyListeners = new Set<() => void>();

export function readSearchHistory(): string[] {
  if (historyCache) return historyCache;
  try {
    const parsed: unknown = JSON.parse(window.localStorage.getItem(HISTORY_KEY) ?? "[]");
    historyCache = Array.isArray(parsed)
      ? parsed.filter((entry): entry is string => typeof entry === "string").slice(0, HISTORY_LIMIT)
      : [];
  } catch {
    historyCache = [];
  }
  return historyCache;
}

function writeSearchHistory(next: string[]): void {
  historyCache = next;
  try {
    window.localStorage.setItem(HISTORY_KEY, JSON.stringify(next));
  } catch {
    // Private windows and full storage keep the list for this session only.
  }
  for (const listener of historyListeners) listener();
}

/** Remembers a search the person used (they opened one of its results). */
export function rememberSearch(query: string): void {
  const next = rememberQuery(readSearchHistory(), query);
  if (next.join("\u0000") !== readSearchHistory().join("\u0000")) writeSearchHistory(next);
}

/** Forgets them all: they are the person's words, and go with the account. */
export function clearSearchHistory(): void {
  historyCache = null;
  try {
    window.localStorage.removeItem(HISTORY_KEY);
  } catch {
    // Storage that refuses this refused to keep them, too.
    historyCache = [];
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
