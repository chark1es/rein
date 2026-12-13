import { ArrowDownIcon, ArrowUpIcon, ChevronDownIcon } from "lucide-react";
import { type ReactNode, useMemo, useRef } from "react";
import { useTranslation } from "react-i18next";

import { type RowDrag, ThreadRow } from "@/components/inbox/ThreadRow";
import { type DragView, type SweepView, useThreadDrag } from "@/components/inbox/useThreadDrag";
import { settleManyAndAdvance } from "@/features/threads/flow";
import { toggleSection, useThreadSettings } from "@/features/threads/settings";
import { showMoreSettled, useSettledTailCount } from "@/features/threads/settledTail";
import type { HostSummary, ThreadSection, ThreadSummary } from "@/gen";
import { useRowMachine } from "@/hooks/use-inbox-input";
import { projectName } from "@/lib/grouping";
import { formatNumber, i18n } from "@/lib/i18n";
import {
  type InboxPartition,
  SETTLED_TAIL_PAGE,
  type ShelfSection,
  settledShown as settledRows,
  shelfRows,
} from "@/lib/inbox";
import {
  openThread,
  prefetchThread,
  threadArrangeSupported,
  threadLifecycleSupported,
  unsettleThread,
  useApp,
  wakeThread,
} from "@/lib/store/appStore";
import { splitThreadId } from "@/lib/store/machines";
import { buildListItems } from "@/lib/threadDrop";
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
  /** Each row's part in a drag, in the desktop sidebar's one list. */
  drag?: (thread: ThreadSummary) => RowDrag;
};

/** One run of thread rows. */
export function ThreadRows({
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
          now={now}
          context={withProject ? threadProject(thread, projectNames) : null}
          project={
            folderName !== undefined
              ? folderName
              : thread.chat
                ? null
                : threadProject(thread, projectNames)
          }
          showHost={showHost}
          onOpen={() => openThread(thread.thread_id)}
          onIntent={() => prefetchThread(thread.thread_id)}
          {...(drag ? { drag: drag(thread) } : {})}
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
export function ThreadSections({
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
  const lifecycle = useApp((state) => threadLifecycleSupported(state));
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
  const ids = (rows: readonly ThreadSummary[]) => rows.map((row) => row.thread_id);
  // Cheap to build each render: a few markers and the rows already shown.
  const items = buildListItems({
    pinned: ids(parts.pinned),
    active: ids(parts.active),
    working: { count: parts.working.length, shown: ids(workingShown) },
    snoozed: { count: parts.snoozed.length, shown: ids(snoozedShown) },
    settled: ids(settledShown),
  });
  const drag = useThreadDrag({
    enabled: dragEnabled,
    rootRef,
    parts,
    items,
    activeTimeOrdered: settings.workingSection,
    threads,
    onSweep: (action, keys) => {
      // One Undo for the whole sweep, as T3 offers; un-settle and wake have none.
      if (action === "settle") {
        void settleManyAndAdvance(keys);
        return;
      }
      void (async () => {
        for (const key of keys) {
          if (action === "unsettle") await unsettleThread(key);
          else await wakeThread(key);
        }
      })();
    },
  });
  const view = drag.view;
  const sweep: SweepView | null = drag.sweep;
  const rowDrag =
    (section: ThreadSection) =>
    (thread: ThreadSummary): RowDrag => ({
      section,
      ...(dragEnabled
        ? {
            onPointerDown: (event) => drag.onRowPointerDown(event, thread, section),
            onSweepPointerDown: (event, action) =>
              drag.onSweepPointerDown(event, thread, section, action, (key) => {
                const other = threads[key];
                return (
                  other !== undefined &&
                  threadMenuModel(other, { now: Date.now(), lifecycle }).rowAction === action
                );
              }),
          }
        : {}),
      lifted: view?.key === thread.thread_id,
      verb: view?.key === thread.thread_id ? view.verb : null,
      swept: sweep?.keys.has(thread.thread_id) ?? false,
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

  return (
    <div
      ref={rootRef}
      className={cn(variant === "phone" ? "q-inbox q-ph-pg" : "q-inbox", view && "dragging")}
    >
      {view ? <DragBoundary view={view} /> : null}
      {rows(parts.pinned, "pinned", "q-inbox-pinned")}
      {folders ?? rows(parts.active, "active", "q-inbox-active")}
      {afterActive}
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
