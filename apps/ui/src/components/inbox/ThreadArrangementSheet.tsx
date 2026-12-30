import "@/styles/threadArrangement.css";

import { ChevronDownIcon, GripVerticalIcon } from "lucide-react";
import {
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { Sheet, SheetClose, SheetContent, SheetTitle } from "@/components/ui/sheet";
import { closeArrange, useArrangeOpen } from "@/features/threads/arrange";
import { useThreadSettings } from "@/features/threads/settings";
import type { ThreadSummary } from "@/gen";
import { useInboxNow } from "@/hooks/use-now";
import { type DragSession, startDragSession } from "@/lib/dragSession";
import { formatNumber } from "@/lib/i18n";
import {
  isSettled,
  partitionThreads,
  SETTLED_TAIL_INITIAL,
  SETTLED_TAIL_PAGE,
  sortInboxByReturn,
} from "@/lib/inbox";
import { haptic } from "@/lib/platform/haptic";
import { dropInFlight, dropThread, threadArrangeSupported, useApp } from "@/lib/store/appStore";
import { shownThreads } from "@/lib/store/pendingPatches";
import {
  type ArrangeVerb,
  arrangeVerb,
  type DropPlan,
  type DropTarget,
  dragGapOffset,
  type MoveDestination,
  orderAfterMove,
  planDrop,
} from "@/lib/threadDrop";
import { moveClosed } from "@/lib/threadMenu";
import { cn } from "@/lib/utils";

type Section = "pinned" | "active" | "snoozed" | "settled";
type Destination = Exclude<MoveDestination, string> & { section: "pinned" | "active" | "settled" };
type Sections = Record<Section, ThreadSummary[]>;

/** How far a handle moves before the press becomes a drag. */
const DRAG_DISTANCE = 4;
const SCROLL_EDGE = 48;

/**
 * The plan for carrying `thread` from `source` to `destination` (T3's mobile
 * move planner, on the shared drop plan), or `null` when nothing would change.
 */
export function planArrangeMove(input: {
  thread: ThreadSummary;
  source: Section;
  destination: Destination;
  sections: Pick<Sections, "pinned" | "active">;
  /** Active is ordered by return time and keeps no order of its own. */
  activeTimeOrdered: boolean;
}): DropPlan | null {
  const { thread, source, destination, sections } = input;
  const id = thread.thread_id;
  const pinnedIds = sections.pinned.map((row) => row.thread_id);
  const activeIds = sections.active.map((row) => row.thread_id);
  let target: DropTarget;
  if (destination.section === "settled") {
    target = { section: "settled", pinnedOrder: pinnedIds, activeOrder: activeIds };
  } else if (destination.section === "pinned") {
    const pinnedOrder = orderAfterMove(pinnedIds, id, destination);
    if (pinnedOrder === null) return null;
    target = {
      section: "pinned",
      pinnedOrder,
      activeOrder: activeIds.filter((key) => key !== id),
    };
  } else {
    const activeOrder = orderAfterMove(activeIds, id, destination);
    if (activeOrder === null) return null;
    target = {
      section: "active",
      pinnedOrder: pinnedIds.filter((key) => key !== id),
      activeOrder,
    };
  }
  const plan = planDrop({
    activeKey: id,
    activeSection: source,
    activePinned: thread.pinned,
    activeSettled: isSettled(thread),
    target,
    pinnedOrder: pinnedIds,
    pinnedKeysById: new Map(sections.pinned.map((row) => [row.thread_id, row.pin_order_key])),
    activeOrder: activeIds,
    activeKeysById: new Map(sections.active.map((row) => [row.thread_id, row.active_order_key])),
    activeTimeOrdered: input.activeTimeOrdered,
  });
  return plan.kind === "none" ? null : plan;
}

type Row = {
  key: string;
  section: Section;
  thread?: ThreadSummary;
  more?: true;
};

type Measured = Row & { top: number; height: number; element: HTMLElement };

type Drag = {
  thread: ThreadSummary;
  source: Section;
  pointerId: number;
  startY: number;
  started: boolean;
  grab: number;
  scroller: HTMLElement;
  rows: Measured[];
  sourceRow: Measured;
  clientY: number;
  frame: number | null;
  destination: Destination | null;
  plan: DropPlan | null;
  exit: DragSession | null;
};

function clearArrangeSlides(list: HTMLElement | null): void {
  for (const element of list?.querySelectorAll<HTMLElement>("[data-arrange-row]") ?? []) {
    element.style.transform = "";
  }
}

/** Mounted once; shows while Arrange threads is open (phone). */
export function ThreadArrangementSheet() {
  const open = useArrangeOpen();
  return open ? <ArrangementSheet /> : null;
}

/**
 * Arrange threads (T3's `ThreadArrangementSheet`): drag a handle within or
 * between Pinned and Active to reorder, pin or unpin; drop on the Settled
 * divider to settle; expand Snoozed or Settled to drag a parked thread back.
 * The card under the finger shows what the drop does, and each drop saves.
 */
function ArrangementSheet() {
  const { t } = useTranslation(["sidebar", "dialogs", "common"]);
  const allThreads = useApp(shownThreads);
  const lifecycle = useApp((state) => threadArrangeSupported(state));
  const busy = useApp((state) => dropInFlight(state));
  const { workingSection } = useThreadSettings();
  const now = useInboxNow(Object.values(allThreads));
  const [expanded, setExpanded] = useState({ snoozed: false, settled: false });
  const [settledCount, setSettledCount] = useState(SETTLED_TAIL_INITIAL);
  const [preview, setPreview] = useState<{
    key: string;
    source: Section;
    title: string;
    /** The section the card would drop into, or `null` where nothing drops. */
    section: Section | null;
    verb: ArrangeVerb | null;
    y: number;
  } | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  const drag = useRef<Drag | null>(null);

  // Working threads stay in Active here, as in T3's sheet.
  const parts = partitionThreads(Object.values(allThreads), {
    now,
    workingSection: false,
  });
  const sections: Sections = {
    pinned: parts.pinned,
    active: workingSection ? sortInboxByReturn(parts.active) : parts.active,
    snoozed: parts.snoozed,
    settled: parts.settled,
  };
  const rows: Row[] = [];
  for (const section of ["pinned", "active", "snoozed", "settled"] as const) {
    if (section === "snoozed" && sections.snoozed.length === 0) continue;
    rows.push({ key: `header:${section}`, section });
    if ((section === "snoozed" || section === "settled") && !expanded[section]) continue;
    const list =
      section === "settled" ? sections.settled.slice(0, settledCount) : sections[section];
    for (const thread of list) rows.push({ key: thread.thread_id, section, thread });
    if (section === "settled" && sections.settled.length > settledCount) {
      rows.push({ key: "settled-more", section, more: true });
    }
  }

  const clearSlides = () => clearArrangeSlides(listRef.current);

  // Take the slide transforms off in the render that shows the drop.
  useLayoutEffect(() => {
    if (preview === null) clearArrangeSlides(listRef.current);
  }, [preview]);
  // Unmounting (the sheet closed) ends a drag: listeners, auto-scroll, card.
  useEffect(() => () => drag.current?.exit?.cancel(), []);

  const plan = (thread: ThreadSummary, source: Section, destination: Destination) =>
    planArrangeMove({ thread, source, destination, sections, activeTimeOrdered: workingSection });

  function measure(scroller: HTMLElement): Measured[] {
    const base = scroller.getBoundingClientRect().top - scroller.scrollTop;
    const byKey = new Map(rows.map((row) => [row.key, row]));
    return [
      ...(listRef.current?.querySelectorAll<HTMLElement>("[data-arrange-row]") ?? []),
    ].flatMap((element) => {
      const row = byKey.get(element.dataset.arrangeRow ?? "");
      if (!row) return [];
      const rect = element.getBoundingClientRect();
      return [{ ...row, element, top: rect.top - base, height: rect.height }];
    });
  }

  function update(current: Drag) {
    const { scroller } = current;
    const contentY = current.clientY - scroller.getBoundingClientRect().top + scroller.scrollTop;
    const target =
      current.rows.find((row) => contentY < row.top + row.height) ?? current.rows.at(-1);
    let destination: Destination | null = null;
    if (target && target.section !== "snoozed") {
      if (target.section === "settled") {
        if (current.source !== "settled") {
          destination = { section: "settled", targetId: null, placement: "before" };
        }
      } else {
        const candidate: Destination = {
          section: target.section,
          targetId: target.thread ? target.key : null,
          placement:
            !target.thread || contentY < target.top + target.height / 2 ? "before" : "after",
        };
        if (plan(current.thread, current.source, candidate)) destination = candidate;
      }
    }
    current.destination = destination;
    current.plan = destination ? plan(current.thread, current.source, destination) : null;
    // Open the gap where the card will land; a settle keeps no place.
    const { sourceRow } = current;
    let insertion = sourceRow.top;
    if (destination && destination.section !== "settled") {
      const anchor = current.rows.find(
        (row) =>
          row.section === destination.section &&
          row.key === (destination.targetId ?? `header:${destination.section}`),
      );
      if (anchor) {
        insertion =
          anchor.top + (!anchor.thread || destination.placement === "after" ? anchor.height : 0);
      }
    }
    for (const row of current.rows) {
      const offset = dragGapOffset(row.top, sourceRow.top, sourceRow.height, insertion);
      row.element.style.transform = offset === 0 ? "" : `translateY(${offset}px)`;
    }
    setPreview({
      key: current.thread.thread_id,
      source: current.source,
      title: current.thread.title,
      section: destination?.section ?? null,
      verb: destination ? arrangeVerb(current.source, destination.section) : null,
      y: Math.max(0, contentY - current.grab),
    });
  }

  function finish(current: Drag, commit: boolean) {
    current.exit?.stop();
    if (drag.current === current) drag.current = null;
    if (current.frame !== null) cancelAnimationFrame(current.frame);
    current.frame = null;
    if (!current.started) return;
    const destination = current.destination;
    if (commit && current.plan && destination) {
      void dropThread(current.thread.thread_id, current.plan, destination.section);
    } else {
      clearSlides();
    }
    setPreview(null);
  }

  function onHandleDown(
    event: ReactPointerEvent<HTMLButtonElement>,
    thread: ThreadSummary,
    section: Section,
  ) {
    if (event.button !== 0 || drag.current || busy || !lifecycle) return;
    const scroller = listRef.current;
    if (!scroller) return;
    event.preventDefault();
    const rowElement = event.currentTarget.closest<HTMLElement>("[data-arrange-row]");
    if (!rowElement) return;
    const rect = rowElement.getBoundingClientRect();
    const current: Drag = {
      thread,
      source: section,
      pointerId: event.pointerId,
      startY: event.clientY,
      started: false,
      grab: event.clientY - rect.top,
      scroller,
      rows: [],
      sourceRow: {
        key: thread.thread_id,
        section,
        thread,
        element: rowElement,
        top: 0,
        height: rect.height,
      },
      clientY: event.clientY,
      frame: null,
      destination: null,
      plan: null,
      exit: null,
    };
    drag.current = current;
    const move = (moved: PointerEvent) => {
      current.clientY = moved.clientY;
      if (!current.started) {
        if (Math.abs(moved.clientY - current.startY) < DRAG_DISTANCE) return;
        current.started = true;
        if (moved.pointerType === "touch") haptic("impact");
        current.exit?.capture();
        current.rows = measure(scroller);
        current.sourceRow =
          current.rows.find((row) => row.key === thread.thread_id) ?? current.sourceRow;
        const tick = () => {
          if (drag.current !== current) return;
          const bounds = scroller.getBoundingClientRect();
          const y = current.clientY;
          const speed =
            y < bounds.top + SCROLL_EDGE
              ? -Math.min(1, (bounds.top + SCROLL_EDGE - y) / SCROLL_EDGE)
              : y > bounds.bottom - SCROLL_EDGE
                ? Math.min(1, (y - bounds.bottom + SCROLL_EDGE) / SCROLL_EDGE)
                : 0;
          if (speed !== 0) {
            const before = scroller.scrollTop;
            scroller.scrollTop = before + speed * 10;
            if (scroller.scrollTop !== before) update(current);
          }
          current.frame = requestAnimationFrame(tick);
        };
        current.frame = requestAnimationFrame(tick);
      }
      moved.preventDefault();
      update(current);
    };
    current.exit = startDragSession({
      pointerId: current.pointerId,
      target: event.currentTarget,
      onMove: move,
      onRelease: () => finish(current, true),
      onCancel: () => finish(current, false),
      escapes: () => current.started,
    });
  }

  /** The handle's keyboard alternative: arrows move it one place in its section. */
  function onHandleKey(
    event: ReactKeyboardEvent<HTMLButtonElement>,
    thread: ThreadSummary,
    section: Section,
  ) {
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
    if (section !== "pinned" && section !== "active") return;
    event.preventDefault();
    const list = sections[section].map((row) => row.thread_id);
    const index = list.indexOf(thread.thread_id);
    const neighbour = list[index + (event.key === "ArrowUp" ? -1 : 1)];
    if (!neighbour || busy) return;
    const destination: Destination = {
      section,
      targetId: neighbour,
      placement: event.key === "ArrowUp" ? "before" : "after",
    };
    const planned = plan(thread, section, destination);
    if (planned) void dropThread(thread.thread_id, planned, section);
  }

  const headerLabel = (section: Section) => t(`sections.${section}`);

  return (
    <Sheet
      defaultOpen
      onOpenChange={(next) => {
        // Dismissing the sheet mid-drag drops nothing.
        if (!next) drag.current?.exit?.cancel();
      }}
      onOpenChangeComplete={(next) => {
        if (!next) closeArrange();
      }}
    >
      <SheetContent size="large" initialFocus="content">
        <div className="flex h-11 shrink-0 items-center px-2">
          <span className="w-16 shrink-0" />
          <SheetTitle className="min-w-0 flex-1 truncate text-center text-lg font-semibold">
            {t("dialogs:arrange.title")}
          </SheetTitle>
          <SheetClose className="hit-area relative inline-flex h-11 min-w-16 shrink-0 items-center justify-end rounded-md ps-3 pe-2 text-lg text-accent-tx outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-ring">
            {t("common:done")}
          </SheetClose>
        </div>
        <p className="q-arrange-hint">
          {t("dialogs:arrange.hint")}
          {workingSection ? ` ${t("dialogs:arrange.timeOrdered")}` : ""}
        </p>
        <div ref={listRef} className={cn("q-arrange", preview && "dragging")}>
          {rows.map((row) => {
            if (!row.thread && !row.more) {
              const collapsible = row.section === "snoozed" || row.section === "settled";
              const count = sections[row.section].length;
              const empty = (row.section === "pinned" || row.section === "active") && count === 0;
              // The section the card would drop into takes the accent.
              const target = preview !== null && preview.section === row.section;
              return (
                <div
                  key={row.key}
                  data-arrange-row={row.key}
                  className={cn("q-arrange-h", target && "target")}
                >
                  {collapsible ? (
                    <button
                      type="button"
                      className="q-arrange-h-btn"
                      aria-expanded={expanded[row.section as "snoozed" | "settled"]}
                      onClick={() =>
                        setExpanded((value) => ({
                          ...value,
                          [row.section]: !value[row.section as "snoozed" | "settled"],
                        }))
                      }
                    >
                      <span>{headerLabel(row.section)}</span>
                      <span className="q-num ct">{formatNumber(count)}</span>
                      <span className="q-arrange-fill" />
                      {row.section === "settled" && preview && preview.source !== "settled" ? (
                        <span className="drop">{t("dialogs:arrange.settledDrop")}</span>
                      ) : null}
                      <ChevronDownIcon
                        className={cn(
                          "q-arrange-chev q-icon s14",
                          !expanded[row.section as "snoozed" | "settled"] && "closed",
                        )}
                        strokeWidth={1.5}
                        aria-hidden
                      />
                    </button>
                  ) : (
                    <span className="q-arrange-h-lab">
                      <span>{headerLabel(row.section)}</span>
                      <span className="q-num ct">{formatNumber(count)}</span>
                      {empty ? (
                        <span className="empty">
                          {row.section === "pinned"
                            ? t("dialogs:arrange.emptyPinned")
                            : t("dialogs:arrange.emptyActive")}
                        </span>
                      ) : null}
                    </span>
                  )}
                </div>
              );
            }
            if (row.more) {
              const hidden = sections.settled.length - settledCount;
              return (
                <div key={row.key} data-arrange-row={row.key} className="q-arrange-row">
                  <button
                    type="button"
                    className="q-arrange-more"
                    onClick={() => setSettledCount((count) => count + SETTLED_TAIL_PAGE)}
                  >
                    {t("sections.showMore", { count: Math.min(hidden, SETTLED_TAIL_PAGE) })}
                  </button>
                </div>
              );
            }
            const thread = row.thread as ThreadSummary;
            return (
              <div
                key={row.key}
                data-arrange-row={row.key}
                className={cn("q-arrange-row", preview?.key === row.key && "lifted")}
              >
                <span className="q-arrange-title" dir="auto">
                  {thread.title}
                </span>
                <button
                  type="button"
                  className="q-arrange-handle"
                  data-drawer-no-drag=""
                  aria-label={t("dialogs:arrange.handle", { title: thread.title })}
                  aria-description={t("dialogs:arrange.handleHint")}
                  disabled={!lifecycle || busy || moveClosed(thread)}
                  onPointerDown={(event) => onHandleDown(event, thread, row.section)}
                  onKeyDown={(event) => onHandleKey(event, thread, row.section)}
                >
                  <GripVerticalIcon className="q-icon s20" strokeWidth={1.5} aria-hidden />
                </button>
              </div>
            );
          })}
          {preview ? (
            <div className="q-arrange-card" style={{ transform: `translateY(${preview.y}px)` }}>
              <span className="q-arrange-title">{preview.title}</span>
              {preview.verb ? (
                <span className="q-arrange-verb">{t(`drag.verbs.${preview.verb}`)}</span>
              ) : null}
            </div>
          ) : null}
        </div>
      </SheetContent>
    </Sheet>
  );
}
