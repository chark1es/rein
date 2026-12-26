import { ChevronDownIcon, ChevronUpIcon } from "lucide-react";
import {
  type KeyboardEvent,
  memo,
  type RefObject,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import {
  currentEntry,
  stepFrom,
  TIMELINE_MIN_TURNS,
  type TimelineEntry,
  type TimelineMark,
  type TimelinePlace,
  timelineMarks,
} from "./timeline";
import "./timeline.css";

/** One mark's height, in px (`.q-timeline-mark`). */
const MARK_HEIGHT = 10;
/** Room kept free above the marks, and below them for the step buttons, in px. */
const MARKS_MARGIN = 150;
/** Most marks drawn, however tall the window. */
const MAX_MARKS = 48;
/** With less room than this many marks, only the step buttons show. */
const MIN_MARKS = 5;

const START: TimelinePlace = { row: 0, inside: false, atEnd: true };

/** The marks a stream this tall has room for; 0 when too few to be of use. */
export function marksThatFit(height: number): number {
  const fit = Math.min(MAX_MARKS, Math.floor((height - MARKS_MARGIN) / MARK_HEIGHT));
  return fit < MIN_MARKS ? 0 : fit;
}

/**
 * A long thread's minimap and its Previous and Next turn buttons, over the
 * stream's trailing gutter. A phone, whose gutter is too narrow for marks,
 * gets the buttons, and only away from the end, where they would cover the
 * newest reply.
 *
 * It sits inside the stream's live region but says nothing by itself
 * (`aria-live="off"`): a new turn is announced once, by the turn.
 */
export const TimelineNav = memo(function TimelineNav({
  entries,
  scroller,
  locate,
  onJump,
  onEarlier,
  compact,
}: {
  entries: readonly TimelineEntry[];
  scroller: RefObject<HTMLElement | null>;
  /** Reads where the reader is now. Stable. */
  locate: () => TimelinePlace;
  /** Brings a turn's row to the top. */
  onJump: (row: number) => void;
  /** Loads the turns before the first one, when the thread has more. */
  onEarlier: (() => void) | null;
  /** The phone's layout: no minimap. */
  compact: boolean;
}) {
  const { t } = useTranslation("navigation");
  const shown = entries.length >= TIMELINE_MIN_TURNS;
  const [place, setPlace] = useState<TimelinePlace>(START);
  const [height, setHeight] = useState(0);

  // Where the reader is, read once a frame while they scroll. A thread short
  // enough to need no timeline costs nothing.
  // biome-ignore lint/correctness/useExhaustiveDependencies: new turns move the rows, so the place is read again
  useEffect(() => {
    const element = scroller.current;
    if (!shown || !element) return;
    let frame = 0;
    const read = () => {
      frame = 0;
      setHeight(element.clientHeight);
      const next = locate();
      setPlace((now) =>
        now.row === next.row && now.inside === next.inside && now.atEnd === next.atEnd ? now : next,
      );
    };
    const later = () => {
      if (frame === 0) frame = requestAnimationFrame(read);
    };
    later();
    element.addEventListener("scroll", later, { passive: true });
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(later);
    observer?.observe(element);
    return () => {
      cancelAnimationFrame(frame);
      element.removeEventListener("scroll", later);
      observer?.disconnect();
    };
  }, [shown, scroller, locate, entries]);

  const limit = compact ? 0 : marksThatFit(height);
  const marks = useMemo(() => (shown ? timelineMarks(entries, limit) : []), [shown, entries, limit]);
  if (!shown || (compact && place.atEnd)) return null;

  const current = currentEntry(entries, place);
  const previous = stepFrom(entries, place, -1);
  const next = stepFrom(entries, place, 1);
  const earlier = previous === null ? onEarlier : null;

  return (
    <nav className="q-timeline" aria-label={t("timeline.label")} aria-live="off">
      {marks.length > 0 ? <Marks marks={marks} current={current} onJump={onJump} /> : null}
      <div className="q-timeline-steps">
        <Tip
          label={earlier ? t("timeline.earlier") : t("timeline.previous")}
          command={earlier ? undefined : "turn.previous"}
          side="left"
        >
          <button
            type="button"
            className="q-timeline-step"
            aria-label={earlier ? t("timeline.earlier") : t("timeline.previous")}
            // Kept focusable at either end, so a keyboard step does not lose its place.
            aria-disabled={previous === null && earlier === null}
            onClick={() => {
              if (previous) onJump(previous.row);
              else earlier?.();
            }}
          >
            <ChevronUpIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
        <Tip label={t("timeline.next")} command="turn.next" side="left">
          <button
            type="button"
            className="q-timeline-step"
            aria-label={t("timeline.next")}
            aria-disabled={next === null}
            onClick={() => {
              if (next) onJump(next.row);
            }}
          >
            <ChevronDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </button>
        </Tip>
      </div>
    </nav>
  );
});

/** The marks: one tab stop, the arrow keys move between them, Enter jumps. */
function Marks({
  marks,
  current,
  onJump,
}: {
  marks: readonly TimelineMark[];
  current: TimelineEntry | null;
  onJump: (row: number) => void;
}) {
  const { t } = useTranslation("navigation");
  const listRef = useRef<HTMLOListElement | null>(null);
  const [focused, setFocused] = useState<string | null>(null);
  const at = marks.findIndex(
    (mark) =>
      current !== null && mark.first.number <= current.number && current.number <= mark.last.number,
  );
  const held = marks.findIndex((mark) => mark.first.id === focused);
  const stop = held >= 0 ? held : Math.max(0, at);

  const onKeyDown = (event: KeyboardEvent<HTMLOListElement>) => {
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    // Home and End keep scrolling the thread, as everywhere in the stream.
    const by = event.key === "ArrowUp" ? -1 : event.key === "ArrowDown" ? 1 : 0;
    if (by === 0) return;
    event.preventDefault();
    const index = Math.min(marks.length - 1, Math.max(0, stop + by));
    listRef.current?.querySelectorAll<HTMLButtonElement>("button")[index]?.focus();
  };

  return (
    // biome-ignore lint/a11y/noNoninteractiveElementInteractions: arrow keys move between the buttons inside
    <ol
      ref={listRef}
      className="q-timeline-marks"
      onKeyDown={onKeyDown}
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget)) setFocused(null);
      }}
    >
      {marks.map((mark, index) => {
        const one = mark.first.id === mark.last.id;
        const where = one
          ? t("timeline.turn", { number: mark.first.number })
          : t("timeline.turns", { first: mark.first.number, last: mark.last.number });
        const label = mark.first.prompt
          ? t("timeline.about", { where, prompt: mark.first.prompt })
          : where;
        return (
          <li key={mark.first.id}>
            <Tip label={label} side="left">
              <button
                type="button"
                className="q-timeline-mark"
                aria-label={label}
                aria-current={index === at ? "true" : undefined}
                tabIndex={index === stop ? 0 : -1}
                onFocus={() => setFocused(mark.first.id)}
                onClick={() => onJump(mark.first.row)}
              />
            </Tip>
          </li>
        );
      })}
    </ol>
  );
}
