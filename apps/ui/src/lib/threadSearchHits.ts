/**
 * The palette's thread search: what it finds, in which order, and what was
 * searched for before. How a text matches is in threadSearch.ts.
 */
import type { ThreadSearchHit, ThreadSummary } from "@/gen";
import { fold } from "@/lib/palette";
import type { FindTarget } from "@/lib/threadFind";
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
  const haystack = fold(snippet).replace(/\s+/g, " ");
  const candidates = findTerms(raw);
  return candidates.find((term) => haystack.includes(term)) ?? candidates[0] ?? "";
}

/**
 * What find can look for in a message the query matched, the best first: the
 * whole query, its phrases, its words, and last the words of its phrases, for
 * a phrase the message breaks over two lines: the longest of them says most.
 */
function findTerms(raw: string): string[] {
  const query = parseSearchQuery(raw);
  const typed = fold(raw)
    .replace(/[“”„"]/g, " ")
    .replace(/\s+/g, " ")
    .trim();
  const broken = query.phrases
    .flatMap((phrase) => phrase.split(" "))
    .sort((one, other) => other.length - one.length);
  return [typed, ...query.phrases, ...query.words, ...broken].filter(Boolean);
}

/**
 * The very message a hit quotes, for find to open on (ADR-314). Undefined for
 * a daemon that does not name it: find then goes by the text alone.
 */
export function targetOfHit(raw: string, hit: ThreadSearchHit): FindTarget | undefined {
  if (!hit.turn_id || !hit.item_id) return undefined;
  return { turnId: hit.turn_id, itemId: hit.item_id, quote: hit.snippet, terms: findTerms(raw) };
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

export {
  clearSearchHistory,
  HISTORY_LIMIT,
  readSearchHistory,
  rememberQuery,
  rememberSearch,
  resetSearchHistoryCache,
  subscribeSearchHistory,
} from "./searchHistory";
