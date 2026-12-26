import { ChevronDownIcon, ChevronUpIcon, XIcon } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Tip } from "@/components/ui/tooltip";
import { useRootFlag } from "@/hooks/use-root-flag";
import { formatNumber } from "@/lib/i18n";
import { fold } from "@/lib/palette";
import { useBackLayer } from "@/lib/platform/backStack";
import { loadEarlierUntil, useApp } from "@/lib/store/appStore";
import type { StreamTurn } from "@/lib/store/projection";
import { findMatches, rangesIn, stepMatch } from "@/lib/threadFind";
import { closeThreadFind, revealToolForFind, setThreadFindQuery, useThreadFind } from "./store";

/** The stream scrolls a row into view when it hears this (see ThreadStream). */
export const FIND_ROW_EVENT = "rein:find-row";

const ALL = "rein-find";
const CURRENT = "rein-find-current";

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
  const [index, setIndex] = useState(-1);
  /** The current match is shown as the page selection (no highlight API). */
  const selectedMatch = useRef(false);
  const matches = useMemo(
    () => (open ? findMatches(turns, find.query) : []),
    [open, turns, find.query],
  );
  const current = index >= 0 ? matches[index] : undefined;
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
  const hasMatch = matches.length > 0;
  useEffect(() => {
    const query = find.query;
    if (!open || !earlierReady || hasMatch || !query.trim()) return;
    let wanted = true;
    void loadEarlierUntil(
      threadId,
      (loaded) => findMatches(loaded, query).length > 0,
      () => wanted,
    );
    return () => {
      wanted = false;
    };
  }, [open, earlierReady, hasMatch, find.query, threadId]);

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

  // A new query starts at the first match.
  // biome-ignore lint/correctness/useExhaustiveDependencies: only the query resets the position
  useEffect(() => {
    setIndex(matches.length > 0 ? 0 : -1);
  }, [find.query, open]);

  // The thread grew or shrank: keep the position in range.
  useEffect(() => {
    if (index >= matches.length) setIndex(matches.length > 0 ? matches.length - 1 : -1);
  }, [index, matches.length]);

  const stream = useCallback(() => root?.querySelector<HTMLElement>(".q-stream") ?? null, [root]);

  /** Marks every match on screen, and the current one, then brings it into view. */
  const paint = useCallback(
    (scrollToCurrent: boolean) => {
      const container = stream();
      const api = highlights();
      const needle = fold(find.query.trim());
      if (!container || !needle) {
        clearHighlights();
        return;
      }
      const all: Range[] = [];
      let currentRange: Range | null = null;
      for (const element of container.querySelectorAll<HTMLElement>("[data-find-item]")) {
        const ranges = rangesIn(element, needle);
        all.push(...ranges);
        if (current && element.dataset.findItem === current.key && !currentRange) {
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
        currentRange?.getBoundingClientRect?.() ??
        container
          .querySelector<HTMLElement>(`[data-find-item="${CSS.escape(current.key)}"]`)
          ?.getBoundingClientRect();
      if (!target) return;
      if (target.top < box.top + 24 || target.bottom > box.bottom - 24) {
        container.scrollTop += target.top - box.top - box.height / 2;
      }
    },
    [stream, find.query, current],
  );

  // Move to the current match: reveal its tool call, have the stream render
  // its row, then mark and centre it once the row is on screen.
  useEffect(() => {
    if (!open) return;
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
  }, [open, current, threadId, paint]);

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
    if (back?.isConnected) back.focus();
  };
  useBackLayer(open, close);

  if (!open) return null;

  const step = (direction: 1 | -1) => setIndex((at) => stepMatch(at, matches.length, direction));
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
            step(event.shiftKey ? -1 : 1);
          } else if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            close();
          }
        }}
      />
      <span className="q-find-count q-num" aria-live="polite">
        {hasQuery
          ? matches.length > 0
            ? t("find.count", {
                current: formatNumber(index + 1),
                total: formatNumber(matches.length),
              })
            : t("find.none")
          : null}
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
