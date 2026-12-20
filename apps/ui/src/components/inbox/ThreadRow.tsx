import {
  AlarmClockOffIcon,
  CheckIcon,
  CircleCheckIcon,
  GitBranchIcon,
  Layers2Icon,
  type LucideIcon,
  MessageSquareDashedIcon,
  MoreHorizontalIcon,
  PinIcon,
  PinOffIcon,
  RotateCcwIcon,
  UngroupIcon,
} from "lucide-react";
import {
  memo,
  type PointerEvent as ReactPointerEvent,
  useCallback,
  useEffect,
  useRef,
} from "react";
import { useTranslation } from "react-i18next";

import { EntityAvatar } from "@/components/agent/EntityAvatar";
import { MachineMark } from "@/components/common/MachineMark";
import { BulkMenuItems } from "@/components/inbox/BulkThreadActions";
import { RowHarnesses, RowPullRequest } from "@/components/inbox/RowExtras";
import { ThreadMenuItems } from "@/components/inbox/ThreadMenu";
import { snoozeWakeLabel } from "@/components/shell/snoozeWake";
import { Menu, MenuContent, MenuContextTrigger, MenuTrigger } from "@/components/ui/menu";
import { Tip } from "@/components/ui/tooltip";
import { RowLoadMark } from "@/features/hostLoad/RowLoadMark";
import { settleAndAdvance } from "@/features/threads/flow";
import {
  clearThreadSelection,
  pickThreadRange,
  startThreadSelectMode,
  toggleThreadPicked,
  useSelecting,
  useSelectMode,
  useThreadInBulk,
  useThreadPicked,
} from "@/features/threads/selection";
import type { HostSummary, ThreadSection, ThreadSummary } from "@/gen";
import type { RowMachine } from "@/hooks/use-inbox-input";
import { harnessLabel, machineSeed } from "@/lib/entities";
import { moveRowFocus } from "@/lib/focusAreas";
import { absoluteTime, tokensPerSecond } from "@/lib/format";
import { projectAbbreviation, projectName } from "@/lib/grouping";
import { formatAge, formatNumber } from "@/lib/i18n";
import type enSidebar from "@/lib/i18n/locales/en/sidebar.json";
import { isSettled, isSnoozed, isUnread, isWorking, routeThreadId } from "@/lib/inbox";
import { type CommandId, isApplePlatform } from "@/lib/keybindings";
import {
  openThread,
  prefetchThread,
  threadDaemonNow,
  threadLifecycleFor,
  unsettleThread,
  useApp,
  wakeThread,
} from "@/lib/store/appStore";
import type { DropVerb } from "@/lib/threadDrop";
import { threadMenuModel } from "@/lib/threadMenu";
import { useThreadRowLayout } from "@/lib/threadRowLayout";
import { cn } from "@/lib/utils";
import { isWaiting, threadWaits, waitsDetail, waitsPhrase } from "@/lib/waits";

/**
 * What a press on a row starts, shared by every row of a list. The handlers
 * take the row's thread and section, so one object serves every row and
 * keeps its identity across renders: a memoised row is not redrawn because
 * its list was (ADR-114).
 */
export type RowDragActions = {
  /** Starts a drag; absent where rows cannot be dragged. */
  onPointerDown?: (
    event: ReactPointerEvent<HTMLDivElement>,
    thread: ThreadSummary,
    section: ThreadSection,
  ) => void;
  /** Starts a range action from a row's Settle, Un-settle or Wake button. */
  onSweepPointerDown?: (
    event: ReactPointerEvent<HTMLButtonElement>,
    thread: ThreadSummary,
    section: ThreadSection,
    action: "settle" | "unsettle" | "wake",
  ) => void;
};

/** A row's part in a drag or a range action (`useThreadDrag`). */
export type RowDrag = {
  section: ThreadSection;
  /** The list's handlers, one stable object for all its rows. */
  actions: RowDragActions;
  /** This row is the one being dragged. */
  lifted: boolean;
  /** What dropping it here would do; shown on the lifted row. */
  verb: DropVerb | null;
  /** A second thing the same drop does (leaving its group), shown after `verb`. */
  alsoVerb?: DropVerb | null;
  /** A range action is sweeping over this row. */
  swept: boolean;
};

const VERB_ICONS: Record<DropVerb, LucideIcon> = {
  pin: PinIcon,
  unpin: PinOffIcon,
  settle: CircleCheckIcon,
  unsettle: RotateCcwIcon,
  wake: AlarmClockOffIcon,
  group: Layers2Icon,
  ungroup: UngroupIcon,
};

type ThreadRowProps = {
  thread: ThreadSummary;
  host: HostSummary | undefined;
  selected: boolean;
  tabStop?: boolean;
  resumeAt?: string | null;
  now: number;
  /**
   * Line two's lead: the project in the one-list sidebar, or nothing under a
   * project folder (whose header already names it). The host follows when
   * threads span more than one host.
   */
  context?: string | null;
  /**
   * The project's name, as its folder or a rename calls it, for the state
   * slot's two letters; null for a chat. Unset, it is the folder's name.
   */
  project?: string | null;
  /** Show the host on line two (threads span more than one host). */
  showHost?: boolean;
  /**
   * The computer the thread runs on, while more than one is connected
   * (ADR-115): it leads line two with its face and name.
   */
  machine?: RowMachine | null;
  /** Opens the row; unset, the row opens its own thread (`openThread`). */
  onOpen?: () => void;
  onFocus?: () => void;
  /**
   * The person is about to open the row: a press, a hover that lingers, or
   * keyboard focus. Used to start reading the thread before the open lands.
   * Unset, the row starts reading its own thread (`prefetchThread`).
   */
  onIntent?: () => void;
  /** Dragging and the range action, in the desktop sidebar. */
  drag?: RowDrag;
};

type StatusKey = keyof typeof enSidebar.row.status;

/**
 * The row's status as a catalogue key and tone; the row words it. It is the
 * row's only word for its state, so a host that went away is said over work
 * it can no longer confirm, as the thread's glyph does (glyphForThread).
 */
function statusFor(
  thread: ThreadSummary,
  hostOnline: boolean,
): {
  key: StatusKey;
  tone: string;
  rate?: string;
  what?: string;
  detail?: string;
} {
  const critical =
    thread.agent_state === "awaiting_approval" ||
    thread.agent_state === "error" ||
    thread.agent_state === "unreachable";
  if (!hostOnline && isWorking(thread) && thread.agent_state !== "done") {
    return { key: "unreachable", tone: "danger" };
  }
  if ((thread.pending_guest_requests ?? 0) > 0 && !critical) {
    return { key: "request", tone: "you" };
  }
  // A turn that ended into a wait says what it waits on, quietly (ADR-078).
  if (!critical && isWaiting(thread)) {
    if (!hostOnline) return { key: "unreachable", tone: "danger" };
    const waits = threadWaits(thread);
    return { key: "waiting", tone: "wait", what: waitsPhrase(waits), detail: waitsDetail(waits) };
  }
  switch (thread.agent_state) {
    case "awaiting_approval":
      return { key: "needsApproval", tone: "you" };
    case "error":
      return { key: "failed", tone: "danger" };
    case "unreachable":
      return { key: "unreachable", tone: "danger" };
    case "queued":
      return { key: "queued", tone: "" };
    case "scheduled":
      return { key: "scheduled", tone: "warn" };
    case "rate_limited":
      return thread.needs_attention
        ? { key: "limitedNeedsYou", tone: "warn" }
        : { key: "limited", tone: "warn" };
    case "done":
      if (isSettled(thread)) return { key: "settled", tone: "" };
      return isUnread(thread) ? { key: "unread", tone: "you" } : { key: "done", tone: "" };
    case "idle":
      return { key: isSettled(thread) ? "settled" : "idle", tone: "" };
    case "running_tool": {
      const rate = tokensPerSecond(thread.usage.tps);
      return rate === "—"
        ? { key: "running", tone: "" }
        : { key: "runningRate", tone: "", rate: formatNumber(Number(rate)) };
    }
    case "thinking":
      return { key: "thinking", tone: "" };
    case "searching":
      return { key: "searching", tone: "" };
    case "reading":
      return { key: "reading", tone: "" };
    case "editing":
      return { key: "editing", tone: "" };
  }
}

/**
 * What a click on a row does (ADR-146): in the phone's Select mode it picks
 * the row; Cmd-click (Ctrl-click off Apple) adds or removes it from the
 * selection and Shift-click picks the range from the anchor, as T3's
 * sidebar does; a plain click lets go of any selection and opens the row.
 */
export function rowClickIntent(
  event: Pick<MouseEvent, "metaKey" | "ctrlKey" | "shiftKey">,
  selectMode: boolean,
  apple: boolean = isApplePlatform,
): "toggle" | "range" | "open" {
  if (event.shiftKey) return "range";
  if (selectMode || (apple ? event.metaKey : event.ctrlKey)) return "toggle";
  return "open";
}

/** How long a mouse rests on a row before it counts as about to open it. */
export const HOVER_INTENT_MS = 120;

/**
 * How long a finger (or pen) stays down on a row before it counts. A scroll
 * that starts on the row cancels the pointer first, so flicking through the
 * list reads nothing.
 */
export const PRESS_INTENT_MS = 50;

/**
 * Calls `onIntent` when the person is about to open the row: a mouse resting
 * on it for {@link HOVER_INTENT_MS}, or a primary touch or pen press held for
 * {@link PRESS_INTENT_MS}. A mouse press says nothing more than its hover
 * did, and in the sidebar it may be the start of a drag; another button
 * (a right-click for the menu) is not an open either.
 */
function useOpenIntent(onIntent: (() => void) | undefined) {
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const clear = useCallback(() => {
    if (timer.current !== null) clearTimeout(timer.current);
    timer.current = null;
  }, []);
  useEffect(() => clear, [clear]);
  const after = (ms: number) => {
    if (!onIntent) return;
    clear();
    timer.current = setTimeout(() => {
      timer.current = null;
      onIntent();
    }, ms);
  };
  return {
    onPointerEnter: (event: ReactPointerEvent) => {
      if (event.pointerType === "mouse") after(HOVER_INTENT_MS);
    },
    onPointerDown: (event: ReactPointerEvent) => {
      if (event.pointerType === "mouse" || event.button !== 0) return;
      after(PRESS_INTENT_MS);
    },
    onPointerLeave: clear,
    onPointerCancel: clear,
  };
}

/**
 * Whether a row would draw the same: every prop by identity, and its part in
 * a drag by field, since the list builds that object afresh each render.
 */
export function sameRowProps(prev: ThreadRowProps, next: ThreadRowProps): boolean {
  const keys = new Set([...Object.keys(prev), ...Object.keys(next)]) as Set<keyof ThreadRowProps>;
  for (const key of keys) {
    if (key === "drag") continue;
    if (!Object.is(prev[key], next[key])) return false;
  }
  const a = prev.drag;
  const b = next.drag;
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.section === b.section &&
    a.actions === b.actions &&
    a.lifted === b.lifted &&
    a.verb === b.verb &&
    (a.alsoVerb ?? null) === (b.alsoVerb ?? null) &&
    a.swept === b.swept
  );
}

/**
 * One thread in a list. Memoised (ADR-114): a row redraws when its own
 * thread, host, selection or drag part changes, or the list's clock ticks;
 * never because another thread, a token or a terminal chunk arrived.
 */
export const ThreadRow = memo(ThreadRowView, sameRowProps);

function ThreadRowView({
  thread,
  host,
  selected,
  tabStop = false,
  resumeAt = null,
  now,
  context = null,
  project: projectProp,
  showHost = false,
  machine = null,
  onOpen,
  onFocus,
  onIntent,
  drag,
}: ThreadRowProps) {
  const { t } = useTranslation("sidebar");
  const threadId = thread.thread_id;
  const open = onOpen ?? (() => openThread(threadId));
  const prefetch = onIntent ?? (() => prefetchThread(threadId));
  const intent = useOpenIntent(prefetch);
  // The row's own computer decides what it offers (ADR-115): another
  // computer's daemon may be older or newer than the one in front.
  const lifecycle = useApp((state) => threadLifecycleFor(thread.thread_id, state));
  // The list's clock on this thread's own daemon's clock, for the times that
  // daemon stamped (its last activity, the queued-turn window).
  const daemonNow = useApp((state) => threadDaemonNow(thread.thread_id, now, state));
  // Picked for a bulk action (ADR-146); a row re-renders only when its own
  // answer changes.
  const picked = useThreadPicked(thread.thread_id);
  const selecting = useSelecting();
  // The thread on screen, not the row the list remembers: on the phone's
  // Inbox no thread is open, though one row stays remembered.
  const onScreen = useApp(
    (state) => routeThreadId(state.ui.route, state.ui.selectedThreadId) === thread.thread_id,
  );
  const selectMode = useSelectMode();
  const bulkMenu = useThreadInBulk(thread.thread_id);
  const status = statusFor(thread, host?.online ?? false);
  const limited = thread.agent_state === "scheduled" || thread.agent_state === "rate_limited";
  // A host that went away is said over a snooze's wake time: nothing else on
  // the row says so.
  const snoozed = isSnoozed(thread, now) && status.key !== "unreachable";
  const statusText = snoozed
    ? snoozeWakeLabel(thread.snoozed_until, now)
    : resumeAt && limited
      ? t("row.resumes", { time: absoluteTime(resumeAt) })
      : t(`row.status.${status.key}`, { rate: status.rate, what: status.what });
  const model = threadMenuModel(thread, { now, lifecycle, daemonNow });
  // The harness shows as its logo at the end of line 2, so its name no longer
  // crowds out the project and branch.
  // The computer names itself already; its host is said only when it is
  // another one (a WSL distribution).
  const layout = useThreadRowLayout();
  // With one computer connected no row names it, but its own host still goes
  // by the computer's name once someone named it (ADR-141).
  const front = useApp((state) => (state.focus === null ? undefined : state.machines[state.focus]));
  const rawHostName = showHost ? (host?.name ?? thread.host) : null;
  const hostName =
    rawHostName !== null &&
    machine === null &&
    front?.named &&
    front.hostName?.toLowerCase() === rawHostName.toLowerCase()
      ? front.name
      : rawHostName;
  // The state slot names the project: a list of mixed projects can be read by
  // its left edge, and the status word at the end of line 2 carries the state.
  const project =
    projectProp !== undefined
      ? projectProp
      : thread.chat
        ? null
        : projectName(thread.project_path ?? thread.workspace_path ?? "");
  // A renamed computer's own host is still the computer (ADR-141).
  const ownHost =
    hostName !== null &&
    [machine?.name, machine?.hostName].some(
      (name) => name && name.toLowerCase() === hostName.toLowerCase(),
    );
  const meta = [layout.project ? context : null, hostName && !ownHost ? hostName : null]
    .filter(Boolean)
    .join(" · ");

  const shortcut = (command: CommandId) => (selected ? command : undefined);
  // No hover action while the daemon would refuse it (a running turn).
  const rowAction =
    model.rowAction === null
      ? null
      : model.rowAction === "wake"
        ? {
            label: t("menu.wake"),
            title: t("row.wakeTitle", { title: thread.title }),
            icon: AlarmClockOffIcon,
            command: "thread.snooze" as const,
            run: () => void wakeThread(thread.thread_id),
          }
        : model.rowAction === "unsettle"
          ? {
              label: t("menu.unsettle"),
              title: t("row.unsettleTitle", { title: thread.title }),
              icon: RotateCcwIcon,
              command: "thread.settle" as const,
              run: () => void unsettleThread(thread.thread_id),
            }
          : {
              label: t("menu.settle"),
              title: t("row.settleTitle", { title: thread.title }),
              icon: CircleCheckIcon,
              command: "thread.settle" as const,
              run: () => void settleAndAdvance(thread.thread_id),
            };
  const RowActionIcon = rowAction?.icon;
  const lifted = drag?.lifted ?? false;
  const VerbIcon = drag?.verb ? VERB_ICONS[drag.verb] : null;
  const AlsoIcon = drag?.verb && drag.alsoVerb ? VERB_ICONS[drag.alsoVerb] : null;

  return (
    <Menu>
      <div
        className={cn(
          "q-row",
          selected && "sel",
          isSettled(thread) && "dim",
          lifted && "lifted",
          drag?.swept && "swept",
          picked && "picked",
        )}
        {...(drag
          ? {
              "data-drag-item": thread.thread_id,
              "data-drag-section": drag.section,
              "data-drag-slide": "",
              ...(drag.actions.onPointerDown
                ? {
                    onPointerDown: (event: ReactPointerEvent<HTMLDivElement>) =>
                      drag.actions.onPointerDown?.(event, thread, drag.section),
                  }
                : {}),
            }
          : {})}
      >
        <MenuContextTrigger
          role="option"
          // While a selection exists, selected means picked; the open row is
          // then the current one, as a listbox with several selected says it.
          aria-selected={selecting ? picked : selected}
          aria-current={selecting && onScreen ? "true" : undefined}
          tabIndex={tabStop ? 0 : -1}
          data-thread-id={thread.thread_id}
          className="flex min-w-0 basis-full gap-2.5 rounded-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
          onMouseDown={(event) => {
            // A Shift- or Cmd/Ctrl-click picks rows; it must not also select
            // the list's text, as a browser does by default.
            if (rowClickIntent(event, false) !== "open") event.preventDefault();
          }}
          onClick={(event) => {
            const intent = rowClickIntent(event, selectMode);
            if (intent === "open") {
              clearThreadSelection();
              open();
              return;
            }
            event.preventDefault();
            if (intent === "range") pickThreadRange(thread.thread_id);
            else toggleThreadPicked(thread.thread_id);
          }}
          onFocus={() => {
            onFocus?.();
            prefetch();
          }}
          {...intent}
          onKeyDown={(event) => {
            if (event.key === "Enter" || event.key === " ") {
              event.preventDefault();
              // Cmd/Ctrl+Enter opens the row too, and goes no further: as a
              // shortcut it would approve the open thread's approval (ADR-110).
              event.stopPropagation();
              // In Select mode the key picks the row, as a tap does.
              if (selectMode) {
                toggleThreadPicked(thread.thread_id);
                return;
              }
              clearThreadSelection();
              open();
              return;
            }
            // Up and Down move between rows without opening them (ADR-110).
            if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
            if (moveRowFocus(event.currentTarget, event.key)) event.preventDefault();
          }}
        >
          <span className="q-row-st">
            {selectMode ? (
              <span className="q-row-pick" aria-hidden="true">
                {picked ? <CheckIcon className="q-icon s12" strokeWidth={2} /> : null}
              </span>
            ) : project ? (
              <span className="q-row-proj" title={project} aria-hidden="true">
                {projectAbbreviation(project)}
              </span>
            ) : (
              <span className="q-row-chat q-faint" title={t("chats.title")} aria-hidden="true">
                <MessageSquareDashedIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
              </span>
            )}
          </span>
          <span className="q-row-main">
            <span className="q-row-l1">
              <span
                className={cn("q-row-title", thread.title_generating && "q-title-generating")}
                title={thread.title}
                aria-busy={thread.title_generating ? true : undefined}
              >
                {thread.title}
              </span>
              {thread.pinned ? (
                <PinIcon
                  className="q-icon s12 q-row-pin"
                  strokeWidth={1.5}
                  role="img"
                  aria-label={t("row.pinned")}
                />
              ) : null}
              <RowLoadMark rowId={thread.thread_id} />
              <span className="q-row-time q-num">{formatAge(thread.last_activity, daemonNow)}</span>
            </span>
            <span className="q-row-l2">
              {machine ? (
                <span className="q-row-machine" title={t("row.onMachine", { name: machine.name })}>
                  <EntityAvatar
                    seed={machineSeed(machine.seed)}
                    kind="machine"
                    label={machine.name}
                    size={12}
                  />
                  <span className="q-row-machine-name">{machine.name}</span>
                  <MachineMark color={machine.color} />
                </span>
              ) : null}
              {meta ? (
                <span className="q-row-meta" title={meta}>
                  {meta}
                </span>
              ) : null}
              {layout.branch && thread.branch ? (
                <span className="q-row-branch">
                  <GitBranchIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                  <span className="q-mono" title={thread.branch}>
                    {thread.branch}
                  </span>
                </span>
              ) : null}
              {/* While dragged, the row shows what the drop does instead of its
                  status (T3); within its own section it shows nothing. */}
              {lifted ? (
                drag?.verb && VerbIcon ? (
                  <span className="q-row-verb">
                    <VerbIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
                    {t(`drag.verbs.${drag.verb}`)}
                    {drag.alsoVerb && AlsoIcon ? (
                      <>
                        <span aria-hidden>·</span>
                        <AlsoIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
                        {t(`drag.verbs.${drag.alsoVerb}`)}
                      </>
                    ) : null}
                  </span>
                ) : null
              ) : (
                <span
                  className={cn("q-row-status", !snoozed && status.tone)}
                  title={snoozed ? undefined : status.detail}
                >
                  {statusText}
                </span>
              )}
              {layout.pullRequest && thread.pull_request ? (
                <RowPullRequest brief={thread.pull_request} />
              ) : null}
              <RowHarnesses
                harness={thread.harness}
                previous={thread.previous_harnesses ?? []}
                showHistory={layout.provider}
              />
            </span>
          </span>
        </MenuContextTrigger>
        {/* In Select mode a tap picks the row; its own actions step aside. */}
        <span className="q-row-tools" hidden={selectMode}>
          {rowAction && RowActionIcon ? (
            <Tip label={rowAction.label} command={shortcut(rowAction.command)}>
              <button
                type="button"
                className="q-ibtn hit-area"
                aria-label={rowAction.title}
                tabIndex={tabStop ? 0 : -1}
                onClick={rowAction.run}
                onPointerDown={(event) => {
                  if (model.rowAction && drag)
                    drag.actions.onSweepPointerDown?.(event, thread, drag.section, model.rowAction);
                }}
              >
                <RowActionIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              </button>
            </Tip>
          ) : null}
          <MenuTrigger
            aria-label={t("row.actionsFor", { title: thread.title })}
            className="q-ibtn hit-area"
            tabIndex={tabStop ? 0 : -1}
          >
            <MoreHorizontalIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          </MenuTrigger>
        </span>
      </div>
      <MenuContent align="end" className="min-w-56">
        {/* One of several picked rows acts on all of them (ADR-146). */}
        {bulkMenu ? (
          <BulkMenuItems />
        ) : (
          <ThreadMenuItems
            thread={thread}
            shortcuts={selected}
            {...(selectMode ? {} : { onSelectMode: () => startThreadSelectMode(thread.thread_id) })}
            label={t("row.harnessOn", {
              harness: harnessLabel(thread.harness),
              host: host?.name ?? thread.host,
            })}
          />
        )}
      </MenuContent>
    </Menu>
  );
}
