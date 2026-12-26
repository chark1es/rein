/**
 * One tab's find on page (ADR-271): what the bar asks the shell, one question
 * at a time, and what it hears back.
 *
 * Typing outruns a slow page, so only the newest question waits. Whether it
 * starts a search or goes on with one is decided when it is sent: a new text
 * starts one, and so does the same text after the tab loaded another page.
 */

import type { BrowserBridge, TabEvent } from "./bridge";

/**
 * What the page has: only whether the text is there, or, where the webview
 * counts, how many matches there are and which one shows (from 1).
 */
export type PageMatches = {
  found: boolean;
  count: { current: number | null; total: number } | null;
};

export type PageFinder = {
  /** Finds `text`: the first match of a new text, then the next, or with `back` the one before. */
  find(text: string, back?: boolean): void;
  /** Ends the search and unmarks the page. */
  stop(): void;
};

/** How long "no matches" waits for the webview's count to catch up. */
const NONE_WAIT_MS = 200;

export function pageFinder(
  bridge: BrowserBridge,
  tab: string,
  show: (matches: PageMatches | null) => void,
): PageFinder {
  /** The text in the bar, which a page that finished loading is searched for. */
  let wanted = "";
  /** The text the page is searched for now; empty when it is not. */
  let searched = "";
  /** The page may hold marks of a search, to take off at its end. */
  let marked = false;
  let waiting: { text: string; back: boolean } | null = null;
  let busy = false;
  let stopped = false;
  let none: ReturnType<typeof setTimeout> | undefined;

  const say = (matches: PageMatches | null) => {
    clearTimeout(none);
    if (!stopped) show(matches);
  };

  const send = async () => {
    if (busy) return;
    busy = true;
    while (waiting) {
      const { text, back } = waiting;
      waiting = null;
      const fresh = text !== searched;
      if (text === "" && !marked) continue;
      searched = text;
      marked = text !== "";
      if (text === "") say(null);
      try {
        const found = await bridge.find(tab, text, { back: back && !fresh, fresh });
        if (found !== null && !waiting && searched === text) say({ found, count: null });
      } catch {
        // The tab closed, or its page is stuck: the next try starts over.
        if (searched === text) searched = "";
        if (!waiting) say(null);
      }
    }
    busy = false;
  };

  const off = bridge.listen((event: TabEvent) => {
    if (event.tab !== tab) return;
    if (event.kind === "loading" || event.kind === "loaded") {
      // Another page: its matches are not known, and the old search is gone.
      searched = "";
      if (event.kind === "loading") say(null);
      else if (wanted !== "") {
        // One asked while it loaded searched a page that was not there yet.
        waiting = { text: wanted, back: false };
        void send();
      }
    } else if (event.kind === "found" && searched !== "") {
      const { current, total } = event;
      const matches = { found: total > 0, count: { current, total } };
      if (total > 0) {
        say(matches);
        return;
      }
      // A search that just began can report zero before its first match.
      clearTimeout(none);
      none = setTimeout(() => say(matches), NONE_WAIT_MS);
    }
  });

  return {
    find: (text, back = false) => {
      wanted = text;
      waiting = { text, back };
      void send();
    },
    stop: () => {
      stopped = true;
      clearTimeout(none);
      off();
      waiting = { text: "", back: false };
      void send();
    },
  };
}
