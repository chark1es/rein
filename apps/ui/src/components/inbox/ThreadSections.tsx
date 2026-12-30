import { ArrowDownIcon, ArrowUpIcon, ChevronDownIcon } from "lucide-react";
import { Fragment, memo, type ReactNode, useEffect, useLayoutEffect, useMemo, useRef } from "react";
import { useTranslation } from "react-i18next";

import { ThreadGroupBlock } from "@/components/inbox/ThreadGroupBlock";
import { type RowDragActions, ThreadRow } from "@/components/inbox/ThreadRow";
import { type DragView, type SweepView, useThreadDrag } from "@/components/inbox/useThreadDrag";
import { UnreadableRoom } from "@/components/shell/UnreadableThreads";
import { settleManyAndAdvance } from "@/features/threads/flow";
import {
  groupOfRow,
  groupsOnRow,
  setThreadsGroup,
  useAnyGroups,
  useClosedGroups,
  useInGroups,
} from "@/features/threads/groups";
import { pruneThreadSelection } from "@/features/threads/selection";
import { toggleSection, useThreadSettings } from "@/features/threads/settings";
import { showMoreSettled, useSettledTailCount } from "@/features/threads/settledTail";
import type { HostSummary, ThreadSection, ThreadSummary } from "@/gen";
import { useRowMachine } from "@/hooks/use-inbox-input";
import { projectName } from "@/lib/grouping";
import { formatNumber, i18n } from "@/lib/i18n";
import {
  type InboxPartition,
  inboxOrder,
  isSnoozed,
  SETTLED_TAIL_PAGE,
  type ShelfSection,
  settledShown as settledRows,
  shelfRows,
} from "@/lib/inbox";
import {
  runBulkThreadAction,
  summaryOf,
  threadArrangeSupported,
  threadDaemonNow,
  threadLifecycleFor,
  useApp,
} from "@/lib/store/appStore";
import { splitThreadId } from "@/lib/store/machines";
import { buildListItems } from "@/lib/threadDrop";
import {
  asGroup,
  mergeGroups,
  type SectionUnit,
  sectionUnits,
  shownUnitRows,
} from "@/lib/threadGroups";
import { threadMenuModel } from "@/lib/threadMenu";
import { cn } from "@/lib/utils";

/** A thread's project, for line two of a row outside a project folder. */
export function threadProject(thread: ThreadSummary, names?: Map<string, string>): string {
  // A chat has no project; its own folder name is not one either.
  if (thread.chat) return i18n.t("sidebar:chats.title");
  const path = thread.project_path ?? thread.workspace_path;
  return names?.get(`${thread.host}\u0000${path}`) ?? projectName(path);
}

type Variant = "side" | "phone";

/**
 * A run of rows' part in a drag: its section, the list's shared handlers and
 * what the drag shows now. Each row reads its own part from it.
 */
export type SectionDrag = {
  section: ThreadSection;
  actions: RowDragActions;
  /** The lifted row and what dropping it would do; null while nothing is dragged. */
  view: { key: string; verb: DragView["verb"]; also: DragView["also"] } | null;
  /** The rows a range action is sweeping over. */
  swept: ReadonlySet<string> | null;
};

type RowsProps = {
  threads: ThreadSummary[];
  hosts: Record<string, HostSummary>;
  selectedId: string | null;
  now: number;
  /** Line two leads with the project (rows outside a project folder). */
  withProject: boolean;
  showHost: boolean;
  projectNames?: Map<string, string>;
  /**
   * Rows under a project folder: the folder's name (as renamed), which names
   * every row's project; null under the chats folder.
   */
  folderName?: string | null;
  className?: string;
  /** The rows' part in a drag, in the desktop sidebar's one list. */
  drag?: SectionDrag;
};

/** The same rows in the same order: a list rebuilt around one changed row still is. */
function sameRows(a: readonly ThreadSummary[], b: readonly ThreadSummary[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let index = 0; index < a.length; index += 1) if (a[index] !== b[index]) return false;
  return true;
}

function sameSectionDrag(a: SectionDrag | undefined, b: SectionDrag | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.section === b.section &&
    a.actions === b.actions &&
    a.swept === b.swept &&
    (a.view?.key ?? null) === (b.view?.key ?? null) &&
    (a.view?.verb ?? null) === (b.view?.verb ?? null) &&
    (a.view?.also ?? null) === (b.view?.also ?? null)
  );
}

function sameRowsProps(prev: RowsProps, next: RowsProps): boolean {
  const keys = new Set([...Object.keys(prev), ...Object.keys(next)]) as Set<keyof RowsProps>;
  for (const key of keys) {
    if (key === "threads" || key === "drag") continue;
    if (!Object.is(prev[key], next[key])) return false;
  }
  return sameRows(prev.threads, next.threads) && sameSectionDrag(prev.drag, next.drag);
}

/**
 * One run of thread rows. Memoised by its rows' identities (ADR-114): the
 * sections are rebuilt whenever any thread changes, but a run whose rows are
 * the same objects draws nothing, and in a run that changed only the changed
 * rows redraw (`ThreadRow` is memoised too).
 */
export const ThreadRows = memo(ThreadRowsView, sameRowsProps);

function ThreadRowsView({
  threads,
  hosts,
  selectedId,
  now,
  withProject,
  showHost,
  projectNames,
  folderName,
  className,
  drag,
}: RowsProps) {
  const machineFor = useRowMachine();
  if (threads.length === 0) return null;
  return (
    <div className={className ? `q-rows ${className}` : "q-rows"}>
      {threads.map((thread) => (
        <ThreadRow
          key={thread.thread_id}
          thread={thread}
          host={hosts[thread.host]}
          machine={machineFor(thread)}
          selected={selectedId === thread.thread_id}
          tabStop={selectedId === thread.thread_id}
          resumeAt={thread.resume_at ?? thread.limit?.reset_at ?? null}
          snoozed={isSnoozed(thread, now)}
          context={withProject ? threadProject(thread, projectNames) : null}
          project={
            folderName !== undefined
              ? folderName
              : thread.chat
                ? null
                : threadProject(thread, projectNames)
          }
          showHost={showHost}
          {...(drag
            ? {
                drag: {
                  section: drag.section,
                  actions: drag.actions,
                  lifted: drag.view?.key === thread.thread_id,
                  verb: drag.view?.key === thread.thread_id ? drag.view.verb : null,
                  alsoVerb: drag.view?.key === thread.thread_id ? drag.view.also : null,
                  swept: drag.swept?.has(thread.thread_id) ?? false,
                },
              }
            : {})}
        />
      ))}
    </div>
  );
}

/** A row of a computer other than the one in front (ADR-115). */
function isScopedRow(id: string): boolean {
  return splitThreadId(id).machine !== null;
}

/** A folding section's heading: its name, a muted count and a chevron. */
function ShelfHeading({
  variant,
  section,
  count,
  open,
  dropTarget = false,
}: {
  variant: Variant;
  section: ShelfSection;
  count: number;
  open: boolean;
  /** A dragged thread would drop here (Settled); the heading takes the accent. */
  dropTarget?: boolean;
}) {
  const { t } = useTranslation("sidebar");
  const base = variant === "phone" ? "q-ph-shelf" : "q-shelf";
  return (
    <button
      type="button"
      className={base}
      aria-expanded={open}
      onClick={() => toggleSection(section)}
      data-drag-marker={`${section}-header`}
      data-drag-slide=""
      {...(dropTarget ? { "data-drop-target": "" } : {})}
    >
      <span>{t(`sections.${section}`)}</span>
      <span className={`${base}-ct q-num`}>{formatNumber(count)}</span>
      <span className={`${base}-fill`} />
      <ChevronDownIcon
        className={variant === "phone" ? `${base}-chev q-icon` : `${base}-chev q-icon s14`}
        strokeWidth={1.5}
        aria-hidden
      />
    </button>
  );
}

/**
 * The Pinned and Active boundary, shown only while a thread is dragged (T3).
 * With no pins, Pinned is the list's top edge: a line there takes the
 * accent when a drop would pin.
 */
function DragBoundary({ view }: { view: DragView }) {
  const { t } = useTranslation("sidebar");
  if (!view.labels.pins) {
    return (
      <div
        className="q-drag-edge"
        aria-hidden
        {...(view.target === "pinned" ? { "data-target": "" } : {})}
      />
    );
  }
  return (
    <div className="q-drag-bound" style={{ top: view.labels.active }} aria-hidden>
      <span className="q-drag-label" {...(view.target === "pinned" ? { "data-target": "" } : {})}>
        <ArrowUpIcon className="q-icon s12" strokeWidth={1.5} />
        {t("sections.pinned")}
      </span>
      <span className="q-drag-label" {...(view.target === "active" ? { "data-target": "" } : {})}>
        <ArrowDownIcon className="q-icon s12" strokeWidth={1.5} />
        {t("sections.active")}
      </span>
    </div>
  );
}

/**
 * The list in T3's order: Pinned, then Active (or the project folders),
 * then the Working, Snoozed and Settled sections, which fold away and
 * remember per device whether they are open. Working and Snoozed show only
 * while they hold a thread; Settled is always named, so a closed shelf still
 * says how much is in it. A closed section still shows the open thread.
 *
 * In the desktop sidebar's one list, rows drag between and within sections
 * (`useThreadDrag`). Grouping by project turns that off, as in T3, and so
 * does a search or filter, or a daemon older than ADR-056.
 */
/**
 * Memoised: the sidebar redraws for its own reasons (the connection, the
 * layout) and the list draws nothing then unless what it lists changed.
 */
export const ThreadSections = memo(ThreadSectionsView);

function ThreadSectionsView({
  variant,
  parts,
  hosts,
  selectedId,
  revealId,
  now,
  showHost,
  projectNames,
  folders,
  afterActive,
}: {
  variant: Variant;
  parts: InboxPartition;
  hosts: Record<string, HostSummary>;
  /** The selected row, which is highlighted wherever it shows. */
  selectedId: string | null;
  /** The thread on screen (`routeThreadId`), which a closed section still shows. */
  revealId: string | null;
  now: number;
  showHost: boolean;
  projectNames?: Map<string, string>;
  /** Project folders in place of the Active rows, when grouping by project. */
  folders?: ReactNode;
  /**
   * Shown right under the Active rows (ADR-134): the ungrouped list's
   * registered projects that have no thread yet.
   */
  afterActive?: ReactNode;
}) {
  const { t } = useTranslation("sidebar");
  const settings = useThreadSettings();
  const open = settings.openSections;
  const settledCount = useSettledTailCount();
  const arrange = useApp((state) => threadArrangeSupported(state));
  const searching = useApp(
    (state) =>
      state.ui.query.trim() !== "" ||
      Object.values(state.ui.filter).some((value) => value !== null && value !== false),
  );
  const threads = useApp((state) => state.threads);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const settledShown = settledRows(parts.settled, open.settled, settledCount, revealId);
  const hiddenSettled = open.settled ? Math.max(0, parts.settled.length - settledShown.length) : 0;
  const workingShown = shelfRows(parts.working, open.working, revealId);
  const snoozedShown = shelfRows(parts.snoozed, open.snoozed, revealId);
  // Arranging writes order keys on one daemon; with another computer's rows
  // in the list it would renumber threads that daemon does not have
  // (ADR-115), so dragging is off while the list is mixed. Rows of the
  // computer in front still have Move up and Move down in their menus; rows
  // of a computer in the background have neither yet (`moveContext` reads
  // only the front's threads).
  const mixed = useMemo(
    () => Object.values(parts).some((rows) => rows.some((row) => isScopedRow(row.thread_id))),
    [parts],
  );
  const dragEnabled = variant === "side" && !folders && arrange && !searching && !mixed;
  // The range action settles, un-settles or wakes each thread on its own
  // computer (ADR-146), so it works while several computers' rows are listed
  // and on a daemon that cannot take a one-request drop.
  const sweepEnabled = variant === "side" && !folders && !searching;
  // A picked thread the list no longer has (deleted, its computer gone)
  // leaves the selection; one that moved to a closed section stays picked.
  useEffect(() => {
    const listed = Object.values(parts).flatMap((rows) => rows.map((row) => row.thread_id));
    pruneThreadSelection(new Set(listed));
  }, [parts]);
  // Thread groups (ADR-145) list in the one list only; project folders hold
  // Active by project instead.
  const inGroups = useInGroups();
  const groupsOn = useAnyGroups() && !folders;
  const closedGroups = useClosedGroups();
  const groups = useMemo(
    () => (groupsOn ? mergeGroups(inboxOrder(parts), inGroups) : null),
    [groupsOn, parts, inGroups],
  );
  const pinnedUnits = groups ? sectionUnits(parts.pinned, "pinned", groups, inGroups) : null;
  const activeUnits = groups ? sectionUnits(parts.active, "active", groups, inGroups) : null;
  const pinnedShown = pinnedUnits
    ? shownUnitRows(pinnedUnits, closedGroups, revealId)
    : parts.pinned;
  const activeShown = activeUnits
    ? shownUnitRows(activeUnits, closedGroups, revealId)
    : parts.active;
  // Joining and leaving a group by dragging works across computers, since
  // each thread changes on its own computer; reordering needs one computer.
  const groupDrag = variant === "side" && groups !== null && !searching;
  const anyDrag = dragEnabled || groupDrag;
  const ids = (rows: readonly ThreadSummary[]) => rows.map((row) => row.thread_id);
  // Cheap to build each render: a few markers and the rows already shown.
  const items = buildListItems({
    pinned: ids(pinnedShown),
    active: ids(activeShown),
    working: { count: parts.working.length, shown: ids(workingShown) },
    snoozed: { count: parts.snoozed.length, shown: ids(snoozedShown) },
    settled: ids(settledShown),
  });
  const drag = useThreadDrag({
    enabled: anyDrag,
    arrange: dragEnabled,
    groups:
      groupDrag && groups
        ? {
            can: (key) => groupsOnRow(key),
            of: (key) => groupOfRow(key),
            join: (key, id) => {
              const group = groups.get(id);
              if (group) void setThreadsGroup([key], asGroup(group));
            },
            leave: (key) => void setThreadsGroup([key], null),
          }
        : null,
    rootRef,
    parts,
    items,
    activeTimeOrdered: settings.workingSection,
    threads,
    onSweep: (action, keys) => {
      // One Undo for the whole sweep, as T3 offers; un-settle and wake have
      // none. Each computer gets its own threads, side by side (ADR-146).
      if (action === "settle") {
        void settleManyAndAdvance(keys);
        return;
      }
      void runBulkThreadAction(action, keys);
    },
  });
  const view = drag.view;
  const sweep: SweepView | null = drag.sweep;
  // The drag's handlers are rebuilt every render; the rows get one object
  // that calls the latest ones, so a memoised row is not redrawn for them.
  const latestDrag = useRef(drag);
  useLayoutEffect(() => {
    latestDrag.current = drag;
  });
  const actions = useMemo<RowDragActions>(
    () => ({
      ...(anyDrag
        ? {
            onPointerDown: (event, thread, section) =>
              latestDrag.current.onRowPointerDown(event, thread, section),
          }
        : {}),
      ...(sweepEnabled
        ? {
            onSweepPointerDown: (event, thread, section, action) =>
              latestDrag.current.onSweepPointerDown(event, thread, section, action, (key) => {
                // Another computer's row is read on that computer, by that
                // computer's own daemon version (ADR-115).
                const other = summaryOf(key);
                return (
                  other !== undefined &&
                  threadMenuModel(other, {
                    now: Date.now(),
                    lifecycle: threadLifecycleFor(key),
                    daemonNow: threadDaemonNow(key, Date.now()),
                  }).rowAction === action
                );
              }),
          }
        : {}),
    }),
    [anyDrag, sweepEnabled],
  );
  const dragView = useMemo(
    () => (view ? { key: view.key, verb: view.verb, also: view.also } : null),
    [view],
  );
  const swept = sweep?.keys ?? null;
  const rowDrag = (section: ThreadSection): SectionDrag => ({
    section,
    actions,
    view: dragView,
    swept,
  });
  const rows = (threads: ThreadSummary[], section: ThreadSection, className?: string) => (
    <ThreadRows
      threads={threads}
      hosts={hosts}
      selectedId={selectedId}
      now={now}
      withProject
      showHost={showHost}
      {...(projectNames ? { projectNames } : {})}
      {...(className ? { className } : {})}
      {...(variant === "side" && !folders ? { drag: rowDrag(section) } : {})}
    />
  );

  // A section with groups: runs of loose rows, and each group's block.
  const unitList = (
    units: SectionUnit[],
    section: "pinned" | "active",
    className: string,
  ): ReactNode => {
    if (units.length === 0) return null;
    const out: ReactNode[] = [];
    let loose: ThreadSummary[] = [];
    const flush = () => {
      if (loose.length === 0) return;
      out.push(
        <Fragment key={`rows:${loose[0]?.thread_id}`}>{rows(loose, section, "q-tg-run")}</Fragment>,
      );
      loose = [];
    };
    for (const unit of units) {
      if (unit.kind === "thread") {
        loose.push(unit.thread);
        continue;
      }
      flush();
      const closed = closedGroups.has(unit.group.id);
      out.push(
        <ThreadGroupBlock
          key={`group:${unit.group.id}`}
          group={unit.group}
          rows={unit.rows}
          section={section}
          closed={closed}
          selectedId={selectedId}
          now={now}
          variant={variant}
          dropTarget={view?.group === unit.group.id}
        >
          {rows(
            closed ? unit.rows.filter((row) => row.thread_id === revealId) : unit.rows,
            section,
            "q-tg-rows",
          )}
        </ThreadGroupBlock>,
      );
    }
    flush();
    // One list: its runs and blocks space themselves (phone.css on phones).
    return <div className={cn(className, "q-tg-sec")}>{out}</div>;
  };

  return (
    <div
      ref={rootRef}
      className={cn(variant === "phone" ? "q-inbox q-ph-pg" : "q-inbox", view && "dragging")}
    >
      {view && dragEnabled ? <DragBoundary view={view} /> : null}
      {pinnedUnits
        ? unitList(pinnedUnits, "pinned", "q-inbox-pinned")
        : rows(parts.pinned, "pinned", "q-inbox-pinned")}
      {folders ??
        (activeUnits
          ? unitList(activeUnits, "active", "q-inbox-active")
          : rows(parts.active, "active", "q-inbox-active"))}
      {afterActive}
      {variant === "side" ? <UnreadableRoom /> : null}
      <div className="q-shelves">
        {parts.working.length > 0 ? (
          <section aria-label={t("sections.working")}>
            <ShelfHeading
              variant={variant}
              section="working"
              count={parts.working.length}
              open={open.working}
            />
            {rows(workingShown, "working")}
          </section>
        ) : null}
        {parts.snoozed.length > 0 ? (
          <section aria-label={t("sections.snoozed")}>
            <ShelfHeading
              variant={variant}
              section="snoozed"
              count={parts.snoozed.length}
              open={open.snoozed}
            />
            {rows(snoozedShown, "snoozed")}
          </section>
        ) : null}
        <section aria-label={t("sections.settled")}>
          <ShelfHeading
            variant={variant}
            section="settled"
            count={parts.settled.length}
            open={open.settled}
            dropTarget={view?.target === "settled"}
          />
          {rows(settledShown, "settled")}
          {hiddenSettled > 0 ? (
            <button
              type="button"
              className={variant === "phone" ? "q-ph-shelf-more" : "q-shelf-more"}
              onClick={showMoreSettled}
              data-drag-slide=""
            >
              {t("sections.showMore", { count: Math.min(hiddenSettled, SETTLED_TAIL_PAGE) })}
            </button>
          ) : null}
        </section>
      </div>
    </div>
  );
}
