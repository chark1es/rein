/**
 * The palette's thread search: what it finds, in which order, and what was
 * searched for before. How a text matches is in threadSearch.ts.
 */
import type { ThreadSummary } from "@/gen";
import { fold } from "@/lib/palette";
import {
  isEmptyQuery,
  parseSearchQuery,
  type SearchQuery,
  textMatches,
  threadSearchFields,
} from "./threadSearch";

/**
 * The text find-in-thread opens with for a message hit (ADR-110). Find looks
 * for one literal string, so quote marks and word order are dropped: the
 * query's words as typed (quotes stripped) when they appear together in the
 * matching message, else its first phrase or word that does, else its first
 * term. `snippet` is the daemon's excerpt, which holds the match.
 */
export function findTextForHit(raw: string, snippet: string): string {
  const query = parseSearchQuery(raw);
  const typed = fold(raw)
    .replace(/[“”„"]/g, " ")
    .replace(/\s+/g, " ")
    .trim();
  const haystack = fold(snippet).replace(/\s+/g, " ");
  const candidates = [typed, ...query.phrases, ...query.words].filter(Boolean);
  return candidates.find((term) => haystack.includes(term)) ?? candidates[0] ?? "";
}

/**
 * How well a matching thread fits, for ordering results: 0 when it does not
 * match. Everything in the title beats a match that needs other fields, and a
 * title that starts with the query beats one that merely holds it.
 */
export function threadSearchScore(
  thread: ThreadSummary,
  query: SearchQuery,
  hostName?: string,
): number {
  if (isEmptyQuery(query)) return 1;
  const fields = threadSearchFields(thread, hostName);
  if (textMatches(fields.title, query)) {
    const first = query.phrases[0] ?? query.words[0] ?? "";
    return fields.title.startsWith(first) ? 4 : 3;
  }
  return textMatches(`${fields.title} \u0000 ${fields.rest}`, query) ? 2 : 0;
}

function activity(thread: ThreadSummary): number {
  const value = Date.parse(thread.last_activity);
  return Number.isFinite(value) ? value : 0;
}

/**
 * Every thread that matches, best first, then most recently active. Child
 * threads (subagents) are left out, as the list leaves them out.
 */
export function searchThreads(
  threads: readonly ThreadSummary[],
  raw: string,
  hostName: (thread: ThreadSummary) => string | undefined = () => undefined,
): ThreadSummary[] {
  const query = parseSearchQuery(raw);
  return threads
    .filter((thread) => !thread.parent_thread_id)
    .map((thread) => ({ thread, score: threadSearchScore(thread, query, hostName(thread)) }))
    .filter((entry) => entry.score > 0)
    .sort(
      (a, b) =>
        b.score - a.score ||
        activity(b.thread) - activity(a.thread) ||
        (a.thread.thread_id < b.thread.thread_id ? -1 : 1),
    )
    .map((entry) => entry.thread);
}

// ---------------------------------------------------------------------------
// Recent searches (per device)
// ---------------------------------------------------------------------------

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

export function clearSearchHistory(): void {
  writeSearchHistory([]);
}

export function subscribeSearchHistory(listener: () => void): () => void {
  historyListeners.add(listener);
  return () => historyListeners.delete(listener);
}

/** For tests: forget the cached list so the next read goes to storage. */
export function resetSearchHistoryCache(): void {
  historyCache = null;
}
