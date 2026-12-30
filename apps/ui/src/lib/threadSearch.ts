/**
 * Thread search, shared by the command palette and the thread list filter
 * (ADR-110), after T3 Code's thread search.
 *
 * A query is words and `"exact phrases"`. Every word must appear somewhere in
 * the thread's fields (title, branch, project, host, model, harness), in any
 * order; a quoted phrase must appear as written, words together. Matching
 * ignores case, and accents on Latin letters, the way the palette does.
 *
 * Message text and linked pull requests live on the daemon, not in the
 * summaries the client holds, so they are searched there
 * (`search_threads`, see `useMessageSearch`).
 */
import type { ThreadSummary } from "@/gen";
import { harnessLabel, harnessSlug } from "@/lib/entities";
import { fold } from "@/lib/palette";

export type SearchQuery = {
  /** Folded words outside quotes; each must appear somewhere. */
  words: string[];
  /** Folded quoted phrases; each must appear as written. */
  phrases: string[];
};

/**
 * Splits a query into words and `"quoted phrases"`. An unclosed quote runs to
 * the end, so typing `"fix the` already searches for the phrase so far.
 * Straight and typographic double quotes both count.
 */
export function parseSearchQuery(raw: string): SearchQuery {
  const words: string[] = [];
  const phrases: string[] = [];
  const text = fold(raw).replace(/[“”„]/g, '"');
  let rest = text;
  while (rest.length > 0) {
    const open = rest.indexOf('"');
    const before = open < 0 ? rest : rest.slice(0, open);
    words.push(...before.split(/\s+/).filter(Boolean));
    if (open < 0) break;
    const close = rest.indexOf('"', open + 1);
    const phrase = (close < 0 ? rest.slice(open + 1) : rest.slice(open + 1, close))
      .replace(/\s+/g, " ")
      .trim();
    if (phrase) phrases.push(phrase);
    rest = close < 0 ? "" : rest.slice(close + 1);
  }
  return { words, phrases };
}

export function isEmptyQuery(query: SearchQuery): boolean {
  return query.words.length === 0 && query.phrases.length === 0;
}

/** Whether `haystack` (already folded) holds every word and phrase. */
export function textMatches(haystack: string, query: SearchQuery): boolean {
  const spaced = haystack.replace(/\s+/g, " ");
  return (
    query.words.every((word) => spaced.includes(word)) &&
    query.phrases.every((phrase) => spaced.includes(phrase))
  );
}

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

/** The last folder of a path, either separator. */
export function folderName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

type SearchFields = { title: string; rest: string };

/**
 * The fields each summary was found by, with the host name they hold. A
 * summary is replaced, never changed, so typing folds each thread once and
 * not again for every key.
 */
const knownFields = new WeakMap<ThreadSummary, { hostName: string; fields: SearchFields }>();

/** The fields a thread is found by, folded, title first. */
export function threadSearchFields(thread: ThreadSummary, hostName = ""): SearchFields {
  const known = knownFields.get(thread);
  if (known?.hostName === hostName) return known.fields;
  const fields = readSearchFields(thread, hostName);
  knownFields.set(thread, { hostName, fields });
  return fields;
}

function readSearchFields(thread: ThreadSummary, hostName: string): SearchFields {
  const project = thread.project_path ?? thread.workspace_path;
  return {
    title: fold(thread.title),
    rest: fold(
      [
        thread.branch ?? "",
        project,
        folderName(project),
        thread.workspace_path,
        thread.host,
        hostName,
        thread.model,
        thread.reported_model ?? "",
        harnessLabel(thread.harness),
        harnessSlug(thread.harness),
      ].join(" \u0000 "),
    ),
  };
}

/** Whether a thread's own fields match `query`; an empty query matches every thread. */
export function threadMatches(thread: ThreadSummary, query: SearchQuery, hostName?: string) {
  if (isEmptyQuery(query)) return true;
  const fields = threadSearchFields(thread, hostName);
  return textMatches(`${fields.title} \u0000 ${fields.rest}`, query);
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
