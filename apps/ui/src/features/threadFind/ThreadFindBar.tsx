import { ChevronDownIcon, ChevronUpIcon, XIcon } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Tip } from "@/components/ui/tooltip";
import { focusAgain } from "@/features/composer/autofocus";
import { useLatest } from "@/hooks/use-latest";
import { useRootFlag } from "@/hooks/use-root-flag";
import { formatNumber } from "@/lib/i18n";
import { chordFromEvent, formatChord } from "@/lib/keybindings";
import { fold } from "@/lib/palette";
import { useBackLayer } from "@/lib/platform/backStack";
import { loadEarlierUntil, useApp } from "@/lib/store/appStore";
import type { StreamTurn } from "@/lib/store/projection";
import {
  countOccurrences,
  type FindMatch,
  type FoldedItems,
  findMatches,
  findTarget,
  matchId,
  quotedOccurrence,
  rangesIn,
  stepMatch,
} from "@/lib/threadFind";
import {
  beginJump,
  closeThreadFind,
  endJump,
  type FindJump,
  leaveJump,
  refineJump,
  revealToolForFind,
  setThreadFindQuery,
  settleJump,
  useThreadFind,
} from "./store";

/** The stream scrolls a row into view when it hears this (see ThreadStream). */
export const FIND_ROW_EVENT = "rein:find-row";

const ALL = "rein-find";
const CURRENT = "rein-find-current";

/** The match on show, and the query it was found for. */
type FindPlace = { query: string; index: number; id: string };

type HighlightRegistry = {
  set: (name: string, value: unknown) => void;
  delete: (name: string) => void;
};

/** The CSS Custom Highlight API, where the webview has it. */
function highlights(): { registry: HighlightRegistry; make: (ranges: Range[]) => unknown } | null {
  const css = globalThis.CSS as unknown as { highlights?: HighlightRegistry } | undefined;
  const Ctor = (globalThis as { Highlight?: new (...ranges: Range[]) => unknown }).Highlight;
  if (!css?.highlights || !Ctor) return null;
  return { registry: css.highlights, make: (ranges) => new Ctor(...ranges) };
}

/** Makes `range` the document's selection. */
function selectRange(range: Range): void {
  const selection = window.getSelection();
  if (!selection) return;
  selection.removeAllRanges();
  selection.addRange(range);
}

/** Cmd/Ctrl+G steps forward, with Shift back, as in a browser's own find. */
function stepOf(event: KeyboardEvent): 1 | -1 | null {
  const chord = chordFromEvent(event);
  if (!chord) return null;
  const written = formatChord(chord);
  return written === "mod+g" ? 1 : written === "mod+shift+g" ? -1 : null;
}

/** Whether `element` is where `match` is: its item, on its row. */
function holds(element: HTMLElement, match: FindMatch): boolean {
  if (element.dataset.findItem !== match.key) return false;
  const row = element.closest<HTMLElement>("[data-index]")?.dataset.index;
  return row === undefined || row === String(match.row);
}

function jumpText(jump: FindJump, failed: boolean) {
  if (jump.state === "gone") return "find.gone";
  if (jump.state === "there") return "find.none";
  return failed ? "find.unread" : "find.looking";
}

const NO_TURNS: readonly string[] = [];

const SAID = {
  looking: "find.saidLooking",
  gone: "find.saidGone",
  there: "find.none",
} as const;

function clearHighlights(): void {
  const api = highlights();
  api?.registry.delete(ALL);
  api?.registry.delete(CURRENT);
}

/**
 * Find in thread (Cmd/Ctrl+F, ADR-110): searches every loaded message, plan
 * and tool call of the open thread, including rows scrolled out of view and
 * folded tool output. Enter and Shift+Enter step through matches; Escape
 * closes and puts focus back where it was.
 */
export function ThreadFindBar({
  threadId,
  turns,
  root,
}: {
  threadId: string;
  turns: readonly StreamTurn[];
  /** The thread pane, which holds the stream. */
  root: HTMLElement | null;
}) {
  const { t } = useTranslation("thread");
  const find = useThreadFind();
  const open = find.open && find.threadId === threadId;
  // The floating notices move under the bar.
  useRootFlag("thread-find", open);
  const input = useRef<HTMLInputElement | null>(null);
  const returnFocus = useRef<HTMLElement | null>(null);
  // Where the search stands; another query starts at its first match. The
  // match is held by name: its number changes when older turns join above it,
  // and it must not.
  const [place, setPlace] = useState<FindPlace | null>(null);
  /** Counts the person's own steps, so a step onto the same match shows it again. */
  const [steps, setSteps] = useState(0);
  /** The current match is shown as the page selection (no highlight API). */
  const selectedMatch = useRef(false);
  // One search's folded text, dropped when the bar closes.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `open` starts a new search
  const folded = useMemo<FoldedItems>(() => new WeakMap(), [open]);
  const matches = useMemo(
    () => (open ? findMatches(turns, find.query, folded) : []),
    [open, turns, find.query, folded],
  );
  // The message a search result named (ADR-314). Until Find stands on it, no
  // match is current: another message with the same words is not what was chosen.
  const jump = open ? find.jump : null;
  const jumping = jump?.state;
  const looking = jump?.state === "looking" ? jump : null;
  const failed = useApp((state) => state.logs[threadId]?.earlierFailed === true);
  /** What is loaded is the thread as the daemon has it, not this device's copy. */
  const live = useApp((state) => {
    const log = state.logs[threadId];
    return log?.loaded === true && !log.loading && !log.cached && !log.needsTail;
  });
  const atStart = useApp((state) => state.logs[threadId]?.earlier === undefined);
  /** What a rewind took out of the loaded turns. */
  const cutTurns = useApp((state) => state.logs[threadId]?.cutTurns) ?? NO_TURNS;
  const landing = useMemo(
    () => (looking && live ? findTarget(turns, looking.target) : null),
    [looking, live, turns],
  );
  const index = useMemo(() => {
    if (landing && looking) {
      const { itemId, quote } = looking.target;
      const first = matches.findIndex((match) => match.row === landing.row && match.key === itemId);
      if (first < 0) return -1;
      const wanted = quotedOccurrence(landing.text, fold(find.query.trim()), quote);
      return matches[first + wanted]?.row === landing.row ? first + wanted : first;
    }
    if (jump) return -1;
    if (place === null || place.query !== find.query) return matches.length > 0 ? 0 : -1;
    const there = matches[place.index];
    if (there && matchId(there) === place.id) return place.index;
    const moved = matches.findIndex((match) => matchId(match) === place.id);
    // It is gone (a rewind): the nearest one left.
    return moved >= 0 ? moved : Math.min(place.index, matches.length - 1);
  }, [matches, place, find.query, landing, looking, jump]);
  const current = index >= 0 ? matches[index] : undefined;
  const currentId = current ? matchId(current) : null;
  const latest = useLatest({ matches, index, current });
  // A long thread opens at its newest turns (ADR-229). With no match among
  // them, Find reads older pages until one turns up or the thread's start
  // is reached, so text a message search found is never reported missing.
  const earlierReady = useApp((state) => {
    const log = state.logs[threadId];
    return (
      log?.earlier !== undefined &&
      !log.loadingEarlier &&
      !log.loading &&
      !log.cached &&
      !log.earlierFailed
    );
  });
  /** Older pages may still have the query: nothing is said about it yet. */
  const moreToRead = useApp((state) => {
    const log = state.logs[threadId];
    return log?.earlier !== undefined && !log.earlierFailed && !log.cached;
  });
  const hasMatch = matches.length > 0;
  const target = looking?.target;
  const reached = target ? landing !== null : jump !== null || hasMatch;
  useEffect(() => {
    const query = find.query;
    if (!open || !earlierReady || reached || !query.trim()) return;
    let wanted = true;
    void loadEarlierUntil(
      threadId,
      (loaded) =>
        target
          ? findTarget(loaded, target) !== null
          : findMatches(loaded, query, folded).length > 0,
      () => wanted,
    );
    return () => {
      wanted = false;
    };
  }, [open, earlierReady, reached, find.query, threadId, folded, target]);

  // A jump ends on its message, or without one: at the thread's start, and
  // when a rewind took the thread's end away while older pages were read.
  const begun = useRef<{ target: object; end: string | undefined } | null>(null);
  useEffect(() => {
    if (!looking) return;
    beginJump(looking);
    if (!live) return;
    const { target } = looking;
    if (begun.current?.target !== target) begun.current = { target, end: turns.at(-1)?.id };
    const { end } = begun.current;
    if (end !== undefined && !turns.some((turn) => turn.id === end)) {
      // Read again from its newest turns after a gap, the thread can have gone on past
      // that end: it is in the pages before these, and so may the message be.
      if (!atStart && !cutTurns.includes(end)) {
        begun.current = { target, end: turns.at(-1)?.id };
        return;
      }
      settleJump(looking, "gone");
      return;
    }
    if (!landing) {
      if (atStart) settleJump(looking, "gone");
      return;
    }
    if (index < 0) {
      // The message breaks these words over lines: go by one it has whole.
      const term = target.terms.find((word) => countOccurrences(landing.text, word) > 0);
      if (term !== undefined && term !== find.query) {
        refineJump(looking, term);
        return;
      }
      window.dispatchEvent(
        new CustomEvent(FIND_ROW_EVENT, { detail: { threadId, row: landing.row } }),
      );
      settleJump(looking, "there");
      return;
    }
    // Only once the place is held: the search goes on from it, not from its first match.
    if (place !== null && place.query === find.query && place.id === currentId) endJump(looking);
  }, [
    looking,
    live,
    atStart,
    cutTurns,
    landing,
    index,
    turns,
    threadId,
    find.query,
    place,
    currentId,
  ]);
  // Another thread was opened: this jump is not taken up on the way back.
  const elsewhere = find.jump !== null && find.threadId !== threadId ? find.jump : null;
  useEffect(() => {
    if (elsewhere) leaveJump(elsewhere);
  }, [elsewhere]);

  // Each open (and Cmd+F again while open) focuses the field with its text selected.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `nonce` changes on every Cmd+F, which must select again
  useLayoutEffect(() => {
    if (!open) return;
    if (!returnFocus.current) {
      const active = document.activeElement;
      returnFocus.current = active instanceof HTMLElement ? active : null;
    }
    input.current?.focus();
    input.current?.select();
  }, [open, find.nonce]);

  // Hold on to the match shown, however the thread grows or shrinks around it.
  // With none (a query that finds nothing, the bar closed) the search is over:
  // the next one starts at its first match, also for a query it had before.
  useEffect(() => {
    setPlace(currentId === null ? null : { query: find.query, index, id: currentId });
  }, [currentId, index, find.query]);

  // What is read out: where a search or a step of the person's own landed. The
  // count beside it goes on by itself while a reply streams, unsaid (ADR-315).
  const [said, setSaid] = useState("");
  const searching = jump === null && !hasMatch && moreToRead;
  // biome-ignore lint/correctness/useExhaustiveDependencies: another query, a step and the end of a search are the triggers
  useEffect(() => {
    if (searching) return;
    const { matches, index } = latest.current;
    setSaid(
      !open || !find.query.trim()
        ? ""
        : jumping
          ? t(jumping === "looking" && failed ? "find.saidUnread" : SAID[jumping])
          : matches.length === 0
            ? t(failed ? "find.saidUnread" : "find.none")
            : t("find.said", {
                current: formatNumber(index + 1),
                total: formatNumber(matches.length),
              }),
    );
  }, [open, find.query, steps, searching, jumping, failed]);

  const stream = useCallback(() => root?.querySelector<HTMLElement>(".q-stream") ?? null, [root]);

  /** Marks every match on screen, and the current one, then brings it into view. */
  const paint = useCallback(
    (scrollToCurrent: boolean) => {
      const { current } = latest.current;
      const container = stream();
      const api = highlights();
      const needle = fold(find.query.trim());
      if (!container || !needle) {
        clearHighlights();
        return;
      }
      const all: Range[] = [];
      let currentRange: Range | null = null;
      let currentElement: HTMLElement | null = null;
      for (const element of container.querySelectorAll<HTMLElement>("[data-find-item]")) {
        const ranges = rangesIn(element, needle);
        all.push(...ranges);
        if (current && !currentElement && holds(element, current)) {
          currentElement = element;
          currentRange = ranges[Math.min(current.occurrence, ranges.length - 1)] ?? null;
        }
      }
      if (api) {
        api.registry.set(ALL, api.make(all));
        if (currentRange) api.registry.set(CURRENT, api.make([currentRange]));
        else api.registry.delete(CURRENT);
      } else if (scrollToCurrent && currentRange) {
        // Webviews without the CSS Custom Highlight API (older WebKitGTK)
        // still see where the match is: it becomes the page's selection, as
        // a browser's own find shows it. Only on a move, so scrolling past
        // other matches never takes the selection.
        selectRange(currentRange);
        selectedMatch.current = true;
      }
      if (!scrollToCurrent || !current) return;
      const box = container.getBoundingClientRect();
      const target =
        currentRange?.getBoundingClientRect?.() ?? currentElement?.getBoundingClientRect();
      if (!target) return;
      if (target.top < box.top + 24 || target.bottom > box.bottom - 24) {
        container.scrollTop += target.top - box.top - box.height / 2;
      }
    },
    [stream, find.query],
  );

  // Move to the current match: reveal its tool call, have the stream render
  // its row, then mark and centre it once the row is on screen. Only when it
  // is another match, or the person asked: a running reply makes new matches
  // many times a second, and the reader may have scrolled on (ADR-295). A jump
  // moves nothing before it has ended on its message: it may still be given up.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `currentId` and `steps` are the triggers
  useEffect(() => {
    if (!open || jumping) return;
    const { current } = latest.current;
    revealToolForFind(current?.toolCallId ?? null);
    if (!current) {
      paint(false);
      return;
    }
    window.dispatchEvent(
      new CustomEvent(FIND_ROW_EVENT, { detail: { threadId, row: current.row } }),
    );
    let second = 0;
    const first = requestAnimationFrame(() => {
      second = requestAnimationFrame(() => paint(true));
    });
    return () => {
      cancelAnimationFrame(first);
      cancelAnimationFrame(second);
    };
  }, [open, currentId, steps, threadId, paint, jumping]);

  // What the thread added since is marked too, and nothing moves for it.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `matches` is the trigger
  useEffect(() => {
    if (!open) return;
    const frame = requestAnimationFrame(() => paint(false));
    return () => cancelAnimationFrame(frame);
  }, [open, matches, paint]);

  // Rows the virtualizer renders while the person scrolls get their marks too.
  useEffect(() => {
    const container = stream();
    if (!open || !container) return;
    let frame = 0;
    const onScroll = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => paint(false));
    };
    container.addEventListener("scroll", onScroll, { passive: true });
    return () => {
      cancelAnimationFrame(frame);
      container.removeEventListener("scroll", onScroll);
    };
  }, [open, stream, paint]);

  useEffect(() => {
    if (!open) clearHighlights();
    return clearHighlights;
  }, [open]);

  const close = () => {
    closeThreadFind();
    const back = returnFocus.current;
    returnFocus.current = null;
    if (back) focusAgain(back);
  };
  useBackLayer(open, close);

  const step = (direction: 1 | -1) => {
    // Moving on by hand ends a jump; the matches there are count from here.
    if (jump) endJump(jump);
    const { matches, index } = latest.current;
    const next = stepMatch(index, matches.length, direction);
    const match = matches[next];
    if (!match) return;
    setPlace({ query: find.query, index: next, id: matchId(match) });
    setSteps((count) => count + 1);
  };
  const stepRef = useLatest(step);

  // Ahead of the chord's other uses, wherever focus is in the thread; a
  // terminal keeps its own Ctrl+G.
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.isComposing || event.keyCode === 229) return;
      const direction = stepOf(event);
      if (direction === null) return;
      const target = event.target instanceof Element ? event.target : null;
      if (target?.closest(".terminal-surface")) return;
      if (target && target !== document.body && !root?.contains(target)) return;
      event.preventDefault();
      event.stopPropagation();
      stepRef.current(direction);
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [open, root]);

  if (!open) return null;

  const hasQuery = find.query.trim().length > 0;

  return (
    <search className="q-find" aria-label={t("find.label")}>
      <input
        ref={input}
        className="q-find-in"
        value={find.query}
        placeholder={t("find.placeholder")}
        aria-label={t("find.label")}
        spellCheck={false}
        autoCapitalize="none"
        autoCorrect="off"
        onChange={(event) => setThreadFindQuery(event.target.value)}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return;
          if (selectedMatch.current && event.key !== "Enter") {
            // The match took the page selection; typing goes back to the field.
            selectedMatch.current = false;
            const field = event.currentTarget;
            field.setSelectionRange(field.value.length, field.value.length);
          }
          if (event.key === "Enter") {
            event.preventDefault();
            // The Enter that chose the result may still be held down.
            if (looking && event.repeat) return;
            step(event.shiftKey ? -1 : 1);
          } else if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            close();
          }
        }}
      />
      <span className="sr-only" role="status" aria-live="polite">
        {said}
      </span>
      <span className="q-find-count q-num">
        {!hasQuery
          ? null
          : jump
            ? t(jumpText(jump, failed))
            : matches.length > 0
              ? t("find.count", {
                  current: formatNumber(index + 1),
                  total: formatNumber(matches.length),
                })
              : t("find.none")}
      </span>
      <Tip label={t("find.previous")}>
        <button
          type="button"
          className="q-ibtn"
          aria-label={t("find.previous")}
          aria-disabled={matches.length === 0}
          onClick={() => step(-1)}
        >
          <ChevronUpIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </button>
      </Tip>
      <Tip label={t("find.next")}>
        <button
          type="button"
          className="q-ibtn"
          aria-label={t("find.next")}
          aria-disabled={matches.length === 0}
          onClick={() => step(1)}
        >
          <ChevronDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </button>
      </Tip>
      <Tip label={t("find.close")}>
        <button type="button" className="q-ibtn" aria-label={t("find.close")} onClick={close}>
          <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </button>
      </Tip>
    </search>
  );
}
