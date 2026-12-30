import {
  defaultRangeExtractor,
  observeElementRect,
  type Range as RowRange,
  useVirtualizer,
} from "@tanstack/react-virtual";
import { ArrowDownIcon, CircleCheckIcon, RotateCcwIcon, XIcon } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { SwapLabel } from "@/components/common/SwapLabel";
import { Tip } from "@/components/ui/tooltip";
import { MessageAttachments } from "@/features/attachments/MessageAttachments";
import { TimelineNav } from "@/features/timeline/TimelineNav";
import { type TimelinePlace, TimelineReader } from "@/features/timeline/timeline";
import type { QueuedMessage, ThreadSummary } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { harnessLabel } from "@/lib/entities";
import { absoluteTime, formatCost, formatTokens } from "@/lib/format";
import { formatDuration } from "@/lib/i18n/durations";
import { isSettled, isWorking } from "@/lib/inbox";
import {
  discardUnsentMessage,
  limitThreadReads,
  loadEarlierTurns,
  retryUnsentMessage,
  useApp,
} from "@/lib/store/appStore";
import type { MessageItem, PendingMessage, StreamTurn } from "@/lib/store/projection";
import { isRealTurn } from "@/lib/store/projection";
import {
  placesGeneration,
  recallPlace,
  rememberPlace,
  restoredOffset,
} from "@/lib/store/streamPlaces";
import { cn } from "@/lib/utils";
import { QueuedTurn } from "./QueuedTurn";
import { ReadingAnchor } from "./readingAnchor";
import { StreamFollow, scrollsByKey } from "./streamFollow";
import { measuredOrViewport } from "./streamRect";
import { ThreadAnnouncer } from "./ThreadAnnouncer";
import { TurnBlock, turnSummaryProps } from "./TurnBlock";

/** The height a row is laid out at before it is measured, in px. */
const ROW_ESTIMATE = 160;
/** Space below the last row, in px. */
const STREAM_PADDING_END = 20;
/** Room above the first row for the earlier-messages line (ADR-229), in px. */
const EARLIER_ROW = 44;

type Row =
  | { kind: "turn"; turn: StreamTurn; key: string }
  | { kind: "pending"; message: PendingMessage; key: string }
  | { kind: "queued"; message: QueuedMessage; key: string; index: number };

/**
 * The row a turn shortcut moves to.
 *
 * `realTurns` is the ascending list of rows an agent really ran. Moving back
 * from a row past the first real turn stays on that turn instead of landing on
 * a divider, and moving forward from the last one stays there.
 */
export function nextTurnIndex(
  realTurns: readonly number[],
  current: number,
  direction: number,
): number {
  if (realTurns.length === 0) return Math.max(0, current);
  if (direction < 0) {
    const previous = realTurns.filter((index) => index < current).at(-1);
    return previous ?? (realTurns[0] as number);
  }
  return realTurns.find((index) => index > current) ?? (realTurns.at(-1) as number);
}

/**
 * The person's message before the transcript has it: sending, waiting for the
 * connection in the outbox, sent, or kept as Not sent with its text and a
 * Retry (ADR-093).
 */
export function PendingTurn({ threadId, message }: { threadId: string; message: PendingMessage }) {
  const { t } = useTranslation("thread");
  const { t: tc } = useTranslation("composer");
  if (message.unsent) {
    // A reply that may already be in the thread is never resent on its own:
    // only an explicit Send again, which says it may add a second copy.
    const uncertain = message.uncertain === true;
    return (
      <div className="q-turn q-you-msg" data-unsent={uncertain ? "uncertain" : "unsent"}>
        {message.text ? (
          <div className="q-bubble" dir="auto">
            {message.text}
          </div>
        ) : null}
        <MessageAttachments attachments={message.attachments} align="end" />
        {message.why ? (
          <div className="q-you-why" dir="auto">
            {message.why}
          </div>
        ) : null}
        <div className="q-you-meta">
          <span className={uncertain ? undefined : "q-unsent"}>
            {uncertain ? tc("queue.maybeDelivered") : t("stream.notSent")}
          </span>
          <Tip lazy label={tc("queue.sendAgainTitle")} disabled={!uncertain}>
            <button
              type="button"
              className="q-btn ghost q-edit-here"
              onClick={() => retryUnsentMessage(threadId, message.id)}
            >
              <RotateCcwIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              <SwapLabel labels={[t("stream.retry"), tc("queue.sendAgain")]} on={uncertain} />
            </button>
          </Tip>
          <button
            type="button"
            className="q-btn ghost q-edit-here"
            onClick={() => discardUnsentMessage(threadId, message.id)}
          >
            <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("stream.discard")}
          </button>
        </div>
      </div>
    );
  }
  return (
    <div className={cn("q-turn q-you-msg", message.sending && "q-faint")}>
      {message.text ? (
        <div className="q-bubble" dir="auto">
          {message.text}
        </div>
      ) : null}
      <MessageAttachments attachments={message.attachments} align="end" />
      <div className="q-you-meta">
        <span>
          {!message.sending
            ? t("stream.sent")
            : message.waiting
              ? t("stream.waiting")
              : t("stream.sending")}
        </span>
      </div>
    </div>
  );
}

/**
 * The line under a quiet thread: how it finished, or where it came from.
 *
 * An imported conversation was written elsewhere, so claiming a duration and
 * token count for it would be invented: it says where it came from instead.
 */
export function ThreadReceipt({ summary, turns }: { summary: ThreadSummary; turns: StreamTurn[] }) {
  const { t } = useTranslation("thread");
  // Only a finished turn on a thread that is neither working nor settled.
  if (isWorking(summary) || isSettled(summary) || summary.agent_state !== "done") return null;
  // A switch divider is not a turn the agent wrote: it must neither make a
  // conversation look imported nor hide that it was.
  const written = turns.filter(isRealTurn);
  // An imported conversation with no agent turn at all (only the person's
  // messages, or only the cue rows that stand in for them) still came from
  // somewhere: the summary remembers the source even when no turn carries the
  // flag.
  const copiedOnly = written.length > 0 && written.every((turn) => turn.imported);
  // Copied history is not a finished turn of this thread. An imported
  // conversation says where it came from; a fork says nothing here until it has
  // run a turn of its own, and then its own receipt is the honest one.
  if (copiedOnly && summary.forked_from) return null;
  const imported = written.length > 0 ? copiedOnly : summary.imported_from != null;
  // The thread may have switched harness since the import. The receipt names
  // where the conversation came from, never the provider it runs on now.
  const source =
    summary.imported_from ??
    written.find((turn) => turn.imported && turn.harness)?.harness ??
    summary.harness;
  return (
    <div className="q-live-line">
      <CircleCheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      <span>
        {imported
          ? t("stream.imported", {
              harness: harnessLabel(source),
              time: absoluteTime(summary.last_activity),
            })
          : t("stream.finished", {
              time: absoluteTime(summary.last_activity),
              duration: formatDuration(summary.usage.duration_ms),
              tokens: formatTokens(summary.usage.input_tokens + summary.usage.output_tokens),
              cost: formatCost(summary.usage.cost_micros),
            })}
      </span>
    </div>
  );
}

/** How long after its send a pending message still counts as just sent, in ms. */
const JUST_SENT_MS = 10_000;

/** The key of the row holding `node`, or null outside the rows. */
function rowKeyAt(node: Node | null): string | null {
  const element = node instanceof Element ? node : node?.parentElement;
  return element?.closest<HTMLElement>(".q-vrow")?.dataset.rowKey ?? null;
}

/** The window's height, or 0 where there is no window. */
function viewportHeight(): number {
  return typeof window === "undefined" ? 0 : window.innerHeight;
}

export function ThreadStream({
  threadId,
  summary,
  turns,
  pending,
  onReply,
  onEditFromHere,
  editDisabledReason = null,
  staleAt = null,
}: {
  threadId: string;
  summary: ThreadSummary;
  turns: StreamTurn[];
  pending: PendingMessage[];
  onReply: () => void;
  onEditFromHere?: ((item: MessageItem) => void) | undefined;
  editDisabledReason?: string | null | undefined;
  staleAt?: number | null;
}) {
  const { t } = useTranslation("thread");
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const columnRef = useRef<HTMLDivElement | null>(null);
  // ThreadPane keys the stream by thread, so this is read once per thread
  // shown: a thread opened again lands where it was left, measured rows and
  // all, and one never visited (or left at its end) opens at its end
  // (ADR-114). The place is per host, and kept only while its row is there.
  // Keyed by computer too: two computers can share a host name (ADR-115).
  const front = useApp((state) => state.focus);
  const host = `${front ?? ""}\u0000${summary.host}`;
  const place = useRef(recallPlace(host, threadId)).current;
  const isPhone = useIsPhone();
  // A log read from its newest turns (ADR-229) has older turns to offer: a
  // quiet line sits in the space above the first row and loads them when it
  // comes into view, so the rows' indices never move.
  const earlierState = useApp((state) => {
    const log = state.logs[threadId];
    if (log?.earlier === undefined) return "none";
    if (log.loadingEarlier) return "loading";
    if (log.earlierFailed) return "failed";
    // The log is being read again or caught up: older turns wait for it.
    if (log.loading || log.cached) return "blocked";
    return limitThreadReads(state.connection) ? "limited" : "ready";
  });
  const earlier = earlierState !== "none";
  const loadingEarlier = earlierState === "loading";
  const earlierFailed = earlierState === "failed";
  const earlierReady = earlierState === "ready" || earlierState === "limited";
  const basePadding = isPhone ? 8 : 28;
  const paddingStart = basePadding + (earlier ? EARLIER_ROW : 0);

  const editingId = useApp((state) => state.ui.queuedEdit?.messageId ?? null);
  const queuedEditThread = useApp((state) => state.ui.queuedEdit?.threadId ?? null);
  // The queue's rows are fetched separately from the summary, which only counts
  // them: a full queue can be larger than one transport frame.
  const queue = useApp((state) => state.queues[threadId]);
  const queued = queue?.queued;
  const queuedTotal = queue?.total ?? 0;

  const rows = useMemo<Row[]>(() => {
    const next: Row[] = turns.map((turn) => ({
      kind: "turn",
      turn,
      key: turn.id,
    }));
    for (const message of pending) {
      next.push({ kind: "pending", message, key: message.id });
    }
    (queued ?? []).forEach((message, index) => {
      next.push({
        kind: "queued",
        message,
        key: `queued:${message.message_id}`,
        index,
      });
    });
    return next;
  }, [turns, pending, queued]);

  // Where the first frame rests: the reader's place when its row is still
  // in the log, else the end. Read once, like `place`.
  // Computed in an initializer so a streamed token never pays for the scan.
  const [restoreAt] = useState(() =>
    restoredOffset(
      rows.map((row) => row.key),
      place,
      { paddingStart, paddingEnd: STREAM_PADDING_END, estimate: ROW_ESTIMATE },
    ),
  );
  // A switch to another computer forgets every place; this stream's place
  // belongs to the set it mounted in and is not saved into the new one.
  const [mountedIn] = useState(placesGeneration);
  // Whether the stream keeps its end in sight (see `streamFollow.ts`). The
  // pin and cancel reach the virtualizer through a ref: it is made below.
  const virtualizerRef = useRef<{ scrollToEnd: () => void; cancelScroll: () => void } | null>(null);
  const turnCount = useRef(turns.length);
  turnCount.current = turns.length;
  const [jumpShown, setJumpShown] = useState(restoreAt !== null);
  // The turns as last drawn, for handlers set up once.
  const turnsRef = useRef(turns);
  turnsRef.current = turns;
  const [follow] = useState(
    () =>
      new StreamFollow(restoreAt === null, {
        pin: () => {
          virtualizerRef.current?.scrollToEnd();
          focusTurn.current = Math.max(0, turnCount.current - 1);
          focusTurnId.current = turnsRef.current[focusTurn.current]?.id ?? null;
        },
        cancel: () => virtualizerRef.current?.cancelScroll(),
        onChange: (following) => setJumpShown(!following),
      }),
  );
  // The turn Previous and Next Turn step from: the newest at the end, or the
  // one the reader had reached. Set before the first paint, so a shortcut
  // pressed at once starts from where the stream rests.
  const focusTurn = useRef(
    restoreAt === null
      ? Math.max(0, turns.length - 1)
      : Math.min(place?.focusTurn ?? 0, Math.max(0, turns.length - 1)),
  );
  // The same turn by id: older turns joining above (ADR-229) move every
  // index, and the shortcut must go on from the turn it reached.
  const focusTurnId = useRef<string | null>(turns[focusTurn.current]?.id ?? null);
  useLayoutEffect(() => {
    const id = focusTurnId.current;
    if (id === null) return;
    const index = turns.findIndex((turn) => turn.id === id);
    if (index >= 0) focusTurn.current = index;
  }, [turns]);

  // The rows Previous Turn and Next Turn stop on: the turns an agent really
  // ran. A switch divider and a user-message cue have no work behind them, so
  // stopping on one looks like the shortcut did nothing.
  const realTurns = useMemo(
    () => turns.flatMap((turn, index) => (isRealTurn(turn) ? [index] : [])),
    [turns],
  );

  // Rows a selection runs through stay mounted while it lasts: a row that
  // left the page would take its part of the selection with it, and Copy
  // would give only the rest.
  const selectedRows = useRef<readonly [string, string] | null>(null);
  const rowsRef = useRef(rows);
  rowsRef.current = rows;
  useEffect(() => {
    const onSelectionChange = () => {
      const selection = document.getSelection();
      const scroller = scrollRef.current;
      selectedRows.current = null;
      if (!selection || selection.isCollapsed || !scroller) return;
      const inside = (node: Node | null) => (scroller.contains(node) ? rowKeyAt(node) : null);
      const from = inside(selection.anchorNode);
      const to = inside(selection.focusNode);
      // One end outside the rows (the composer) still keeps the other's row.
      if (from !== null || to !== null) {
        selectedRows.current = [(from ?? to) as string, (to ?? from) as string];
      }
    };
    document.addEventListener("selectionchange", onSelectionChange);
    return () => document.removeEventListener("selectionchange", onSelectionChange);
  }, []);
  const rangeExtractor = useCallback((range: RowRange) => {
    const shown = defaultRangeExtractor(range);
    const selected = selectedRows.current;
    if (!selected) return shown;
    const ends = selected.map((key) => rowsRef.current.findIndex((row) => row.key === key));
    const known = ends.filter((index) => index >= 0);
    if (known.length === 0) return shown;
    const kept = new Set(shown);
    for (let index = Math.min(...known); index <= Math.max(...known); index += 1) kept.add(index);
    return [...kept].sort((left, right) => left - right);
  }, []);

  const totalSize = useRef(-1);
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => ROW_ESTIMATE,
    overscan: 4,
    rangeExtractor,
    // A row that grew moves the rows below it, and the end, in the frame that
    // paints it: through React they would follow a frame later, overlapped
    // until then (ADR-295). `top`, not a transform, which would give each row
    // a compositor layer and its text greyscale edges.
    directDomUpdates: true,
    directDomUpdatesMode: "position",
    onChange: (instance) => {
      const total = instance.getTotalSize();
      if (total === totalSize.current) return;
      totalSize.current = total;
      follow.resized();
    },
    paddingStart,
    paddingEnd: STREAM_PADDING_END,
    // The first frame already shows the rows it will rest on: the newest, or
    // the ones the reader left. Past the end, the range is the last rows.
    initialOffset: restoreAt ?? Number.MAX_SAFE_INTEGER,
    // Sizes are cached by row key, so a row that left the log costs nothing.
    ...(place ? { initialMeasurementsCache: place.measurements } : {}),
    getItemKey: (index) => rows[index]?.key ?? index,
    // A scroller that measures 0 tall would get no rows at all (see
    // `measuredOrViewport`); the thread is never drawn as an empty stream.
    initialRect: measuredOrViewport({ width: 0, height: 0 }, viewportHeight()),
    observeElementRect: (instance, callback) =>
      observeElementRect(instance, (rect) => callback(measuredOrViewport(rect, viewportHeight()))),
  });
  virtualizerRef.current = virtualizer;
  // The virtualizer writes the column's height itself.
  const setColumn = useCallback(
    (node: HTMLDivElement | null) => {
      columnRef.current = node;
      virtualizer.containerRef(node);
    },
    [virtualizer],
  );

  const lastRow = rows[rows.length - 1];
  const lastItem =
    lastRow?.kind === "turn" ? lastRow.turn.items[lastRow.turn.items.length - 1] : undefined;
  const signature = lastRow
    ? lastRow.kind === "turn"
      ? `${lastRow.key}:${lastRow.turn.items.length}:${lastRow.turn.status}:${
          lastItem?.kind === "message"
            ? `${lastItem.itemId}:${lastItem.text.length}`
            : lastItem?.kind === "tool"
              ? `${lastItem.toolCall.tool_call_id}:${lastItem.toolCall.status}`
              : (lastItem?.itemId ?? "")
        }`
      : lastRow.kind === "pending"
        ? `${lastRow.key}:${lastRow.message.sending}:${lastRow.message.unsent ?? false}`
        : `${lastRow.key}:${lastRow.message.text.length}`
    : "";

  // Before the first paint: rest at the end, or where the reader left it.
  // Leaving remembers the place for the next visit.
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs once per mount; the stream is keyed by thread
  useLayoutEffect(() => {
    if (restoreAt !== null) virtualizer.scrollToOffset(restoreAt);
    else if (rows.length > 0) virtualizer.scrollToIndex(rows.length - 1, { align: "end" });
    return () => {
      const offset = virtualizer.scrollOffset ?? 0;
      const anchor = virtualizer.getVirtualItemForOffset(offset);
      rememberPlace(
        host,
        threadId,
        {
          atBottom: follow.following || anchor === undefined,
          anchorKey: anchor ? String(anchor.key) : "",
          anchorDelta: anchor ? offset - anchor.start : 0,
          focusTurn: focusTurn.current,
          measurements: virtualizer.takeSnapshot(),
        },
        mountedIn,
      );
    };
  }, []);

  // Follow the end by size: the scroller (a growing composer or tray, the
  // keyboard) and the rows' column (a reply revealing, an image decoding, a
  // block highlighting after the turn ends).
  useLayoutEffect(() => {
    const element = scrollRef.current;
    if (!element) return;
    return follow.attach(element, columnRef.current ? [columnRef.current] : []);
  }, [follow]);

  // Away from the end, the line being read stays when a panel or the window
  // makes the text wrap anew.
  const [reading] = useState(() => new ReadingAnchor(() => follow.following));
  useLayoutEffect(() => {
    const [scroller, column] = [scrollRef.current, columnRef.current];
    if (!scroller || !column) return;
    return reading.attach(scroller, column);
  }, [reading]);

  // A new row or token also pins while following, before any size settles.
  // biome-ignore lint/correctness/useExhaustiveDependencies: signature is the content fingerprint that retriggers the tail follow
  useEffect(() => {
    if (rows.length > 0) follow.request();
  }, [signature, rows.length, follow]);

  // Whoever sends wants to see it, wherever they had scrolled. Pending rows
  // are only ever this device's own; one that comes back after a restart was
  // written long before.
  const seenPending = useRef(new Set(pending.map((message) => message.id)));
  useLayoutEffect(() => {
    const sent = pending.some(
      (message) =>
        !seenPending.current.has(message.id) &&
        message.sending &&
        Date.now() - Date.parse(message.at) < JUST_SENT_MS,
    );
    seenPending.current = new Set(pending.map((message) => message.id));
    if (sent) follow.follow();
  }, [pending, follow]);

  // The frames still putting the reader back after older turns joined above.
  // A move of their own ends them, or they would pull the view off it.
  const placing = useRef(0);
  const stopPlacing = useCallback(() => {
    cancelAnimationFrame(placing.current);
    placing.current = 0;
    reading.release();
  }, [reading]);
  useEffect(() => stopPlacing, [stopPlacing]);
  // So does a scroll of the reader's own: a wheel, a finger, a key, or a press on
  // the scrollbar, which lands on the scroller itself and not on what is in it.
  useEffect(() => {
    const scroller = scrollRef.current;
    if (!scroller) return;
    const stop = (event: Event) => {
      if (placing.current === 0) return;
      if (event.type === "pointerdown" && event.target !== scroller) return;
      if (event instanceof KeyboardEvent && !scrollsByKey(event)) return;
      stopPlacing();
    };
    const moves = ["wheel", "touchmove", "pointerdown", "keydown"] as const;
    for (const type of moves) scroller.addEventListener(type, stop, { passive: true });
    return () => {
      for (const type of moves) scroller.removeEventListener(type, stop);
    };
  }, [stopPlacing]);

  const goToTurn = useCallback(
    (next: number) => {
      // The reader chose a turn: the next token must not pull them away. A
      // landing at the end follows again.
      stopPlacing();
      follow.release({ cancel: false });
      focusTurn.current = next;
      focusTurnId.current = turnsRef.current[next]?.id ?? null;
      virtualizer.scrollToIndex(next, { align: "start" });
    },
    [virtualizer, follow, stopPlacing],
  );

  useEffect(() => {
    const handler = (event: Event) => {
      const direction = (event as CustomEvent<{ direction: number }>).detail?.direction ?? 0;
      goToTurn(nextTurnIndex(realTurns, focusTurn.current, direction));
    };
    window.addEventListener("rein:turn", handler);
    return () => window.removeEventListener("rein:turn", handler);
  }, [realTurns, goToTurn]);

  // The minimap and its step buttons, which start from where the reader is.
  const [timeline] = useState(() => new TimelineReader());
  const entries = useMemo(() => timeline.read(turns), [timeline, turns]);
  const locate = useCallback((): TimelinePlace => {
    const scroller = scrollRef.current;
    if (!scroller) return { row: 0, inside: false, atEnd: true };
    const offset = scroller.scrollTop;
    // A pixel in: a row brought to the top can rest a fraction above it.
    const top = virtualizer.getVirtualItemForOffset(offset + 1);
    return {
      row: top?.index ?? 0,
      inside: top !== undefined && offset - top.start > 4,
      atEnd: scroller.scrollHeight - scroller.clientHeight - offset <= 8,
    };
  }, [virtualizer]);
  const loadEarlier = useCallback(() => void loadEarlierTurns(threadId), [threadId]);

  // Older turns arrive above the reader: the row they were reading keeps its
  // place on screen instead of being pushed down by what was added. The new
  // rows are laid out at an estimate first and shrink or grow as they are
  // measured, so the place is set again over a few frames until it holds.
  const shown = useRef<{ firstKey: string; key: string; inView: number } | null>(null);
  useLayoutEffect(() => {
    const scroller = scrollRef.current;
    if (!scroller) return;
    const previous = shown.current;
    if (previous && rows[0] && rows[0].key !== previous.firstKey && !follow.following) {
      const oldFirst = rows.findIndex((row) => row.key === previous.firstKey);
      const index = oldFirst > 0 ? rows.findIndex((row) => row.key === previous.key) : -1;
      const place = (left: number, put: number | null) => {
        placing.current = 0;
        const start = virtualizer.measurementsCache[index]?.start;
        // Sent, End or Jump to latest since: the end is where they want to be.
        if (start === undefined || follow.following) return;
        const wanted = start - previous.inView;
        // Measuring rows moves the view no further than to `wanted`. Anything else
        // is the reader, also where no press on the scrollbar is reported.
        const top = scroller.scrollTop;
        if (put !== null && (top < Math.min(put, wanted) - 2 || top > Math.max(put, wanted) + 2)) {
          return;
        }
        if (Math.abs(scroller.scrollTop - wanted) > 1) virtualizer.scrollToOffset(wanted);
        const now = scroller.scrollTop;
        if (left > 0) placing.current = requestAnimationFrame(() => place(left - 1, now));
      };
      stopPlacing();
      if (index >= 0) place(8, null);
    }
    // The first row on screen, and how far into the view it starts.
    const offset = scroller.scrollTop;
    const anchor = virtualizer.getVirtualItemForOffset(offset);
    const row = anchor ? rows[anchor.index] : undefined;
    shown.current =
      rows[0] && anchor && row
        ? { firstKey: rows[0].key, key: row.key, inView: anchor.start - offset }
        : null;
  });

  // A short opening page can already be inside the observer's margin.
  // On a slow link wait for the reader to leave the end or tap the button.
  const autoEarlier = earlierReady && (earlierState !== "limited" || jumpShown);
  const earlierRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const element = earlierRef.current;
    const root = scrollRef.current;
    if (!autoEarlier || !element || !root) return;
    if (typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) void loadEarlierTurns(threadId);
      },
      { root, rootMargin: "400px 0px 0px 0px" },
    );
    observer.observe(element);
    return () => observer.disconnect();
  }, [autoEarlier, threadId]);
  const earlierStatus = loadingEarlier
    ? t("stream.loadingEarlier")
    : earlierFailed
      ? t("stream.earlierFailed")
      : "";

  // Find in thread brings its current match's row on screen; the bar then
  // marks and centres the match itself (ADR-110).
  useEffect(() => {
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<{ threadId: string; row: number }>).detail;
      if (!detail || detail.threadId !== threadId) return;
      stopPlacing();
      follow.release({ cancel: false });
      virtualizer.scrollToIndex(detail.row, { align: "center" });
    };
    window.addEventListener("rein:find-row", handler);
    return () => window.removeEventListener("rein:find-row", handler);
  }, [threadId, virtualizer, follow, stopPlacing]);

  return (
    // What is new is read out by the announcer: rows come and go here as the
    // reader scrolls.
    <div
      ref={scrollRef}
      className="q-stream"
      aria-label={t("stream.label")}
      role="log"
      aria-live="off"
    >
      <ThreadAnnouncer turns={turns} />
      {/* Always mounted, so a change of what it says is announced. */}
      <span className="sr-only" role="status" aria-live="polite">
        {earlierStatus}
      </span>
      <div ref={setColumn} className="q-col q-col-v" style={{ position: "relative" }}>
        {earlier ? (
          <div
            ref={earlierRef}
            className="q-stream-earlier"
            style={{ top: basePadding, height: EARLIER_ROW }}
          >
            {earlierFailed ? <span>{t("stream.earlierFailed")}</span> : null}
            {/* One button throughout, so keyboard focus stays on it while
                the turns load. */}
            <button
              type="button"
              className="q-stream-earlier-btn"
              aria-busy={loadingEarlier}
              aria-disabled={!earlierReady && !earlierFailed}
              onClick={() => {
                if (earlierReady || earlierFailed) void loadEarlierTurns(threadId);
              }}
            >
              <SwapLabel
                labels={[t("stream.earlier"), t("stream.loadingEarlier"), t("stream.earlierRetry")]}
                on={loadingEarlier ? 1 : earlierFailed ? 2 : 0}
              />
            </button>
          </div>
        ) : null}
        {virtualizer.getVirtualItems().map((item) => {
          const row = rows[item.index];
          if (!row) return null;
          return (
            <div
              key={item.key}
              ref={virtualizer.measureElement}
              data-index={item.index}
              data-row-key={row.key}
              className="q-vrow"
            >
              {row.kind === "turn" ? (
                <TurnBlock
                  turn={row.turn}
                  turns={turns}
                  threadId={threadId}
                  {...turnSummaryProps(summary, row.turn)}
                  onReply={onReply}
                  onEditFromHere={onEditFromHere}
                  editDisabledReason={editDisabledReason}
                  staleAt={item.index === rows.length - 1 ? staleAt : null}
                />
              ) : row.kind === "pending" ? (
                <PendingTurn threadId={threadId} message={row.message} />
              ) : (
                <QueuedTurn
                  threadId={threadId}
                  summary={summary}
                  message={row.message}
                  index={row.index}
                  total={queuedTotal}
                  editing={queuedEditThread === threadId && editingId === row.message.message_id}
                />
              )}
            </div>
          );
        })}
      </div>
      {/* Its room is there while the thread works, so the receipt moves nothing. */}
      <div className="q-col q-receipt">
        <ThreadReceipt summary={summary} turns={turns} />
      </div>
      {jumpShown ? (
        <div className="q-stream-jump">
          <button type="button" className="q-btn q-stream-jump-btn" onClick={() => follow.follow()}>
            <ArrowDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            {t("stream.jumpToLatest")}
          </button>
        </div>
      ) : null}
      <TimelineNav
        entries={entries}
        scroller={scrollRef}
        locate={locate}
        onJump={goToTurn}
        onEarlier={earlierReady || earlierFailed ? loadEarlier : null}
        compact={isPhone}
      />
    </div>
  );
}

export { ThreadStreamSkeleton } from "./ThreadSkeletons";
