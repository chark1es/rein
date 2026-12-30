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
