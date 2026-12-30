import { useSyncExternalStore } from "react";
import { isDemoMode } from "@/features/demo/demoMode";
import {
  forgetHostLoad,
  noteHostLoad,
  noteHostLoadConnection,
  wireHostLoad,
} from "@/features/hostLoad/hostLoadStore";
import {
  chooserClosedByDraft,
  chooserOpened,
  reportAdded,
  reportAddOpened,
  reportChooser,
} from "@/features/newThread/chooserOutcome";
import { bindPendingAdd, clearPendingAdd, pendingAdd } from "@/features/newThread/continueAfterAdd";
import { isPlacementMove, noteManualPlacement } from "@/features/notifications/placement";
import {
  clearActiveRemote,
  readActiveRemote,
  remoteDescriptor,
  writeActiveRemote,
} from "@/features/remote/active";
import { leftAloneList } from "@/features/rewind/left-alone";
import { type CarriedDraft, copyDraft } from "@/features/threads/draftGroupDrop";
import { getThreadSettings } from "@/features/threads/settings";
import type {
  ActivePlacement,
  ApprovalDecision,
  ApprovalKind,
  Attachment,
  ClientRequest,
  DroppedSetting,
  Event,
  HarnessKind,
  HostId,
  HostSummary,
  LimitStatus,
  MachineColor,
  ManagedPolicySummary,
  ProtoError,
  QueueAction,
  QueuedMessage,
  ResumeSchedule,
  RewindPlan,
  RewoundPrompt,
  RuntimeMode,
  SelfUpdate,
  ThreadGroup,
  ThreadId,
  ThreadOrderKey,
  ThreadSummary,
  TurnId,
  WorktreeRequest,
} from "@/gen";
import { isTurnRunning } from "@/lib/agent";
import { setBounded } from "@/lib/boundedMap";
import type { ReinClient, ResponseOf } from "@/lib/client/client";
import {
  isTransientEvent,
  neverDispatched,
  outcomeUnknown,
  withAvailableVersion,
} from "@/lib/client/client";
import { createClientFromEnv, readBootConfig } from "@/lib/client/config";
import { deviceRefused } from "@/lib/client/connectionStatus";
import { clientProto, clientSource, toProtoError } from "@/lib/client/errors";
import { setFrameFront, setFrameMachine } from "@/lib/client/frames";
import { relayLink, reportedSlow, SLOW_RTT_MS } from "@/lib/client/linkPace";
import { isSameComputer } from "@/lib/client/reached";
import { pinnedDaemonKey } from "@/lib/client/secure";
import type {
  ConnectionSnapshot,
  ConnectionStatus,
  CursorSeed,
  EventEnvelope,
  ReadyInfo,
} from "@/lib/client/types";
import { belowDraft, drafts, LOCAL_THREAD_PREFIX, moveLocalThreadDraft } from "@/lib/drafts";
import { type HostSwitches, onHostSwitchNews, withConnectSwitches } from "@/lib/host-switch";
import { i18n, translateNamespace } from "@/lib/i18n";
import { joinSentences } from "@/lib/i18n/sentences";
import { isArchived, isLegacySummary, isSettled, partitionThreads } from "@/lib/inbox";
import { meetThread, setKeptHosts } from "@/lib/keptHost";
import { messageTooLong, tooLongError } from "@/lib/messageSize";
import { trimMessage } from "@/lib/messageText";
import { orderKeyBetween, topOfRunOrderKey } from "@/lib/orderKey";
import { pressCount, typedCount } from "@/lib/personInput";
import { isConversationWindow } from "@/lib/platform/conversationWindow";
import { localDaemonShell } from "@/lib/platform/localDaemonShell";
import { addBusyCheck } from "@/lib/platform/otaSafeApply";
import { hasLocalDaemon, isPhoneApp, needsComputer } from "@/lib/platform/phoneStart";
import type { PullRequestStart } from "@/lib/pullStart";
import { forgetVisits, rememberVisit, renameVisit } from "@/lib/recentThreads";
import {
  entryMachine,
  forgetBehind,
  pushRoute,
  type Route,
  readRoute,
  replaceRoute,
  routePath,
  stampEntry,
} from "@/lib/router";
import { askRowReveal } from "@/lib/rowReveal";
import { composerShown } from "@/lib/shownComposers";
import { canSnooze, hasQueuedTurnStart } from "@/lib/snooze";
import { tellComputerNamed } from "@/lib/store/computerNamed";
import { applyTerminalTheme } from "@/lib/terminalTheme";
import { applyAppearance, themeColorFor } from "@/lib/theme/appearance";
import { activeThread } from "@/lib/thread-selection";
import {
  BULK_AT_ONCE,
  type BulkOutcome,
  type BulkThreadAction,
  failuresByComputer,
  runPerComputer,
} from "@/lib/threadBulk";
import {
  applyDrop,
  type DropPlan,
  type DropSection,
  type MoveDestination,
  planAssignments,
  planMove,
  withoutPin,
  withPlacement,
} from "@/lib/threadDrop";
import { harnessUpdateWait, isLegacyHookNotice } from "@/lib/threadErrors";
import { moveClosed, settleRefused } from "@/lib/threadMenu";
import {
  beginUndoClaim,
  executeThreadUndo,
  invalidateUndo,
  planThreadUndo,
  resetThreadUndo,
  setUndoNoticeView,
  showUndoNotice,
  showUndoNotices,
  type ThreadUndoPlan,
  type ThreadUndoStep,
  UNDO_WINDOW_MS,
  type UndoClaim,
  type UndoEntry,
  type UndoKind,
  type UndoPress,
  type UndoThreadState,
  undoLatestThreadAction,
} from "@/lib/threadUndo";
import { dismissToast, pushToast, type ToastAction, type ToastId } from "@/lib/toast";
import type { Pass } from "./cache/fence";
import { tellThreadsForgotten } from "./cache/forgotten";
import {
  accountMark,
  forgetLongRefused,
  forgetSavedHost,
  hereSince,
  reachSaved,
  replaceSavedThreads,
  savedThreads,
  setImageHost,
  signedOutElsewhere,
} from "./cache/instance";
import {
  endReply,
  isReplyOver,
  keepsReplyClaims,
  mayReplyGo,
  noteWorkOwner,
  type ReplyLeave,
  reviveReply,
  stopReply,
  unclaimReply,
} from "./cache/keptWork";
import {
  daemonKeyOf,
  hostKeyFor,
  type SavedLog,
  savedKeyFor,
  type ThreadCache,
} from "./cache/threadCache";
import {
  type ComputerIdentity,
  type HeldCopy,
  type HeldStatus,
  type HeldThread,
  heldOrder,
  heldReplyCopy,
  heldReplyIdIn,
  isHeldReplyAccepted,
  noteHeldReplyAccepted,
  readAllHeldReplies,
  removeHeldReply,
  saveHeldReply,
} from "./heldReplies";
import {
  KEPT_COMPUTERS_KEY,
  mayBeFor,
  noteKeptComputer,
  ownerFor,
  type Proofs,
  rememberComputer,
} from "./keptComputers";
import { knownNotKept } from "./keptMachines";
import {
  defaultNewThreadMachine,
  LOCAL_MACHINE,
  type MachineInfo,
  type MachineKey,
  machineIdOf,
  machineKeyFor,
  readAlwaysOn,
  readMachineColors,
  scopedThreadId,
  splitThreadId,
  sshIdOf,
  writeAlwaysOn,
  writeLastNewThreadMachine,
  writeMachineColor,
  wslDistroOf,
  wslMachineKey,
} from "./machines";
import { pageOwner } from "./pageOwner";
import {
  changedFields,
  handOf,
  type PendingPatches,
  shownThread,
  shownThreads,
  stillPending,
  type ThreadPatch,
  valuesOf,
} from "./pendingPatches";
import {
  createThreadLog,
  foldEvent,
  foldEvents,
  isRealTurn,
  messageExists,
  type PendingMessage,
  prependEarlier,
  type StreamTurn,
  type ThreadLog,
  withoutDeliveredPending,
} from "./projection";
import {
  announceExpiry,
  endRefusals,
  expiredTargets,
  keptDataAccess,
  keptDataTarget,
  nextExpiry,
  noteAccepted,
  noteRefusal,
  onRefusalsChange,
  refusalOf,
  refuses,
  setKeptDataTarget,
  setKnownComputers,
} from "./refusals";
import { forgetRefusedSend, noteRefusedSend, resetRefusedSendsForTests } from "./refusedSends";
import { forgetStreamPlaces } from "./streamPlaces";
import { mergeThreadList } from "./threadList";
import { inTurn } from "./threadTurns";
import { noteTurnEdge, noteTurnGap, noteTurnMode, watchTurnModes } from "./turnModes";

export type Theme = "light" | "dark" | "system";

export type UiView = "thread" | "ide";
export type PanelTab =
  | "changes"
  | "files"
  | "subagents"
  | "preview"
  | "browser"
  | "side-chat"
  | "device";

/** A dev server's page in the Preview tab (ADR-158). */
export type ServerPreview = {
  port: number;
  /** What the frame loads: `http://localhost:<port>/` on the same computer, the
   * shell's forward (`http://127.0.0.1:<local>/`) otherwise. */
  url: string;
  /** `tunnel` when the page comes through a forward; `demo` in demo mode. */
  via: "local" | "tunnel" | "demo";
  /** The page's path, query and hash on the server (a clicked link's), if not its root. */
  route?: string;
};

export type ThreadFilterState = {
  host: HostId | null;
  harness: HarnessKind | null;
  needsAttention: boolean;
  unread: boolean;
};

export type LayoutState = {
  sidebarOpen: boolean;
  sidebarWidth: number;
  panelOpen: boolean;
  panelWidth: number;
  panelTab: PanelTab;
  view: UiView;
  terminalOpen: boolean;
  closedProjects: Record<string, boolean>;
  librarySelected: string;
};

export type UiState = {
  route: Route;
  query: string;
  selectedThreadId: ThreadId | null;
  paletteOpen: boolean;
  shortcutsOpen: boolean;
  /** The new-thread draft is on screen in place of the main view. */
  newThreadOpen: boolean;
  /** The "New thread in…" project chooser is open. */
  newThreadChooserOpen: boolean;
  /** The Link pull request dialog is open for the focused thread. */
  linkPrOpen: boolean;
  theme: Theme;
  /**
   * The thread whose unpin waits for a confirmation, when this device asks
   * first; a list for a multi-select's Unpin (ADR-146).
   */
  unpinConfirm: ThreadId | readonly ThreadId[] | null;
  filter: ThreadFilterState;
  filterOpen: boolean;
  moreOpen: boolean;
  limitsOpen: boolean;
  /** Settings → Shortcuts is capturing a chord; global shortcuts stand down. */
  recordingShortcut: boolean;
  /** Where the new-thread draft starts: a project folder, or a chat. */
  newThreadPreset: NewThreadTarget | null;
  /** The Add project dialog is open. */
  addProjectOpen: boolean;
  /** The queued message currently open in the composer for editing. */
  queuedEdit: { threadId: ThreadId; messageId: string } | null;
  focusComposerNonce: number;
  focusFilesNonce: number;
  pendingIdePath: string | null;
  /** The line `pendingIdePath` opens at, from a file reference (ADR-128). */
  pendingIdeLine: number | null;
  /** The file the IDE editor currently shows, for the panel tree's selection. */
  ideActivePath: string | null;
  /** The file whose text or diff is on screen in the IDE; null while it loads or cannot be shown. */
  ideShown?: IdeShown | null;
  /** The HTML file the Preview tab shows, scoped to its thread. */
  /**
   * The open preview: a workspace file, or a dev server's page when `server`
   * is set (then `path` is its label, `localhost:<port>`, ADR-158).
   */
  preview: { threadId: ThreadId; path: string; server?: ServerPreview } | null;
  /** The preview is open full-width in the main area instead of the panel. */
  previewExpanded: boolean;
  /**
   * The right panel fills the window in place of the conversation (T3's
   * Cmd+Alt+E, ADR-110). Not saved: a new window starts beside the thread.
   */
  panelMaximized: boolean;
  /**
   * Prompts a rewind returned and words added to a thread, waiting for that
   * thread's composer to adopt them, oldest first.
   *
   * The draft that was already in the box stays above them; the token lets the
   * composer consume each one exactly once.
   */
  composerRestores: ComposerRestore[];
  pendingRouteFocus: boolean;
  layout: LayoutState;
};

/** Words and files handed to one thread's composer. */
export type ComposerRestore = {
  threadId: ThreadId;
  /** Whose thread it is (`pageOwner.ts`): another computer can have one of that id. */
  owner?: string;
  token: number;
  prompt: string;
  attachments: Attachment[];
};

const LAYOUT_KEY = "rein.layout";
const DEFAULT_LAYOUT: LayoutState = {
  sidebarOpen: true,
  sidebarWidth: 288,
  panelOpen: false,
  panelWidth: 400,
  panelTab: "changes",
  view: "thread",
  terminalOpen: false,
  closedProjects: { "orion\u0000/home/you/code/infra": true },
  librarySelected: "",
};

function readLayout(): LayoutState {
  try {
    const raw = window.localStorage.getItem(LAYOUT_KEY);
    if (!raw) return { ...DEFAULT_LAYOUT, closedProjects: { ...DEFAULT_LAYOUT.closedProjects } };
    const parsed = JSON.parse(raw) as Partial<LayoutState>;
    const stored = parsed.panelTab;
    // A preview is scoped to a file and a live thread; after a reload there is
    // nothing to show, so return to the file tree instead.
    const panelTab: PanelTab =
      stored === "files" || stored === "subagents" || stored === "browser" || stored === "device"
        ? stored
        : stored === "preview"
          ? "files"
          : "changes";
    return {
      ...DEFAULT_LAYOUT,
      ...parsed,
      panelTab,
      sidebarWidth: clampNumber(parsed.sidebarWidth, 240, 420, DEFAULT_LAYOUT.sidebarWidth),
      panelWidth: clampNumber(parsed.panelWidth, 320, 640, DEFAULT_LAYOUT.panelWidth),
      closedProjects: { ...DEFAULT_LAYOUT.closedProjects, ...(parsed.closedProjects ?? {}) },
    };
  } catch {
    return { ...DEFAULT_LAYOUT, closedProjects: { ...DEFAULT_LAYOUT.closedProjects } };
  }
}

function clampNumber(value: unknown, min: number, max: number, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.max(min, Math.min(max, value))
    : fallback;
}

/** How long a pane's width has to rest before it is saved. */
const LAYOUT_WRITE_DELAY_MS = 250;

/** What this window changed in its layout and has not saved yet. */
let unsavedLayout: Partial<LayoutState> = {};
let layoutTimer: ReturnType<typeof setTimeout> | null = null;

/**
 * Remembers what `layout` changes in the one on screen. Call it before the
 * state takes `layout`.
 *
 * Another window has its own copy, read when it opened: only the changed
 * fields (and folders) go into what is stored now, so its folders and widths
 * stay (ADR-261). A pane being dragged changes its width with every pointer
 * move and is saved once it rests.
 */
function writeLayout(layout: LayoutState): void {
  const { closedProjects: shownFolders, ...shown } = getState().ui.layout;
  const { closedProjects: folders, ...fields } = layout;
  // The view (Thread/IDE) is a per-visit choice; the rest of the shell is
  // remembered the way the prototype remembers panel and width.
  const changed = (Object.keys(fields) as (keyof typeof fields)[]).filter(
    (key) => key !== "view" && fields[key] !== shown[key],
  );
  const toggled = Object.keys({ ...shownFolders, ...folders }).filter(
    (key) => folders[key] !== shownFolders[key],
  );
  if (changed.length === 0 && toggled.length === 0) return;
  unsavedLayout = {
    ...unsavedLayout,
    ...Object.fromEntries(changed.map((key) => [key, fields[key]])),
    closedProjects: {
      ...unsavedLayout.closedProjects,
      ...Object.fromEntries(toggled.map((key) => [key, folders[key] === true])),
    },
  };
  const resizing =
    toggled.length === 0 && changed.every((key) => key === "sidebarWidth" || key === "panelWidth");
  if (!resizing) {
    saveLayout();
    return;
  }
  if (layoutTimer !== null) clearTimeout(layoutTimer);
  layoutTimer = setTimeout(saveLayout, LAYOUT_WRITE_DELAY_MS);
}

/** Puts this window's unsaved changes into the layout stored now. */
function saveLayout(): void {
  if (layoutTimer !== null) clearTimeout(layoutTimer);
  layoutTimer = null;
  const { closedProjects: toggled = {}, ...fields } = unsavedLayout;
  if (Object.keys(fields).length === 0 && Object.keys(toggled).length === 0) return;
  unsavedLayout = {};
  const stored = readLayout();
  const closedProjects = { ...stored.closedProjects };
  for (const [key, closed] of Object.entries(toggled)) {
    if (closed) closedProjects[key] = true;
    else delete closedProjects[key];
  }
  try {
    window.localStorage.setItem(
      LAYOUT_KEY,
      JSON.stringify({ ...stored, ...fields, closedProjects, view: "thread" }),
    );
  } catch {
    // Layout memory is a convenience; the session still works without it.
  }
}

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  // A window closed right after a drag keeps its width.
  window.addEventListener("pagehide", saveLayout);
}

export type PendingCreate = {
  tempId: ThreadId;
  prompt: string;
  at: number;
  /**
   * The client start id sent with `create_thread` (ADR-062). The daemon's
   * summary carries it back, so the row is matched by id, never guessed.
   */
  startId?: string;
};

/**
 * The queue rows this client has for one thread.
 *
 * The thread summary only counts the queue, because a full queue can be larger
 * than a paired transport's frame. The rows are fetched separately and paged;
 * `revision` says which version of the queue they are, so a late reply cannot
 * put back a message that already started.
 */
export type ThreadQueue = {
  queued: QueuedMessage[];
  total: number;
  revision: number;
};

export type AppState = {
  connection: ConnectionSnapshot;
  /**
   * The phone has nothing to connect to: no rein-connect machine, direct
   * pairing or daemon token (ADR-083). Home shows "No computer connected"
   * instead of a connection state, and no socket is opened.
   */
  noComputer: boolean;
  /**
   * The computer in use (ADR-134) when it is not the one in front: chosen in
   * the hosts menu while a thread or draft of the front computer was open.
   * New chats and Add project use it at once; what is open stays open on its
   * own computer (its view reads the front's data), and the chosen computer
   * comes to the front once that is left. Null: the one in front is in use.
   */
  chosenMachine?: MachineKey | null;
  /**
   * The hosts to offer: the daemon's list with Connect's switches applied
   * (ADR-057), so a host switched off anywhere drops out of every picker at
   * once. Written only through `withConnectSwitches`.
   */
  hosts: Record<HostId, HostSummary>;
  /** The host list exactly as the daemon last sent it. */
  daemonHosts: HostSummary[];
  /** Connect's host switches per machine id, from the remote store. */
  hostSwitches: Record<string, HostSwitches>;
  threads: Record<ThreadId, ThreadSummary>;
  /**
   * Journal sequence of the newest summary this client has applied per thread.
   *
   * A reply that carries a summary without one (a create response) must not
   * overwrite a summary projected from a newer event.
   */
  threadSeqs: Record<ThreadId, number>;
  /** Queue rows per thread, fetched separately from the summary. */
  queues: Record<ThreadId, ThreadQueue>;
  logs: Record<ThreadId, ThreadLog>;
  threadErrors: Record<ThreadId, ProtoError>;
  loadingThreads: boolean;
  threadsError: ProtoError | null;
  lastSyncAt: number | null;
  serverVersion: string | null;
  /** The administrator's policy on the connected computer; `null` without one. */
  managedPolicy?: ManagedPolicySummary | null;
  /**
   * How another rein can update the connected machine (ADR-095); `null`
   * before the handshake and for an older daemon.
   */
  selfUpdate: SelfUpdate | null;
  /**
   * When `selfUpdate` was last said, by the hello or a pushed
   * `host_update_available` (ADR-138): a probe newer than this wins.
   */
  selfUpdateAt: number | null;
  /** Daemon host id of the machine this client is talking to. */
  localHostId: HostId | null;
  /**
   * The daemon machine's IANA time zone, or `null` when an older daemon did
   * not report one. Schedule editors default to it.
   */
  daemonTimezone: string | null;
  /**
   * The thread-lifecycle model the daemon speaks (`hello.thread_lifecycle`).
   * `2` and above accept the ADR-056 requests (settle, pin, visit); below
   * that only `set_thread_tab` and `snooze` place a thread.
   */
  threadLifecycle: number;
  /**
   * Whether the connected daemon continues turns a restart cut short
   * (`hello.continue_after_restart`, ADR-117): `null` for an older daemon,
   * which cannot, else its machine setting.
   */
  continueAfterRestart: boolean | null;
  /**
   * The connected daemon's Thread groups switch (`hello.thread_groups`,
   * ADR-145): `null` for an older daemon, whose threads have no groups.
   */
  threadGroups: boolean | null;
  /** Whether it takes an ungroup for named threads only (`hello.ungroup_members`). */
  ungroupMembers: boolean;
  threadMoves: boolean | null;
  /**
   * How many saved threads the daemon could not read and set apart (ADR-302):
   * `null` when it does not say so to this device (an older daemon, a guest, a
   * device without full access).
   */
  damagedThreads: number | null;
  /** The daemon's run (`hello.daemon_boot_id`): another one read every saved thread again. */
  daemonBootId: string | null;
  /**
   * The connect machine the connected daemon owns, from its `hello`.
   *
   * A direct socket reaches exactly this daemon, so this is the machine the
   * notifier must keep online. It is never this UI's own device row.
   */
  daemonMachineId: string | null;
  pendingCreates: PendingCreate[];
  /** What is in flight on a thread, as a kind (`shell:threadActions.*`). */
  pendingActions: Record<ThreadId, ThreadActionKind | undefined>;
  /**
   * What thread actions already show while the daemon applies them (ADR-296),
   * laid over `threads`, which stay what the daemon said. Whatever draws a
   * thread's place, name or unread mark reads through `shownThreads`,
   * `mergedRows` or `summaryOf`, never `threads`.
   */
  pendingPatches: PendingPatches;
  /**
   * The thread list on screen came from this device's saved threads, not yet
   * from the daemon (ADR-094). Set at boot when a saved list is shown, cleared
   * by the first list the daemon sends. Status copy reads it to say "showing
   * saved threads"; `lastSyncAt` holds when they were saved.
   */
  savedData: SavedDataState | null;
  /**
   * The computer whose threads fill the fields above (ADR-115): `local` for
   * this device's own way in, `machine:<id>` for one on the account, `null`
   * when there is none (a phone with no computer).
   */
  focus: MachineKey | null;
  /**
   * Every other connected computer's copy of the fields above, kept current
   * by its own connection. Bringing one to the front swaps it in.
   */
  elsewhere: Record<MachineKey, MachineSlice>;
  /** What is shown about each connected computer, the one in front included. */
  machines: Record<MachineKey, MachineInfo>;
  ui: UiState;
};

/**
 * The fields that belong to one connection (ADR-115). The computer in front
 * keeps them at the top of the state; every other one keeps its own copy in
 * `elsewhere`.
 */
export const SLICE_KEYS = [
  "connection",
  "hosts",
  "daemonHosts",
  "threads",
  "threadSeqs",
  "queues",
  "logs",
  "threadErrors",
  "loadingThreads",
  "threadsError",
  "lastSyncAt",
  "serverVersion",
  "managedPolicy",
  "selfUpdate",
  "selfUpdateAt",
  "localHostId",
  "daemonTimezone",
  "threadLifecycle",
  "continueAfterRestart",
  "threadGroups",
  "ungroupMembers",
  "threadMoves",
  "damagedThreads",
  "daemonBootId",
  "daemonMachineId",
  "pendingCreates",
  "pendingActions",
  "pendingPatches",
  "savedData",
] as const satisfies ReadonlyArray<keyof AppState>;

export type MachineSlice = Pick<AppState, (typeof SLICE_KEYS)[number]>;

/** The connection fields of `state`, as one computer's copy. */
export function sliceOf(state: AppState): MachineSlice {
  const slice = {} as Record<string, unknown>;
  for (const key of SLICE_KEYS) slice[key] = state[key];
  return slice as MachineSlice;
}

/** A computer that has sent nothing yet. */
export function emptySlice(): MachineSlice {
  return sliceOf({ ...createInitialState(), loadingThreads: true });
}

/** Where the saved list on screen came from. */
export type SavedDataState = {
  /** When the list was saved from a live connection. */
  savedAt: number;
  /** The saved host it belongs to (the daemon's journal or machine id). */
  hostKey: string;
};

const initialTheme = (): Theme => {
  const config = readBootConfig();
  if (config.theme) return config.theme;
  try {
    const stored = window.localStorage.getItem("rein.theme");
    if (stored === "light" || stored === "dark" || stored === "system") return stored;
  } catch {
    // localStorage may be unavailable in a locked-down webview.
  }
  return "system";
};

function createInitialState(): AppState {
  const route = readRoute();
  return {
    connection: {
      status: "connecting",
      attempt: 0,
      transport: "direct",
      lastConnectedAt: null,
      lastEventAt: null,
      latencyMs: null,
      error: null,
    },
    noComputer: false,
    hosts: {},
    daemonHosts: [],
    hostSwitches: {},
    threads: {},
    threadSeqs: {},
    queues: {},
    logs: {},
    threadErrors: {},
    loadingThreads: true,
    threadsError: null,
    lastSyncAt: null,
    serverVersion: null,
    managedPolicy: null,
    selfUpdate: null,
    selfUpdateAt: null,
    localHostId: null,
    daemonTimezone: null,
    threadLifecycle: 1,
    continueAfterRestart: null,
    threadGroups: null,
    ungroupMembers: false,
    threadMoves: null,
    damagedThreads: null,
    daemonBootId: null,
    daemonMachineId: null,
    pendingCreates: [],
    pendingActions: {},
    pendingPatches: {},
    savedData: null,
    focus: null,
    elsewhere: {},
    machines: {},
    ui: {
      route,
      query: "",
      selectedThreadId: route.kind === "thread" ? route.threadId : null,
      paletteOpen: false,
      shortcutsOpen: false,
      newThreadOpen: false,
      newThreadChooserOpen: false,
      linkPrOpen: false,
      theme: initialTheme(),
      unpinConfirm: null,
      filter: { host: null, harness: null, needsAttention: false, unread: false },
      filterOpen: false,
      moreOpen: false,
      limitsOpen: false,
      recordingShortcut: false,
      newThreadPreset: null,
      addProjectOpen: false,
      queuedEdit: null,
      focusComposerNonce: 0,
      focusFilesNonce: 0,
      pendingIdePath: null,
      pendingIdeLine: null,
      ideActivePath: null,
      preview: null,
      previewExpanded: false,
      panelMaximized: false,
      composerRestores: [],
      pendingRouteFocus: true,
      layout: {
        ...readLayout(),
        view: route.kind === "ide" ? "ide" : "thread",
        // The /ide deep link is an editor first: open its file tree.
        ...(route.kind === "ide" ? { panelOpen: true, panelTab: "files" as PanelTab } : {}),
      },
    },
  };
}

type Store = {
  getState: () => AppState;
  setState: (next: AppState) => void;
  subscribe: (listener: () => void) => () => void;
};

function createStore(initial: AppState): Store {
  let state = initial;
  const listeners = new Set<() => void>();
  return {
    getState: () => state,
    setState: (next) => {
      state = next;
      for (const listener of listeners) listener();
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

export const store = createStore(createInitialState());
watchTurnModes(store);

export function useApp<T>(selector: (state: AppState) => T): T {
  return useSyncExternalStore(
    store.subscribe,
    () => selector(store.getState()),
    () => selector(store.getState()),
  );
}

export function getState(): AppState {
  return store.getState();
}

function setState(next: AppState): void {
  store.setState(next);
}

// ---------------------------------------------------------------------------
// Theme
// ---------------------------------------------------------------------------

export function resolvedTheme(theme: Theme): "light" | "dark" {
  if (theme !== "system") return theme;
  if (typeof window === "undefined") return "light";
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

/**
 * `--bg` from tokens.css as hex, for the browser's `theme-color` (the phone
 * status bar and the browser chrome). public/theme-boot.js and
 * apps/web/scripts/hosted.ts carry the same two values.
 */
export const THEME_COLOR = { light: "#fdfdfe", dark: "#131416" } as const;

/**
 * Puts the resolved theme on the document. public/theme-boot.js does the same
 * before the first paint, so the two must set the same things.
 */
export function applyTheme(theme: Theme): void {
  if (typeof document === "undefined") return;
  const resolved = resolvedTheme(theme);
  document.documentElement.classList.toggle("dark", resolved === "dark");
  document.documentElement.classList.toggle("light", resolved === "light");
  document.documentElement.dataset.theme = resolved;
  // Every theme-color meta follows the app's theme, including the hosted
  // build's light/dark pair, so a theme that differs from the system's
  // still colours the status bar to match the page. A theme other than
  // Quiet brings its own page colour (ADR-150).
  for (const meta of document.querySelectorAll<HTMLMetaElement>('meta[name="theme-color"]')) {
    meta.content = themeColorFor(resolved);
  }
}

export function setTheme(theme: Theme): void {
  try {
    window.localStorage.setItem("rein.theme", theme);
  } catch {
    // Non-fatal: the theme still applies for this session.
  }
  applyTheme(theme);
  setState({ ...getState(), ui: { ...getState().ui, theme } });
}

export function toggleTheme(): void {
  setTheme(resolvedTheme(getState().ui.theme) === "dark" ? "light" : "dark");
}

// ---------------------------------------------------------------------------
// Toasts
// ---------------------------------------------------------------------------

export { dismissToast, promiseToast, pushToast, type ToastVariant } from "@/lib/toast";

// ---------------------------------------------------------------------------
// UI actions
// ---------------------------------------------------------------------------

export function navigate(
  route: Route,
  options: { keepNewThread?: boolean; replace?: boolean; root?: boolean } = {},
): void {
  // The IDE route names no thread. A conversation window has only its
  // thread's own IDE view, which keeps the thread in the address.
  if (route.kind === "ide" && isConversationWindow()) {
    setUi({ paletteOpen: false });
    if (getState().ui.route.kind === "thread") setView("ide");
    return;
  }
  // `replace` rewrites the current history entry, so Back does not return to
  // a screen that has finished its job (Add a computer once a computer is set).
  // `root` also forgets what is behind: the errand that led here is done.
  const state = getState();
  if (options.replace || options.root) replaceRoute(route, state.focus);
  else pushRoute(route, state.focus);
  if (options.root) forgetBehind();
  // Thread links keep whichever view is open; every other destination is a
  // page, so it only makes sense on the Thread side of the shell. A thread
  // that takes the IDE page's place (its way back) shows its conversation.
  const leavesIde = options.replace === true && state.ui.route.kind === "ide";
  const view: UiView =
    route.kind === "ide"
      ? "ide"
      : route.kind === "thread" && !leavesIde
        ? state.ui.layout.view
        : "thread";
  const layout: LayoutState = { ...state.ui.layout, view };
  if (layout.view !== state.ui.layout.view) writeLayout(layout);
  const threadId = route.kind === "thread" ? route.threadId : (state.ui.selectedThreadId ?? null);
  const keepPreview =
    (route.kind === "thread" || route.kind === "ide") &&
    state.ui.preview !== null &&
    state.ui.preview.threadId === threadId;
  setState({
    ...state,
    ui: {
      ...state.ui,
      route,
      selectedThreadId: route.kind === "thread" ? route.threadId : state.ui.selectedThreadId,
      preview: keepPreview ? state.ui.preview : null,
      previewExpanded: keepPreview ? state.ui.previewExpanded : false,
      pendingRouteFocus: true,
      paletteOpen: false,
      // Going anywhere else leaves the new-thread draft (its text stays saved);
      // only the start itself moves the route underneath it.
      newThreadOpen: options.keepNewThread ? state.ui.newThreadOpen : false,
      layout,
    },
  });
  if (route.kind === "thread") {
    rememberVisit(route.threadId, state.focus);
    markOpened(route.threadId);
    void ensureThread(route.threadId);
    trimOpened();
  }
}

export function openThread(threadId: ThreadId): void {
  // A row of another computer brings that computer to the front first
  // (ADR-115): its list and connection are already here, so the thread opens
  // with nothing dropped and nothing read again but its own log.
  const { machine, threadId: own } = splitThreadId(threadId);
  // The swap and the navigation are one move: the hosts menu's waiting
  // choice never takes the front in between, under the thread (ADR-134).
  const opened = asOneFrontMove(() => {
    // Back finds the screen being left on the computer it belongs to.
    stampEntry(getState().focus);
    if (machine !== null && !focusMachine(machine)) return false;
    navigate({ kind: "thread", threadId: own });
    return true;
  });
  if (opened) visitThread(own);
}

/** A thread a tapped phone alert names: its id and, from a newer Connect, its computer. */
export type ThreadLinkTarget = { threadId: ThreadId; machineId: string | null };

/**
 * How long a tapped alert waits for its computer to be connected, on a cold
 * start that has not kept the account's computers yet (ADR-221).
 */
export const LINKED_COMPUTER_WAIT_MS = 20_000;

/** The tapped alert waiting for its computer, if any. */
let waitingLink: { timer: ReturnType<typeof setTimeout>; unsubscribe: () => void } | null = null;

function tellLinkIsElsewhere(): void {
  pushToast({
    variant: "info",
    title: i18n.t("shell:threadLink.otherComputer"),
    description: i18n.t("shell:threadLink.otherComputerDescription"),
  });
}

function stopWaitingForLink(): void {
  if (!waitingLink) return;
  clearTimeout(waitingLink.timer);
  waitingLink.unsubscribe();
  waitingLink = null;
}

/**
 * The connected computer a rein-connect machine id names: its account
 * connection, or this device's own way in when that daemon is the machine
 * (a direct pairing to the same computer). Null when none is kept yet.
 */
export function connectedKeyOfMachine(
  machineId: string,
  state: AppState = getState(),
): MachineKey | null {
  const keys = connectedMachines(state);
  const account = machineKeyFor(machineId);
  if (keys.includes(account)) return account;
  for (const key of keys) {
    const slice = key === state.focus ? state : state.elsewhere[key];
    if (slice?.daemonMachineId === machineId) return key;
  }
  return null;
}

function openedThreadOf(route: Route): string | null {
  return route.kind === "thread" ? route.threadId : null;
}

/** Opens the linked thread on its own computer, if that computer is kept. */
function openOnItsComputer(target: ThreadLinkTarget & { machineId: string }): boolean {
  const state = getState();
  const key = connectedKeyOfMachine(target.machineId, state);
  if (key === null) return false;
  const id = key === state.focus ? target.threadId : scopedThreadId(key, target.threadId);
  askRowReveal(id);
  openThread(id);
  return true;
}

/**
 * Opens the thread a tapped phone alert names (ADR-221).
 *
 * Thread ids are per daemon, so an alert from a newer Connect also names the
 * computer: the thread opens there, bringing that computer to the front, and
 * the computer in front is never asked for a thread it does not have. On a
 * cold start the account's computers may not be kept yet, so the tap waits
 * for its computer, up to {@link LINKED_COMPUTER_WAIT_MS}, and gives up if
 * the person opens something else meanwhile. A computer this device never
 * connects to says so quietly instead of opening an empty thread: at once
 * when the account's machine list is already read, else after the wait. An older
 * alert with no computer opens on the computer in front, as before.
 */
export function openLinkedThread(target: ThreadLinkTarget): void {
  stopWaitingForLink();
  const { machineId } = target;
  if (machineId === null) {
    askRowReveal(target.threadId);
    openThread(target.threadId);
    return;
  }
  const linked = { threadId: target.threadId, machineId };
  if (openOnItsComputer(linked)) return;
  // A warm tap: the account's list is read and this device does not keep
  // that computer (removed here, never compared, or not on the account), so
  // waiting cannot help. Only a cold start waits for its computer.
  if (knownNotKept(machineId)) {
    tellLinkIsElsewhere();
    return;
  }
  const tappedOn = openedThreadOf(getState().ui.route);
  const unsubscribe = store.subscribe(() => {
    if (!waitingLink) return;
    // The person opened a thread themselves: the tap no longer applies.
    const now = openedThreadOf(getState().ui.route);
    if (now !== null && now !== tappedOn) {
      stopWaitingForLink();
      return;
    }
    if (connectedKeyOfMachine(machineId) === null) return;
    stopWaitingForLink();
    openOnItsComputer(linked);
  });
  const timer = setTimeout(() => {
    stopWaitingForLink();
    tellLinkIsElsewhere();
  }, LINKED_COMPUTER_WAIT_MS);
  waitingLink = { timer, unsubscribe };
}

/**
 * Tells the daemon the person opened a thread, which clears `unread` there
 * for every device. An older daemon has no visits; a refusal (a view-only
 * device) changes nothing the person needs to hear about.
 */
export function visitThread(threadId: ThreadId): void {
  if (!threadLifecycleSupported()) return;
  const { machine, threadId: own } = splitThreadId(threadId);
  if (machine !== null && machine !== getState().focus) {
    const other = clientFor(machine);
    if (other) void sendVisit(other, threadId, own);
    return;
  }
  threadId = own;
  // Opening a thread visits it, and so does the open thread while it still
  // reads unread (the daemon's answer has not cleared it yet): one visit in
  // flight per thread is enough.
  if (visitsInFlight.has(threadId)) return;
  visitsInFlight.add(threadId);
  void sendVisit(getClient(), threadId, own).finally(() => visitsInFlight.delete(threadId));
}

/** The unread mark goes at the press, unless another turn ends meanwhile. */
function sendVisit(app: ReinClient, threadId: ThreadId, own: ThreadId): Promise<Answer> {
  return showEarly(
    {
      changes: [{ threadId, change: (thread) => ({ ...thread, unread: false }) }],
      watch: ["last_turn_completed_at"],
    },
    () =>
      app
        .request({ type: "visit_thread", thread_id: own })
        .then((): Answer => "accepted", answerOf),
  );
}

/** Threads with a `visit_thread` on its way. */
const visitsInFlight = new Set<ThreadId>();

/**
 * On a slow link a speculative transcript competes with the conversation
 * being read. Prefer the actual round trip to the machine. Browser estimates
 * describe the internet connection, so keep them off local daemon reads.
 */
export function limitThreadReads(connection: ConnectionSnapshot): boolean {
  if ((connection.latencyMs ?? 0) >= SLOW_RTT_MS) return true;
  if (connection.transport !== "relay" && connection.transport !== "tailscale") return false;
  if (connection.transport === "relay" ? relayLink.weak : reportedSlow()) return true;
  if (typeof navigator === "undefined") return false;
  const network = (navigator as Navigator & { connection?: { saveData?: boolean } }).connection;
  return network?.saveData === true;
}

/**
 * Starts reading a thread the person is about to open (a press, a hover or
 * keyboard focus on its row), so it is often on screen by the time the open
 * lands. The same rules as opening it: a thread already loaded, loading or
 * failing is left alone, and a saved copy is looked up once (ADR-101).
 */
export function prefetchThread(threadId: ThreadId): void {
  // Another computer's thread is read when it is opened, on its own connection.
  const { machine, threadId: own } = splitThreadId(threadId);
  if (machine !== null && machine !== getState().focus) return;
  threadId = own;
  const state = getState();
  if (!state.threads[threadId]) return;
  const route = state.ui.route;
  const onScreen = route.kind === "thread" && route.threadId === threadId;
  if (!onScreen && limitThreadReads(state.connection)) return;
  // Only a thread with nothing in memory yet becomes "read ahead"; one opened
  // before keeps its place.
  if (!state.logs[threadId] && !onScreen && !warmOnly.includes(threadId)) {
    warmOnly.push(threadId);
  }
  ensureThread(threadId);
  trimWarm();
}

/** Most threads kept in memory that were read ahead but never opened. */
export const WARM_PREFETCH_MAX = 6;

/**
 * Threads read ahead by {@link prefetchThread} and not opened since, oldest
 * first. They are capped at {@link WARM_PREFETCH_MAX} and never written to
 * the device's saved copy.
 */
const warmOnly: ThreadId[] = [];

/** The person opened `threadId`: it is no longer only read ahead. */
function markOpened(threadId: ThreadId): void {
  forgetWarm(threadId);
  const opened = openedOrder.indexOf(threadId);
  if (opened >= 0) openedOrder.splice(opened, 1);
  openedOrder.push(threadId);
}

/** The threads this page started, by the temporary id each was first shown under. */
const startedAs = new Map<ThreadId, ThreadId>();

/**
 * A thread started here took its real id: it keeps the place its temporary
 * id had in the opened order, so the newest thread is not the first dropped.
 * The order is that of the start's computer (`key`): the front's own, or the
 * one kept with a computer in the back (ADR-115), which takes it with it
 * when it comes to the front again.
 */
function renameOpened(tempId: ThreadId, threadId: ThreadId, key: MachineKey | null = null): void {
  renameVisit(tempId, threadId, key ?? getState().focus);
  startedAs.set(tempId, threadId);
  const entry = key === null ? undefined : background.get(key);
  const opened = entry ? entry.opened : openedOrder;
  const warm = entry ? entry.warm : warmOnly;
  const read = warm.indexOf(tempId);
  if (read >= 0) warm.splice(read, 1);
  const index = opened.indexOf(tempId);
  if (index < 0) return;
  const existing = opened.indexOf(threadId);
  if (existing >= 0) opened.splice(existing, 1);
  opened[opened.indexOf(tempId)] = threadId;
}

/**
 * `threadId` leaves the read-ahead set without being opened: its log was
 * dropped, so it joins neither set.
 */
function forgetWarm(threadId: ThreadId): void {
  const index = warmOnly.indexOf(threadId);
  if (index >= 0) warmOnly.splice(index, 1);
}

/**
 * Most opened threads whose logs stay in memory and follow live events
 * (ADR-114). Past it the least recently opened is dropped; opening it again
 * draws the device's saved copy at once and reads the live log beside it,
 * as any open does (ADR-101).
 */
export const OPEN_LOGS_MAX = 16;

/** Threads the person opened, least recently first. */
const openedOrder: ThreadId[] = [];

/**
 * Whether a thread's log must stay in memory whatever its age: it is on
 * screen or selected, still loading, or holds something the person has to
 * act on or is waiting for. That is a message not yet confirmed, an approval
 * or question not yet answered (or whose answer is still on its way or
 * failed), a guest message to let in, an edit queued or under way, or a
 * thread the daemon says needs them. Dropping one of those would lose state
 * the saved copy and a later read cannot give back (an answer in flight, an
 * error to retry) or hide a card the person must see the moment they return.
 */
function logPinned(state: AppState, threadId: ThreadId, log: ThreadLog): boolean {
  const route = state.ui.route;
  if (route.kind === "thread" && route.threadId === threadId) return true;
  if (threadId === state.ui.selectedThreadId) return true;
  if (log.loading || log.pending.length > 0 || log.guestRequests.length > 0) return true;
  if (Object.values(log.approvals).some((approval) => approval.status !== "resolved")) return true;
  if (state.ui.queuedEdit?.threadId === threadId) return true;
  if (state.pendingActions[threadId] !== undefined) return true;
  const summary = state.threads[threadId];
  return (
    summary !== undefined &&
    (summary.needs_attention ||
      summary.agent_state === "awaiting_approval" ||
      summary.pending_guest_requests > 0)
  );
}

/**
 * Drops the least recently opened logs past {@link OPEN_LOGS_MAX}, never one
 * {@link logPinned} keeps; read-ahead logs have their own cap. The opened
 * order only ever names threads with a log, so it stays as bounded as the
 * logs are.
 */
function trimOpened(): void {
  const state = getState();
  for (let index = openedOrder.length - 1; index >= 0; index -= 1) {
    if (!state.logs[openedOrder[index] as ThreadId]) openedOrder.splice(index, 1);
  }
  const kept = Object.keys(state.logs).filter((threadId) => !warmOnly.includes(threadId));
  if (kept.length <= OPEN_LOGS_MAX) return;
  // A log this app never marked opened (read for another reason) goes first.
  const order = [...kept.filter((threadId) => !openedOrder.includes(threadId)), ...openedOrder];
  const logs = { ...state.logs };
  let count = kept.length;
  for (const threadId of order) {
    if (count <= OPEN_LOGS_MAX) break;
    const log = logs[threadId];
    if (!log || logPinned(state, threadId, log)) continue;
    delete logs[threadId];
    savedLogLookups.delete(threadId);
    frontSaved.logs.delete(threadId);
    const index = openedOrder.indexOf(threadId);
    if (index >= 0) openedOrder.splice(index, 1);
    count -= 1;
  }
  if (count < kept.length) setState({ ...state, logs });
  trimBytes();
}

/** The opened set, least recent first; for tests. */
export function openedThreadsForTests(): readonly ThreadId[] {
  return openedOrder;
}

/**
 * Drops the oldest read-ahead logs past the cap. The thread on screen counts
 * as opened; one {@link logPinned} keeps (a read still under way, an
 * unanswered approval) is left for a later trim. A dropped thread is read
 * again if it is opened.
 */
function trimWarm(limit = WARM_PREFETCH_MAX): void {
  if (warmOnly.length <= limit) return;
  const state = getState();
  const route = state.ui.route;
  const logs = { ...state.logs };
  let dropped = false;
  for (const threadId of [...warmOnly]) {
    if (warmOnly.length <= limit) break;
    if (route.kind === "thread" && route.threadId === threadId) {
      markOpened(threadId);
      continue;
    }
    const log = logs[threadId];
    if (log && logPinned(state, threadId, log)) continue;
    delete logs[threadId];
    savedLogLookups.delete(threadId);
    frontSaved.logs.delete(threadId);
    forgetWarm(threadId);
    dropped = true;
  }
  if (dropped) setState({ ...state, logs });
}

/** Release a speculative read and its watch, unless the user took it over. */
function dropSpeculativeRead(threadId: ThreadId, failed = false): boolean {
  if (!warmOnly.includes(threadId)) return false;
  const state = getState();
  if (!failed && !limitThreadReads(state.connection)) return false;
  const log = state.logs[threadId];
  // This load owns the loading pin. All other reasons to keep it still apply.
  if (log && logPinned(state, threadId, { ...log, loading: false })) return false;
  forgetWarm(threadId);
  savedLogLookups.delete(threadId);
  frontSaved.logs.delete(threadId);
  setState({ ...state, logs: omitKey(state.logs, threadId) });
  return true;
}

/** The read-ahead set, oldest first; for tests. */
export function warmThreadsForTests(): readonly ThreadId[] {
  return warmOnly;
}

/**
 * How much the logs kept in memory may hold together, as estimated by
 * {@link logBytes}. The counts above bound how many logs there are; this
 * bounds how big they get, since a few long agent threads can hold far more
 * than many short ones. The phone's WebView has the least room: when Android
 * kills its renderer for memory, the whole app goes with it.
 */
export const KEPT_LOGS_BYTES = 96 * 1024 * 1024;
export const KEPT_LOGS_BYTES_PHONE = 24 * 1024 * 1024;

let keptLogsBudgetOverride: number | null = null;

function keptLogsBudget(): number {
  if (keptLogsBudgetOverride !== null) return keptLogsBudgetOverride;
  return isPhoneApp() ? KEPT_LOGS_BYTES_PHONE : KEPT_LOGS_BYTES;
}

/** Sets the kept-logs budget for a test; `null` goes back to the platform's. */
export function setKeptLogsBudgetForTests(bytes: number | null): void {
  keptLogsBudgetOverride = bytes;
}

/**
 * Each turn's estimated size, by identity. The projection is copy-on-write
 * (ADR-114), so only a turn an event changed is measured again.
 */
const turnBytes = new WeakMap<StreamTurn, number>();

/**
 * Roughly what a log holds in memory: its turns as JSON, at two bytes a
 * character (a JavaScript string's worst case). An estimate for a budget,
 * not a measurement.
 */
export function logBytes(log: ThreadLog): number {
  let total = 0;
  for (const turn of log.turns) {
    let bytes = turnBytes.get(turn);
    if (bytes === undefined) {
      try {
        bytes = JSON.stringify(turn).length * 2;
      } catch {
        bytes = 0;
      }
      turnBytes.set(turn, bytes);
    }
    total += bytes;
  }
  return total;
}

/**
 * Drops kept logs, read-ahead ones first and then the least recently opened,
 * until together they fit {@link keptLogsBudget}. One {@link logPinned}
 * keeps is never dropped, so the thread on screen stays however big it is.
 */
function trimBytes(): void {
  const state = getState();
  const budget = keptLogsBudget();
  const sizes = new Map<ThreadId, number>();
  let total = 0;
  for (const [threadId, log] of Object.entries(state.logs)) {
    const bytes = logBytes(log);
    sizes.set(threadId, bytes);
    total += bytes;
  }
  if (total <= budget) return;
  const order = [
    ...warmOnly,
    ...Object.keys(state.logs).filter(
      (threadId) => !warmOnly.includes(threadId) && !openedOrder.includes(threadId),
    ),
    ...openedOrder,
  ];
  const logs = { ...state.logs };
  let dropped = false;
  for (const threadId of order) {
    if (total <= budget) break;
    const log = logs[threadId];
    if (!log || logPinned(state, threadId, log)) continue;
    delete logs[threadId];
    savedLogLookups.delete(threadId);
    frontSaved.logs.delete(threadId);
    forgetWarm(threadId);
    const index = openedOrder.indexOf(threadId);
    if (index >= 0) openedOrder.splice(index, 1);
    total -= sizes.get(threadId) ?? 0;
    dropped = true;
  }
  if (dropped) setState({ ...state, logs });
}

/**
 * Whether a computer in the back keeps `threadId`'s log through memory
 * pressure: the parts of {@link logPinned} that hold for a thread not on
 * screen.
 */
function slicePinned(slice: MachineSlice, threadId: ThreadId, log: ThreadLog): boolean {
  if (log.loading || log.pending.length > 0 || log.guestRequests.length > 0) return true;
  if (Object.values(log.approvals).some((approval) => approval.status !== "resolved")) return true;
  if (slice.pendingActions[threadId] !== undefined) return true;
  const summary = slice.threads[threadId];
  return (
    summary !== undefined &&
    (summary.needs_attention ||
      summary.agent_state === "awaiting_approval" ||
      summary.pending_guest_requests > 0)
  );
}

/** Background logs subscribe to the same live detail as the front's logs. */
function trimBackgroundWarm(slice: MachineSlice, warm: ThreadId[]): MachineSlice["logs"] {
  let kept = slice.logs;
  for (let index = warm.length - 1; index >= 0; index--) {
    const id = warm[index] as ThreadId;
    const log = kept[id];
    if (log && slicePinned(slice, id, log)) continue;
    warm.splice(index, 1);
    if (!log) continue;
    if (kept === slice.logs) kept = { ...kept };
    delete kept[id];
  }
  return kept;
}

/**
 * The app went on the system's kill list without the system saying it is
 * short of memory (Android's `TRIM_MEMORY_BACKGROUND`, which Android 14+
 * sends after an ordinary trip away): let go of the logs that were only read
 * ahead, on every computer, and of whatever is past the byte budget. Logs the
 * person opened stay, so coming back and switching threads is still instant
 * (ADR-114).
 */
export function trimKeptLogs(): void {
  const state = getState();
  const logs = { ...state.logs };
  let changed = false;
  for (const threadId of [...warmOnly]) {
    const log = logs[threadId];
    if (log && logPinned(state, threadId, log)) continue;
    savedLogLookups.delete(threadId);
    if (log) {
      delete logs[threadId];
      frontSaved.logs.delete(threadId);
      changed = true;
    }
    forgetWarm(threadId);
  }
  const elsewhere = { ...state.elsewhere };
  for (const [key, slice] of Object.entries(state.elsewhere)) {
    const entry = background.get(key);
    if (!entry || entry.warm.length === 0) continue;
    const kept = trimBackgroundWarm(slice, entry.warm);
    if (kept === slice.logs) continue;
    elsewhere[key] = { ...slice, logs: kept };
    changed = true;
  }
  if (changed) setState({ ...state, logs, elsewhere });
  trimBytes();
}

/**
 * The system says the app is short of memory (Android's `onTrimMemory` while
 * it runs low, or before Android 14 a moderate or complete trim; an iOS
 * memory warning): let go of every kept log that can be read again, on
 * every computer, keeping only the thread on screen and the ones
 * {@link logPinned} keeps. Reopening a dropped thread draws the device's
 * saved copy at once and reads the live log beside it (ADR-101).
 */
export function releaseKeptLogs(): void {
  const state = getState();
  const logs = { ...state.logs };
  let changed = false;
  for (const [threadId, log] of Object.entries(state.logs)) {
    if (logPinned(state, threadId, log)) continue;
    delete logs[threadId];
    savedLogLookups.delete(threadId);
    frontSaved.logs.delete(threadId);
    changed = true;
  }
  for (let index = openedOrder.length - 1; index >= 0; index -= 1) {
    if (!logs[openedOrder[index] as ThreadId]) openedOrder.splice(index, 1);
  }
  for (let index = warmOnly.length - 1; index >= 0; index -= 1) {
    const threadId = warmOnly[index] as ThreadId;
    if (!logs[threadId]) {
      savedLogLookups.delete(threadId);
      warmOnly.splice(index, 1);
    }
  }
  const elsewhere = { ...state.elsewhere };
  for (const [key, slice] of Object.entries(state.elsewhere)) {
    const kept: Record<ThreadId, ThreadLog> = {};
    let sliceChanged = false;
    for (const [threadId, log] of Object.entries(slice.logs)) {
      if (slicePinned(slice, threadId, log)) kept[threadId] = log;
      else sliceChanged = true;
    }
    if (!sliceChanged) continue;
    elsewhere[key] = { ...slice, logs: kept };
    const entry = background.get(key);
    if (entry) {
      entry.opened = entry.opened.filter((threadId) => kept[threadId] !== undefined);
      entry.warm = entry.warm.filter((threadId) => kept[threadId] !== undefined);
    }
    changed = true;
  }
  if (changed) setState({ ...state, logs, elsewhere });
}

export function setQuery(query: string): void {
  const state = getState();
  setState({ ...state, ui: { ...state.ui, query } });
}

export function setSelectedThread(threadId: ThreadId | null): void {
  const state = getState();
  const keepPreview = state.ui.preview !== null && state.ui.preview.threadId === threadId;
  setState({
    ...state,
    ui: {
      ...state.ui,
      selectedThreadId: threadId,
      preview: keepPreview ? state.ui.preview : null,
      previewExpanded: keepPreview ? state.ui.previewExpanded : false,
    },
  });
}

export function setUi(patch: Partial<UiState>): void {
  const state = getState();
  setState({ ...state, ui: { ...state.ui, ...patch } });
}

export function togglePalette(): void {
  const state = getState();
  setState({ ...state, ui: { ...state.ui, paletteOpen: !state.ui.paletteOpen } });
}

export function closePalette(): void {
  setUi({ paletteOpen: false });
}

export function openShortcuts(): void {
  setUi({ shortcutsOpen: true, paletteOpen: false });
}

export function closeShortcuts(): void {
  setUi({ shortcutsOpen: false });
}

/**
 * Where a new thread starts: a folder on a host (a project, or any folder a
 * thread already ran in), or a chat, which has no project and gets its own
 * new folder on the host.
 */
export type NewThreadTarget = (
  | { host: string; workspace: string; chat?: false }
  | { host: string; workspace?: undefined; chat: true }
) & {
  /** The start screen opened it by itself; the person did not choose it. */
  auto?: true;
  /**
   * Every computer this project (or chat) can start on (ADR-134), for the
   * draft's computer choice. Absent: only the computer in front.
   */
  places?: NewThreadPlace[];
  /** The project's key across computers (`SidebarProject.key`), to remember the choice by. */
  project?: string;
  /**
   * The draft that moved here, or that **Work on this PR** (ADR-266) starts
   * with. The view puts it in the slot once (`takeDraftSeed`): what a thread
   * starts with is what the slot says, never this.
   */
  carry?: CarriedDraft;
  /** The person asked for this draft: one that is in the slot goes to its stash. */
  aside?: true;
  /**
   * The computer the draft is for (ADR-134). `openNewThread` always sets it
   * on the draft it opens; a caller may leave it out and let the host say.
   */
  machine?: MachineKey;
  /** **New thread in group** (ADR-145): the group the thread joins when it starts. */
  group?: ThreadGroup;
  /**
   * The group a draft moved here from a computer that lists groups, on one
   * that does not: it starts outside it, and says so.
   */
  groupSkipped?: ThreadGroup;
};

/**
 * One computer a new thread can start on, and its folder there (ADR-134):
 * `host` is that computer's daemon host id; no `workspace` is a chat.
 */
export type NewThreadPlace = { machine: MachineKey; host: string; workspace?: string };

/** Whether two new-thread drafts are for the same host and project (or both chats). */
function sameNewThreadTarget(a: NewThreadTarget | null, b: NewThreadTarget | null): boolean {
  if (!a || !b) return a === b;
  return (
    a.host === b.host && (a.chat === true) === (b.chat === true) && a.workspace === b.workspace
  );
}

/**
 * Starts a new thread, like T3 Code's "New thread". With a target (a
 * project's own "New thread" action) the draft opens straight away; without
 * one the project chooser asks where first.
 *
 * Every draft goes through here, and here alone binds it (ADR-134): a draft
 * is always for one computer's daemon host and that same computer's folder,
 * with that computer in front (the draft reads the front's hosts and
 * harnesses). A target on another computer brings that computer to the
 * front first, at once and reading nothing again; one whose computer is no
 * longer connected is refused (false), never opened on whichever computer
 * happens to be in front.
 *
 * A window that shows one conversation has no place for a draft: it is
 * refused there too, and a notice says where new threads start.
 */
export function openNewThread(preset?: NewThreadTarget): boolean {
  if (isConversationWindow()) {
    setUi({ paletteOpen: false });
    void translateNamespace("navigation", "window.noDraft")
      .then((title) => pushToast({ variant: "info", title }))
      .catch(() => undefined);
    return false;
  }
  if (!preset) {
    // The chooser lists every connected computer's projects (ADR-134): the
    // computer is chosen with the project, so nothing moves to the front
    // before the person picks one.
    chooserOpened();
    setUi({ newThreadChooserOpen: true, paletteOpen: false });
    return true;
  }
  const state = getState();
  // Placing a draft is a choice of computer (ADR-134), made now; the start
  // screen's own draft is not the person's choice.
  const chosen = preset.auto !== true;
  // A copy keeps the person's choice to start outside the draft's group (ADR-145).
  let target: NewThreadTarget = copyDraft(preset);
  const open = {
    newThreadOpen: true,
    newThreadChooserOpen: false,
    paletteOpen: false,
  } as const;
  // A draft opened over the chooser closes it: unless the chooser itself
  // picked it, that is no pick (ADR-154).
  const placed = (): true => {
    if (state.ui.newThreadChooserOpen) chooserClosedByDraft();
    return true;
  };
  if (state.focus !== null) {
    const place = draftPlaceOf(preset, state);
    if (place === null) {
      pushToast({ variant: "error", title: i18n.t("sidebar:hosts.toasts.machineGone") });
      return false;
    }
    target = { ...target, host: place.host, machine: place.machine };
    if (place.machine !== state.focus) {
      // One transition: the computer comes to the front with the draft
      // already bound to it and the hosts menu's choice settled (placing a
      // new thread is a choice of computer too), so nothing in between can
      // move the front again under the draft (ADR-134).
      if (!moveFrontNow(place.machine, { ui: { ...open, newThreadPreset: target } })) return false;
      writeLastNewThreadMachine(place.machine);
      return placed();
    }
    if (chosen) {
      // On the computer in front: the same choice, in one update, so a
      // hosts-menu choice made before it no longer waits to take the front
      // or names where new chats start.
      writeLastNewThreadMachine(place.machine);
      setState({
        ...state,
        chosenMachine: null,
        ui: { ...state.ui, ...open, newThreadPreset: target },
      });
      return placed();
    }
  }
  setUi({ ...open, newThreadPreset: target });
  return placed();
}

/**
 * The computer and own daemon host a draft target is for (ADR-134): the
 * computer it names, else the one a merged-list host (`host@@machine`)
 * names, else the connected computer whose daemon has that host. Null when
 * no connected computer has it, or the named one is no longer connected.
 */
export function draftPlaceOf(
  target: Pick<NewThreadTarget, "host" | "machine">,
  state: AppState = getState(),
): { machine: MachineKey; host: string } | null {
  const front = state.focus;
  const connected = front === null ? [] : connectedMachines(state);
  const { machine: scoped, threadId: host } = splitThreadId(target.host);
  const named = target.machine ?? scoped;
  if (named !== undefined && named !== null) {
    return connected.includes(named) ? { machine: named, host } : null;
  }
  const owns = (key: MachineKey) => {
    const slice = sliceFor(key, state);
    return (
      slice !== undefined &&
      (slice.localHostId === host ||
        host in slice.hosts ||
        slice.daemonHosts.some((entry) => entry.host_id === host))
    );
  };
  const owner = connected.find(owns);
  if (owner !== undefined) return { machine: owner, host };
  // One computer only (or its hello is not in yet): its own target.
  if (front !== null && connected.length <= 1) return { machine: front, host };
  return null;
}

/**
 * Opens a new-thread draft on `place`'s computer (ADR-134), through
 * `openNewThread`, and remembers that computer as the one new threads start
 * on. False when it is no longer connected.
 */
export function openNewThreadOn(
  place: NewThreadPlace,
  extra: Pick<NewThreadTarget, "places" | "project" | "carry" | "group" | "groupSkipped"> = {},
): boolean {
  const rest = {
    machine: place.machine,
    ...(extra.group ? { group: extra.group } : {}),
    ...(extra.groupSkipped ? { groupSkipped: extra.groupSkipped } : {}),
    ...(extra.places && extra.places.length > 0 ? { places: extra.places } : {}),
    ...(extra.project ? { project: extra.project } : {}),
    ...(extra.carry ? { carry: extra.carry } : {}),
  };
  const opened = openNewThread(
    place.workspace === undefined
      ? { host: place.host, chat: true, ...rest }
      : { host: place.host, workspace: place.workspace, ...rest },
  );
  if (opened && getState().focus !== null) writeLastNewThreadMachine(place.machine);
  return opened;
}

/**
 * Every connected computer a chat can start on now, by its daemon's host,
 * the one in front first.
 */
export function chatPlaces(state: AppState = getState()): NewThreadPlace[] {
  // Before any computer is in front, the store's own fields are the only one.
  if (state.focus === null) {
    return state.localHostId ? [{ machine: LOCAL_MACHINE, host: state.localHostId }] : [];
  }
  return connectedMachines(state).flatMap((machine) => {
    const host = sliceFor(machine, state)?.localHostId;
    return host ? [{ machine, host }] : [];
  });
}

/**
 * Starts a new chat on the computer new threads start on (the last one used
 * while it is online, ADR-115), with every other connected computer offered
 * in the draft.
 */
export function openNewChat(
  /** What the draft takes along to the computer it opens on (its group, ADR-145). */
  carried?: (machine: MachineKey) => Pick<NewThreadTarget, "group" | "groupSkipped">,
): boolean {
  const state = getState();
  const places = chatPlaces(state);
  const preferred = defaultNewThreadMachine(
    places.map((place) => place.machine),
    state.focus,
    (key) => sliceFor(key, state)?.connection.status === "online",
  );
  const place = places.find((candidate) => candidate.machine === preferred) ?? places[0];
  if (!place) return false;
  return openNewThreadOn(place, { places, ...carried?.(place.machine) });
}

/**
 * Closes the project chooser. A close that follows a pick reports nothing
 * new: the pick already said what happened (`reportChooser`).
 */
export function closeNewThreadChooser(): void {
  reportChooser({ kind: "dismissed" });
  setUi({ newThreadChooserOpen: false });
}

/** Opens the "Link pull request" dialog for the focused thread. */
export function openLinkPullRequest(): void {
  setUi({ linkPrOpen: true, paletteOpen: false });
}

export function closeLinkPullRequest(): void {
  setUi({ linkPrOpen: false });
}

/**
 * Opens Add project on the computer in use (ADR-134): one chosen in the
 * hosts menu behind an open thread or draft comes to the front for the
 * dialog (it lists that computer's folders and runs its clones), and what
 * it closed underneath opens again when the dialog closes.
 */
export function openAddProject(): void {
  const state = getState();
  const inUse = machineInUse(state);
  if (inUse !== null && inUse !== state.focus) moveFrontNow(inUse, { park: true });
  // Each opening is its own: an add begun for a new thread belongs to this
  // one, and a capture waiting through it hears which opening it is
  // (ADR-154), so a later, separate add never continues either.
  addProjectOpenings += 1;
  addProjectOpening = addProjectOpenings;
  bindPendingAdd(addProjectOpening);
  reportAddOpened(addProjectOpening);
  setUi({ addProjectOpen: true, paletteOpen: false });
}

/** How many times Add project opened, and which opening is showing. */
let addProjectOpenings = 0;
let addProjectOpening = 0;

/**
 * Closes Add project. An add made to start a thread ("Add project…" in the
 * chooser) continues into its draft on the computer it was added on, through
 * the move the chooser decided (`moveDraftAfterAdd`, which keeps the draft's
 * group, ADR-145); otherwise what the dialog's computer choice closed
 * underneath opens again.
 */
export function closeAddProject(): void {
  const opening = addProjectOpening;
  setUi({ addProjectOpen: false });
  const waiting = pendingAdd();
  if (waiting) {
    clearPendingAdd(waiting);
    if (waiting.added && waiting.opening === opening) {
      forgetParked();
      const opened = waiting.continueInto({
        host: waiting.added.host,
        workspace: waiting.added.path,
        machine: waiting.machine ?? null,
      });
      // Said explicitly, for a capture waiting on the chooser (ADR-154).
      reportAdded(opening, opened ? getState().ui.newThreadPreset : null);
      return;
    }
  }
  returnToParked();
  reportAdded(opening, null);
}

export function closeNewThread(): void {
  setUi({ newThreadOpen: false });
}

export function requestComposerFocus(): void {
  setUi({ focusComposerNonce: getState().ui.focusComposerNonce + 1 });
}

export function setFilter(patch: Partial<ThreadFilterState>): void {
  const state = getState();
  setState({ ...state, ui: { ...state.ui, filter: { ...state.ui.filter, ...patch } } });
}

export function clearFilter(): void {
  setFilter({ host: null, harness: null, needsAttention: false, unread: false });
}

// ---------------------------------------------------------------------------
// Layout: one sidebar, one right panel, and the Thread/IDE view
// ---------------------------------------------------------------------------

/** DESIGN §Layout 6: main keeps at least this much room; the right panel yields first. */
export const MAIN_MIN_WIDTH = 560;

/** Whether the right panel fits beside the sidebar and a 560 px main. */
export function panelFits(layout: LayoutState, viewportWidth: number): boolean {
  const sidebar = layout.sidebarOpen ? layout.sidebarWidth : 0;
  return viewportWidth - sidebar - layout.panelWidth >= MAIN_MIN_WIDTH;
}

/** What decides whether the shell puts the right panel on screen. */
export interface PanelScreen {
  route: Route;
  layout: LayoutState;
  /** The new-thread draft has the main view. */
  drafting: boolean;
  panelMaximized: boolean;
  /** The shell has a thread to hang the panel on. */
  hasThread: boolean;
  phone: boolean;
  viewportWidth: number;
}

/**
 * Where AppShell puts the right panel: `"beside"` main, `"maximized"` in
 * place of it, or `null` when it renders none (a phone, a draft, no thread,
 * or no room beside a 560 px main). The shell and anything that asks "is the
 * panel on screen?" (a side chat's notifications) share this one predicate,
 * so they can't drift.
 */
export function panelPlacement(screen: PanelScreen): "beside" | "maximized" | null {
  const { route, layout } = screen;
  if (screen.phone || screen.drafting || !layout.panelOpen || !screen.hasThread) return null;
  const ide = layout.view === "ide" && (route.kind === "thread" || route.kind === "ide");
  if (route.kind !== "thread" && !ide) return null;
  if (screen.panelMaximized) return "maximized";
  return panelFits(layout, screen.viewportWidth) ? "beside" : null;
}

/**
 * Whether a request for the panel (which closes the sidebar to make room,
 * `claimPanelRoom`) would get it on screen at this width.
 */
export function panelCanOpen(state: Pick<AppState, "ui">, viewportWidth: number): boolean {
  if (state.ui.panelMaximized) return true;
  return panelFits({ ...state.ui.layout, sidebarOpen: false }, viewportWidth);
}

/**
 * A person asked for the panel. When it would leave main under the floor,
 * the sidebar closes to make room instead of the request doing nothing.
 * Automatic resizes never come through here: they hide the panel first.
 */
function claimPanelRoom(layout: LayoutState): LayoutState {
  if (!layout.panelOpen || !layout.sidebarOpen || typeof window === "undefined") return layout;
  if (panelFits(layout, window.innerWidth)) return layout;
  return { ...layout, sidebarOpen: false };
}

export function setLayout(patch: Partial<LayoutState>): void {
  const state = getState();
  const merged = { ...state.ui.layout, ...patch };
  const layout = patch.panelOpen === true ? claimPanelRoom(merged) : merged;
  writeLayout(layout);
  setState({ ...state, ui: { ...state.ui, layout } });
}

export function setView(view: UiView): void {
  const { route: from, layout: before, panelMaximized } = getState().ui;
  if (before.view === view && (view !== "thread" || from.kind !== "ide")) return;
  // A panel that fills the window would hide the conversation asked for.
  if (view === "thread" && panelMaximized) setUi({ panelMaximized: false });
  const state = getState();
  if (view === "thread" && state.ui.route.kind === "ide") {
    // The IDE's own page names no thread: the way back is the conversation
    // whose project it shows, in the page's place.
    const thread = activeThread(state.threads, state.ui.selectedThreadId);
    navigate(thread ? { kind: "thread", threadId: thread.thread_id } : { kind: "inbox" }, {
      keepNewThread: true,
      replace: true,
    });
    return;
  }
  const revealed = view === "ide" && !state.ui.layout.panelOpen;
  const base: LayoutState = {
    ...state.ui.layout,
    view,
    // Entering the IDE with the panel closed reveals the file tree; the panel
    // is part of the editor rather than an overlay.
    ...(revealed ? { panelOpen: true, panelTab: "files" as PanelTab } : {}),
  };
  const layout = revealed ? claimPanelRoom(base) : base;
  writeLayout(layout);
  setState({ ...state, ui: { ...state.ui, layout } });
}

export function toggleView(): void {
  setView(getState().ui.layout.view === "ide" ? "thread" : "ide");
}

export function toggleSidebar(): void {
  setLayout({ sidebarOpen: !getState().ui.layout.sidebarOpen });
}

export function setSidebarWidth(width: number): void {
  setLayout({ sidebarWidth: Math.max(240, Math.min(420, Math.round(width))) });
}

export function togglePanel(): void {
  const state = getState();
  if (state.ui.panelMaximized) setUi({ panelMaximized: false });
  setLayout({ panelOpen: !state.ui.layout.panelOpen });
}

/**
 * Fills the window with the right panel, opening it first when it is closed;
 * again puts it back beside the conversation (ADR-110).
 */
export function togglePanelMaximized(): void {
  const state = getState();
  if (state.ui.panelMaximized) {
    setUi({ panelMaximized: false });
    return;
  }
  // Full width needs no room beside the thread, so the panel opens as it is.
  const layout: LayoutState = { ...state.ui.layout, panelOpen: true };
  writeLayout(layout);
  setState({ ...state, ui: { ...state.ui, panelMaximized: true, previewExpanded: false, layout } });
}

export function setPanelTab(panelTab: PanelTab): void {
  setLayout({ panelOpen: true, panelTab });
}

/** The custom event a phone listens for to open the preview sheet. */
export const PREVIEW_EVENT = "rein:preview";

/**
 * Points the open server page at a new address, without moving the panel: a
 * Reload that had to start the page's forward again (ADR-158).
 */
export function updateServerPreview(threadId: ThreadId, path: string, server: ServerPreview): void {
  const state = getState();
  const current = state.ui.preview;
  if (!current?.server || current.threadId !== threadId || current.path !== path) return;
  setState({ ...state, ui: { ...state.ui, preview: { ...current, server } } });
}

/**
 * Opens one HTML file in the Preview tab.
 *
 * The Files action and an `.html` link in an agent message both come here. A
 * phone hears the event and opens its panel sheet instead.
 */
export function openPreview(path: string, threadId?: ThreadId, server?: ServerPreview): void {
  const state = getState();
  // A link in a PR body or another page is not about the selected thread.
  if (!threadId && state.ui.route.kind !== "thread") return;
  const target =
    threadId ??
    (state.ui.route.kind === "thread" ? state.ui.route.threadId : null) ??
    state.ui.selectedThreadId;
  if (!target) return;
  const layout = claimPanelRoom({ ...state.ui.layout, panelOpen: true, panelTab: "preview" });
  writeLayout(layout);
  setState({
    ...state,
    ui: {
      ...state.ui,
      preview: server ? { threadId: target, path, server } : { threadId: target, path },
      previewExpanded: false,
      layout,
    },
  });
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent(PREVIEW_EVENT, { detail: { threadId: target, path } }));
  }
}

/**
 * Shows the Preview tab's server list for the thread in front, with no
 * file or server page open: a `localhost` link clicked where there is no
 * built-in browser (ADR-148). A phone hears the event and opens its sheet.
 */
export function showServerList(threadId: ThreadId): void {
  const state = getState();
  const layout = claimPanelRoom({ ...state.ui.layout, panelOpen: true, panelTab: "preview" });
  writeLayout(layout);
  setState({ ...state, ui: { ...state.ui, preview: null, previewExpanded: false, layout } });
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent(PREVIEW_EVENT, { detail: { threadId } }));
  }
}

/** Closes the preview and returns the panel to Files. */
export function closePreview(): void {
  const state = getState();
  const layout: LayoutState =
    state.ui.layout.panelTab === "preview"
      ? { ...state.ui.layout, panelTab: "files" }
      : state.ui.layout;
  writeLayout(layout);
  setState({
    ...state,
    ui: { ...state.ui, preview: null, previewExpanded: false, layout },
  });
}

export function expandPreview(): void {
  const state = getState();
  if (!state.ui.preview) return;
  // The main area is the full-width view; the panel would only repeat it.
  const layout: LayoutState = { ...state.ui.layout, panelOpen: false };
  writeLayout(layout);
  setState({
    ...state,
    ui: { ...state.ui, previewExpanded: true, layout },
  });
}

export function collapsePreview(): void {
  const state = getState();
  if (!state.ui.previewExpanded) return;
  const layout = claimPanelRoom({
    ...state.ui.layout,
    panelOpen: true,
    panelTab: "preview",
  });
  writeLayout(layout);
  setState({
    ...state,
    ui: { ...state.ui, previewExpanded: false, layout },
  });
}

export function setPanelWidth(width: number): void {
  setLayout({ panelWidth: Math.max(320, Math.min(640, Math.round(width))) });
}

export function toggleProject(key: string): void {
  const closed = { ...getState().ui.layout.closedProjects };
  if (closed[key]) delete closed[key];
  else closed[key] = true;
  setLayout({ closedProjects: closed });
}

export function setLibrarySelected(librarySelected: string): void {
  setLayout({ librarySelected });
}

export function toggleTerminal(): void {
  setLayout({ terminalOpen: !getState().ui.layout.terminalOpen });
}

export function requestFilesFocus(): void {
  const state = getState();
  const layout = claimPanelRoom({ ...state.ui.layout, panelOpen: true, panelTab: "files" });
  writeLayout(layout);
  setState({
    ...state,
    ui: { ...state.ui, layout, focusFilesNonce: state.ui.focusFilesNonce + 1 },
  });
}

/**
 * Opens a workspace file in the IDE, at `line` when one is given (a file
 * reference in an agent's message, ADR-128).
 */
export function openInIde(path: string, line: number | null = null): void {
  const state = getState();
  const opening = !state.ui.layout.panelOpen;
  const base: LayoutState = {
    ...state.ui.layout,
    view: "ide",
    ...(opening ? { panelOpen: true, panelTab: "files" as PanelTab } : {}),
  };
  const layout = opening ? claimPanelRoom(base) : base;
  writeLayout(layout);
  setState({
    ...state,
    ui: { ...state.ui, layout, pendingIdePath: path, pendingIdeLine: line },
  });
}

/** A file on screen in the IDE, with whose it is: two threads can have the same path. */
export type IdeShown = { path: string; threadId: ThreadId; workspace: string };

export function setIdeActivePath(path: string | null, shown: IdeShown | null = null): void {
  const state = getState();
  const last = state.ui.ideShown ?? null;
  const isSame =
    last?.path === shown?.path &&
    last?.threadId === shown?.threadId &&
    last?.workspace === shown?.workspace;
  if (state.ui.ideActivePath === path && isSame) return;
  setState({ ...state, ui: { ...state.ui, ideActivePath: path, ideShown: shown } });
}

export function takePendingIdePath(): string | null {
  const state = getState();
  const path = state.ui.pendingIdePath;
  if (path !== null) {
    setState({ ...state, ui: { ...state.ui, pendingIdePath: null, pendingIdeLine: null } });
  }
  return path;
}

// ---------------------------------------------------------------------------
// Connection bootstrap
// ---------------------------------------------------------------------------

let client: ReinClient | null = null;
let started = false;
// Feature frames (usage, models, schedules, limits...) feed stores that show
// the computer in front; one kept in the background is read when it comes
// to the front instead (ADR-115).
setFrameFront((source) => source === client);
// A frame delivered from every computer names the one it came from (ADR-134).
setFrameMachine((source) => machineOfClient(source as ReinClient));
let windowHooked = false;
const clientListeners = new Set<(client: ReinClient) => void>();

/**
 * Notifies whenever the transport client is created or replaced.
 *
 * A sign-in, pairing or host switch rebuilds the whole client, so anything
 * bound to the previous connection (such as the workspace watch) has to move
 * to the new one. Listeners run before the new client starts.
 */
export function onClientChange(listener: (client: ReinClient) => void): () => void {
  clientListeners.add(listener);
  return () => clientListeners.delete(listener);
}

export function getClient(): ReinClient {
  if (!client) {
    client = createClientFromEnv();
    clientKeys.set(client, envMachineKey() ?? LOCAL_MACHINE);
    for (const listener of [...clientListeners]) listener(client);
  }
  return client;
}

/**
 * Replaces the client and reconnects.
 *
 * Signing in, pairing and switching hosts all change the transport (plain WS,
 * Noise direct, or the relay), so the whole client is rebuilt rather than
 * trying to swap a live transport underneath an established session.
 */
export function restartConnection(): void {
  const previous = client;
  // What the old connection showed is saved before it goes, so switching
  // back opens on it. Its last events are folded first: nothing takes them
  // once it is replaced.
  flushEvents();
  void saveToCache();
  // The computer the configuration now names may be kept in the background
  // already (ADR-115). A restart means its way in changed (a new pairing, a
  // new key, a sign-in), so that connection goes and a fresh one replaces it.
  const nextKey = envMachineKey();
  if (nextKey !== null) dropBackground(nextKey);
  frontReady = null;
  const before = cacheTargetKey;
  resetCacheSession();
  // Another identity (or none that can be trusted yet) takes over: nothing
  // the old one showed stays on screen. The save above still lands under the
  // old host and the target it was reached through, which is where it
  // belongs; the new connection saves only once its own hello and list arrive.
  const next = cacheTarget();
  if (before === null || next === null || before !== next) dropShownView();
  else staleOpenLogs();
  client = null;
  started = false;
  try {
    previous?.stop();
  } catch {
    // A client that never started has nothing to stop.
  }
  startConnection();
}

/**
 * The open logs a replaced connection leaves: nothing says the new one starts
 * where it stopped, so each is read from its own cursor once connected.
 */
function staleOpenLogs(): void {
  const state = getState();
  const logs = Object.fromEntries(
    Object.entries(state.logs).map(([threadId, log]) => [
      threadId,
      isLiveLog(log) && !threadId.startsWith(LOCAL_THREAD_PREFIX) ? { ...log, cached: true } : log,
    ]),
  );
  setState({ ...state, logs });
}

/**
 * Starts the client on whatever the configuration now names, or stops it
 * when there is nothing (ADR-083). Boot and every restart decide the same
 * way, so a computer picked, paired or forgotten after boot moves home
 * between "No computer connected" and its threads with no page reload.
 */
function startOrPark(app: ReinClient): void {
  const noComputer = needsComputer(readBootConfig());
  const state = getState();
  if (state.noComputer !== noComputer || noComputer) {
    // A computer that just appeared has sent no threads yet: home shows them
    // loading until its first list, not "No projects yet".
    setState({ ...state, noComputer, loadingThreads: !noComputer });
  }
  // A phone with no computer opens on the empty home; dialing the loopback
  // default would only fail and be shown as offline. The client is stopped
  // instead, so a request made meanwhile fails at once rather than waiting.
  if (noComputer) {
    app.stop();
    return;
  }
  app.start();
}

/** Events with the client they came on, so each lands on its own computer. */
const eventQueue: Array<{ envelope: EventEnvelope; app: ReinClient | null }> = [];
const appEventListeners = new Set<(event: EventEnvelope) => void>();
/** The flush waiting to run: on the next frame, or on a timer. */
let pendingFlush:
  | { kind: "frame"; handle: number }
  | { kind: "timer"; handle: ReturnType<typeof setTimeout> }
  | null = null;

/**
 * Events queued before a flush runs whether or not a frame comes. A burst
 * (a replay, a fast stream) folds in slices of at most this many instead of
 * one long frame.
 */
export const EVENT_QUEUE_FLUSH_AT = 512;

/**
 * How often queued events are folded while the window is hidden. A hidden
 * or minimised window gets no animation frames, so frames alone would let
 * the queue grow for as long as it stays away and land in one long frame on
 * return.
 */
export const HIDDEN_FLUSH_MS = 250;

function documentHidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

/**
 * The phone app is put away (ADR-221): Android keeps the page running in the
 * background, and nobody sees what it folds or saves. Set by the phone shell
 * once the page has been hidden a while (`lib/platform/appAway.ts`).
 */
let appAway = false;

/**
 * Puts the store in, or out of, its put-away mode (ADR-221).
 *
 * Away, the computer in front probes at the background rate like every other
 * computer, events wait in the queue (still folded at once past
 * {@link EVENT_QUEUE_FLUSH_AT}, so it stays bounded) and the periodic cache
 * save stops: the save on hide already ran. A computer that is out of reach is
 * not dialed again until the app is back ({@link holdWhileAway}). Pushes reach the phone through
 * FCM whatever the page does. Back, everything resumes at once: the queue
 * folds, a save is scheduled and the front client returns to the
 * foreground rate, probing a link that went quiet.
 */
export function setAppAway(on: boolean): void {
  if (appAway === on) return;
  appAway = on;
  client?.setBackground(on);
  if (client) holdWhileAway(client);
  for (const entry of background.values()) holdWhileAway(entry.client);
  if (on) {
    cancelPendingFlush();
    if (saveTimer !== null) {
      clearTimeout(saveTimer);
      saveTimer = null;
    }
    cancelBackgroundSave();
    return;
  }
  if (eventQueue.length > 0) flushEvents();
  scheduleCacheSave();
  scheduleBackgroundSave();
}

/**
 * Tells a connection whether the app is put away (ADR-297): away, it is not
 * dialed again after a drop unless a reply of the person's or a start still
 * waits for that computer (or an upload runs, which the client knows).
 */
function holdWhileAway(app: ReinClient): void {
  app.holdRetries?.(
    appAway
      ? () =>
          outbox.some((entry) => outboxClient(entry.machine) === app) ||
          (sliceFor(clientKeys.get(app) ?? null)?.pendingCreates.length ?? 0) > 0
      : null,
  );
}

/** Whether the store is in its put-away mode, for tests. */
export function appAwayForTests(): boolean {
  return appAway;
}

/**
 * Subscribes to raw protocol events before projection.
 *
 * Feature stores use this for data that the thread projection summarises away,
 * such as a subagent's live budget counters. Listeners survive a reconnect
 * because `startConnection` keeps its set across client rebuilds.
 */
export function onAppEvent(listener: (event: EventEnvelope) => void): () => void {
  appEventListeners.add(listener);
  return () => appEventListeners.delete(listener);
}

/**
 * Folds queued events on the next frame while the window is visible, so a
 * stream redraws once per frame. A hidden window, which gets no frames, folds
 * them on a timer instead, and a queue past {@link EVENT_QUEUE_FLUSH_AT} is
 * folded at once either way.
 */
function scheduleFlush(replayed = false): void {
  const hidden = documentHidden();
  const full = eventQueue.length >= EVENT_QUEUE_FLUSH_AT;
  // Put away: nothing is folded until the app is back, or the queue is full.
  if (appAway && !full) return;
  // A replay arrives whole just before its ready, which first says which logs
  // may fold it (ADR-297): the timer below runs after both.
  if (hidden && full && !replayed) {
    // A background window's timers can be held back for a minute; nothing is
    // drawn while it is hidden, so the fold runs now and the queue stays short.
    cancelPendingFlush();
    flushEvents();
    return;
  }
  const urgent = hidden || full;
  if (pendingFlush !== null) {
    // A timer already set runs soon enough; a frame that may never come
    // (the window was hidden since) or that is too far for this queue is
    // replaced by one.
    if (!urgent || pendingFlush.kind === "timer") return;
    cancelPendingFlush();
  }
  const run = () => {
    pendingFlush = null;
    flushEvents();
  };
  if (!urgent && typeof requestAnimationFrame === "function") {
    pendingFlush = { kind: "frame", handle: requestAnimationFrame(run) };
    return;
  }
  const delay = full ? 0 : hidden ? HIDDEN_FLUSH_MS : 16;
  pendingFlush = { kind: "timer", handle: setTimeout(run, delay) };
}

function cancelPendingFlush(): void {
  if (pendingFlush === null) return;
  if (pendingFlush.kind === "timer") clearTimeout(pendingFlush.handle);
  else if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(pendingFlush.handle);
  pendingFlush = null;
}

/** Events waiting for the next flush; for tests and budgets. */
export function queuedEventCountForTests(): number {
  return eventQueue.length;
}

// A bad journal entry can recur on replay. Limit both reads and diagnostics
// per client and thread, without retaining a history of failed threads.
const foldRepairs = new WeakMap<ReinClient, Map<ThreadId | null, number>>();

function repairFold(app: ReinClient, { event, seq }: EventEnvelope, lists: Set<ReinClient>): void {
  const id =
    typeof event === "object" &&
    event &&
    "thread_id" in event &&
    typeof event.thread_id === "string"
      ? event.thread_id
      : null;
  const recent = foldRepairs.get(app) ?? new Map<ThreadId | null, number>();
  const now = Date.now();
  for (const [key, at] of recent) {
    if (now - at >= 60_000) recent.delete(key);
  }
  if (recent.has(id) || recent.size >= 64) return;
  recent.set(id, now);
  foldRepairs.set(app, recent);
  console.error(
    "Failed to fold event",
    typeof event?.type === "string" ? event.type : "unknown",
    typeof seq === "number" ? seq : null,
  );
  if (app === client) {
    if (id) void loadThread(id, 0, { fresh: true });
    else void loadThreads();
    return;
  }
  const key = clientKeys.get(app);
  if (key === undefined) return;
  const entry = background.get(key);
  if (entry?.client !== app) return;
  // Only the front can load a transcript. Read it whole on the next focus,
  // even for older daemons that do not support watch_threads.
  if (id && getState().elsewhere[key]?.logs[id]) {
    if (!entry.reread.includes(id)) entry.reread.push(id);
  } else if (!lists.has(app)) {
    lists.add(app);
    void listBackground(key, app);
  }
}

/** Exposed for tests and for the pause/resume path. */
export function flushEvents(): void {
  if (eventQueue.length === 0) return;
  const batch = eventQueue.splice(0, eventQueue.length);
  const before = getState();
  let next = before;
  const failed = new Map<EventEnvelope, ReinClient>();
  function fold(state: AppState, envelope: EventEnvelope, source: ReinClient | null): AppState {
    const mark = adoptedStarts.length;
    const staleMark = staleTails.length;
    try {
      return applyEvent(state, envelope);
    } catch {
      adoptedStarts.length = mark;
      staleTails.length = staleMark;
      if (source) failed.set(envelope, source);
      return state;
    }
  }
  /**
   * A summary is noted as it is folded in, with the transcript as it is at that
   * point: a mode the thread had for a moment only may be the running turn's.
   */
  const noteMode = ({ event }: EventEnvelope, key: MachineKey | null, folded: AppState) => {
    const merged = (id: ThreadId) => (key === null ? id : scopedThreadId(key, id));
    if (event.type === "turn_started" || event.type === "turn_completed") {
      noteTurnEdge(merged(event.thread_id));
      const now = folded.threads[event.thread_id];
      if (now && event.type === "turn_started") {
        noteTurnMode(merged(event.thread_id), now, folded.logs[event.thread_id]);
      }
      return;
    }
    if (event.type !== "thread_upserted") return;
    const { type: _type, ...summary } = event;
    const id = summary.thread_id;
    noteTurnMode(merged(id), summary, folded.logs[id]);
  };
  for (const { envelope, app } of batch) {
    // An event belongs to the computer whose connection sent it, whichever
    // one is in front by the time it is applied (ADR-115).
    if (app === null || app === client) {
      next = fold(next, envelope, app ?? client);
      if (!failed.has(envelope)) noteMode(envelope, next.focus, next);
      continue;
    }
    const key = clientKeys.get(app);
    const slice = key === undefined ? undefined : next.elsewhere[key];
    if (key === undefined || !slice || background.get(key)?.client !== app) continue;
    const composed = { ...next, ...slice };
    const mark = adoptedStarts.length;
    let applied: AppState;
    foldingFor = key;
    try {
      applied = fold(composed, envelope, app);
    } finally {
      foldingFor = null;
      // A start adopted on a computer in the back is read on that computer,
      // once it is in front, never on the front's by the same id.
      for (const threadId of adoptedStarts.splice(mark)) rereadInFront(key, threadId);
    }
    if (applied === composed) continue;
    if (!failed.has(envelope)) noteMode(envelope, key, applied);
    next = { ...next, elsewhere: { ...next.elsewhere, [key]: sliceOf(applied) } };
  }
  if (next !== before) setState(next);
  // Reads write to the store, so start them only after committing the batch.
  if (failed.size) {
    const lists = new Set<ReinClient>();
    for (const [envelope, source] of failed) repairFold(source, envelope, lists);
  }
  if (next === before) return;
  for (const threadId of adoptedStarts.splice(0)) void loadThread(threadId, 0, { fresh: true });
  for (const threadId of staleTails.splice(0)) void loadThread(threadId, 0, { fresh: true });
  if (routePath(before.ui.route) !== routePath(next.ui.route)) replaceRoute(next.ui.route);
  // The summary only counts the queue; it never carries the rows, because a
  // full queue can be larger than a paired transport's frame.
  for (const { envelope, app } of batch) {
    if (failed.has(envelope)) continue;
    if (envelope.event.type !== "thread_upserted") continue;
    if (app === null || app === client) syncQueueWithSummary(envelope.event);
    else {
      const key = clientKeys.get(app);
      if (key !== undefined && background.get(key)?.client === app)
        syncQueueWithSummary(envelope.event, key);
    }
  }
}

/** New threads this client started whose logs a flush moved to their real id. */
const adoptedStarts: ThreadId[] = [];

/**
 * The computer in the back whose event {@link applyEvent} is folding into
 * its own copy, or null for the front's. What the fold does beyond the state
 * (renaming a start in the opened order, asking whether its connection
 * follows only its threads) is that computer's, not the front's (ADR-115).
 */
let foldingFor: MachineKey | null = null;
/**
 * Partial logs in front that a live event left unable to follow on
 * (ADR-229): each is read again from its newest turns once the batch that
 * found them is committed.
 */
const staleTails: ThreadId[] = [];

/** Drops what `app` sent and is not folded yet: its computer is about to be hidden (ADR-297). */
function dropQueuedOf(app: ReinClient): void {
  const kept = eventQueue.filter((queued) => (queued.app ?? client) !== app);
  if (kept.length < eventQueue.length) eventQueue.splice(0, eventQueue.length, ...kept);
}

/**
 * Whether `app`'s computer refuses this device now. Everything it sent that
 * lands late (an event, a list, a queue) asks this first, or what the refusal
 * took off the screen would be back on it.
 */
function refusesNow(app: ReinClient): boolean {
  const state = getState();
  if (app === client) return deviceRefused(state.connection);
  const key = clientKeys.get(app);
  return key !== undefined && deviceRefused(state.elsewhere[key]?.connection);
}

function enqueueEvent(envelope: EventEnvelope, app: ReinClient | null = null): void {
  eventQueue.push({ envelope, app });
  scheduleFlush(envelope.replayed === true);
}

/** Queues a live event as the client's listener does; for tests. */
export function enqueueEventForTests(envelope: EventEnvelope): void {
  eventQueue.push({ envelope, app: null });
}

/**
 * Says a rewind fell back to a handoff, once and only for live news.
 *
 * The daemon journals the fallback, so a replay folds it into the history
 * without repeating a toast the person already saw. `replayed` is the one
 * signal that tells the two apart.
 */
export function noticeRewindFallback(envelope: EventEnvelope): void {
  if (envelope.replayed || envelope.event.type !== "rewind_fell_back") return;
  const harness = getState().threads[envelope.event.thread_id]?.harness;
  const name = harness ? harnessName(harness) : null;
  pushToast({
    variant: "info",
    title: i18n.t("shell:rewind.fellBack"),
    description: name
      ? i18n.t("shell:rewind.fellBackNamed", { harness: name })
      : i18n.t("shell:rewind.fellBackUnnamed"),
  });
}

/**
 * A completed handshake, and the rein-connect machine it reached: the one the
 * client was built for (its transport pins that machine's key), or null for a
 * direct pairing, a daemon URL, or a client whose machine was replaced before
 * it answered. `daemonMachineId` is what the daemon itself reported.
 */
export type ConnectionReady = { machineId: string | null; daemonMachineId: string | null };

const readyListeners = new Set<(ready: ConnectionReady) => void>();

/**
 * Notifies on each completed handshake of the current client. A client that
 * was replaced never reports, so a listener only hears the connection the
 * configuration now names.
 */
export function onConnectionReady(listener: (ready: ConnectionReady) => void): () => void {
  readyListeners.add(listener);
  return () => readyListeners.delete(listener);
}

/** The current client's completed handshake, if it has already finished one. */
export function currentConnectionReady(): ConnectionReady | null {
  if (!frontReady) return null;
  const reached = client ? machineIdOf(clientKeys.get(client) ?? null) : null;
  return { machineId: reached, daemonMachineId: frontReady.daemonMachineId };
}

const machineReadyListeners = new Set<(key: MachineKey) => void>();

/**
 * Notifies on each completed handshake of every connected computer, the one
 * in front and each in the background, once its hello is in the store
 * (ADR-134). Bringing a kept computer to the front is not a handshake and
 * does not notify.
 */
export function onMachineReady(listener: (key: MachineKey) => void): () => void {
  machineReadyListeners.add(listener);
  return () => machineReadyListeners.delete(listener);
}

function noteMachineReady(key: MachineKey): void {
  for (const listener of [...machineReadyListeners]) listener(key);
}

/** Where a thread was just started, for what remembers it (ADR-134). */
export type StartedThread = {
  machine: MachineKey;
  host: HostId;
  workspace: string;
  chat: boolean;
  /** The project's key across computers, when the draft named it. */
  project?: string;
};

const threadStartedListeners = new Set<(started: StartedThread) => void>();

/** Notifies when Start is pressed for a new thread, however its draft was opened (ADR-134). */
export function onThreadStarted(listener: (started: StartedThread) => void): () => void {
  threadStartedListeners.add(listener);
  return () => threadStartedListeners.delete(listener);
}

/** The rein-connect machine in use, if the configuration names one. */
function activeMachineId(): string | null {
  return readBootConfig().remote ? (readActiveRemote()?.machineId ?? null) : null;
}

/** Shows the history entry Back or Forward went to. */
function showEntry(): void {
  let route = readRoute();
  const machine = entryMachine();
  // A thread's id means something only on its own computer, which comes to the
  // front with it. One that is no longer connected leaves only the inbox. So
  // does the IDE page of another computer: it does not say whose thread it had.
  if (
    machine !== null &&
    machine !== getState().focus &&
    (route.kind === "ide" || (route.kind === "thread" && !focusMachine(machine)))
  ) {
    route = { kind: "inbox" };
    replaceRoute(route, getState().focus);
  }
  // A start left before it was answered: its thread, or none if it failed.
  if (
    route.kind === "thread" &&
    route.threadId.startsWith(LOCAL_THREAD_PREFIX) &&
    !getState().threads[route.threadId]
  ) {
    const threadId = startedAs.get(route.threadId);
    route = threadId === undefined ? { kind: "inbox" } : { kind: "thread", threadId };
    replaceRoute(route, getState().focus);
  }
  const state = getState();
  // Leaving the IDE's own page shows the conversation, not its IDE view.
  const view: UiView =
    route.kind === "ide"
      ? "ide"
      : route.kind === "thread" && state.ui.route.kind !== "ide"
        ? state.ui.layout.view
        : "thread";
  setState({
    ...state,
    ui: {
      ...state.ui,
      route,
      selectedThreadId: route.kind === "thread" ? route.threadId : state.ui.selectedThreadId,
      pendingRouteFocus: true,
      // Back and Forward leave a draft as navigating does (its text stays saved).
      newThreadOpen: false,
      layout: { ...state.ui.layout, view },
    },
  });
  if (route.kind === "thread") {
    rememberVisit(route.threadId, state.focus);
    void ensureThread(route.threadId);
  }
}

export function startConnection(): void {
  if (started) return;
  started = true;
  const app = getClient();
  const focus = needsComputer(readBootConfig()) ? null : (clientKeys.get(app) ?? LOCAL_MACHINE);
  // It dials the computer that is selected now, which may not be the one the first
  // render was made of, or which may have refused another tab since.
  const isOther =
    primedView !== null &&
    (focus === null || primedView !== cacheTargetFor(focus) || keptDataAccess(focus) !== "use");
  primedView = null;
  if (isOther) {
    dropShownView();
    // Its hosts too: the other one can stay out of reach, and would go by their names.
    setState({ ...getState(), hosts: {}, daemonHosts: [], localHostId: null });
  }
  const state = getState();
  setState({
    ...state,
    focus,
    machines: focus === null ? state.machines : withMachineInfo(state.machines, focus),
  });
  // Replies a previous run held come back as rows before the first connect
  // (ADR-093), so the outbox sends them once their computer is reachable.
  // The computer in front is known first, so each lands on its own.
  restoreHeldReplies();
  wireClient(app);

  if (typeof window !== "undefined" && !windowHooked) {
    windowHooked = true;
    window.addEventListener("popstate", () => asOneFrontMove(showEntry));
    window.addEventListener("online", retryRefused);
    document.addEventListener("visibilitychange", retryRefused);
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    media.addEventListener("change", () => {
      if (getState().ui.theme === "system") applyTheme("system");
    });
  }

  applyTheme(getState().ui.theme);
  applyAppearance();
  applyTerminalTheme();
  installCacheSaving();
  sweepRefused();
  // Saved threads render while the socket opens; their cursor lets the first
  // subscribe ask only for the gap since they were saved.
  cacheTargetKey = focus === null ? null : cacheTargetFor(focus);
  app.seedCursor(showSavedThreads(app, cacheTargetKey));
  startOrPark(app);
}

// ---------------------------------------------------------------------------
// Every computer at once (ADR-115)
//
// One client per computer. The one in front is `client`, and its threads,
// logs and hosts are the store's usual fields; the rest are kept here with
// their own copy of those fields in `elsewhere`. Every client is wired once;
// its handlers look up where its computer is at the moment they run.
// ---------------------------------------------------------------------------

/** Each client's computer. */
const clientKeys = new WeakMap<ReinClient, MachineKey>();

/** The computer `app` was made for, whether or not it is still connected. */
export function clientMachineKey(app: ReinClient): MachineKey | null {
  return clientKeys.get(app) ?? null;
}

/**
 * The connected computer `app` is the client of, or null when it is no
 * longer one (a removed computer's late frame).
 */
function machineOfClient(app: ReinClient): MachineKey | null {
  if (app === client) return getState().focus ?? clientKeys.get(app) ?? LOCAL_MACHINE;
  const key = clientKeys.get(app);
  return key !== undefined && background.get(key)?.client === app ? key : null;
}

/**
 * One computer an action is about, captured when the action starts
 * (ADR-134): its key and its own client. Everything the action sends, and
 * everything its replies change, goes through this, never through whichever
 * computer is in front by the time a reply comes (`getClient()`).
 */
export type MachineRef = { readonly machine: MachineKey; readonly client: ReinClient };

/**
 * Captures computer `key` (the one in front by default, or this device's
 * own before any is) for an action starting now. Null when it is not
 * connected.
 */
export function machineRef(key?: MachineKey | null): MachineRef | null {
  const focus = getState().focus;
  const machine = key ?? focus ?? LOCAL_MACHINE;
  if (machine === (focus ?? LOCAL_MACHINE)) return { machine, client: getClient() };
  const kept = background.get(machine)?.client;
  return kept ? { machine, client: kept } : null;
}

/** The computer the store's own fields are now: the one in front, else this device's own. */
export function frontMachine(state: AppState = getState()): MachineKey {
  return state.focus ?? LOCAL_MACHINE;
}
const anyEventListeners = new Set<(envelope: EventEnvelope, key: MachineKey) => void>();

/**
 * Hears every connected computer's raw events with the computer they came
 * from (ADR-115), for watchers of the whole inbox such as the notifier.
 * `onAppEvent` stays the computer in front's alone.
 */
export function onAnyMachineEvent(
  listener: (envelope: EventEnvelope, key: MachineKey) => void,
): () => void {
  anyEventListeners.add(listener);
  return () => anyEventListeners.delete(listener);
}
const wiredClients = new WeakSet<ReinClient>();

type BackgroundMachine = {
  client: ReinClient;
  /** Its last hello, once it answered. */
  ready: ReadyInfo | null;
  /** Its own list is the one held for it (read on this daemon run). */
  listed: boolean;
  /**
   * The boot id of the daemon run its list was read from (ADR-114): a warm
   * reconnect keeps the list only while the daemon is that same run.
   */
  listedBoot: string | null;
  /** Threads opened, and read ahead, while it was in front. */
  opened: ThreadId[];
  warm: ThreadId[];
  /**
   * New threads whose log was adopted while it was in the back: it followed
   * none of them by its real id yet, so each is read whole once it is in
   * front (ADR-114).
   */
  reread: ThreadId[];
  /** What was last written of it, and leave to write more, from its last hello. */
  saved: SavedMarks;
  savedPass: Pass | null;
};

/** The computers kept connected behind the one in front. */
const background = new Map<MachineKey, BackgroundMachine>();
/** The hello of the client in front, kept for when it moves to the back. */
let frontReady: ReadyInfo | null = null;
/** Whose words a connection has that only its hello can say it of (`ownerOf`). */
const unprovenOwners = new WeakMap<ReinClient, string>();
/** What `ownerOf` found for a connection, until it says hello again or another window notes a computer. */
let ownerBy = new WeakMap<ReinClient, string>();
/** The computer each connection's last hello came from. */
const reachedBy = new WeakMap<ReinClient, ComputerIdentity>();

/**
 * The computer a reply to `machine` is for: the one its connection reached, or
 * before a hello the one whose saved threads are shown.
 */
function identityOf(machine: MachineKey | null): ComputerIdentity {
  const app = outboxClient(machine);
  const reached = app ? reachedBy.get(app) : undefined;
  if (reached) return reached;
  if (machine === null || machine === getState().focus) {
    return { target: cacheTargetKey, hostKey: viewHostKey && daemonKeyOf(viewHostKey) };
  }
  const saved = getState().elsewhere[machine]?.savedData?.hostKey;
  return { target: cacheTargetFor(machine), hostKey: saved ? daemonKeyOf(saved) : null };
}

// ---------------------------------------------------------------------------
// Which threads each computer streams (ADR-114, per computer by ADR-115)
// ---------------------------------------------------------------------------

/**
 * The thread set last sent to each connection with `watch_threads`, or named
 * by its last subscribe. Absent before either, or after a send failed: the
 * daemon then follows the set it had, or every thread on a new connection.
 */
const watchedKeys = new WeakMap<ReinClient, string>();

/**
 * The threads each connection's daemon certainly follows: those its last
 * subscribe named, then each `watch_threads` it answered. `null` follows
 * every thread. A thread leaves it as soon as a set without it is sent, and
 * joins it only on the daemon's answer, so a log missing here may have been
 * left out of the live stream ({@link unbrokenLogs}).
 */
const confirmedWatch = new WeakMap<ReinClient, ReadonlySet<ThreadId> | null>();

/**
 * The threads whose transcripts `app`'s computer follows: exactly the logs
 * held for that computer (the store's own while it is in front, its copy in
 * `elsewhere` otherwise), by the daemon's own ids. A merged-list id scoped to
 * another computer (`thread@@machine`) names nothing on this daemon and is
 * never sent. A computer whose threads nobody has open follows none, and
 * streams summaries and the kinds always sent (ADR-115's idle cost).
 */
function followedThreadIdsOf(app: ReinClient, state: AppState = getState()): FollowedSet {
  let logs: Record<ThreadId, ThreadLog> | undefined;
  if (app === client) {
    logs = state.logs;
  } else {
    const key = clientKeys.get(app);
    if (key !== undefined && background.get(key)?.client === app) logs = state.elsewhere[key]?.logs;
  }
  return logs ? followedSetOf(logs) : NO_FOLLOWED;
}

/** A computer's followed threads, sorted, and the same set as one comparable key. */
type FollowedSet = { readonly ids: readonly string[]; readonly key: string };

const NO_FOLLOWED: FollowedSet = { ids: [], key: "" };

/**
 * Each logs map's followed set, by the map's identity. `syncThreadWatch` asks
 * on every store change; the logs map changes only when a log is added,
 * dropped or folds an event, so the rest of the time the answer is a lookup
 * instead of a filter, sort and join over every held log (ADR-114).
 */
const followedSets = new WeakMap<Record<ThreadId, ThreadLog>, FollowedSet>();

/** How many followed sets were worked out; for tests. */
export const followedSetStats = { built: 0 };

function followedSetOf(logs: Record<ThreadId, ThreadLog>): FollowedSet {
  let set = followedSets.get(logs);
  if (!set) {
    followedSetStats.built += 1;
    const ids = Object.keys(logs)
      .filter((id) => splitThreadId(id).machine === null)
      .sort();
    set = { ids, key: ids.join("\u0000") };
    followedSets.set(logs, set);
  }
  return set;
}

/** Sends one connection its set when it changed and the connection is up. */
function syncWatchOf(app: ReinClient, status: ConnectionStatus | undefined, state: AppState): void {
  if (!app.threadWatch || status !== "online") return;
  const { ids, key } = followedThreadIdsOf(app, state);
  if (watchedKeys.get(app) === key) return;
  const threadIds = [...ids];
  watchedKeys.set(app, key);
  const before = confirmedWatch.get(app);
  if (before !== undefined) {
    confirmedWatch.set(app, new Set(threadIds.filter((id) => before === null || before.has(id))));
  }
  void app.request({ type: "watch_threads", thread_ids: threadIds }).then(
    () => {
      // A later set may have been sent since: its own answer confirms it.
      if (watchedKeys.get(app) === key) confirmedWatch.set(app, new Set(threadIds));
    },
    () => {
      // Not applied: the next change sends the set again.
      if (watchedKeys.get(app) === key) watchedKeys.delete(app);
    },
  );
}

const NO_LOGS: ReadonlySet<ThreadId> = new Set();

/** Takes events as they come: nothing in it is known to be missing. */
function isLiveLog(log: ThreadLog): boolean {
  return (
    log.loaded &&
    !log.loading &&
    !log.cached &&
    !log.saved &&
    !log.truncated &&
    !log.needsTail &&
    !log.heldOverflow
  );
}

/**
 * The open logs a reconnect left without a gap, so nothing is read for them
 * (ADR-297). A log is one only when every part is certain:
 *
 * - the subscribe resumed from this client's own cursor on the same journal
 *   and the same daemon run, and skipped nothing;
 * - it named the thread, so the replay carried the thread's transcript;
 * - the daemon followed the thread until the drop, so nothing before the
 *   cursor was left out either;
 * - the log was live, not loading, saved or already stale.
 *
 * Call it before the new subscribe's set is recorded, and before the replayed
 * events are folded. Anything else is read again, as before.
 */
function unbrokenLogs(
  app: ReinClient,
  info: ReadyInfo,
  previous: ReadyInfo | null,
  logs: Record<ThreadId, ThreadLog>,
): ReadonlySet<ThreadId> {
  const before = confirmedWatch.get(app);
  if (
    !info.reconnected ||
    info.resumedFrom === null ||
    info.snapshotRequired ||
    info.followedThreads === null ||
    before === undefined ||
    previous === null ||
    info.journalId === null ||
    info.journalId !== previous.journalId ||
    info.daemonBootId === null ||
    info.daemonBootId !== previous.daemonBootId
  ) {
    return NO_LOGS;
  }
  const kept = new Set<ThreadId>();
  for (const threadId of info.followedThreads) {
    const log = logs[threadId];
    if (log && isLiveLog(log) && (before === null || before.has(threadId))) kept.add(threadId);
  }
  return kept;
}

/**
 * The open logs whose events may have been left out around a reconnect: the
 * daemon filters, and it either replayed nothing or did not certainly follow
 * the thread both before and after the drop. Folding an event into one would
 * move its cursor past the hole, so each stops at its own cursor until it is
 * read from there.
 */
function holdBrokenLogs(
  app: ReinClient,
  info: ReadyInfo,
  logs: Record<ThreadId, ThreadLog>,
): Record<ThreadId, ThreadLog> {
  const before = confirmedWatch.get(app);
  if (!info.reconnected || info.followedThreads === null || before === undefined) return logs;
  const named = new Set(info.resumedFrom === null ? [] : info.followedThreads);
  let next = logs;
  for (const [threadId, log] of Object.entries(logs)) {
    if (!isLiveLog(log)) continue;
    if (named.has(threadId) && (before === null || before.has(threadId))) continue;
    // A start still in flight has no thread on the daemon to read.
    if (threadId.startsWith(LOCAL_THREAD_PREFIX) || splitThreadId(threadId).machine !== null) {
      continue;
    }
    if (next === logs) next = { ...logs };
    next[threadId] = { ...log, cached: true };
  }
  return next;
}

/** Records the set a new subscribe named: the connection follows exactly it. */
function noteSubscribed(app: ReinClient, info: ReadyInfo): void {
  // Every thread when none was named, until the daemon is told otherwise.
  if (info.followedThreads) {
    watchedKeys.set(app, info.followedThreads.join("\u0000"));
    confirmedWatch.set(app, new Set(info.followedThreads));
  } else {
    watchedKeys.delete(app);
    confirmedWatch.set(app, null);
  }
}

/**
 * Tells each connected computer which of its threads' transcripts this
 * device follows (ADR-114): the computer in front and every one in the back,
 * each its own set. A reconnect's subscribe already carries the set
 * (`followThreads`), so the replay of the gap is filtered too; this sends
 * only later changes. Every other thread's `message_delta`, `tool_call`,
 * `item_completed` and `plan` stay on its computer; summaries, turn starts
 * and ends, approvals and alerts still arrive. It runs on every store change,
 * so a set is sent before the `get_thread` of a log just added (`loadThread`
 * adds it first), and a daemon applies requests in order. Logs move with
 * their computer when another comes to the front, and both sets are checked
 * again then. An older daemon is never asked and keeps sending everything.
 */
function syncThreadWatch(): void {
  const state = getState();
  if (client) syncWatchOf(client, state.connection.status, state);
  for (const [key, entry] of background) {
    syncWatchOf(entry.client, state.elsewhere[key]?.connection.status, state);
  }
}

store.subscribe(syncThreadWatch);

/** A new thread to read whole once its computer, now in the back, is in front. */
function rereadInFront(key: MachineKey, threadId: ThreadId): void {
  const entry = background.get(key);
  if (entry?.client.threadWatch && !entry.reread.includes(threadId)) entry.reread.push(threadId);
}

/** The computer the configuration names: the machine in use, or this device's own way in. */
function envMachineKey(): MachineKey | null {
  const machine = activeMachineId();
  if (machine) return machineKeyFor(machine);
  return needsComputer(readBootConfig()) ? null : LOCAL_MACHINE;
}

function withMachineInfo(
  machines: Record<MachineKey, MachineInfo>,
  key: MachineKey,
  patch: Partial<MachineInfo> = {},
): Record<MachineKey, MachineInfo> {
  const known = machines[key];
  const machineId = machineIdOf(key);
  const named = patch.named ?? known?.named ?? false;
  // A name the computer said itself outranks one read from Connect's list,
  // which may predate it (ADR-141).
  const name =
    patch.named || !known?.named ? patch.name || known?.name || "" : known.name || patch.name || "";
  const next: MachineInfo = {
    key,
    name,
    kind:
      machineId !== null
        ? "account"
        : sshIdOf(key) !== null
          ? "ssh"
          : wslDistroOf(key) !== null
            ? "wsl"
            : "local",
    machineId,
    alwaysOn:
      patch.alwaysOn !== undefined
        ? patch.alwaysOn
        : (known?.alwaysOn ?? readAlwaysOn()[key] ?? null),
    named,
    hostName: patch.hostName !== undefined ? patch.hostName : (known?.hostName ?? null),
    renameable: patch.renameable ?? known?.renameable ?? false,
    color:
      patch.color !== undefined ? patch.color : (known?.color ?? readMachineColors()[key] ?? null),
  };
  const colorSupported = patch.colorSupported ?? known?.colorSupported;
  if (colorSupported !== undefined) next.colorSupported = colorSupported;
  if (
    known &&
    known.name === next.name &&
    known.alwaysOn === next.alwaysOn &&
    known.color === next.color &&
    known.colorSupported === next.colorSupported &&
    known.kind === next.kind &&
    (known.named ?? false) === next.named &&
    (known.hostName ?? null) === next.hostName &&
    (known.renameable ?? false) === next.renameable
  ) {
    return machines;
  }
  return { ...machines, [key]: next };
}

function defaultListThreadsFilter() {
  return {
    tabs: [],
    host: null,
    harness: null,
    search: null,
    include_snoozed: true,
    include_children: false,
    // Side chats stay in the store so their panel and a link to one still
    // work after a reload; the sidebar's partition leaves them out of the
    // rows (ADR-112). An older daemon ignores the field and has none.
    include_side_chats: true,
  };
}

/**
 * In-flight `list_threads` requests pipelined right behind `hello` +
 * `subscribe` (ADR-178), consumed by `loadThreads` / `listBackground` on
 * `ready` (or discarded on a warm resume that keeps its existing list).
 */
const prefetchedLists = new WeakMap<ReinClient, Promise<ListAnswer>>();

/** A thread list, and how many counts of unreadable threads were heard when it was asked for. */
type ListAnswer = { response: ResponseOf<"list_threads">; heard: number };

/** How often each connection said by itself how many threads it cannot read (ADR-325). */
const damagedHeard = new WeakMap<ReinClient, number>();

async function askThreadList(
  app: ReinClient,
  options?: { pipelineAfterHello: true },
): Promise<ListAnswer> {
  const heard = damagedHeard.get(app) ?? 0;
  const body = { type: "list_threads", filter: defaultListThreadsFilter() } as const;
  return { response: await (options ? app.request(body, options) : app.request(body)), heard };
}

/** The count in a list answer, or `held` where the computer said a newer one since. */
function damagedIn(app: ReinClient | null, answer: ListAnswer, held: number | null): number | null {
  if (!isLatest(app, answer)) return held;
  const { response } = answer;
  return response.type === "threads" ? (response.damaged_thread_count ?? null) : held;
}

/**
 * Another number of threads a computer cannot read, also after a repair on another
 * device (ADR-325). One that can be read again is in the list from then on, and no
 * event says so (ADR-302): the list is read.
 */
function noteDamagedCount(app: ReinClient, count: number): void {
  if (refusesNow(app)) return;
  const key = app === client ? getState().focus : clientKeys.get(app);
  if (key === undefined) return;
  damagedHeard.set(app, (damagedHeard.get(app) ?? 0) + 1);
  const held = sliceFor(key)?.damagedThreads ?? null;
  if (held === count) return;
  if (app === client) setState({ ...getState(), damagedThreads: count });
  else patchBackground(app, () => ({ damagedThreads: count }));
  if (held === null || count >= held) return;
  // Should the read not end, the next hello says the same number: the list on screen is
  // no longer one to keep (`keepList`), until one that was asked for from now on is in.
  if (app === client) listedBootId = null;
  else {
    const entry = background.get(key ?? LOCAL_MACHINE);
    if (entry?.client === app) entry.listedBoot = null;
  }
  void retryThreadList(key);
}

/** Whether a list was asked for after the last count its computer said by itself. */
const isLatest = (app: ReinClient | null, { heard }: ListAnswer): boolean =>
  app === null || (damagedHeard.get(app) ?? 0) === heard;

/**
 * What a list leaves out by what was asked, and is no less there: starts still in
 * flight, and subagents' threads, which it never names, while their history is open.
 */
function rowsBesideList(slice: MachineSlice): ThreadId[] {
  const children = Object.values(slice.threads).filter(({ thread_id: id, parent_thread_id }) => {
    const log = slice.logs[id];
    return parent_thread_id != null && log !== undefined && (log.loaded || log.loading);
  });
  return [
    ...slice.pendingCreates.map((pending) => pending.tempId),
    ...children.map((child) => child.thread_id),
  ];
}

function shouldPrefetchList(app: ReinClient): boolean {
  if (app === client) {
    return listedHostKey === null || listedBootId === null || getState().savedData !== null;
  }
  const key = clientKeys.get(app);
  const entry = key !== undefined ? background.get(key) : undefined;
  return entry !== undefined && (!entry.listed || entry.listedBoot === null);
}

function wireClient(app: ReinClient): void {
  if (wiredClients.has(app)) return;
  wiredClients.add(app);
  if (appAway) holdWhileAway(app);

  // Every subscribe on this connection names the threads its own computer
  // follows, read at that moment, so a reconnect after sleep is not replayed
  // another thread's tokens (ADR-114), wherever the computer is by then.
  app.followThreads(() => followedThreadIdsOf(app).ids);

  // Pipeline the initial thread list in the same RTT as `hello` + `subscribe`
  // whenever this connection does not already hold a live list from the
  // current daemon run (ADR-178). Warm resumes keep their list (ADR-114) and
  // skip prefetching.
  app.onHelloSent?.(() => {
    if (!shouldPrefetchList(app)) return;
    const promise = askThreadList(app, { pipelineAfterHello: true });
    void promise.catch(() => undefined);
    prefetchedLists.set(app, promise);
  });

  app.onStatus((connection) => {
    if (connection.status === "offline") prefetchedLists.delete(app);
    // Before anybody hears of the refusal: a store listener may fold the queue.
    if (deviceRefused(connection)) dropQueuedOf(app);
    // An unreachable computer's load is not shown and offers no Stop while
    // it retries; what an offline one said is stale (ADR-140).
    noteHostLoadConnection(app, connection.status === "online");
    if (connection.status === "offline") forgetHostLoad(app);
    if (app !== client) {
      const key = clientKeys.get(app);
      const entry = key === undefined ? undefined : background.get(key);
      const refusedBefore =
        key !== undefined && deviceRefused(getState().elsewhere[key]?.connection);
      patchBackground(app, (slice) => ({
        connection,
        ...(entry?.warm.length && limitThreadReads(connection)
          ? { logs: trimBackgroundWarm(slice, entry.warm) }
          : {}),
      }));
      if (connection.status === "online" && key !== undefined) leaveSleepingFront(key);
      if (key !== undefined && deviceRefused(connection) && !refusedBefore) {
        hideRefusedBackground(key, app);
        noteRefusedBy(key);
      }
      return;
    }
    if (connection.status === "online") frontSettled = true;
    setState({ ...getState(), connection });
    // A log read ahead also subscribes to every live delta. Release those
    // subscriptions when the link slows, retaining opened and pinned logs.
    if (app === client && warmOnly.length > 0 && limitThreadReads(connection)) trimWarm(0);
    // The daemon refuses this device: nothing of it is shown any more.
    if (deviceRefused(connection)) {
      hideRefusedHost(app);
      noteRefusedBy(frontKey());
    }
  });

  // Each computer's load warnings (ADR-140), kept by computer.
  wireHostLoad(app, () => machineOfClient(app));

  // The daemon learnt of a release after its hello (ADR-138): what that
  // computer can update to is kept current, wherever it is.
  app.onHostUpdateAvailable((version) => {
    const next = (selfUpdate: SelfUpdate | null): SelfUpdate | null =>
      withAvailableVersion(selfUpdate, { version });
    const at = Date.now();
    if (app !== client) {
      patchBackground(app, (slice) =>
        slice.selfUpdate ? { selfUpdate: next(slice.selfUpdate), selfUpdateAt: at } : null,
      );
      return;
    }
    const state = getState();
    if (!state.selfUpdate) return;
    setState({ ...state, selfUpdate: next(state.selfUpdate), selfUpdateAt: at });
  });

  // Thread groups was turned on or off on that computer (ADR-145): its rows
  // list in or out of their groups at once, on every device.
  app.onThreadGroupsChanged((enabled) => {
    if (app !== client) {
      patchBackground(app, (slice) =>
        slice.threadGroups === null ? null : { threadGroups: enabled },
      );
      return;
    }
    const state = getState();
    if (state.threadGroups !== null && state.threadGroups !== enabled) {
      setState({ ...state, threadGroups: enabled });
    }
  });
  app.onThreadMovesChanged?.((enabled) => {
    if (app !== client) {
      patchBackground(app, (slice) =>
        slice.threadMoves === null ? null : { threadMoves: enabled },
      );
      return;
    }
    const state = getState();
    if (state.threadMoves !== null && state.threadMoves !== enabled) {
      setState({ ...state, threadMoves: enabled });
    }
  });
  app.onDamagedThreadsChanged?.((count) => noteDamagedCount(app, count));
  // Another device changed this computer's colour (ADR-150).
  app.onMachineAppearance((appearance) => noteMachineColor(app, appearance.color));

  app.onEvent((envelope) => {
    if (refusesNow(app)) return;
    enqueueEvent(envelope, app);
    const key = clientKeys.get(app);
    // The computer was renamed, from any device (ADR-141).
    if (
      key !== undefined &&
      envelope.event.type === "hosts_changed" &&
      envelope.event.computer_name
    ) {
      noteComputerName(key, envelope.event.computer_name);
    }
    if (key !== undefined) for (const listener of [...anyEventListeners]) listener(envelope, key);
    if (app !== client) return;
    // A planned native rewind can still be refused when the next session
    // starts. The daemon journals that moment; say it once, live, and let a
    // replay fold the event without repeating the news.
    noticeRewindFallback(envelope);
    for (const listener of appEventListeners) listener(envelope);
  });

  app.onReady((info) => {
    // A replay for the features bound to the front (`focusMachine`): this
    // connection already answered, and its list is already here. Its load
    // too: the replayed hello's would undo a newer push (ADR-140).
    if (replayingReady) return;
    // It accepts this device: what was hidden of it may be used from here on.
    const answered = app === client ? frontKey() : (clientKeys.get(app) ?? LOCAL_MACHINE);
    reachedBy.set(app, {
      target: cacheTargetFor(answered),
      hostKey: hostKeyFor(info.journalId ?? null, info.daemonMachineId),
    });
    noteAccepted(answered);
    noteOwner(app, answered, info);
    sayWhoseRepliesAre(app);
    noteHostLoad(app, machineOfClient(app), info.hostLoad ?? null);
    if (app !== client) {
      backgroundReady(app, info);
      return;
    }
    // The subscribe already replayed the gap of the threads it named: those
    // logs only fold it, before anything asks for a range again (ADR-297).
    const shown = getState();
    const unbroken = unbrokenLogs(app, info, frontReady, shown.logs);
    const logs = holdBrokenLogs(app, info, shown.logs);
    noteSubscribed(app, info);
    if (logs !== shown.logs) setState({ ...shown, logs });
    if (info.reconnected && info.resumedFrom !== null) flushEvents();
    // The list on screen is this daemon's own, read since it last started,
    // and the subscribe replayed every event since it was read, every summary
    // change included: a warm resume keeps it instead of reading up to 1,000
    // summaries again (ADR-114). A cold start, a skipped gap, another
    // computer or a restarted daemon (whose restore re-read fields such as a
    // branch without journaling them) reads it. So does another number of
    // unreadable threads: one that was repaired came into the list without an
    // event (ADR-302). These marks are the front's own; a computer in the back
    // keeps its own (`backgroundReady`).
    const keepList =
      info.resumedFrom !== null &&
      !info.snapshotRequired &&
      getState().savedData === null &&
      getState().damagedThreads === (info.damagedThreads ?? null) &&
      listedHostKey !== null &&
      listedHostKey === liveHostKey &&
      savedKeyOf(answered, info) === liveHostKey &&
      info.daemonBootId !== null &&
      listedBootId === info.daemonBootId;
    frontReady = info;
    adoptLiveHost(info);
    const state = getState();
    setState({
      ...state,
      ...readyFields(state, info),
      connection: { ...state.connection, error: null },
    });
    noteMachineHello(app, info);
    const reached = machineIdOf(clientKeys.get(app) ?? null);
    for (const listener of [...readyListeners]) {
      listener({ machineId: reached, daemonMachineId: info.daemonMachineId });
    }
    noteMachineReady(getState().focus ?? LOCAL_MACHINE);
    // Queue rows are keyed by the daemon's revision counter, which starts over
    // with a new daemon: a reconnect reads them again, and any answer replaces
    // the ones kept on screen meanwhile (ADR-297).
    setState({ ...getState(), queues: outdatedQueues(getState().queues) });
    // An Undo offered before the connection dropped was planned from the old
    // list; the list is re-seeded now, so it is withdrawn rather than replayed
    // over whatever the daemon says the threads look like.
    resetThreadUndo();
    syncThreadWatch();
    if (keepList) prefetchedLists.delete(app);
    // Nothing of what was read before counts any more: the end of the conversation on
    // screen is asked for ahead of the list, which can be long (ADR-325).
    const route = getState().ui.route;
    if (info.snapshotRequired && route.kind === "thread" && getState().logs[route.threadId]?.loaded)
      void loadThread(route.threadId, 0, { fresh: true });
    void (keepList ? keepThreadList() : loadThreads()).then(() => {
      // Another computer came to the front meanwhile: this one's logs are
      // caught up when it is back.
      if (app !== client) return;
      const current = getState();
      const catchUp = (threadId: ThreadId, log: ThreadLog) => {
        // A log that is not live catches up from a confirmed cursor, or whole. When the
        // daemon skipped the gap, no log can follow on from its own cursor, so each is
        // marked to be rebuilt (`outdatedLogs`, ADR-094).
        if (log.cached) void catchUpLog(threadId, log);
        // One that is live was read since then.
        else if (info.snapshotRequired) return;
        // It has the whole gap already, and is still live.
        else if (unbroken.has(threadId) && isLiveLog(log)) return;
        // A live log asks for the gap since its last event on this journal.
        else if (info.reconnected && log.loaded) void loadThread(threadId, log.nextSeq);
      };
      // Request the visible conversation before older tabs can fill the link.
      const visible = current.ui.route.kind === "thread" ? current.ui.route.threadId : null;
      if (visible !== null) {
        const log = current.logs[visible];
        if (log?.loaded || log?.cached) catchUp(visible, log);
        else if (hasOnlyRows(log) && mayHaveSavedLog(visible)) ensureThread(visible);
        else void loadThread(visible, log?.nextSeq ?? 0);
      }
      for (const [threadId, log] of Object.entries(current.logs)) {
        if (threadId !== visible) catchUp(threadId, log);
      }
    });
  });
}

/**
 * Queue rows from before a reconnect: still shown, and older than any answer.
 * An edit or a removal pressed on one is the daemon's to refuse.
 */
function outdatedQueues(queues: Record<ThreadId, ThreadQueue>): Record<ThreadId, ThreadQueue> {
  return Object.fromEntries(
    Object.entries(queues).map(([threadId, queue]) => [threadId, { ...queue, revision: -1 }]),
  );
}

/**
 * Brings a computer's queue rows in step with its list, once it has it again
 * after a (re)connect: rows of threads with nothing waiting go, and the rest
 * are read. In the background only the threads held there have rows to show.
 */
function refreshQueues(key: MachineKey | null): void {
  const slice = sliceFor(key);
  if (!slice) return;
  const front = key === getState().focus;
  const waiting = (threadId: ThreadId) => (slice.threads[threadId]?.queued_count ?? 0) > 0;
  const gone = Object.entries(slice.queues).filter(
    ([threadId, queue]) => queue.revision < 0 && !waiting(threadId),
  );
  if (gone.length > 0) {
    patchMachine(key, (current) => {
      const queues = { ...current.queues };
      for (const [threadId] of gone) delete queues[threadId];
      return { queues };
    });
  }
  for (const threadId of Object.keys(slice.threads)) {
    if (!waiting(threadId)) continue;
    if (front || slice.logs[threadId] || slice.queues[threadId]) {
      void loadThreadQueue(idOn(key, threadId));
    }
  }
}

/**
 * Open logs after the daemon skipped the gap: also what one restored from an
 * older backup answers, whose journal ends below this device's cursor. Neither
 * a cursor nor what is above it means anything then, so each stops taking
 * events and is read again whole. The rows' sequences go too ({@link
 * mergeThreadList} would keep a row the restored daemon never had). A read of
 * `app` still under way is over: its answer is not used ({@link loadThread}).
 */
function outdatedLogs(
  app: ReinClient,
  logs: Record<ThreadId, ThreadLog>,
): Record<ThreadId, ThreadLog> {
  readsOutdated.set(app, (readsOutdated.get(app) ?? 0) + 1);
  return Object.fromEntries(
    Object.entries(logs).map(([threadId, log]) => {
      const { held: _held, heldOverflow: _overflow, ...rest } = log;
      const settled = log.loading ? { ...rest, loading: false } : log;
      return [
        threadId,
        log.loaded ? { ...settled, cached: true, truncated: true } : { ...settled, nextSeq: 0 },
      ];
    }),
  );
}

/** How often each connection's daemon came back without the events between. */
const readsOutdated = new WeakMap<ReinClient, number>();

/** What a hello says about the daemon, as connection fields. */
function readyFields(
  state: Pick<AppState, "hostSwitches">,
  info: ReadyInfo,
): Partial<MachineSlice> {
  return {
    ...hostsFrom(state, info.hosts, info.daemonMachineId),
    serverVersion: info.serverVersion,
    managedPolicy: info.managedPolicy ?? null,
    selfUpdate: info.selfUpdate,
    selfUpdateAt: Date.now(),
    localHostId: info.localHostId,
    daemonTimezone: info.daemonTimezone || null,
    threadLifecycle: info.threadLifecycle,
    continueAfterRestart: info.continueAfterRestart ?? null,
    threadGroups: info.threadGroups ?? null,
    ungroupMembers: info.ungroupMembers ?? false,
    threadMoves: info.threadMoves ?? null,
    damagedThreads: info.damagedThreads ?? null,
    daemonBootId: info.daemonBootId,
    daemonMachineId: info.daemonMachineId,
  };
}

/**
 * Remembers what a hello says about its computer: whether it is usually on
 * (kept on this device for when it cannot be reached) and its name. Call after
 * readyFields on either connection: the name listener looks up the local
 * daemon's account id, which this very hello may have supplied or changed.
 */
function noteMachineHello(app: ReinClient, info: ReadyInfo): void {
  const key = clientKeys.get(app);
  if (key === undefined) return;
  const alwaysOn = info.alwaysOn ?? null;
  if (alwaysOn !== null) writeAlwaysOn(key, alwaysOn);
  const state = getState();
  const local = key === LOCAL_MACHINE;
  const hostName = info.hosts.find((host) => host.host_id === info.localHostId)?.name ?? null;
  // The computer names itself (ADR-141); an older daemon doesn't, and this
  // device's own computer is then named after its host.
  const computerName = info.computerName ?? null;
  const name = computerName ?? (local ? hostName : null);
  // An older daemon keeps no colour: what this device remembers stands.
  const colorSupported = info.machineAppearance ?? false;
  const color = colorSupported ? (info.appearance?.color ?? null) : undefined;
  if (color !== undefined) writeMachineColor(key, color);
  const machines = withMachineInfo(state.machines, key, {
    ...(alwaysOn !== null ? { alwaysOn } : {}),
    ...(name ? { name } : {}),
    ...(computerName ? { named: true } : {}),
    hostName,
    renameable: computerName !== null,
    ...(color !== undefined ? { color } : {}),
    colorSupported,
  });
  if (machines !== state.machines) setState({ ...state, machines });
  if (computerName) tellComputerNamed(key, computerName);
}

export { onComputerNamed } from "./computerNamed";

/**
 * Takes the name a connected computer says it has now (ADR-141): its answer
 * to a rename, or a `hosts_changed` that carries it.
 */
export function noteComputerName(key: MachineKey, name: string): void {
  if (!name) return;
  const state = getState();
  const machines = withMachineInfo(state.machines, key, { name, named: true });
  if (machines !== state.machines) setState({ ...state, machines });
  tellComputerNamed(key, name);
}

/**
 * Takes a rename rein-connect pushed (ADR-141). It is newer than anything
 * read before it, so it replaces even a name the computer said: the
 * computer takes the same name when it next connects.
 */
export function noteMachineRenamed(key: MachineKey, name: string): void {
  const state = getState();
  if (!state.machines[key] || !name) return;
  const machines = withMachineInfo(state.machines, key, { name, named: true });
  if (machines !== state.machines) setState({ ...state, machines });
}

/** Shows and remembers the colour a computer now wears. */
function noteMachineColor(app: ReinClient, color: MachineColor | null): void {
  const key = clientKeys.get(app);
  if (key === undefined) return;
  writeMachineColor(key, color);
  const state = getState();
  const machines = withMachineInfo(state.machines, key, { color });
  if (machines !== state.machines) setState({ ...state, machines });
}

/**
 * Gives a connected computer a colour, or takes it away (ADR-150). The
 * colour is saved on its daemon, so every device shows it.
 */
export async function setMachineColor(
  key: MachineKey,
  color: MachineColor | null,
): Promise<{ ok: true } | { ok: false; error: string }> {
  const app = clientFor(key);
  if (!app) return { ok: false, error: i18n.t("shell:machineColors.offline") };
  try {
    const response = await app.request({
      type: "set_machine_appearance",
      appearance: { color },
    });
    noteMachineColor(app, response.appearance.color);
    return { ok: true };
  } catch (error) {
    const proto = toProtoError(error);
    return { ok: false, error: proto.hint ?? proto.message };
  }
}

/**
 * Whether the start is over: the computer in front answered once, or the
 * person moved to another one. Until then a computer that is often offline
 * does not hold the app (T3's rule, ADR-115).
 */
let frontSettled = false;

/**
 * At start, the computer in front may be one that is often offline (a laptop
 * that sleeps) and is not answering. The first other computer that does comes
 * to the front instead, so the app opens on threads that are live, unless the
 * person is reading one of the sleeping computer's threads.
 */
function leaveSleepingFront(answered: MachineKey): void {
  if (frontSettled) return;
  const state = getState();
  const front = state.focus;
  if (front === null || front === answered) return;
  if (state.connection.status === "online") {
    frontSettled = true;
    return;
  }
  if (state.machines[front]?.alwaysOn !== false) return;
  if (state.ui.route.kind === "thread" || state.ui.newThreadOpen) return;
  frontSettled = true;
  focusMachine(answered);
}

/** Changes one background computer's copy of the connection fields. */
function patchBackground(
  app: ReinClient,
  patch: (slice: MachineSlice) => Partial<MachineSlice> | null,
): void {
  const key = clientKeys.get(app);
  if (key === undefined || background.get(key)?.client !== app) return;
  const state = getState();
  const slice = state.elsewhere[key];
  if (!slice) return;
  const changes = patch(slice);
  if (!changes) return;
  setState({ ...state, elsewhere: { ...state.elsewhere, [key]: { ...slice, ...changes } } });
}

/** A computer in the background answered: its hosts, then its own list. */
function backgroundReady(app: ReinClient, info: ReadyInfo): void {
  const key = clientKeys.get(app);
  const entry = key === undefined ? undefined : background.get(key);
  if (key === undefined || !entry || entry.client !== app) return;
  const state = getState();
  // Logs the subscribe brought up to date stay live, as in front (ADR-297).
  const unbroken = unbrokenLogs(app, info, entry.ready, state.elsewhere[key]?.logs ?? {});
  noteSubscribed(app, info);
  // A warm resume keeps the list held for this computer, as the front does
  // (ADR-114), by this computer's own marks: the list was read from this
  // same daemon run, and the subscribe replayed every summary change since.
  // The front's list and marks are not this computer's, and are left alone.
  const previous = entry.ready;
  const hostKey = savedKeyOf(key, info);
  const previousHostKey = previous === null ? null : savedKeyOf(key, previous);
  const savedHostKey = state.elsewhere[key]?.savedData?.hostKey ?? null;
  // Rows and seqs held from another journal (or daemon) never outlive it
  // (ADR-094): the list merge keeps rows whose seq is above the new head
  // (ADR-204), and another journal's seqs mean nothing against it. The front
  // does the same in `adoptLiveHost`.
  const otherJournal =
    (previous !== null && previousHostKey !== hostKey) ||
    (savedHostKey !== null && savedHostKey !== hostKey);
  const keepList =
    info.resumedFrom !== null &&
    !info.snapshotRequired &&
    entry.listed &&
    state.elsewhere[key]?.savedData === null &&
    state.elsewhere[key].damagedThreads === (info.damagedThreads ?? null) &&
    previous !== null &&
    hostKey !== null &&
    previousHostKey === hostKey &&
    info.daemonBootId !== null &&
    entry.listedBoot === info.daemonBootId;
  entry.ready = info;
  const scope = { target: cacheTargetFor(key), hostKey };
  entry.savedPass = passForSaves(key, scope.target, hostKey);
  if (entry.saved.refused) entry.saved = newSavedMarks();
  if (info.historyReplaced) dropSavedLogs(key, hostKey, entry.savedPass);
  noteWorkOf(key, scope.target, hostKey);
  if (!keepList) {
    entry.listed = false;
    entry.listedBoot = null;
  }
  if (info.snapshotRequired) noteTurnGap(key, sliceFor(key)?.logs ?? {});
  if (otherJournal) {
    entry.opened = [];
    entry.warm = [];
    entry.reread = [];
    patchBackground(app, dropSliceView);
  }
  patchBackground(app, (slice) => ({
    ...readyFields(state, info),
    connection: { ...slice.connection, error: null },
    queues: outdatedQueues(slice.queues),
    // Any other log kept from when it was in front may stop short of what
    // the daemon skipped: it catches up when it is in front again. Marked
    // before the replay is folded, so its cursor stays where it was.
    logs: info.snapshotRequired
      ? outdatedLogs(app, slice.logs)
      : Object.fromEntries(
          Object.entries(slice.logs).map(([threadId, log]) => [
            threadId,
            info.reconnected && !unbroken.has(threadId) ? { ...log, cached: log.loaded } : log,
          ]),
        ),
    ...(info.snapshotRequired ? { threadSeqs: {} } : {}),
    ...(keepList ? { loadingThreads: false, threadsError: null, lastSyncAt: Date.now() } : {}),
  }));
  noteMachineHello(app, info);
  syncThreadWatch();
  if (unbroken.size > 0) flushEvents();
  if (keepList) {
    prefetchedLists.delete(app);
    refreshQueues(key);
  } else void listBackground(key, app);
  noteMachineReady(key);
}

/**
 * A background computer's copy emptied of another journal's threads, as
 * `dropShownView` empties the front's: optimistic rows of starts still in
 * flight stay.
 */
function dropSliceView(slice: MachineSlice): Partial<MachineSlice> {
  const threads: Record<ThreadId, ThreadSummary> = {};
  const logs: Record<ThreadId, ThreadLog> = {};
  for (const pending of slice.pendingCreates) {
    const optimistic = slice.threads[pending.tempId];
    if (optimistic) threads[pending.tempId] = optimistic;
    const log = slice.logs[pending.tempId];
    if (log) logs[pending.tempId] = log;
  }
  return {
    threads,
    threadSeqs: {},
    logs,
    queues: {},
    damagedThreads: null,
    daemonBootId: null,
    savedData: null,
    lastSyncAt: null,
    loadingThreads: true,
  };
}

/** Reads one computer's list again, wherever it is. A failure is said where the list is. */
export async function retryThreadList(key: MachineKey | null): Promise<void> {
  if (key === getState().focus) await loadThreads();
  else if (key !== null) {
    const entry = background.get(key);
    if (entry) await listBackground(key, entry.client);
  }
}

/** Reads a background computer's thread list into its copy. */
async function listBackground(key: MachineKey, app: ReinClient): Promise<void> {
  const forBoot = background.get(key)?.ready?.daemonBootId ?? null;
  const scope = saveScopeOf(key);
  patchBackground(app, (slice) =>
    slice.threadsError ? { threadsError: null, loadingThreads: true } : null,
  );
  try {
    const prefetched = prefetchedLists.get(app);
    if (prefetched) prefetchedLists.delete(app);
    const answer = await (prefetched ?? askThreadList(app));
    if (refusesNow(app)) return;
    // Opened meanwhile: the list is still the one this computer waits for.
    if (app === client) applyFrontList(answer, scope.hostKey, forBoot);
    else applyBackgroundList(app, answer, forBoot);
  } catch (error) {
    listFailed(app, error);
  }
}

/** Says on whichever copy the computer has now that its list could not be read. */
function listFailed(app: ReinClient, error: unknown): void {
  const failed = { loadingThreads: false, threadsError: toProtoError(error) };
  if (app === client) setState({ ...getState(), ...failed });
  else patchBackground(app, () => failed);
}

/**
 * Puts a list `app` answered into its background copy, if `app` is still a
 * computer kept in the background. `forBoot` is the daemon run it was asked
 * of. Returns whether it was applied.
 */
function applyBackgroundList(app: ReinClient, answer: ListAnswer, forBoot: string | null): boolean {
  const { response } = answer;
  if (response.type !== "threads") return false;
  const key = clientKeys.get(app);
  const entry = key === undefined ? undefined : background.get(key);
  if (key === undefined || !entry || entry.client !== app) return false;
  // As in `loadThreads` (ADR-204): earlier events first, then the list,
  // keeping newer and unchanged rows.
  flushEvents();
  // Marked before the rows land: what waits for the list hears of it by them.
  entry.listed = true;
  // Read from the daemon run now live; otherwise the next resume reads it again.
  const isFresh = forBoot === entry.ready?.daemonBootId && isLatest(app, answer);
  entry.listedBoot = isFresh ? forBoot : null;
  patchBackground(app, (slice) => ({
    threads: mergeThreadList(
      slice.threads,
      slice.threadSeqs,
      response.threads,
      response.head_seq,
      rowsBesideList(slice),
    ),
    damagedThreads: damagedIn(app, answer, slice.damagedThreads),
    loadingThreads: false,
    threadsError: null,
    lastSyncAt: Date.now(),
    savedData: null,
  }));
  refreshQueues(key);
  void saveBackground(key, entry);
  return true;
}

/**
 * Saves a background computer's list and open logs, so the next start shows
 * them at once (ADR-094): when its list is read, every so often while it
 * changes, and when the page is hidden ({@link saveBackgrounds}). Only its own
 * live list is written, and never for a computer added over SSH.
 */
async function saveBackground(
  key: MachineKey,
  entry: BackgroundMachine,
  { periodic = false }: { periodic?: boolean } = {},
): Promise<void> {
  const cache = cacheFor(key);
  const info = entry.ready;
  const slice = getState().elsewhere[key];
  if (!cache || !info || !slice || !entry.listed) return;
  const { target, hostKey } = saveScopeOf(key);
  if (hostKey === null || !entry.savedPass || signedOutElsewhere()) return;
  await writeSaved(
    cache,
    entry.saved,
    {
      target,
      hostKey,
      machineId: info.daemonMachineId ?? machineIdOf(key),
      pass: entry.savedPass,
      cursor: entry.client.cursor(),
      slice,
      warm: entry.warm,
    },
    periodic,
  );
}

/** What a background computer's saves are kept under: its target and its hello's journal. */
function saveScopeOf(key: MachineKey): { target: string | null; hostKey: string | null } {
  const info = background.get(key)?.ready;
  return {
    target: cacheTargetFor(key),
    hostKey: info ? savedKeyOf(key, info) : null,
  };
}

type SavedHost = NonNullable<Awaited<ReturnType<ThreadCache["loadTarget"]>>>;

/** How long a saved list already read waits for the others' (ADR-297). */
const SAVED_LISTS_WAIT_MS = 150;
/** Saved lists still being read, and what shows the ones that were. */
let savedReads = 0;
let savedShows: Array<() => void> = [];
let savedShowTimer: ReturnType<typeof setTimeout> | null = null;

function showSavedLists(): void {
  if (savedShowTimer !== null) clearTimeout(savedShowTimer);
  savedShowTimer = null;
  for (const show of savedShows.splice(0)) show();
}

/**
 * A background computer's saved list, shown while it connects; its cursor
 * seeds the subscribe. Computers kept together (a launch) are read one after
 * another and shown in one go, so the merged list moves once for all of them.
 */
async function showSavedBackground(key: MachineKey, app: ReinClient): Promise<CursorSeed | null> {
  const cache = cacheFor(key);
  const target = cacheTargetFor(key);
  if (!cache || target === null) return null;
  savedReads += 1;
  let saved: SavedHost | null;
  try {
    saved = await cache.loadTarget(target, ownerOf(key) ?? target);
  } catch {
    saved = null;
  } finally {
    savedReads -= 1;
  }
  if (saved) {
    const found = saved;
    savedShows.push(() => showSavedOf(key, app, target, found));
  }
  if (savedReads === 0) showSavedLists();
  else if (saved) savedShowTimer ??= setTimeout(showSavedLists, SAVED_LISTS_WAIT_MS);
  return saved ? seedOf(saved) : null;
}

/** The cursor a saved list goes on from, with the daemon run that issued it. */
function seedOf({ journalId, cursor, bootId }: SavedHost): CursorSeed | null {
  return journalId ? { journalId, seq: cursor, ...(bootId ? { bootId } : {}) } : null;
}

/** Puts a computer's saved list on its own copy, or in front if it came there meanwhile. */
function showSavedOf(key: MachineKey, app: ReinClient, target: string, found: SavedHost): void {
  if (app === client) {
    showSavedInFront(app, target, found);
    return;
  }
  // It refused this device while the list was read.
  if (keptDataAccess(key) !== "use") return;
  const info = background.get(key)?.ready;
  // Its hello named another journal since: those rows are not its own (ADR-094).
  if (info && savedKeyOf(key, info) !== found.hostKey) return;
  const state = getState();
  patchBackground(app, (slice) => {
    // Its own list already arrived.
    if (slice.lastSyncAt !== null && slice.savedData === null) return null;
    const threads: Record<ThreadId, ThreadSummary> = {};
    for (const summary of found.threads) threads[summary.thread_id] = summary;
    return {
      ...hostsFrom(state, found.hosts, found.machineId),
      threads,
      threadSeqs: found.threadSeqs,
      localHostId: slice.localHostId ?? found.localHostId,
      loadingThreads: false,
      threadsError: null,
      lastSyncAt: found.savedAt,
      savedData: { savedAt: found.savedAt, hostKey: found.hostKey },
    };
  });
}

/**
 * The saved-threads store for `key`'s threads: none for a computer added over
 * SSH, whose threads are never read from or written to this device (ADR-142),
 * whether it is in front or in the background. A save is keyed by the
 * daemon's journal, so without this a background list or a transcript in
 * front would still reach it, and outlive Remove.
 */
function cacheFor(key: MachineKey | null): ThreadCache | null {
  if (sshIdOf(key) !== null || keptDataAccess(key ?? LOCAL_MACHINE) !== "use") return null;
  return savedThreads();
}

/** The saved-threads store for the connection in front (see {@link cacheFor}). */
function frontCache(): ThreadCache | null {
  return cacheFor(frontKey());
}

/** The computer the client in front belongs to. */
function frontKey(): MachineKey {
  return (client && clientKeys.get(client)) ?? getState().focus ?? LOCAL_MACHINE;
}

/**
 * Forgets what this device saved of `key`'s daemon, by the journal its hello
 * named: Remove on a computer added over SSH leaves nothing of it behind,
 * whatever an older build saved (ADR-142).
 */
export async function forgetSavedThreadsOf(key: MachineKey): Promise<void> {
  endRefusals((target) => target === key);
  // What a page keeps of it in memory goes as well (`pageOwner.ts`).
  tellThreadsForgotten((target) => target === keptDataTarget(key));
  const info = key === getState().focus ? frontReady : background.get(key)?.ready;
  if (!info) return;
  const hostKey = savedKeyOf(key, info);
  if (hostKey !== null) await forgetSavedHost(hostKey);
}

/**
 * The saved host a client's chat images are kept under (ADR-297): the journal
 * its threads are saved by, known from its hello or, before one, from the saved
 * list on screen. None for a computer added over SSH, for the demo, and for
 * this device's own daemon, whose files are already here.
 */
function imageHostOf(app: object): string | null {
  const key = clientKeys.get(app as ReinClient);
  if (key === undefined || !cacheFor(key) || cacheTargetFor(key) === null) return null;
  if (app === client) return liveHostKey ?? viewHostKey;
  const entry = background.get(key);
  if (entry?.client !== app) return null;
  const info = entry.ready;
  return info ? savedKeyOf(key, info) : (getState().elsewhere[key]?.savedData?.hostKey ?? null);
}

/** The daemon key of a computer the shell added over SSH; the sync of computers says. */
const sshDaemonKeys = new Map<MachineKey, string>();
export function noteSshDaemonKey(key: MachineKey, daemonKey: string): void {
  sshDaemonKeys.set(key, daemonKey);
}

/**
 * What proves which computer `key` leads to (`keptComputers.ts`): what this device
 * pinned, never what a hello says. Empty for a daemon at an address, which nothing
 * proves. Null while a pairing is being made, and in the demo and mock sessions,
 * whose computer is no other's.
 */
export function proofsOf(key: MachineKey): Proofs | null {
  if (isDemoMode()) return null;
  const config = readBootConfig();
  if (config.mock) return null;
  const machine = machineIdOf(key);
  const target = cacheTargetFor(key);
  const daemonKey = machine
    ? remoteDescriptor(machine)?.daemonNoiseKey
    : target?.startsWith("paired:")
      ? target.slice("paired:".length)
      : sshDaemonKeys.get(key);
  const proven = daemonKey ? [`key:${daemonKey.toLowerCase()}`] : [];
  if (target !== null) return [target, ...proven];
  if (key !== LOCAL_MACHINE) return [key, ...proven];
  if (config.localSecure) return null;
  // The desktop's shell dials its own user's daemon and no other (ADR-261).
  if (localDaemonShell() === null) return [];
  return [config.wslPrimary ? wslMachineKey(config.wslPrimary) : "own"];
}

/**
 * What the words kept for `key`'s computer go under (`keptHost.ts`, ADR-323): known
 * before it answers, and the same after. Only a daemon at an address has to answer
 * first. Null while nothing is known.
 */
function ownerOf(key: MachineKey): string | null {
  const app = key === (getState().focus ?? frontKey()) ? client : background.get(key)?.client;
  const had = app ? ownerBy.get(app) : undefined;
  if (had !== undefined) return had;
  const proofs = proofsOf(key);
  if (proofs === null || (proofs.length === 0 && !app)) return null;
  const owner = proofs.length > 0 ? ownerFor(proofs) : ((app && unprovenOwners.get(app)) ?? null);
  if (app && owner !== null) ownerBy.set(app, owner);
  return owner;
}

/**
 * What this device keeps of the computer behind `key` goes under, from its hello:
 * threads, images and unsaved work. A daemon that names no journal has another owner
 * with each hello, so there its own name has to do.
 */
function savedKeyOf(
  key: MachineKey,
  info: Pick<ReadyInfo, "journalId" | "daemonMachineId">,
): string | null {
  const daemon = hostKeyFor(info.journalId ?? null, info.daemonMachineId);
  if (daemon === null) return null;
  const owner = ownerOf(key) ?? "";
  return savedKeyFor(daemon, owner.startsWith("once:") ? daemon : owner);
}

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("storage", ({ key }) => {
    if (key === null || key === KEPT_COMPUTERS_KEY) ownerBy = new WeakMap();
  });
}

/**
 * Notes the computer that just answered. At an address any computer can: its journal
 * tells it apart there, and is no proof anywhere else. Without one, each hello can
 * be another computer's: its words go under a name nothing else ever gets, and are
 * offered from the next hello on.
 */
function noteOwner(app: ReinClient, key: MachineKey, info: ReadyInfo): void {
  const proofs = proofsOf(key);
  ownerBy = new WeakMap();
  if (proofs === null) return;
  const own = info.hosts.find(({ host_id }) => host_id === info.localHostId);
  const hosts = [info.localHostId, ...info.hosts.map(({ host_id }) => host_id)];
  const about = {
    way: key,
    name: getState().machines[key]?.name || (own?.name ?? ""),
    hosts: hosts.filter((host) => host !== null),
    after: accountMark(),
  };
  if (proofs.length > 0) {
    noteKeptComputer(proofs, about);
    return;
  }
  const named = info.journalId ? `journal:${info.journalId}` : `once:${newStartId()}`;
  unprovenOwners.set(app, named);
  noteKeptComputer(proofs, about, { named });
}

/** Words typed while a thread was starting go under its real id, on its own computer. */
function moveStartedDraft(
  key: MachineKey | null,
  host: HostId,
  tempId: ThreadId,
  threadId: ThreadId,
): void {
  const way = key ?? getState().focus ?? frontKey();
  const owner = ownerOf(way);
  if (owner !== null) meetThread(way, host, threadId, owner);
  // Another computer can have come to the front since the words were typed, and a plain id
  // is one of its threads.
  const isInFront = way === (getState().focus ?? frontKey());
  const to = isInFront || owner === null ? threadId : scopedThreadId(way, threadId);
  moveLocalThreadDraft(host, tempId, to);
}

/** The owners whose words can be reached now: on a computer that is connected and accepts this device. */
export function reachableOwners(state: AppState = getState()): string[] {
  return connectedMachines(state)
    .filter((key) => keptDataAccess(key) === "use")
    .map(ownerOf)
    .filter((owner) => owner !== null);
}

/** The computers this app is connected to: what proves each, and its hosts' names. */
export function namedComputers(
  state: AppState = getState(),
): { key: MachineKey; owner: string | null; proofs: Proofs; hosts: string[] }[] {
  return connectedMachines(state).map((key) => {
    const slice = sliceFor(key, state);
    const owner = ownerOf(key);
    const proofs = proofsOf(key) ?? [];
    // Only for its place in the account's list: this computer's own daemon, or the
    // one this page came from, is believed about that. No other one is.
    const isOwn =
      wslDistroOf(key) !== null ||
      (key === LOCAL_MACHINE && hasLocalDaemon() && cacheTargetFor(key) === null);
    const entry = isOwn && slice?.daemonMachineId ? machineKeyFor(slice.daemonMachineId) : null;
    return {
      key,
      owner,
      proofs: [...new Set([...proofs, owner, entry])].filter((proof) => proof !== null),
      hosts: [
        ...new Set([
          ...(slice?.localHostId ? [slice.localHostId] : []),
          ...Object.keys(slice?.hosts ?? {}),
        ]),
      ],
    };
  });
}

/** Notes what is known of the computer whose words `owner` names. */
function rememberOwner(owner: string): void {
  const known = namedComputers().find((computer) => computer.owner === owner);
  const proofs = known ? proofsOf(known.key) : null;
  // One at an address was noted at its hello, before it had a name.
  if (!known || !proofs || proofs.length === 0) return;
  const name = getState().machines[known.key]?.name ?? "";
  rememberComputer(proofs, { way: known.key, name, hosts: known.hosts, after: accountMark() });
}

setKeptHosts({
  ofThread: (host, threadId, machine) => {
    const state = getState();
    const has = (key: MachineKey) => sliceFor(key, state)?.threads?.[threadId]?.host === host;
    // The computer in front comes first: its threads are on screen.
    const key = machine ?? connectedMachines(state).find(has);
    return key === undefined ? null : ownerOf(key);
  },
  ofComputer: (machine) => ownerOf(machine ?? getState().focus ?? frontKey()),
  ofClient: (app) => {
    const key = clientKeys.get(app as ReinClient);
    return key === undefined ? null : ownerOf(key);
  },
  front: () => getState().focus ?? frontKey(),
  countOf: (host, threadId) => {
    const state = getState();
    return connectedMachines(state).filter(
      (key) => sliceFor(key, state)?.threads?.[threadId]?.host === host,
    ).length;
  },
  mayTake: (owner, at) => mayBeFor(owner, at, hereSince()),
  hasThread: (app, threadId) => {
    const key = clientKeys.get(app as ReinClient) ?? null;
    return key !== null && listIsLive(key) && sliceFor(key)?.threads[threadId] !== undefined;
  },
  remember: rememberOwner,
});

setImageHost(imageHostOf);
/** Where each computer's data was last found to be kept. */
const keptTargets = new Map<MachineKey, string>();
setKeptDataTarget((key) => {
  try {
    const target = cacheTargetFor(key) ?? key;
    keptTargets.set(key, target);
    return target;
  } catch {
    // Storage does not say which computer is in use: as it was before.
    return keptTargets.get(key) ?? key;
  }
});
setKnownComputers(() =>
  Object.values(getState().machines).flatMap(({ key, name }) => {
    const target = cacheTargetFor(key);
    return target === null ? [] : [{ target, name, host: sliceFor(key)?.localHostId ?? null }];
  }),
);

/** Where a computer's threads are saved on this device (ADR-094). */
function cacheTargetFor(key: MachineKey): string | null {
  if (isDemoMode()) return null;
  const config = readBootConfig();
  if (config.mock) return null;
  const machine = machineIdOf(key);
  if (machine) return `machine:${machine}`;
  // A computer added over SSH is never this device's own pairing; its
  // threads are not saved here (ADR-142). Nor is a WSL distribution, whose key
  // names it already.
  if (sshIdOf(key) !== null || wslDistroOf(key) !== null) return null;
  if (config.pairing) return null;
  if (config.localSecure) {
    const pin = pinnedDaemonKey();
    return pin ? `paired:${pin}` : null;
  }
  return null;
}

/**
 * Keeps a computer connected (ADR-115). The computer in front, or one already
 * kept, is left as it is (its name and answer are updated); any other gets a
 * client of its own, built by `make`, which connects in the background and
 * shows its saved list until its own arrives.
 */
export function keepMachine(key: MachineKey, info: { name: string }, make: () => ReinClient): void {
  const state = getState();
  const machines = withMachineInfo(state.machines, key, { name: info.name });
  if (machines !== state.machines) setState({ ...getState(), machines });
  if (!started || state.focus === key || background.has(key)) return;
  const app = make();
  clientKeys.set(app, key);
  wireClient(app);
  app.setBackground(true);
  background.set(key, {
    client: app,
    ready: null,
    listed: false,
    listedBoot: null,
    opened: [],
    warm: [],
    reread: [],
    saved: newSavedMarks(),
    savedPass: null,
  });
  const current = getState();
  // Replies held for it since the start show on its own log (ADR-093).
  const slice = emptySlice();
  const seeded = { ...slice, logs: withHeldRows(key, slice.logs) };
  setState({ ...current, elsewhere: { ...current.elsewhere, [key]: seeded } });
  app.seedCursor(showSavedBackground(key, app));
  app.start();
}

/** Stops a background computer's connection and forgets its copy. */
function dropBackground(key: MachineKey): void {
  const entry = background.get(key);
  if (!entry) return;
  background.delete(key);
  try {
    entry.client.stop();
  } catch {
    // A client that never started has nothing to stop.
  }
  const state = getState();
  if (!(key in state.elsewhere)) return;
  const { [key]: _gone, ...elsewhere } = state.elsewhere;
  setState({ ...state, elsewhere });
}

/**
 * Stops keeping a computer connected (ADR-115): it was switched off, removed
 * on this device, or left the account. A computer in the background just
 * goes. The one in front first hands the front to another connected computer
 * (this device's own daemon first, then one that is online); with none left,
 * the app goes back to what its configuration names, as a sign-out does.
 */
export function releaseMachine(key: MachineKey): void {
  const state = getState();
  if (state.focus !== key) {
    dropBackground(key);
    const { [key]: _gone, ...machines } = getState().machines;
    if (key in getState().machines) setState({ ...getState(), machines });
    return;
  }
  const next =
    (background.has(LOCAL_MACHINE) ? LOCAL_MACHINE : null) ??
    [...background.keys()].find(
      (candidate) => getState().elsewhere[candidate]?.connection.status === "online",
    ) ??
    [...background.keys()][0] ??
    null;
  if (next !== null && focusMachine(next)) {
    dropBackground(key);
    const { [key]: _gone, ...machines } = getState().machines;
    setState({ ...getState(), machines });
    leaveThreadOf(key);
    return;
  }
  // Nothing else is connected: the configuration decides, as before. It stays
  // as it is when it names another computer, which another tab uses.
  if (readActiveRemote()?.machineId === machineIdOf(key)) clearActiveRemote();
  const { [key]: _gone, ...machines } = getState().machines;
  setState({ ...getState(), machines });
  restartConnection();
}

/** The thread on screen belonged to a computer that went: home instead. */
function leaveThreadOf(_key: MachineKey): void {
  const route = getState().ui.route;
  if (route.kind === "thread" && !getState().threads[route.threadId]) {
    navigate({ kind: "inbox" }, { replace: true });
  }
}

/** Every connected computer, the one in front first. */
export function connectedMachines(state: AppState = getState()): MachineKey[] {
  const keys = state.focus === null ? [] : [state.focus];
  for (const key of Object.keys(state.elsewhere)) if (!keys.includes(key)) keys.push(key);
  return keys;
}

/** The client of a connected computer, or null when it is not connected. */
export function clientFor(key: MachineKey | null): ReinClient | null {
  if (key === null) return client;
  // The computer in front always has the app's own client.
  if (key === getState().focus) return getClient();
  return background.get(key)?.client ?? null;
}

/**
 * One computer's connection fields as they stand now: the store's own when it
 * is in front (or nothing is), its copy in `elsewhere` otherwise, and
 * `undefined` when it is not connected.
 */
export function sliceFor(
  key: MachineKey | null,
  state: AppState = getState(),
): MachineSlice | undefined {
  return key === null || key === state.focus ? state : state.elsewhere[key];
}

/**
 * Changes one computer's connection fields wherever they are now (ADR-115):
 * the store's own while it is in front, its copy in `elsewhere` otherwise.
 * Anything tied to a thread is written on that thread's own computer, so a
 * computer coming to the front in between never takes it, and never loses
 * it. Nothing happens when the computer is not connected.
 */
export function patchMachine(
  key: MachineKey | null,
  patch: (slice: MachineSlice) => Partial<MachineSlice> | null,
): void {
  const state = getState();
  if (key === null || key === state.focus) {
    const changes = patch(state);
    if (changes) setState({ ...state, ...changes });
    return;
  }
  const slice = state.elsewhere[key];
  if (!slice) return;
  const changes = patch(slice);
  if (!changes) return;
  setState({ ...state, elsewhere: { ...state.elsewhere, [key]: { ...slice, ...changes } } });
}

/**
 * Where a merged-list id lives (ADR-115): its computer (the one in front for
 * a plain id; `null` only while none is), the daemon's own id for it there,
 * and that computer's client (`null` when it is no longer connected).
 * Every request about a thread goes through this, never `getClient()`.
 */
export function threadTarget(
  id: string,
  state: AppState = getState(),
): { key: MachineKey | null; threadId: ThreadId; client: ReinClient | null } {
  const { machine, threadId } = splitThreadId(id);
  if (machine === null || machine === state.focus) {
    return { key: state.focus, threadId, client: getClient() };
  }
  return { key: machine, threadId, client: background.get(machine)?.client ?? null };
}

/** Writes a summary a reply carried on its own computer's list. */
export function upsertThreadOn(key: MachineKey | null, summary: ThreadSummary): void {
  // The reply came, and then the computer refused this device (ADR-297).
  if (deviceRefused(sliceFor(key)?.connection)) return;
  patchMachine(key, (slice) => ({
    threads: { ...slice.threads, [summary.thread_id]: summary },
  }));
}

/**
 * A log that was still loading when its computer left the front stops
 * waiting for an answer that is dropped (its view generation is gone): it
 * reads again from its own cursor once it is back in front. An older page
 * still being read is dropped the same way.
 */
function settleLoadingLogs(slice: MachineSlice): MachineSlice {
  let changed = false;
  const logs: Record<ThreadId, ThreadLog> = {};
  for (const [threadId, log] of Object.entries(slice.logs)) {
    if (log.loading) {
      const {
        held: _held,
        heldOverflow: _overflow,
        loadingEarlier: _loadingEarlier,
        ...rest
      } = log;
      logs[threadId] = { ...rest, loading: false, cached: rest.loaded };
      changed = true;
    } else if (log.loadingEarlier) {
      // Its older page is dropped with the view (ADR-229): back in front,
      // the line offers it again instead of waiting for it for good.
      const { loadingEarlier: _loadingEarlier, ...rest } = log;
      logs[threadId] = rest;
      changed = true;
    } else {
      logs[threadId] = log;
    }
  }
  return changed ? { ...slice, logs } : slice;
}

/**
 * Brings a connected computer to the front (ADR-115): its threads, logs and
 * hosts become the store's fields, and the one that was in front keeps its
 * connection and its copy in the background. No handshake is redone and
 * nothing is read again: its list and any log kept for it are on screen at
 * once. False when `key` is not connected.
 *
 * The caller decides what to show: opening one of its threads navigates
 * after this returns. `with` is applied in the same store update as the
 * swap (ADR-134), so nothing that listens to the store ever sees the new
 * computer in front without it (a draft bound to it, the hosts menu's
 * choice settled).
 */
export function focusMachine(
  key: MachineKey,
  with_: { ui?: Partial<UiState>; chosenMachine?: MachineKey | null } = {},
): boolean {
  if (getState().focus === key) return true;
  const entry = background.get(key);
  if (!entry) return false;
  // Events already in hand land where they belong before anything moves.
  flushEvents();
  void saveToCache();
  const state = getState();
  const previous = client;
  const previousKey = state.focus;
  const elsewhere = { ...state.elsewhere };
  const incoming = elsewhere[key] ?? emptySlice();
  delete elsewhere[key];
  background.delete(key);
  if (previous && previousKey !== null) {
    const slice = settleLoadingLogs(sliceOf(state));
    const warm = [...warmOnly];
    elsewhere[previousKey] = limitThreadReads(slice.connection)
      ? { ...slice, logs: trimBackgroundWarm(slice, warm) }
      : slice;
    background.set(previousKey, {
      client: previous,
      ready: frontReady,
      listed: listedHostKey !== null && listedHostKey === liveHostKey,
      listedBoot: listedBootId,
      opened: [...openedOrder],
      warm,
      reread: [],
      saved: frontSaved,
      savedPass: livePass,
    });
    previous.setBackground(true);
  }
  // The saved-copy bookkeeping is the front's alone; it starts again for the
  // computer coming in, from what its own connection already knows.
  resetCacheSession();
  viewGeneration += 1;
  openedOrder.splice(0, openedOrder.length, ...entry.opened);
  warmOnly.splice(0, warmOnly.length, ...entry.warm);
  visitsInFlight.clear();
  client = entry.client;
  frontReady = entry.ready;
  // Thread ids are per daemon: a queued edit, a preview and an unpin
  // question held for the open thread go with it. The selection stays on
  // the same row, which the merged list now names the other way (ADR-134).
  // An open draft is the computer that leaves's (its host, folder and
  // harnesses are that daemon's), so it closes with its text saved; only
  // a draft opened for this computer (`openNewThread`) is shown here. The
  // computer in use stays chosen until it is the one in front.
  setState({
    ...state,
    ...incoming,
    elsewhere,
    focus: key,
    noComputer: false,
    chosenMachine:
      with_.chosenMachine !== undefined
        ? with_.chosenMachine
        : state.chosenMachine === key
          ? null
          : (state.chosenMachine ?? null),
    ui: {
      ...state.ui,
      selectedThreadId: rescopeThreadId(state.ui.selectedThreadId, previousKey, key),
      unpinConfirm: null,
      queuedEdit: null,
      preview: null,
      previewExpanded: false,
      newThreadOpen: false,
      ...with_.ui,
    },
  });
  // Waking a parked client publishes the in-flight retry synchronously.
  // Apply that status to the new front after installing its saved slice.
  // A phone put away keeps even the front at the background rate (ADR-221).
  entry.client.setBackground(appAway);
  frontSettled ||= incoming.connection.status === "online";
  adoptKeptSession(key, entry);
  writeFrontRecord(key);
  for (const listener of [...clientListeners]) listener(entry.client);
  // What binds to the front's client waits for a handshake; this one
  // already had its own, so it is told again.
  if (entry.ready) {
    replayingReady = true;
    try {
      entry.client.replayReady(entry.ready);
    } finally {
      replayingReady = false;
    }
  }
  // Queue rows a reconnect left unread there are read now.
  if (Object.values(incoming.queues).some(({ revision }) => revision < 0)) refreshQueues(key);
  // New threads adopted while it was in the back are read whole now.
  for (const threadId of entry.reread.splice(0)) {
    if (getState().logs[threadId]) void loadThread(threadId, 0, { fresh: true });
  }
  return true;
}

/**
 * A merged-list id as it reads once `next` is in front instead of `previous`:
 * the old front's plain id gets its scope, the new front's loses it.
 */
export function rescopeThreadId(
  id: string | null,
  previous: MachineKey | null,
  next: MachineKey,
): string | null {
  if (id === null) return null;
  const { machine, threadId } = splitThreadId(id);
  if (machine === null) return previous === null ? null : scopedThreadId(previous, threadId);
  return machine === next ? threadId : id;
}

/** True while `focusMachine` replays a kept connection's hello. */
let replayingReady = false;

/** The saved-copy bookkeeping for a computer that was kept in the background. */
function adoptKeptSession(key: MachineKey, entry: BackgroundMachine): void {
  cacheTargetKey = cacheTargetFor(key);
  const saved = getState().savedData?.hostKey ?? null;
  const info = entry.ready;
  if (!info) {
    viewHostKey = saved;
    lastLiveHostKey = saved;
    liveBootId = null;
    listedBootId = null;
    return;
  }
  const hostKey = savedKeyOf(key, info);
  liveHostKey = hostKey;
  // The boot marks of its own list come with it (ADR-114).
  liveBootId = info.daemonBootId;
  listedBootId = entry.listed ? entry.listedBoot : null;
  lastLiveHostKey = hostKey;
  liveTarget = cacheTargetKey;
  liveMachineId = info.daemonMachineId ?? machineIdOf(key);
  // What was forgotten of it while it was in the back stays so.
  livePass = entry.savedPass;
  listedHostKey = entry.listed ? hostKey : null;
  viewHostKey = entry.listed ? hostKey : saved;
}

/**
 * Records which computer is in front, so the next start opens on it: the
 * machine in use for one on the account, none for this device's own daemon.
 */
function writeFrontRecord(key: MachineKey): void {
  const machine = machineIdOf(key);
  if (machine === null) {
    if (readActiveRemote() !== null) clearActiveRemote();
    return;
  }
  const descriptor = remoteDescriptor(machine);
  if (descriptor && readActiveRemote()?.machineId !== machine) writeActiveRemote(descriptor);
}

/**
 * The summary behind a merged-list id: the computer in front's own thread
 * for a plain id, another computer's for a scoped one (ADR-115). It reads as
 * the thread shows, with any action still on its way (ADR-296).
 */
export function summaryOf(id: string, state: AppState = getState()): ThreadSummary | undefined {
  const { machine, threadId } = splitThreadId(id);
  const slice = machine === null || machine === state.focus ? state : state.elsewhere[machine];
  return slice && shownThread(slice, threadId);
}

/** Every connected computer's threads as they show, by their own ids. */
export function everyThread(state: AppState): ThreadSummary[] {
  const all = Object.values(shownThreads(state));
  for (const slice of Object.values(state.elsewhere))
    all.push(...Object.values(shownThreads(slice)));
  return all;
}

/**
 * Whether what is on screen belongs to the computer in front and needs it
 * there (ADR-134): an open thread (or its IDE view), whose views read the
 * front's data, or a draft the person opened (the start screen's own draft
 * follows the front instead).
 */
export function screenHoldsFront(state: AppState = getState()): boolean {
  const { route, newThreadOpen, newThreadPreset } = state.ui;
  if (route.kind === "thread" || route.kind === "ide") return true;
  return newThreadOpen && newThreadPreset !== null && newThreadPreset.auto !== true;
}

/**
 * The computer in use (ADR-134): the one the hosts menu chose, else the one
 * in front. New chats and Add project use it; the hosts menu marks it.
 */
export function machineInUse(state: AppState = getState()): MachineKey | null {
  const chosen = state.chosenMachine ?? null;
  return chosen !== null && (chosen === state.focus || chosen in state.elsewhere)
    ? chosen
    : state.focus;
}

/**
 * Chooses a connected computer, the way the hosts menu does (ADR-134). It is
 * in use at once: new chats start on it and Add project adds to it. With
 * nothing open it comes to the front now, reading nothing again; a thread or
 * draft open on the computer in front stays open and working on its own
 * computer, and the chosen one comes to the front once that is left. False
 * when `key` is not connected.
 */
export function bringMachineToFront(key: MachineKey): boolean {
  const before = getState();
  if (before.focus !== key && !background.has(key)) return false;
  writeLastNewThreadMachine(key);
  if (before.focus === key) {
    if (before.chosenMachine != null) setState({ ...before, chosenMachine: null });
    return true;
  }
  if (screenHoldsFront(before)) {
    chooseMachine(key);
    return true;
  }
  return focusMachine(key);
}

/** Marks `key` in use behind what is open, to come to the front once it is left. */
function chooseMachine(key: MachineKey): void {
  const state = getState();
  if (state.chosenMachine !== key) setState({ ...state, chosenMachine: key });
  if (!chosenWatch) chosenWatch = store.subscribe(settleChosenMachine);
}

let chosenWatch: (() => void) | null = null;

/** Brings the chosen computer to the front once nothing on screen holds the front. */
function settleChosenMachine(): void {
  const state = getState();
  const chosen = state.chosenMachine;
  if (chosen == null) return;
  // It left meanwhile, or is in front already: nothing waits any more.
  if (chosen === state.focus || !background.has(chosen)) {
    setState({ ...state, chosenMachine: null });
    return;
  }
  if (frontMoves > 0 || screenHoldsFront(state) || state.ui.addProjectOpen) return;
  focusMachine(chosen);
}

/**
 * Moves the front to `key` now, for something that needs that computer at
 * once (a draft opening there, Add project adding to it). A thread open on
 * the computer that leaves is not this one's (the thread view shows the
 * front's threads), so the list takes its place, and a draft of that
 * computer closes with its text saved; `park` keeps either for
 * `returnToParked`. False when `key` is not connected.
 */
export function moveFrontNow(
  key: MachineKey,
  { park = false, ui }: { park?: boolean; ui?: Partial<UiState> } = {},
): boolean {
  const before = getState();
  if (before.focus === key) return true;
  // The move is one transition: the hosts menu's waiting choice is settled
  // in it (a draft placed here is the newer choice) and does not run while
  // the screen is still being put back.
  return asOneFrontMove(() => {
    if (!focusMachine(key, { ...(ui ? { ui } : {}), ...(ui ? { chosenMachine: null } : {}) })) {
      return false;
    }
    afterFrontMove(before, key, park);
    return true;
  });
}

/**
 * Runs a front move and what it puts on screen as one step: the hosts
 * menu's waiting choice is looked at once, after it, never in between.
 */
function asOneFrontMove<T>(move: () => T): T {
  frontMoves += 1;
  try {
    return move();
  } finally {
    frontMoves -= 1;
    if (frontMoves === 0 && getState().chosenMachine != null) settleChosenMachine();
  }
}

/** What a front move closes and parks: the thread on screen, a draft of the old front. */
function afterFrontMove(before: AppState, key: MachineKey, park: boolean): void {
  // A second move while a dialog is open (its own computer choice) keeps
  // what the first one parked; only something newly closed replaces it.
  const { route, newThreadOpen, newThreadPreset, selectedThreadId } = before.ui;
  if (route.kind === "thread" || route.kind === "ide") {
    const open = route.kind === "thread" ? route.threadId : selectedThreadId;
    if (park && open !== null && before.focus !== null) {
      parked = { thread: rescopeThreadId(open, before.focus, key) ?? open };
    }
    // The thread's id means nothing on the next front: Back must not find it.
    navigate({ kind: "inbox" }, { keepNewThread: true, replace: true });
  }
  if (
    park &&
    parked === null &&
    newThreadOpen &&
    newThreadPreset !== null &&
    newThreadPreset.auto !== true &&
    before.focus !== null
  ) {
    // A copy keeps the person's choice to start outside the draft's group (ADR-145).
    parked = {
      draft: copyDraft(newThreadPreset, { machine: newThreadPreset.machine ?? before.focus }),
    };
  }
}

/** Front moves in progress; the hosts menu's choice waits for them to end. */
let frontMoves = 0;

/** What `moveFrontNow` closed for a dialog, to open again after it. */
let parked: { thread: string } | { draft: NewThreadTarget } | null = null;

/**
 * Opens what `moveFrontNow` closed again, on its own computer, when nothing
 * else has been opened since (the list is still on screen, no draft open).
 * The computer the dialog used stays the one in use.
 */
export function returnToParked(): void {
  const held = parked;
  parked = null;
  const state = getState();
  // The start screen's own draft (opened by itself under the dialog) does
  // not hold the screen: what was parked takes its place.
  const drafting = state.ui.newThreadOpen && state.ui.newThreadPreset?.auto !== true;
  if (held === null || state.ui.route.kind !== "inbox" || drafting) return;
  const inUse = state.focus;
  if ("thread" in held) {
    if (summaryOf(held.thread) === undefined) return;
    openThread(held.thread);
  } else if (!openNewThread(held.draft)) {
    return;
  }
  if (inUse !== null && getState().focus !== inUse) {
    // The dialog's computer stays in use, chosen after the draft reopened.
    chooseMachine(inUse);
    writeLastNewThreadMachine(inUse);
  }
}

/** Forgets what was parked (something else opens in its place). */
function forgetParked(): void {
  parked = null;
}

/** Test hook: every background computer goes, and the bookkeeping starts over. */
export function resetMachinesForTests(): void {
  forgetVisits();
  for (const key of [...background.keys()]) dropBackground(key);
  frontReady = null;
  frontSettled = false;
  cancelBackgroundSave();
  savedElsewhere = null;
  savedShows = [];
  if (savedShowTimer !== null) clearTimeout(savedShowTimer);
  savedShowTimer = null;
  primed = null;
}

// ---------------------------------------------------------------------------
// Saved threads (ADR-094)
//
// The thread list and recently opened logs are saved per daemon, so a cold
// start renders at once (offline too) and a reconnect reads only the gap.
// ---------------------------------------------------------------------------

/** How often a live connection writes what changed to the saved copy. */
const CACHE_SAVE_INTERVAL_MS = 5_000;

/** The target this connection was started for (`cacheTarget`). */
let cacheTargetKey: string | null = null;
/** The saved host the live connection reached, once its `hello` names one. */
let liveHostKey: string | null = null;
/** The rein-connect machine that daemon belongs to, when known. */
let liveMachineId: string | null = null;
/**
 * The target the live connection was reached through, read when its hello
 * named the host. Saves go under this one only: by the time a save runs the
 * active computer may already be another one (a switch writes it first).
 */
let liveTarget: string | null = null;
/** Leave to save the live host, from its hello; a later forget ends it. */
let livePass: Pass | null = null;
/**
 * The saved host whose threads are on screen: the saved list's host, or the
 * live host once it sent its list. `null` when nothing identified is shown.
 */
let viewHostKey: string | null = null;
/** The live host whose own list this connection received; only then is it saved. */
let listedHostKey: string | null = null;
/** The live daemon's boot id (`hello.daemon_boot_id`, ADR-114). */
let liveBootId: string | null = null;
/** The boot id of the daemon whose list `listedHostKey` marks. */
let listedBootId: string | null = null;
/**
 * The last live host this view was connected to. It survives a session reset
 * (a restart onto the same target), so a journal replaced in between is still
 * seen as another identity even when no list arrived (rule A).
 */
let lastLiveHostKey: string | null = null;
/**
 * Bumped whenever the view is dropped. A thread load started under an older
 * generation writes nothing: its log belongs to a view that is gone.
 */
let viewGeneration = 0;
/** Threads whose saved log this connection already looked for. */
const savedLogLookups = new Map<ThreadId, symbol>();
/** What was last written of one computer, by identity: unchanged state is never rewritten. */
type SavedMarks = {
  threads: Record<ThreadId, ThreadSummary> | null;
  /** The rest of the saved list, beside the threads. */
  listParts: readonly unknown[];
  /** The cursor and the daemon run that issued it. */
  cursor: string | null;
  /**
   * The log last written per thread. Only threads whose log is still in
   * memory are named: a dropped log is forgotten here too, so this never keeps
   * a log alive the trims let go.
   */
  logs: Map<ThreadId, ThreadLog>;
  /**
   * When each thread's log was last written, or first held back by a timed
   * save while its turn ran. A running log is still written once this is older
   * than `RUNNING_LOG_SAVE_MS`.
   */
  logAt: Map<ThreadId, number>;
  /** The computer was forgotten since its hello; the next one starts anew. */
  refused?: boolean;
};

function newSavedMarks(): SavedMarks {
  return { threads: null, listParts: [], cursor: null, logs: new Map(), logAt: new Map() };
}

/** The marks of the computer in front; each one behind it keeps its own. */
let frontSaved = newSavedMarks();

/**
 * How stale the saved copy of a running turn may get. A desktop quit tells
 * the page nothing and a crash runs no handler, so this bounds what either
 * loses, as does a turn whose end never arrives.
 */
const RUNNING_LOG_SAVE_MS = 60_000;

/** Saved-log marks still held; for tests. */
export function savedLogRefCountForTests(): number {
  return frontSaved.logs.size;
}
let saveTimer: ReturnType<typeof setTimeout> | null = null;
let cacheSavingInstalled = false;

/** Live events a loading log holds before it reads the gap again instead. */
const HELD_EVENTS_MAX = 2_000;

/** Replaces the saved-threads store (tests); `null` turns saving off. */
export function setThreadCacheForTests(cache: ThreadCache | null): void {
  replaceSavedThreads(cache);
  resetCacheSession();
  viewHostKey = null;
  lastLiveHostKey = null;
  cacheTargetKey = null;
}

function resetCacheSession(): void {
  liveHostKey = null;
  liveTarget = null;
  liveMachineId = null;
  livePass = null;
  listedHostKey = null;
  listedBootId = null;
  liveBootId = null;
  savedLogLookups.clear();
  frontSaved = newSavedMarks();
  if (saveTimer !== null) clearTimeout(saveTimer);
  saveTimer = null;
}

/**
 * Which saved host boot shows: the one the configured connection last
 * reached, named by an identity this device already trusts before any
 * `hello`. A rein-connect machine (its id, whose key the transport pins) or a
 * direct pairing (its pinned daemon key). A daemon reached by address (this
 * computer's, `?daemon=`, a debug URL) has none, so nothing saved is shown for
 * it until its `hello` names its journal. Demo and mock sessions save nothing.
 */
export function cacheTarget(): string | null {
  // A pairing link being used (`?pair=`, or one stored for the next start)
  // may name another daemon than the pin: nothing is trusted until its
  // handshake writes the new pin (`cacheTargetFor`).
  const key = envMachineKey();
  return key === null ? null : cacheTargetFor(key);
}

/**
 * Empties what is on screen of another daemon's threads: the list, its
 * sequences, every log and queue, and the saved marker. Optimistic rows of
 * starts still in flight stay. A save never crosses identities (it is keyed
 * by the host and target its connection named), so only a forget fences one.
 */
function dropShownView(): void {
  warmOnly.length = 0;
  openedOrder.length = 0;
  // A place belongs to a thread on the computer it was read from.
  forgetStreamPlaces();
  viewGeneration += 1;
  viewHostKey = null;
  lastLiveHostKey = null;
  listedHostKey = null;
  listedBootId = null;
  savedLogLookups.clear();
  const state = getState();
  const threads: Record<ThreadId, ThreadSummary> = {};
  const logs: Record<ThreadId, ThreadLog> = {};
  for (const pending of state.pendingCreates) {
    const optimistic = state.threads[pending.tempId];
    if (optimistic) threads[pending.tempId] = optimistic;
    const log = state.logs[pending.tempId];
    if (log) logs[pending.tempId] = log;
  }
  setState({
    ...state,
    threads,
    threadSeqs: {},
    logs,
    queues: {},
    damagedThreads: null,
    daemonBootId: null,
    savedData: null,
    lastSyncAt: null,
    loadingThreads: !state.noComputer,
  });
}

/** How long the first render waits for the saved list (ADR-297). */
const FIRST_RENDER_WAIT_MS = 150;
/** The saved list read before the first render, for `startConnection` to go on with. */
let primed: { target: string; read: Promise<SavedHost | null> } | null = null;
/** Whose saved list the first render has, until the app connects. */
let primedView: string | null = null;

/**
 * Reads the saved list of the computer the app opens on and puts it in the
 * store before the first render, so the first frame already has the threads.
 * A read slower than {@link FIRST_RENDER_WAIT_MS} shows them as it lands, as
 * before. Call it once the platform's secrets and launch links are in: they
 * decide which computer that is.
 */
export async function primeSavedThreads(): Promise<void> {
  if (started || primed !== null || needsComputer(readBootConfig())) return;
  const target = cacheTarget();
  const key = envMachineKey();
  const cache = cacheFor(key);
  if (target === null || key === null || !cache) return;
  const read = cache.loadTarget(target, ownerOf(key) ?? target).catch(() => null);
  primed = { target, read };
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<null>((resolve) => {
    timer = setTimeout(() => resolve(null), FIRST_RENDER_WAIT_MS);
  });
  const saved = await Promise.race([read, late]);
  clearTimeout(timer);
  // Another tab may have picked another computer while it was read, or was refused by it.
  if (!saved || started || cacheTarget() !== target || keptDataAccess(key) !== "use") return;
  putSavedInFront(saved);
  primedView = target;
}

/**
 * Shows the saved list for `target` while `app` connects, and resolves the
 * cursor it was saved at for the first subscribe.
 */
async function showSavedThreads(
  app: ReinClient,
  target: string | null,
): Promise<CursorSeed | null> {
  const cache = frontCache();
  const early = primed?.target === target ? primed.read : null;
  primed = null;
  if (!cache || target === null) return null;
  let saved: SavedHost | null;
  try {
    saved = await (early ?? cache.loadTarget(target, ownerOf(frontKey()) ?? target));
  } catch {
    return null;
  }
  return saved && showSavedInFront(app, target, saved) ? seedOf(saved) : null;
}

/**
 * Puts a saved list on screen for `app`'s computer. False when it may not: the
 * daemon answered first, or the connection was replaced, so its own list is (or
 * will be) on screen and nothing saved may cover it.
 */
function showSavedInFront(app: ReinClient, target: string, saved: SavedHost): boolean {
  if (app !== client || liveHostKey !== null || cacheTargetKey !== target) return false;
  if (keptDataAccess(frontKey()) !== "use") return false;
  // Already there since before the first render.
  if (viewHostKey !== saved.hostKey || getState().savedData?.savedAt !== saved.savedAt) {
    putSavedInFront(saved);
  }
  return true;
}

function putSavedInFront(saved: SavedHost): void {
  const state = getState();
  const threads: Record<ThreadId, ThreadSummary> = {};
  for (const summary of saved.threads) threads[summary.thread_id] = summary;
  for (const pending of state.pendingCreates) {
    const optimistic = state.threads[pending.tempId];
    if (optimistic) threads[pending.tempId] = optimistic;
  }
  viewHostKey = saved.hostKey;
  setState({
    ...state,
    ...hostsFrom(state, saved.hosts, saved.machineId),
    threads,
    threadSeqs: saved.threadSeqs,
    localHostId: state.localHostId ?? saved.localHostId,
    loadingThreads: false,
    threadsError: null,
    lastSyncAt: saved.savedAt,
    savedData: { savedAt: saved.savedAt, hostKey: saved.hostKey },
  });
  const route = getState().ui.route;
  if (route.kind === "thread") ensureThread(route.threadId);
}

/** The saved host whose logs apply to what is on screen now. */
function shownHostKey(): string | null {
  return liveHostKey ?? viewHostKey;
}

/** Whether a saved log for `threadId` may exist and was not looked for yet. */
function mayHaveSavedLog(threadId: ThreadId): boolean {
  return frontCache() !== null && shownHostKey() !== null && !savedLogLookups.has(threadId);
}

/**
 * Whether nothing of a transcript is in memory: no log at all, or one that only
 * holds the rows of replies that wait or were not sent (`withHeldRows`).
 */
function hasOnlyRows(log: ThreadLog | undefined): boolean {
  return !log || (log.turns.length === 0 && log.nextSeq === 0);
}

/** Puts `threadId`'s saved log on screen, marked as not yet caught up. */
async function showSavedLog(threadId: ThreadId): Promise<void> {
  const cache = frontCache();
  const hostKey = shownHostKey();
  const lookup = Symbol();
  savedLogLookups.set(threadId, lookup);
  if (!cache || hostKey === null) return;
  let saved: SavedLog | null;
  try {
    saved = await cache.loadLog(hostKey, threadId);
  } catch {
    return;
  }
  if (!saved || shownHostKey() !== hostKey || savedLogLookups.get(threadId) !== lookup) return;
  const state = getState();
  const current = state.logs[threadId];
  // A live load got there first; it is newer than anything saved.
  if (current?.loaded) return;
  const { truncated, ...transcript } = saved;
  let painted: ThreadLog = {
    ...createThreadLog(),
    ...transcript,
    loaded: true,
    loading: false,
    cached: true,
    saved: true,
    ...(truncated ? { truncated: true } : {}),
  };
  // Rows of replies that wait, or were not sent, are in no saved log.
  const { pending = [] } = withHeldRows(state.focus, state.logs)[threadId] ?? {};
  painted = withoutDeliveredPending({ ...painted, pending });
  setState({
    ...state,
    logs: {
      ...state.logs,
      // A live read already under way (started with this lookup, not after
      // it) keeps its bookkeeping: it still holds live events for its own
      // merge, and replaces this copy whole when it lands. Until then the
      // saved copy is on screen, marked as not caught up.
      [threadId]: current?.loading
        ? {
            ...painted,
            loading: true,
            held: current.held ?? [],
            ...(current.heldOverflow ? { heldOverflow: true } : {}),
          }
        : painted,
    },
  });
}

/**
 * Reads what a log that is not live is missing. A saved copy is always
 * rebuilt from the start: it was saved without attachment ids, tool input and
 * output, so following on from its cursor would leave those missing for good.
 * It stays on screen until the rebuilt log replaces it whole. A live log that
 * went stale (a failed or interrupted read on this journal) reads only the gap
 * after its own cursor (ADR-094).
 */
function catchUpLog(threadId: ThreadId, log: ThreadLog): Promise<void> {
  return log.saved || log.truncated
    ? loadThread(threadId, 0, { fresh: true })
    : loadThread(threadId, log.nextSeq);
}

/** Unsaved IDE work of `key` is kept from this hello on (`keptWork.ts`). */
function noteWorkOf(key: MachineKey | null, target: string | null, hostKey: string | null): void {
  // Under the name a refusal of it goes by (`setKeptDataTarget`).
  const at = target ?? key ?? LOCAL_MACHINE;
  const name = getState().machines[key ?? LOCAL_MACHINE]?.name ?? "";
  noteWorkOwner(key, hostKey === null ? null : { hostKey, target: at, name }, signedOutElsewhere);
}

/**
 * Records which saved host the live connection reached, and the target it was
 * reached through. Anything on screen from another identity (a saved list of
 * another daemon, or a journal that changed under this connection) is dropped
 * whole; saves need no fence for that, since each is keyed by the identity
 * its own connection named. A daemon that skipped the gap leaves every open
 * log unable to follow on: they stop taking live events until reloaded.
 */
function adoptLiveHost(info: ReadyInfo): void {
  const key = frontKey();
  const hostKey = savedKeyOf(key, info);
  const shown = viewHostKey ?? liveHostKey ?? lastLiveHostKey;
  if (shown !== null && shown !== hostKey) dropShownView();
  liveHostKey = hostKey;
  lastLiveHostKey = hostKey;
  // The computer this connection dials, not the one in use by the record every
  // tab shares: another tab may have picked its own since. Its target is read
  // again now: a pairing whose handshake just finished has a pin it did not
  // have at boot.
  cacheTargetKey = cacheTargetFor(key);
  liveTarget = cacheTargetKey;
  liveMachineId = info.daemonMachineId ?? machineIdOf(key);
  noteWorkOf(key, liveTarget, hostKey);
  // The list on screen is this connection's only once it sends one.
  listedHostKey = null;
  listedBootId = null;
  liveBootId = info.daemonBootId;
  if (info.snapshotRequired) {
    const state = getState();
    noteTurnGap(state.focus, state.logs);
    setState({ ...state, logs: outdatedLogs(getClient(), state.logs), threadSeqs: {} });
  }
  // A daemon reached by address had no trusted identity at boot; now that
  // its hello named its journal, its saved list can stand in until its own
  // list arrives.
  if (hostKey?.startsWith("journal:") && viewHostKey === null && listedHostKey === null) {
    void showSavedHost(hostKey);
  }
  livePass = passForSaves(key, liveTarget, hostKey);
  if (frontSaved.refused) frontSaved = newSavedMarks();
  if (info.historyReplaced) dropSavedLogs(key, hostKey, livePass);
}

/**
 * The computer went back to a backup from before what this device last read of it: the
 * transcripts kept here can hold turns it no longer has. They are read again as they
 * are opened. A gap that was only too long to replay drops none (ADR-325).
 */
function dropSavedLogs(key: MachineKey | null, hostKey: string | null, pass: Pass | null): void {
  if (hostKey === null || pass === null) return;
  void cacheFor(key)
    ?.dropLogs(hostKey, pass)
    .catch(() => undefined);
}

/** Leave to save `key`'s threads, from this hello on; null when none are saved. */
function passForSaves(
  key: MachineKey | null,
  target: string | null,
  hostKey: string | null,
): Pass | null {
  return hostKey === null || !cacheFor(key) ? null : reachSaved(target, hostKey);
}

/** Shows `hostKey`'s saved list while the live one is on its way (rule A holds: hello named it). */
async function showSavedHost(hostKey: string): Promise<void> {
  const cache = frontCache();
  if (!cache) return;
  let saved: Awaited<ReturnType<ThreadCache["loadHost"]>>;
  try {
    saved = await cache.loadHost(hostKey);
  } catch {
    return;
  }
  // The live list won, or the connection moved on.
  if (!saved || liveHostKey !== hostKey || listedHostKey !== null || viewHostKey !== null) return;
  const state = getState();
  const threads: Record<ThreadId, ThreadSummary> = {};
  for (const summary of saved.threads) threads[summary.thread_id] = summary;
  for (const pending of state.pendingCreates) {
    const optimistic = state.threads[pending.tempId];
    if (optimistic) threads[pending.tempId] = optimistic;
  }
  viewHostKey = hostKey;
  setState({
    ...state,
    threads,
    threadSeqs: saved.threadSeqs,
    loadingThreads: false,
    lastSyncAt: saved.savedAt,
    savedData: { savedAt: saved.savedAt, hostKey },
  });
}

/**
 * Records that a computer refuses this device (ADR-297). From here on nothing
 * kept of it is shown, used or changed (`keptDataAccess`, asked by `cacheFor`),
 * and nothing is deleted, until it accepts this device again or the wait is up.
 */
function noteRefusedBy(key: MachineKey): void {
  const slice = sliceFor(key);
  const host = slice?.localHostId ?? null;
  const name = getState().machines[key]?.name ?? (host ? slice?.hosts[host]?.name : null) ?? "";
  noteRefusal(key, { name, host });
  sweepRefused();
  if (sshIdOf(key) === null) retryRefusedLater();
}

/**
 * What another tab was told. One this tab is connected to accepts this device all the
 * same; of any other nothing stays on the screen here either.
 */
function followRefusals(): void {
  for (const key of connectedMachines()) {
    if (!refuses(key)) continue;
    const connection = sliceFor(key)?.connection;
    const app = clientFor(key);
    if (connection?.status === "online") noteAccepted(key);
    // One that refused this tab itself is hidden already.
    else if (app && !deviceRefused(connection)) {
      dropQueuedOf(app);
      if (app === client) hideRefusedHost(app);
      else hideRefusedBackground(key, app);
      // A path can come back to the same session, and nothing would be read again.
      app.renewSession();
    }
  }
}
onRefusalsChange(followRefusals);

let sweepTimer: ReturnType<typeof setTimeout> | null = null;
/** The longest a due deletion waits for the clock to be looked at again. */
const SWEEP_AT_MOST_MS = 6 * 60 * 60_000;

/** Deletes what has been hidden for 7 days, and comes back for what is not due yet. */
function sweepRefused(): void {
  if (sweepTimer !== null) clearTimeout(sweepTimer);
  sweepTimer = null;
  if (expiredTargets().length > 0) {
    void forgetLongRefused();
    announceExpiry();
  }
  const due = nextExpiry();
  if (due === null) return;
  const wait = Math.min(Math.max(due - Date.now(), 1_000), SWEEP_AT_MOST_MS);
  sweepTimer = setTimeout(sweepRefused, wait);
}

/** The first and the longest wait before a computer that refuses is asked again. */
const REFUSED_RETRY_MS = { first: 30_000, most: 10 * 60_000 };
let refusedRetryTimer: ReturnType<typeof setTimeout> | null = null;

/**
 * Asks computers that refuse this device again, ever less often: a refusal can
 * be faked or pass, and what is hidden comes back by itself once one accepts.
 * Not while the app is out of view; coming back asks at once. A computer added
 * over SSH waits for Pair again, as before (ADR-142).
 */
function retryRefusedLater(): void {
  if (refusedRetryTimer !== null) return;
  const since = Math.max(0, ...connectedMachines().map((key) => refusalOf(key)?.since ?? 0));
  const wait = Math.min(
    Math.max(Date.now() - since, REFUSED_RETRY_MS.first),
    REFUSED_RETRY_MS.most,
  );
  refusedRetryTimer = setTimeout(retryRefused, wait);
}

function retryRefused(): void {
  if (refusedRetryTimer !== null) clearTimeout(refusedRetryTimer);
  refusedRetryTimer = null;
  if (appAway || (typeof document !== "undefined" && document.visibilityState === "hidden")) return;
  for (const key of connectedMachines()) {
    if (sshIdOf(key) === null && deviceRefused(sliceFor(key)?.connection)) {
      clientFor(key)?.reconnectNow();
    }
  }
}

/**
 * Takes a computer in the background that refuses this device off the screen.
 * It stays listed, saying why it cannot be reached, and what the person wrote
 * for it stays on its rows, out of sight with their threads.
 */
function hideRefusedBackground(key: MachineKey, app: ReinClient): void {
  const entry = background.get(key);
  if (entry?.client !== app) return;
  Object.assign(entry, {
    ready: null,
    listed: false,
    listedBoot: null,
    opened: [],
    warm: [],
    reread: [],
    saved: newSavedMarks(),
  } satisfies Partial<BackgroundMachine>);
  patchBackground(app, (slice) => {
    const empty = dropSliceView(slice);
    return { ...empty, logs: withHeldRows(key, empty.logs ?? {}), loadingThreads: false };
  });
}

/** The same for the computer in front. */
function hideRefusedHost(app: ReinClient): void {
  if (app !== client) return;
  dropShownView();
  resetCacheSession();
  const state = getState();
  setState({ ...state, logs: withHeldRows(state.focus, state.logs) });
}

/**
 * Writes what changed since the last save: the list and cursor, and each
 * loaded log that moved. Only a reconciled, live view is saved; a list still
 * showing saved data has nothing new to write.
 *
 * A `periodic` save (the timer's) writes a log whose turn is still running
 * at most once a minute: that log changes with every flush, and each write
 * would clone the whole transcript (t3code #4006). It is written in full once
 * the turn ends, and at once when the page is hidden, a computer switched or
 * the connection rebuilt (every other caller). A desktop quit or a crash runs
 * none of those, and a turn may never report its end, so the minute bounds
 * what the saved copy misses; the daemon still has it, and catch-up reads it
 * back from the log's own `nextSeq`.
 */
async function saveToCache({ periodic = false }: { periodic?: boolean } = {}): Promise<void> {
  const cache = frontCache();
  const hostKey = liveHostKey;
  const app = client;
  if (!cache || hostKey === null || app === null) return;
  if (!livePass || signedOutElsewhere()) return;
  // Only the daemon's own list, sent on this connection, is written: never
  // a saved list, and never rows left from another identity.
  if (listedHostKey !== hostKey) return;
  await writeSaved(
    cache,
    frontSaved,
    {
      // The target this host was reached through, recorded at its hello (a
      // pairing that finished before it already has its new pin). Never the
      // one active now: a switch to another computer writes that before this
      // runs.
      target: liveTarget,
      hostKey,
      machineId: liveMachineId,
      pass: livePass,
      cursor: app.cursor(),
      slice: getState(),
      warm: warmOnly,
    },
    periodic,
  );
}

/** One computer's live view, as it is written. */
type SavedView = {
  target: string | null;
  hostKey: string;
  machineId: string | null;
  /** From its hello: a forget since then, in any tab, stops the write. */
  pass: Pass;
  cursor: ReturnType<ReinClient["cursor"]>;
  slice: MachineSlice;
  /** Threads read ahead and never opened. */
  warm: readonly ThreadId[];
};

/** Writes what changed in one computer's view since `marks`. */
async function writeSaved(
  cache: ThreadCache,
  marks: SavedMarks,
  { target, hostKey, machineId, pass, cursor, slice: state, warm }: SavedView,
  periodic: boolean,
): Promise<void> {
  if (marks.refused) return;
  // Logs dropped some other way (a computer switched, a thread deleted) let
  // go of their mark here.
  for (const threadId of marks.logs.keys()) {
    if (state.logs[threadId] === undefined) marks.logs.delete(threadId);
  }
  for (const threadId of marks.logAt.keys()) {
    if (state.logs[threadId] === undefined) marks.logAt.delete(threadId);
  }
  if (state.savedData !== null || state.lastSyncAt === null) return;
  const pendingIds = new Set(state.pendingCreates.map((pending) => pending.tempId));
  const writes: Array<Promise<boolean>> = [];
  // What the saved list is made of besides the threads; when none of it
  // changed, a moved cursor is all there is to write.
  const listParts = [
    state.threadSeqs,
    state.daemonHosts,
    state.localHostId,
    state.pendingCreates,
    target,
    cursor.journalId,
    machineId,
  ];
  const listChanged =
    state.threads !== marks.threads ||
    listParts.length !== marks.listParts.length ||
    listParts.some((part, index) => part !== marks.listParts[index]);
  // A cursor is only good with the run that issued it: the two are written together.
  const at = `${cursor.seq} ${cursor.bootId ?? ""}`;
  if (!listChanged && at !== marks.cursor) {
    marks.cursor = at;
    writes.push(cache.saveCursor(hostKey, cursor.seq, pass, cursor.bootId));
  } else if (listChanged) {
    marks.threads = state.threads;
    marks.listParts = listParts;
    marks.cursor = at;
    writes.push(
      cache.saveHost(
        target,
        {
          hostKey,
          journalId: cursor.journalId,
          machineId,
          cursor: cursor.seq,
          bootId: cursor.bootId,
          threads: Object.values(state.threads).filter(
            (summary) => !pendingIds.has(summary.thread_id),
          ),
          threadSeqs: state.threadSeqs,
          hosts: state.daemonHosts,
          localHostId: state.localHostId,
        },
        pass,
      ),
    );
  }
  const logs: Array<{ threadId: ThreadId; log: ThreadLog }> = [];
  const now = Date.now();
  for (const [threadId, log] of Object.entries(state.logs)) {
    if (!log.loaded || log.loading || log.cached || log.saved || pendingIds.has(threadId)) continue;
    // A log left from a computer this app switched away from is not this
    // daemon's: only threads in its own list are saved under its key.
    if (!state.threads[threadId]) continue;
    // Read ahead but never opened: it must not take the place of a thread
    // the person did open in the device's bounded copy (ADR-101).
    if (warm.includes(threadId)) continue;
    if (marks.logs.get(threadId) === log) continue;
    if (periodic && log.turns.at(-1)?.status === "running") {
      const at = marks.logAt.get(threadId);
      if (at === undefined) {
        marks.logAt.set(threadId, now);
        continue;
      }
      if (now - at < RUNNING_LOG_SAVE_MS) continue;
    }
    marks.logs.set(threadId, log);
    marks.logAt.set(threadId, now);
    logs.push({ threadId, log });
  }
  if (logs.length > 0) writes.push(cache.saveLogs(hostKey, logs, pass));
  try {
    // This computer was forgotten since its hello: nothing more is tried.
    if ((await Promise.all(writes)).includes(false)) marks.refused = true;
  } catch {
    // A full or refused store keeps what it had; the next change tries again.
  }
}

/**
 * How often a computer in the background is written while it changes
 * (ADR-297): less often than the one in front, whose threads are being read.
 */
const BACKGROUND_SAVE_INTERVAL_MS = 30_000;
let backgroundSaveTimer: ReturnType<typeof setTimeout> | null = null;
/** The copies as of the last write: a change of any starts the timer. */
let savedElsewhere: AppState["elsewhere"] | null = null;

/**
 * Writes what changed on every computer in the background, so the next start
 * shows each as it last was and not as it was when it connected. The same
 * rules as in front, per computer; see {@link saveBackground}.
 */
function saveBackgrounds(options: { periodic?: boolean } = {}): void {
  savedElsewhere = getState().elsewhere;
  for (const [key, entry] of background) void saveBackground(key, entry, options);
}

function scheduleBackgroundSave(): void {
  if (backgroundSaveTimer !== null || appAway || background.size === 0) return;
  if (getState().elsewhere === savedElsewhere) return;
  backgroundSaveTimer = setTimeout(() => {
    backgroundSaveTimer = null;
    saveBackgrounds({ periodic: true });
  }, BACKGROUND_SAVE_INTERVAL_MS);
}

function cancelBackgroundSave(): void {
  if (backgroundSaveTimer !== null) clearTimeout(backgroundSaveTimer);
  backgroundSaveTimer = null;
}

function scheduleCacheSave(): void {
  if (saveTimer !== null || liveHostKey === null || appAway) return;
  saveTimer = setTimeout(() => {
    saveTimer = null;
    void saveToCache({ periodic: true });
  }, CACHE_SAVE_INTERVAL_MS);
}

/**
 * Saves what changed, at most every few seconds (a running turn's log at most
 * once a minute), and at once when the page is hidden. A desktop quit sends
 * no event, so the timer alone bounds what it loses.
 */
function installCacheSaving(): void {
  if (cacheSavingInstalled) return;
  cacheSavingInstalled = true;
  store.subscribe(scheduleCacheSave);
  store.subscribe(scheduleBackgroundSave);
  // Events in hand first: the cursor written with the threads covers them.
  const saveAll = () => {
    flushEvents();
    void saveToCache();
    saveBackgrounds();
  };
  if (typeof document !== "undefined") {
    document.addEventListener("visibilitychange", () => {
      if (document.visibilityState === "hidden") saveAll();
    });
  }
  if (typeof window !== "undefined") {
    window.addEventListener("pagehide", saveAll);
  }
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

/**
 * A warm resume's list: the one on screen, already brought up to date by the
 * replayed summaries. Only what a reconnect resets is read again: the queue
 * rows (ADR-114).
 */
async function keepThreadList(): Promise<void> {
  const state = getState();
  setState({ ...state, loadingThreads: false, threadsError: null, lastSyncAt: Date.now() });
  // Still this daemon's own list, as `loadThreads` would mark it.
  listedHostKey = liveHostKey;
  listedBootId = liveBootId;
  viewHostKey = liveHostKey;
  refreshQueues(state.focus);
}

export async function loadThreads(): Promise<void> {
  // The identity this list is asked of; it counts as that host's own list only
  // if the same connection and host are still current when it arrives.
  const forHost = liveHostKey;
  const forBoot = liveBootId;
  const state = getState();
  if (!state.loadingThreads) setState({ ...state, loadingThreads: true });
  let target: ReinClient | null = null;
  try {
    target = getClient();
    const prefetched = prefetchedLists.get(target);
    if (prefetched) prefetchedLists.delete(target);
    const answer = await (prefetched ?? askThreadList(target));
    if (refusesNow(target)) return;
    // The connection in front changed during the read: the list is the
    // computer it was asked of, never the one in front now. A computer moved
    // to the back takes it into its own copy; one replaced or removed drops it.
    if (target !== client) {
      applyBackgroundList(target, answer, forBoot);
      return;
    }
    applyFrontList(answer, forHost, forBoot);
  } catch (error) {
    if (target) listFailed(target, error);
    else setState({ ...getState(), loadingThreads: false, threadsError: toProtoError(error) });
  }
}

/**
 * Puts a list the computer in front answered on screen. `forHost` and
 * `forBoot` are the host and the daemon run it was asked of.
 */
function applyFrontList(answer: ListAnswer, forHost: string | null, forBoot: string | null): void {
  const { response } = answer;
  if (response.type !== "threads") return;
  // Events that arrived before the list are folded first: one at or below
  // its head would otherwise land after it and put an older row back.
  flushEvents();
  const current = getState();
  // Rows from events after the daemon read the list stay, and unchanged
  // rows keep their objects (ADR-204).
  const threads = mergeThreadList(
    current.threads,
    current.threadSeqs,
    response.threads,
    response.head_seq,
    rowsBesideList(current),
  );
  setState({
    ...current,
    threads,
    damagedThreads: damagedIn(client, answer, current.damagedThreads),
    loadingThreads: false,
    threadsError: null,
    lastSyncAt: Date.now(),
    // The daemon's own list replaces the saved one.
    savedData: null,
  });
  if (forHost === liveHostKey) {
    listedHostKey = forHost;
    // Read from the daemon run now live; otherwise the next resume reads
    // the list again.
    listedBootId = forBoot === liveBootId && isLatest(client, answer) ? forBoot : null;
    viewHostKey = forHost;
  }
  // Every thread that still has queued messages reads them now: waiting for
  // an unrelated event would leave the rows as they were, or none, for as
  // long as a rate-limit pause lasts.
  refreshQueues(getState().focus);
}

/** A log without its load bookkeeping and the marks of a copy that is not live. */
function liveLog(log: ThreadLog): ThreadLog {
  const {
    cached: _cached,
    truncated: _truncated,
    saved: _saved,
    held: _held,
    heldOverflow: _heldOverflow,
    // An older-page read in flight belongs to the log it started on; a load
    // that lands over it settles it (ADR-229).
    loadingEarlier: _loadingEarlier,
    earlierFailed: _earlierFailed,
    needsTail: _needsTail,
    ...live
  } = log;
  return live;
}

/**
 * Reads a thread's events after `sinceSeq` (or all of them with `fresh`)
 * and makes the result the live log.
 *
 * Live events for the thread that arrive meanwhile are held on the log, not
 * folded (`applyEvent`), and merged here by sequence onto what the pages
 * returned: one the pages already carried is skipped, one after them is
 * applied, so nothing that arrived during the load is lost or doubled. A
 * journal that was wiped or replaced is caught at subscribe (its head is
 * below the client's cursor), and every open log is then rebuilt with
 * `fresh` (ADR-094).
 */
export async function loadThread(
  threadId: ThreadId,
  sinceSeq = 0,
  options: { fresh?: boolean } = {},
): Promise<void> {
  const state = getState();
  const existing = state.logs[threadId] ?? createThreadLog();
  if (existing.loading) return;
  // Every page goes to the client this load started on, and the result lands
  // only in the view it started for (ADR-094).
  const app = getClient();
  const generation = viewGeneration;
  const outdated = readsOutdated.get(app);
  const shownBefore = state.threads[threadId];
  // A load that builds the log from nothing replaces its older side too: an
  // older page read for the log it replaces is not used (ADR-229).
  if (options.fresh === true || sinceSeq === 0) bumpTailEpoch(threadId);
  setState({
    ...state,
    logs: { ...state.logs, [threadId]: { ...existing, loading: true, held: [] } },
    threadErrors: omitKey(state.threadErrors, threadId),
  });
  /**
   * Whether the answer still belongs here. A dropped view takes nothing, and
   * neither does a log the daemon came back without events for: this read was
   * ended there, and another may run by now ({@link outdatedLogs}). A replaced
   * client (same identity) leaves the log to catch up again from
   * its own cursor rather than take an answer from a retired socket.
   */
  const stillCurrent = (): boolean => {
    if (generation !== viewGeneration || readsOutdated.get(app) !== outdated) return false;
    if (app === client) return true;
    const current = getState();
    const log = current.logs[threadId];
    if (log?.loading) {
      const { held: _held, heldOverflow: _overflow, ...rest } = log;
      setState({
        ...current,
        logs: { ...current.logs, [threadId]: { ...rest, loading: false, cached: rest.loaded } },
      });
    }
    return false;
  };

  try {
    // A fresh load builds the log from nothing while the copy on screen stays,
    // then replaces it whole.
    const fresh = options.fresh === true;
    const since = fresh ? 0 : sinceSeq;
    let log = fresh ? createThreadLog() : liveLog(existing);
    let pages = 0;
    // A log built from nothing starts at the thread's newest turns when the
    // daemon can read them first; older turns load as the reader scrolls up
    // (ADR-229). An older daemon sends the whole thread, as before.
    const tail = since === 0 && log.turns.length === 0 && app.threadTail;
    let earlier: number | undefined;
    // A paired session receives a long replay in pages that each fit one
    // transport frame. Keep asking from the last sequence until the daemon
    // says there is nothing more; an older daemon answers everything at once.
    for (;;) {
      const page = await app.request({
        type: "get_thread",
        thread_id: threadId,
        since_seq: pages === 0 ? since : log.nextSeq,
        // Whole summaries are most of a long replay and the fold ignores
        // them; the answer's own summary is current. An older daemon ignores
        // the flag and sends them anyway (ADR-101).
        skip_summaries: true,
        ...(tail && pages === 0
          ? { tail_turns: limitThreadReads(state.connection) ? SMALL_TAIL_TURNS : TAIL_TURNS }
          : {}),
      });
      if (!stillCurrent() || dropSpeculativeRead(threadId)) return;
      if (tail && pages === 0) {
        earlier = page.earlier;
        // The tail is folded as a partial log, so an update whose row lies
        // in an older turn waits for it instead of landing elsewhere.
        if (earlier !== undefined) log = { ...log, earlier };
      }
      // One draft per page: each turn is copied once, however many of the
      // page's events touch it (ADR-114).
      log = foldEvents(log, page.events);
      if (page.next_seq > log.nextSeq) log = { ...log, nextSeq: page.next_seq };
      pages += 1;
      if (!page.more || pages > 10_000) {
        // What waits for its frame came before this answer: it is folded, and
        // held, first, or an older summary would land after the page's.
        flushEvents();
        const current = getState();
        const onScreen = current.logs[threadId];
        // A summary that came by itself while this was read stays: a finished turn
        // does not run again, nor is a mode forgotten that the thread has by now.
        // The page's cursor cannot say that its own is newer: the daemon takes the
        // summary first and reads the journal after it (ADR-322).
        const shown = current.threads[threadId];
        const shownSeq = current.threadSeqs[threadId] ?? 0;
        const summary = shown && shown !== shownBefore ? shown : page.summary;
        // The sends this device has in flight are the ones on screen now: one
        // may have been sent, refused or queued since this read began. One its
        // pages already carried is left out: that would show it twice.
        if (onScreen) log = withoutDeliveredPending({ ...log, pending: onScreen.pending });
        // A tail's own rewinds are placed by the daemon's cut; one it could
        // not place a full read could not place either. Anything after it
        // (a catch-up page, a held event) that a partial log cannot place
        // makes it read its newest turns again (ADR-229).
        if (tail && log.needsTail) {
          const { needsTail: _needsTail, ...rest } = log;
          log = rest;
        }
        const held = [...(onScreen?.held ?? [])].sort((left, right) => left.seq - right.seq);
        log = foldEvents(log, held);
        const reread = log.needsTail === true;
        // An answer this device sent meanwhile is on the copy on screen, not
        // on the one the load started from (ADR-210).
        log = keepLocalApprovalStates(log, onScreen);
        // More arrived than were held: what the log has is right but may stop
        // short, so it reads the gap again from its own (confirmed) cursor.
        const overflowed = onScreen?.heldOverflow === true;
        log = {
          ...liveLog(log),
          loading: false,
          loaded: true,
          ...(overflowed || reread ? { cached: true } : {}),
          ...(reread ? { truncated: true } : {}),
        };
        setState({
          ...current,
          threads: { ...current.threads, [threadId]: summary },
          // How far the summary goes, not the log: held events are none of it.
          threadSeqs: {
            ...current.threadSeqs,
            [threadId]: Math.max(shownSeq, summary === page.summary ? page.next_seq : 0),
          },
          logs: { ...current.logs, [threadId]: log },
          threadErrors: omitKey(current.threadErrors, threadId),
        });
        // A long log read in full may take the kept logs past their budget.
        trimBytes();
        if (reread) void loadThread(threadId, 0, { fresh: true });
        else if (overflowed) void loadThread(threadId, log.nextSeq);
        // The summary only counts the queue; a thread opened while messages
        // wait needs its rows even before another event arrives.
        if (summary.queued_count > 0) void loadThreadQueue(threadId);
        return;
      }
    }
  } catch (error) {
    if (!stillCurrent() || dropSpeculativeRead(threadId, true)) return;
    const current = getState();
    const proto = toProtoError(error);
    const onScreen = current.logs[threadId];
    if (!onScreen) return;
    const logs = { ...current.logs };
    if (proto.code === "not_found" && onScreen.cached) {
      // A saved thread the daemon no longer has.
      delete logs[threadId];
    } else {
      // The gap it failed to read (and anything held meanwhile) is missing,
      // so a log with content stops taking live events until it reads its gap
      // again: it is never left marked live over a hole.
      const { held: _held, heldOverflow: _overflow, ...rest } = onScreen;
      logs[threadId] = {
        ...rest,
        loading: false,
        ...(rest.loaded ? { cached: true } : {}),
      };
    }
    setState({
      ...current,
      logs,
      threadErrors: { ...current.threadErrors, [threadId]: proto },
    });
  }
}

/** Normal opening window and size of explicit history reads (ADR-229). */
export const TAIL_TURNS = 20;
/** The most turns one page of a search through a thread's past asks for. */
const SEARCH_TURNS_MAX = 160;
/** Get several recent turns on screen first. Outstanding cards still come with them. */
const SMALL_TAIL_TURNS = 6;

/**
 * How many times each log was built again from nothing (ADR-229). An older
 * page read for one build is never joined onto the next, even when both cut
 * at the same sequence.
 */
const tailEpochs = new Map<ThreadId, number>();

function bumpTailEpoch(threadId: ThreadId): void {
  tailEpochs.set(threadId, (tailEpochs.get(threadId) ?? 0) + 1);
}

/** The older-page read each log is waiting on, by its own number (ADR-229). */
const earlierReads = new Map<ThreadId, number>();
let earlierReadCount = 0;

/**
 * Reads the turns before a log's `earlier` cut and puts them in front of it
 * (ADR-229): the newest `tailTurns` of them, with a new cut below
 * when older ones remain.
 *
 * The answer lands only in the view and on the log it was asked for: a
 * computer switched meanwhile drops it (parking already cleared its mark),
 * and a log rebuilt from nothing, cut elsewhere, or still loading something
 * else takes none of it. The line then offers the turns again.
 */
export async function loadEarlierTurns(
  threadId: ThreadId,
  tailTurns: number = TAIL_TURNS,
): Promise<void> {
  const state = getState();
  const log = state.logs[threadId];
  const before = log?.earlier;
  if (
    !log ||
    before === undefined ||
    log.loadingEarlier ||
    log.loading ||
    log.cached ||
    !log.loaded
  ) {
    return;
  }
  const app = getClient();
  const generation = viewGeneration;
  const epoch = tailEpochs.get(threadId) ?? 0;
  earlierReadCount += 1;
  const read = earlierReadCount;
  earlierReads.set(threadId, read);
  const { earlierFailed: _failed, ...ready } = log;
  setState({ ...state, logs: { ...state.logs, [threadId]: { ...ready, loadingEarlier: true } } });
  /** Whether this read still belongs to the view and the log it started for. */
  const mine = () =>
    generation === viewGeneration && app === client && earlierReads.get(threadId) === read;
  /** Ends this read without joining anything, offering the turns again. */
  const settle = (failed: boolean) => {
    if (!mine()) return;
    earlierReads.delete(threadId);
    const current = getState();
    const onScreen = current.logs[threadId];
    if (!onScreen?.loadingEarlier) return;
    const { loadingEarlier: _loading, ...rest } = onScreen;
    const mark = failed && onScreen.earlier === before;
    setState({
      ...current,
      logs: { ...current.logs, [threadId]: mark ? { ...rest, earlierFailed: true } : rest },
    });
  };
  try {
    // Folded as a partial log too: an update whose row is older still waits.
    let older = createThreadLog();
    let cursor = 0;
    let earlier: number | undefined;
    for (let pages = 0; ; pages += 1) {
      const page = await app.request({
        type: "get_thread",
        thread_id: threadId,
        since_seq: cursor,
        before_seq: before,
        skip_summaries: true,
        ...(pages === 0 ? { tail_turns: tailTurns } : {}),
      });
      if (!mine()) return;
      // A cut must move down, or the line would ask for the same page again.
      if (pages === 0 && page.earlier !== undefined && page.earlier < before) {
        earlier = page.earlier;
        older = { ...older, earlier };
      }
      older = foldEvents(older, page.events);
      cursor = Math.max(cursor, page.next_seq);
      if (!page.more || pages > 10_000) break;
    }
    const current = getState();
    const onScreen = current.logs[threadId];
    if (
      !onScreen ||
      onScreen.loading ||
      onScreen.cached ||
      onScreen.earlier !== before ||
      (tailEpochs.get(threadId) ?? 0) !== epoch
    ) {
      return settle(false);
    }
    earlierReads.delete(threadId);
    setState({
      ...current,
      logs: { ...current.logs, [threadId]: prependEarlier(older, onScreen, earlier) },
    });
    // Older turns add to what the kept logs hold.
    trimBytes();
  } catch {
    settle(true);
  }
}

/**
 * Reads older pages of a partial log until `found` says its turns hold what
 * is looked for, or no older turns are left (ADR-229): Find in thread, and a
 * message search that opens it, look in the whole thread, not only in the
 * newest turns a long thread opens with. It stops when `wanted` turns false
 * (the query changed), or when a page fails or is set aside (a reload); the
 * caller asks again once the log settles.
 *
 * Each page asks for twice as many turns as the one before, so text far back
 * takes a few round trips. On a slow link the pages stay small: a query that
 * changed must not wait behind a long answer nobody wants any more.
 */
export async function loadEarlierUntil(
  threadId: ThreadId,
  found: (turns: readonly StreamTurn[]) => boolean,
  wanted: () => boolean = () => true,
): Promise<void> {
  let turns = TAIL_TURNS;
  for (let pages = 0; pages < 10_000; pages += 1) {
    const log = getState().logs[threadId];
    if (!log || log.earlier === undefined || !wanted() || found(log.turns)) return;
    if (log.loadingEarlier || log.loading || log.cached || log.earlierFailed) return;
    const before = log.earlier;
    await loadEarlierTurns(threadId, turns);
    if (getState().logs[threadId]?.earlier === before) return;
    if (!limitThreadReads(getState().connection)) turns = Math.min(turns * 2, SEARCH_TURNS_MAX);
  }
}

/**
 * The answer states this device gave a card while a load ran (`sending`,
 * `unclear`, `error`), kept over what the load folded (ADR-210): the load
 * started from an older copy, or from nothing. A card the folded events
 * resolved stays resolved; one they still show pending keeps the state on
 * screen, so a lost reply never leaves its card stuck on `sending`.
 */
function keepLocalApprovalStates(log: ThreadLog, onScreen: ThreadLog | undefined): ThreadLog {
  if (!onScreen) return log;
  let approvals: ThreadLog["approvals"] | null = null;
  for (const [id, local] of Object.entries(onScreen.approvals)) {
    if (local.status !== "sending" && local.status !== "unclear" && local.status !== "error") {
      continue;
    }
    const folded = log.approvals[id];
    if (!folded || folded.status === "resolved" || folded.status === local.status) continue;
    approvals ??= { ...log.approvals };
    approvals[id] = local;
  }
  return approvals ? { ...log, approvals } : log;
}

export function ensureThread(threadId: ThreadId): void {
  const state = getState();
  const log = state.logs[threadId];
  if (log?.cached) {
    // A saved log is on screen; once connected, read what it is missing.
    if (!log.loading && state.connection.status === "online") void catchUpLog(threadId, log);
    return;
  }
  if (log?.loaded || log?.loading) return;
  if (hasOnlyRows(log) && mayHaveSavedLog(threadId)) {
    if (state.connection.status === "online" && !state.threadErrors[threadId]) {
      // Online: the live read and the saved copy start together rather than
      // one after the other. Whichever lands first is drawn; the live read
      // always replaces the saved copy (ADR-101).
      void loadThread(threadId, 0);
      void showSavedLog(threadId);
      return;
    }
    // Offline: show the saved copy, then come back to load or catch it up
    // once connected. The lookup happens once per thread per connection.
    const reading = showSavedLog(threadId);
    const lookup = savedLogLookups.get(threadId);
    void reading.then(() => {
      if (savedLogLookups.get(threadId) === lookup) ensureThread(threadId);
    });
    return;
  }
  // ThreadPane mounts before the first hello; onReady loads the active thread.
  if (state.connection.status !== "online") return;
  if (state.threadErrors[threadId]) return;
  void loadThread(threadId, log?.nextSeq ?? 0);
}

export function retryThread(threadId: ThreadId): void {
  const state = getState();
  setState({ ...state, threadErrors: omitKey(state.threadErrors, threadId) });
  const log = getState().logs[threadId];
  // The same rules as any catch-up: a saved, trimmed or stale log reads its
  // confirmed gap or is rebuilt whole; it never becomes "live" by a partial read.
  if (!log?.loaded) void loadThread(threadId, 0, { fresh: true });
  else if (log.cached || log.saved || log.truncated) void catchUpLog(threadId, log);
  else void loadThread(threadId, log.nextSeq);
}

/**
 * A conversation can be read again: what an earlier read of it failed with says
 * nothing any more, and would keep it from being loaded when it is opened.
 */
export function forgetLoadError(key: MachineKey | null, threadId: ThreadId): void {
  const state = getState();
  const { route } = state.ui;
  const inFront = key === null || key === state.focus;
  if (inFront && state.threadErrors[threadId] && openedThreadOf(route) === threadId) {
    retryThread(threadId);
    return;
  }
  patchMachine(key, (slice) =>
    slice.threadErrors[threadId] ? { threadErrors: omitKey(slice.threadErrors, threadId) } : null,
  );
}

// ---------------------------------------------------------------------------
// Live usage frames
//
// Usage ticks and schedules arrive outside the journal. Feature stores own
// those streams, but the thread list still needs a schedule to show "Resumes
// 14:32" without a full reload.
// ---------------------------------------------------------------------------

export function patchThreadSummary(threadId: ThreadId, patch: Partial<ThreadSummary>): void {
  const state = getState();
  const summary = state.threads[threadId];
  if (!summary) return;
  setState({ ...state, threads: { ...state.threads, [threadId]: { ...summary, ...patch } } });
}

export function applyResumeSchedule(schedule: ResumeSchedule | null): void {
  if (!schedule) {
    // A cleared schedule names no thread, so the cheap path is a fresh list.
    void loadThreads();
    return;
  }
  const summary = getState().threads[schedule.thread_id];
  if (!summary) return;
  patchThreadSummary(schedule.thread_id, {
    resume_at: schedule.resume_at,
    limit: summary.limit
      ? { ...summary.limit, reset_at: schedule.resume_at }
      : {
          harness: null,
          reset_at: schedule.resume_at,
          message: schedule.reason,
        },
  });
}

export function applyLimitObservation(status: LimitStatus): void {
  if (!status.thread_id) return;
  patchThreadSummary(status.thread_id, {
    agent_state: "rate_limited",
    limit: {
      harness: status.harness,
      reset_at: status.reset_at,
      message: status.message,
    },
  });
}

// ---------------------------------------------------------------------------
// Event projection
// ---------------------------------------------------------------------------

function omitKey<T>(record: Record<string, T>, key: string): Record<string, T> {
  if (!(key in record)) return record;
  const next = { ...record };
  delete next[key];
  return next;
}

/**
 * The optimistic row a new thread replaces, if it is one this client started.
 *
 * A thread that carries a start id belongs only to the start that sent that
 * id; another device's thread never consumes a row of ours. A thread without
 * one (an older daemon or client) can only take a row that has no id either,
 * matched by its title, else the oldest.
 */
function pendingCreateFor(
  summary: ThreadSummary,
  pendingCreates: PendingCreate[],
): PendingCreate | undefined {
  if (summary.start_id) {
    return pendingCreates.find((pending) => pending.startId === summary.start_id);
  }
  const unkeyed = pendingCreates.filter((pending) => pending.startId === undefined);
  return (
    unkeyed.find((pending) =>
      summary.title.toLowerCase().startsWith(pending.prompt.slice(0, 24).toLowerCase()),
    ) ?? unkeyed[0]
  );
}

/** Folds one server event into a state; exposed for tests. */
export function applyEvent(state: AppState, envelope: EventEnvelope): AppState {
  const { event } = envelope;

  // A host was switched on or off (ADR-057); the daemon sends its whole list.
  if (event.type === "hosts_changed") {
    return { ...state, ...hostsFrom(state, event.hosts, state.daemonMachineId) };
  }
  // Not in the journal, so it is no part of a log and must not move a log's
  // cursor, even when it names a thread (`memory_changed`). Feature stores
  // listen for these themselves.
  if (isTransientEvent(event)) return state;

  if (event.type === "thread_upserted") {
    const { type: _type, ...summary } = event;
    let threads = { ...state.threads, [summary.thread_id]: summary };
    const threadSeqs = { ...state.threadSeqs, [summary.thread_id]: envelope.seq };
    let logs = state.logs;
    let pendingCreates = state.pendingCreates;
    let ui = state.ui;

    if (!state.threads[summary.thread_id]) {
      const consumed = pendingCreateFor(summary, pendingCreates);
      if (consumed) {
        threads = { ...threads };
        logs = { ...logs };
        const optimisticLog = logs[consumed.tempId];
        delete threads[consumed.tempId];
        delete logs[consumed.tempId];
        if (optimisticLog) logs[summary.thread_id] = optimisticLog;
        // A connection that follows only its threads' transcripts did not
        // name this one until now, so detail written before the next watch
        // update may be missing: it is read once more, whole (ADR-114).
        // The event's own connection decides: a newer computer in the back
        // can sit behind an older one in front, or the other way round.
        const source = foldingFor === null ? client : background.get(foldingFor)?.client;
        if (optimisticLog && source?.threadWatch) adoptedStarts.push(summary.thread_id);
        pendingCreates = pendingCreates.filter((pending) => pending.tempId !== consumed.tempId);
        // Text typed while the thread was still optimistic belongs to the
        // real id now; the temp id is never written to storage.
        moveStartedDraft(foldingFor, summary.host, consumed.tempId, summary.thread_id);
        renameOpened(consumed.tempId, summary.thread_id, foldingFor);
        if (ui.route.kind === "thread" && ui.route.threadId === consumed.tempId) {
          ui = {
            ...ui,
            route: { kind: "thread", threadId: summary.thread_id },
            selectedThreadId: summary.thread_id,
          };
        }
      }
    }

    return {
      ...state,
      threads,
      threadSeqs,
      logs,
      pendingCreates,
      ui,
    };
  }

  // Every thread-scoped event names its thread; there is no "last event"
  // ownership inference left to go wrong on a busy daemon.
  const threadId = "thread_id" in event ? event.thread_id : null;
  if (!threadId) {
    return state;
  }

  const currentLog = state.logs[threadId] ?? createThreadLog();
  // Do not materialise a partial transcript for a thread that was never
  // loaded: `ensureThread` asks for its full history and the sequence numbers
  // keep that load idempotent.
  // Only a live log folds events. One that is loading holds them for the
  // load to merge in order; a saved or stale one may stop short of this
  // event's predecessor and is caught up by sequence instead (ADR-094).
  let folded: ThreadLog | null = null;
  if (currentLog.loading) {
    const held = currentLog.held ?? [];
    folded =
      held.length >= HELD_EVENTS_MAX
        ? { ...currentLog, heldOverflow: true }
        : { ...currentLog, held: [...held, { seq: envelope.seq, event }] };
  } else if (
    currentLog.loaded &&
    !currentLog.cached &&
    // A read of the thread can overtake events still waiting for their frame:
    // the log already holds those.
    envelope.seq > currentLog.nextSeq
  ) {
    folded = foldEvent(currentLog, event, { seq: envelope.seq });
    if (envelope.seq > folded.nextSeq) folded = { ...folded, nextSeq: envelope.seq };
    if (folded.needsTail) {
      // A partial log met something it cannot place (ADR-229): it stops
      // taking live events and is read again from its newest turns, at once
      // in front and when its computer comes back to the front otherwise.
      const { needsTail: _needsTail, ...rest } = folded;
      folded = { ...rest, cached: true, truncated: true };
      if (foldingFor === null) staleTails.push(threadId);
    }
  }

  const summary = state.threads[threadId];
  const nextSummary = summary ? summaryAfter(summary, event) : summary;
  const threadsChanged = nextSummary !== summary && nextSummary !== undefined;
  const logChanged = folded !== null && folded !== currentLog;
  if (!threadsChanged && !logChanged) return state;

  // Most events (every streamed token) change only the log. The thread map
  // keeps its identity then, so the list, the sidebar and everything else
  // that reads `threads` is not drawn again for them (ADR-114).
  return {
    ...state,
    threads: threadsChanged ? { ...state.threads, [threadId]: nextSummary } : state.threads,
    logs: logChanged && folded ? { ...state.logs, [threadId]: folded } : state.logs,
  };
}

/**
 * The summary as an event leaves it until the daemon's next upsert says
 * otherwise; the same object when the event changes nothing it shows.
 */
export function summaryAfter(summary: ThreadSummary, event: Event): ThreadSummary {
  const patch: Partial<ThreadSummary> = {};
  if (event.type === "agent_state_changed") {
    patch.agent_state = event.state;
    if (event.state === "awaiting_approval") patch.needs_attention = true;
  }
  if (event.type === "turn_started") {
    // An ADR-056 daemon sorts by `working`, not the legacy `tab`, so set
    // both and the row moves to Working now rather than when the next
    // summary lands. Turn end is left to the daemon: it holds the row in
    // Working for a 2-second grace that clearing `working` here would skip.
    patch.tab = "working";
    if (!isLegacySummary(summary)) patch.working = true;
    patch.unread = false;
    patch.last_activity = event.started_at;
  }
  if (event.type === "approval_requested") {
    patch.agent_state = "awaiting_approval";
    patch.needs_attention = true;
  }
  if (event.type === "usage_limit_hit") {
    patch.agent_state = "rate_limited";
    patch.needs_attention = !event.auto_resume;
  }
  // Older error rows can also carry a non-blocking notice.
  if (
    event.type === "error" &&
    harnessUpdateWait(event.message) === null &&
    !isLegacyHookNotice(event)
  ) {
    patch.needs_attention = true;
  }
  if (event.type === "turn_completed") {
    patch.last_activity = new Date().toISOString();
  }
  if (event.type === "guest_requested") {
    patch.pending_guest_requests = (summary.pending_guest_requests ?? 0) + 1;
    patch.needs_attention = true;
  }
  if (event.type === "guest_request_resolved") {
    patch.pending_guest_requests = Math.max(0, (summary.pending_guest_requests ?? 0) - 1);
  }
  let changed = false;
  for (const key of Object.keys(patch) as Array<keyof ThreadSummary>) {
    if (summary[key] !== patch[key]) {
      changed = true;
      break;
    }
  }
  return changed ? { ...summary, ...patch } : summary;
}

// ---------------------------------------------------------------------------
// Thread actions
// ---------------------------------------------------------------------------

/** A thread action; its failure toast is `shell:threadActions.<kind>`. */
export type ThreadActionKind =
  | "settle"
  | "unsettle"
  | "archive"
  | "unarchive"
  | "pin"
  | "unpin"
  | "snooze"
  | "wake"
  | "autoSettle"
  | "continue"
  | "continueAfterRestart"
  | "reorder"
  | "interrupt"
  | "mode"
  | "model"
  | "effort"
  | "fastOn"
  | "fastOff"
  | "rename"
  | "switchHarness"
  | "rewind";

/**
 * Takes a thread action's failure reason in place of its toast. `unclear`:
 * the request was written but no answer came back, so it may have landed
 * (ADR-210); that is not a failure.
 */
type ActionReport = (message: string, unclear?: boolean) => void;

/**
 * Hears that a thread was refused, just before the notice that says so, and
 * may give that notice something to press. A lost answer is not a refusal
 * (ADR-210), and never comes here.
 */
export type OnRefused = (threadId: ThreadId) => ToastAction | undefined;

/** The host a thread runs on, or the words for "the host" when it is gone. */
function threadHost(threadId: ThreadId): string {
  return summaryOf(threadId)?.host ?? i18n.t("shell:threadActions.theHost");
}

/**
 * What became of an action. `unclear`: the request was written but no answer
 * came back, so it may have landed; the thread's next summary says (ADR-210).
 */
export type Answer = "accepted" | "refused" | "unclear";

/** What a request that threw says about its action. */
export function answerOf(error: unknown): Answer {
  return outcomeUnknown(error) && !neverDispatched(error) ? "unclear" : "refused";
}

async function accepted(answer: Promise<Answer>): Promise<boolean> {
  return (await answer) === "accepted";
}

type ThreadActionBody = Extract<
  ClientRequest,
  {
    type:
      | "set_thread_tab"
      | "set_thread_runtime_mode"
      | "set_thread_model"
      | "set_thread_reasoning_effort"
      | "set_thread_fast"
      | "snooze"
      | "interrupt"
      | "force_stop_agent"
      | "rename_thread"
      | "settle_thread"
      | "unsettle_thread"
      | "archive_thread"
      | "unarchive_thread"
      | "pin_thread"
      | "unpin_thread"
      | "reorder_active_thread"
      | "reorder_pinned_thread"
      | "set_thread_auto_settle"
      | "continue_thread"
      | "answer_interrupted_question"
      | "set_thread_continue_after_restart";
  }
>;

/** How a placement action goes out. */
type SendHow = {
  /**
   * Where a failure goes instead of its own toast: a bulk action (ADR-146)
   * collects every thread's reason and says them once.
   */
  report?: ActionReport;
  onRefused?: OnRefused | undefined;
  /** Holds the request, though not its place in line, until this resolves. */
  gate?: Promise<void>;
  /** Other threads the same request changes: a drop's neighbours. */
  also?: readonly ThreadId[];
  /**
   * A step of an Undo pressed at `pressedAt`, which has the thread's turn and
   * took down other Undos at the press.
   */
  step?: { pressedAt: number };
};

/** Runs `run` when every earlier press on these threads (merged-list ids) was answered. */
export function inThreadTurn<T>(threadIds: readonly ThreadId[], run: () => Promise<T>): Promise<T> {
  return inTurn(
    threadIds.map((id) => fixedThreadId(id)),
    run,
  );
}

/** What decides a thread's pin, over a group's older pin or unpin still waiting to go. */
const PLACES_PIN: ReadonlySet<ThreadActionKind> = new Set<ThreadActionKind>([
  "pin",
  "unpin",
  "settle",
  "archive",
]);
const pinsPlaced = new Map<ThreadId, number>();
const PINS_PLACED_MAX = 200;

/**
 * When the newest such action a thread's computer took from this device was
 * pressed, or null; `id` is the thread's fixed one.
 */
export function pinPlacedAt(id: ThreadId): number | null {
  return pinsPlaced.get(id) ?? null;
}

/**
 * Asks for a change of a thread's place or name, in the order of the presses
 * on that thread. Only these go through the line: a Stop must not wait behind
 * a pin, and a model or permission choice must stay ahead of the message sent
 * after it, which goes straight out.
 */
function placeThread(
  threadId: ThreadId,
  label: ThreadActionKind,
  body: ThreadActionBody,
  how: SendHow = {},
): Promise<Answer> {
  // Another computer can come to the front while this waits its turn.
  const fixed = fixedThreadId(threadId);
  const pressedAt = how.step?.pressedAt ?? Date.now();
  const ask = async () => {
    const answer = await askThread(fixed, label, body, how);
    if (answer === "accepted" && PLACES_PIN.has(label)) {
      setBounded(pinsPlaced, fixed, pressedAt, PINS_PLACED_MAX);
    }
    return answer;
  };
  if (how.step) return ask();
  return inThreadTurn([fixed, ...(how.also ?? [])], async () => {
    if (how.gate) await how.gate;
    return ask();
  });
}

/** Sends an action now, whatever else is on its way for the thread. */
function runThreadAction(
  threadId: ThreadId,
  label: ThreadActionKind,
  body: ThreadActionBody,
): Promise<boolean> {
  return accepted(askThread(threadId, label, body));
}

async function askThread(
  threadId: ThreadId,
  label: ThreadActionKind,
  body: ThreadActionBody,
  { report, onRefused }: Pick<SendHow, "report" | "onRefused"> = {},
): Promise<Answer> {
  const placement =
    (body.type === "set_thread_tab" && isPlacementMove(body.tab)) ||
    body.type === "settle_thread" ||
    body.type === "unsettle_thread" ||
    body.type === "archive_thread" ||
    body.type === "unarchive_thread";
  // A row of another computer is acted on through that computer's own
  // connection, by its own id (ADR-115); the computer in front stays. What
  // is in flight is marked on that computer too, under its own id, and
  // cleared there whichever computer is in front by then.
  const { key, threadId: own, client: app } = threadTarget(threadId);
  const refuse = (why: string): Answer => {
    const action = onRefused?.(threadId);
    if (report) report(why);
    else {
      pushToast({
        variant: "error",
        title: i18n.t(`shell:threadActions.${label}`, { host: threadHost(threadId) }),
        description: why,
        // Its own notice: the same words about another thread must not keep this button.
        ...(action ? { action, id: `refused ${threadId}` } : {}),
      });
    }
    return "refused";
  };
  if (!app) {
    // Said only where somebody waits for it: the list shows the rest.
    return report || onRefused ? refuse(i18n.t("shell:bulk.notConnected")) : "refused";
  }
  const request = { ...body, thread_id: own };
  setPendingAction(key, own, label);
  try {
    await app.request(request);
    // Moving a thread into Done or Settled is the person's placement, not the
    // daemon finishing a turn: tell the notifier so it cannot pin a remembered
    // live completion on the Done update that follows. A pin toggle only moves
    // through Working and is not a placement. The note is written only after
    // the daemon accepted the move; a failed move changed nothing to explain.
    if (placement) noteManualPlacement(threadId);
    return "accepted";
  } catch (error) {
    const proto = toProtoError(error);
    if (
      body.type === "interrupt" &&
      (sliceFor(key)?.threads[own]?.turn_controls?.stopping || proto.code === "conflict")
    )
      return "accepted";
    // Written, but no reply came back even after any resend: it may have
    // landed, and the thread's own update shows it if it did. That is not a
    // failure to report as one (ADR-210).
    if (answerOf(error) === "unclear") {
      const unclear = i18n.t("shell:threadActions.mayNotHaveSent", { host: threadHost(threadId) });
      if (report) {
        report(unclear, true);
        return "unclear";
      }
      pushToast({
        variant: "info",
        title: unclear,
        description: i18n.t("shell:threadActions.mayNotHaveSentHint"),
      });
      return "unclear";
    }
    return refuse(proto.hint ?? proto.message);
  } finally {
    setPendingAction(key, own, undefined, label);
  }
}

/** Marks (or clears) what is in flight on a thread, on its own computer. */
function setPendingAction(
  key: MachineKey | null,
  threadId: ThreadId,
  label: ThreadActionKind | undefined,
  /** Clears only this one: another action may have started since. */
  only?: ThreadActionKind,
): void {
  patchMachine(key, (slice) =>
    only !== undefined && slice.pendingActions[threadId] !== only
      ? null
      : { pendingActions: { ...slice.pendingActions, [threadId]: label } },
  );
}

// ---------------------------------------------------------------------------
// Actions that show at the press (ADR-296)
// ---------------------------------------------------------------------------

/** What an action changes on the threads it is about, before their computer says so. */
export type PatchPlan = {
  /** Merged-list ids, and each thread as it will read, from how it shows now. */
  changes: ReadonlyArray<{
    threadId: ThreadId;
    change: (shown: ThreadSummary) => ThreadSummary;
  }>;
  /** Fields the action leaves alone but whose change outdates it. */
  watch?: ReadonlyArray<keyof ThreadSummary>;
  /** Whether the daemon would take it now; false shows nothing early. */
  allowed?: (shown: ThreadSummary, daemonNow: number) => boolean;
  drop?: true;
};

let nextPatchId = 1;
/** How long an accepted action waits for the summaries before it lets go anyway. */
const PATCH_RELEASE_MS = 4_000;

type SlicePatches = Map<MachineKey | null, PendingPatches>;

function writePatches(next: SlicePatches): void {
  const before = getState();
  let state = before;
  for (const [key, pendingPatches] of next) {
    if (key === null || key === before.focus) {
      state = { ...state, pendingPatches };
      continue;
    }
    const slice = state.elsewhere[key];
    if (!slice) continue;
    state = { ...state, elsewhere: { ...state.elsewhere, [key]: { ...slice, pendingPatches } } };
  }
  if (state !== before) setState(state);
}

/** Every computer with something pending. */
function patchedSlices(state: AppState = getState()): Array<[MachineKey | null, MachineSlice]> {
  const slices: Array<[MachineKey | null, MachineSlice]> = [
    [state.focus, state],
    ...Object.entries(state.elsewhere),
  ];
  return slices.filter(([, slice]) => Object.keys(slice.pendingPatches ?? {}).length > 0);
}

/** `patches` with each thread's own list run through `edit`; the same object when none changed. */
function editPatches(
  patches: PendingPatches,
  edit: (own: readonly ThreadPatch[], threadId: ThreadId) => readonly ThreadPatch[],
): PendingPatches {
  let next = patches;
  for (const [threadId, own] of Object.entries(patches)) {
    const kept = edit(own, threadId);
    if (kept === own) continue;
    if (next === patches) next = { ...patches };
    if (kept.length === 0) delete next[threadId];
    else next[threadId] = kept;
  }
  return next;
}

/**
 * Shows several actions at once, in one store update; answers an id for each,
 * or null for one that shows nothing early. That is every action while its
 * computer is not online (never pretend a write succeeded, docs/ux.md), on a
 * daemon from before ADR-056, on a thread that is moving away, and one the
 * daemon may refuse.
 */
export function layPatches(plans: readonly PatchPlan[]): Array<number | null> {
  const state = getState();
  const next: SlicePatches = new Map();
  const ids = plans.map((plan) => {
    const id = nextPatchId++;
    let laid = false;
    for (const { threadId, change } of plan.changes) {
      const { key, threadId: own } = threadTarget(threadId, state);
      const slice = sliceFor(key, state);
      const live = slice?.threads[own];
      if (!slice || !live || slice.connection.status !== "online") continue;
      if (slice.threadLifecycle < 2 || isLegacySummary(live)) continue;
      const patches = next.get(key) ?? { ...slice.pendingPatches };
      const shown = shownThread({ threads: slice.threads, pendingPatches: patches }, own) ?? live;
      if (moveClosed(shown)) continue;
      if (plan.allowed?.(shown, threadDaemonNow(threadId, Date.now(), state)) === false) continue;
      const fields = changedFields(shown, change(shown));
      if (Object.keys(fields).length === 0) continue;
      const base = valuesOf(live, fields);
      for (const field of plan.watch ?? []) base[field] = live[field];
      const patch: ThreadPatch = {
        id,
        fields,
        base,
        hand: handOf(live),
        done: false,
        ...(plan.drop ? { drop: true } : {}),
      };
      patches[own] = [...(patches[own] ?? []), patch];
      next.set(key, patches);
      laid = true;
    }
    return laid ? id : null;
  });
  if (next.size > 0) {
    patchWatch ??= store.subscribe(judgePatches);
    writePatches(next);
  }
  return ids;
}

/** Edits every list of patches that holds `id`; answers whether any did. */
function editPatch(
  id: number,
  edit: (own: readonly ThreadPatch[]) => readonly ThreadPatch[],
): boolean {
  const next: SlicePatches = new Map();
  for (const [key, slice] of patchedSlices()) {
    const patches = editPatches(slice.pendingPatches, (own) =>
      own.some((patch) => patch.id === id) ? edit(own) : own,
    );
    if (patches !== slice.pendingPatches) next.set(key, patches);
  }
  if (next.size > 0) writePatches(next);
  return next.size > 0;
}

function dropPatch(id: number): void {
  editPatch(id, (own) => own.filter((patch) => patch.id !== id));
}

/**
 * The action was answered. Refused, the thread reads as the daemon has it
 * again. Otherwise it holds until the next summary says what became of it, or
 * for a few seconds, should none come.
 */
export function endPatch(id: number | null, answer: Answer): void {
  if (id === null) return;
  if (answer === "refused") {
    dropPatch(id);
    return;
  }
  const held = editPatch(id, (own) =>
    own.map((patch) => (patch.id === id ? { ...patch, done: true } : patch)),
  );
  if (held) setTimeout(() => dropPatch(id), PATCH_RELEASE_MS);
}

let patchWatch: (() => void) | null = null;
/** The list each set of patches was last compared with, so other store updates cost nothing. */
const judged = new WeakMap<PendingPatches, Record<ThreadId, ThreadSummary>>();

/** Lets go of every patch the daemon's summaries now show or overrule. */
function judgePatches(): void {
  const slices = patchedSlices();
  if (slices.length === 0) {
    patchWatch?.();
    patchWatch = null;
    return;
  }
  const next: SlicePatches = new Map();
  for (const [key, slice] of slices) {
    if (judged.get(slice.pendingPatches) === slice.threads) continue;
    judged.set(slice.pendingPatches, slice.threads);
    const patches = editPatches(slice.pendingPatches, (own, threadId) => {
      const live = slice.threads[threadId];
      return live ? stillPending(live, own) : [];
    });
    if (patches !== slice.pendingPatches) next.set(key, patches);
  }
  if (next.size > 0) writePatches(next);
}

/** Shows `plan` while `send` runs, and takes it back when `send` was refused. */
export async function showEarly(plan: PatchPlan, send: () => Promise<Answer>): Promise<Answer> {
  // Sent first: what a request reads from the thread is from before its own change.
  const sent = send();
  const [id = null] = layPatches([plan]);
  let answer: Answer = "refused";
  try {
    answer = await sent;
  } finally {
    endPatch(id, answer);
  }
  return answer;
}

/** An action on its way, with the Undo that puts its thread back. */
type UndoableAction = { sent: Promise<Answer>; undo: UndoEntry };

/**
 * Shows an action and its Undo at the press; a refusal takes both back. An
 * action that shows nothing early offers its Undo once it was accepted.
 */
async function runUndoable(plan: PatchPlan | null, start: () => UndoableAction): Promise<Answer> {
  const { sent, undo } = start();
  const [id = null] = plan ? layPatches([plan]) : [];
  if (id !== null) showUndoNotice(undo);
  const answer = await sent;
  endPatch(id, answer);
  if (id === null && answer === "accepted") showUndoNotice(undo);
  else if (id === null || answer === "refused") undo.claim.finish();
  return answer;
}

const stampNow = () => new Date().toISOString();

/** The daemon refuses to put away a thread that works, waits for the person or is about to start. */
function canPutAway(shown: ThreadSummary, daemonNow: number): boolean {
  return !settleRefused(shown) && !hasQueuedTurnStart(shown, daemonNow);
}

function settlePlan(threadId: ThreadId): PatchPlan {
  const now = stampNow();
  return {
    changes: [{ threadId, change: (thread) => applyDrop(thread, "settled", now) }],
    allowed: canPutAway,
  };
}

function archivePlan(threadId: ThreadId): PatchPlan {
  const now = stampNow();
  return {
    changes: [
      {
        threadId,
        change: (thread) => ({ ...applyDrop(thread, "settled", now), archived_at: now }),
      },
    ],
    allowed: (shown, daemonNow) =>
      canPutAway(shown, daemonNow) && shown.parent_thread_id == null && shown.side_chat_of == null,
  };
}

function unarchivePlan(threadId: ThreadId): PatchPlan {
  const now = stampNow();
  return {
    changes: [
      {
        threadId,
        change: (thread) => {
          const { archived_at: archivedAt, ...settled } = thread;
          // Archiving a thread that was not settled settles it in the same
          // moment, so restoring it puts it back in Active.
          return archivedAt != null && thread.settled_at === archivedAt
            ? applyDrop(thread, "active", now)
            : settled;
        },
      },
    ],
  };
}

function pinPlan(threadId: ThreadId, orderKey: string | undefined): PatchPlan {
  const now = stampNow();
  return {
    changes: [{ threadId, change: (thread) => applyDrop(thread, "pinned", now, orderKey) }],
  };
}

function unpinPlan(threadId: ThreadId): PatchPlan {
  return { changes: [{ threadId, change: withoutPin }] };
}

function unsettlePlan(threadId: ThreadId): PatchPlan {
  const now = stampNow();
  return { changes: [{ threadId, change: (thread) => applyDrop(thread, "active", now) }] };
}

function snoozePlan(threadId: ThreadId, until: string | null): PatchPlan {
  const now = stampNow();
  return {
    changes: [
      {
        threadId,
        change: (thread) => {
          const { snooze_until: _until, snoozed_at: _at, ...awake } = thread;
          return until === null
            ? { ...awake, snoozed_until: null }
            : { ...awake, snoozed_until: until, snooze_until: until, snoozed_at: now };
        },
      },
    ],
    allowed: (shown, daemonNow) =>
      until === null ||
      (!isArchived(shown) &&
        shown.agent_state !== "awaiting_approval" &&
        canSnooze(shown, daemonNow)),
  };
}

/** Puts a thread back where it showed before the action an Undo takes back. */
function restorePlan(threadId: ThreadId, before: ThreadSummary | undefined): PatchPlan {
  return {
    changes: before ? [{ threadId, change: (thread) => withPlacement(thread, before) }] : [],
  };
}

// The Undo notice is one toast with an Undo button, replaced as actions add up.
let undoToast: ToastId | null = null;
setUndoNoticeView({
  show: (notice) => {
    if (undoToast !== null) dismissToast(undoToast);
    undoToast = null;
    if (!notice) return;
    undoToast = pushToast({
      title: i18n.t(`shell:undo.${notice.action}`, { count: notice.count }),
      // No list shows an archived thread, so its notice says where it went.
      ...(notice.action === "archived"
        ? { description: i18n.t("shell:undo.archivedWhere", { count: notice.count }) }
        : {}),
      variant: "info",
      ttlMs: UNDO_WINDOW_MS,
      action: {
        label: i18n.t("shell:undo.action"),
        onClick: () => void undoLatestThreadAction(),
      },
    });
  },
  undone: (action, count) => {
    pushToast({
      title: i18n.t(`shell:undo.undone_${action}`, { count }),
      variant: "success",
    });
  },
});

/** Whether the daemon accepts the ADR-056 lifecycle requests. */
export function threadLifecycleSupported(state: AppState = getState()): boolean {
  return state.threadLifecycle >= 2;
}

/**
 * Whether a thread's own computer accepts the ADR-056 lifecycle requests,
 * whichever computer is in front: each computer's daemon may be a different
 * version, so a request about a thread is shaped for the one that receives it.
 */
export function threadLifecycleFor(id: string, state: AppState = getState()): boolean {
  const slice = sliceFor(threadTarget(id, state).key, state);
  return slice !== undefined && slice.threadLifecycle >= 2;
}

/** Whether a thread's own computer can archive it (`thread_lifecycle` 6, ADR-274). */
export function threadArchiveFor(id: string, state: AppState = getState()): boolean {
  const slice = sliceFor(threadTarget(id, state).key, state);
  return slice !== undefined && slice.threadLifecycle >= 6;
}

/** Whether any connected computer can archive, for a page that lists every computer's threads. */
export function anyThreadArchive(state: AppState = getState()): boolean {
  return [state, ...Object.values(state.elsewhere)].some((slice) => slice.threadLifecycle >= 6);
}

/**
 * This device's `clientNow` on the clock of the daemon that holds the thread
 * (its hello's `daemon_now`), for comparing with the times that daemon
 * stamped: a message's age, the queued-turn window. `clientNow` itself when
 * that daemon did not say its clock or is not connected.
 */
export function threadDaemonNow(
  id: string,
  clientNow: number,
  state: AppState = getState(),
): number {
  return threadTarget(id, state).client?.toDaemonClock?.(clientNow) ?? clientNow;
}

/**
 * Whether the daemon takes a drag's whole move as one request and keeps the
 * shared snooze options (`thread_lifecycle` 3). Dragging, Move up and down
 * and Arrange threads need it, so a refused drop never leaves half a move.
 */
export function threadArrangeSupported(state: AppState = getState()): boolean {
  return state.threadLifecycle >= 3;
}

/**
 * Whether the daemon settles threads from their linked pull requests
 * (`thread_lifecycle` 4). An older one stores "settle on merge" but never acts
 * on it, so the switch stays off and cannot be changed there.
 */
export function threadPullRequestSettleSupported(state: AppState = getState()): boolean {
  return state.threadLifecycle >= 4;
}

/**
 * Whether the daemon makes a start idempotent by its client start id and
 * echoes the id on the new thread (`thread_lifecycle` 5, ADR-062). Only then
 * is a start whose answer was lost sent again: an older daemon would make a
 * second thread.
 */
export function startIdsOn(machine: MachineKey | null): boolean {
  return (sliceFor(machine)?.threadLifecycle ?? 1) >= 5;
}

/**
 * The one identity an Undo claim has for a thread: its computer and that
 * computer's own id. A merged-list id is plain for the computer in front and
 * scoped for another, so the same thread can arrive either way (a row's own
 * menu, or Unpin group, which scopes every member); claiming and dropping by
 * this identity makes both name one claim.
 */
function undoIdentity(id: string, state: AppState = getState()): string {
  return fixedThreadId(id, state);
}

/**
 * A merged-list id fixed to the computer it names now (ADR-115): a plain id
 * (the computer in front's thread) comes back scoped with that computer, so
 * it keeps naming the same thread after another computer comes to the front.
 * Whatever sends a request later, after an await or from an Undo, holds this.
 */
export function fixedThreadId(id: string, state: AppState = getState()): ThreadId {
  const { key, threadId } = threadTarget(id, state);
  return idOn(key, threadId);
}

/** Starts an Undo claim for a thread (any merged-list id), by its computer-scoped identity. */
export function claimThreadUndo(kind: UndoKind, id: string, press?: UndoPress): UndoClaim {
  return beginUndoClaim(kind, undoIdentity(id), press);
}

/** Drops an Undo claim for a thread (any merged-list id) a later action replaced. */
function dropThreadUndo(kind: UndoKind, id: string): void {
  invalidateUndo(kind, undoIdentity(id));
}

/** The thread as an Undo plan reads it, from its summary before the action. */
function undoState(threadId: ThreadId, summary: ThreadSummary | undefined): UndoThreadState | null {
  if (!summary) return null;
  if (!threadLifecycleFor(threadId)) {
    return { pinnedAt: summary.pinned ? "" : null, legacyTab: summary.tab };
  }
  return {
    pinnedAt: summary.pinned_at ?? (summary.pinned ? "" : null),
    pinOrderKey: summary.pin_order_key ?? null,
    activeOrderKey: summary.active_order_key ?? null,
    unsettledAt: summary.unsettled_at ?? null,
    // The stored snooze, kept even while a raised hand shows the thread early.
    snoozedUntil: summary.snooze_until ?? summary.snoozed_until ?? null,
  };
}

/**
 * The key for a pin on top. The merged list orders every computer's pins by
 * key (ADR-115), so the top is above all of them, those on their way too.
 */
function topPinKey(state: AppState = getState()): string | null {
  return topOfRunOrderKey(
    everyThread(state)
      .filter((thread) => thread.pinned)
      .map((thread) => thread.pin_order_key),
  );
}

/** The Undos each action takes down at the press: they would fight it. */
const OUTDATED: Partial<Record<ThreadActionKind, readonly UndoKind[]>> = {
  // Pinning clears the snooze and reopens a settled or archived thread.
  pin: ["pin", "settle", "snooze", "archive"],
  unsettle: ["settle", "archive"],
  wake: ["snooze"],
  // Re-pinning or re-snoozing would un-settle.
  settle: ["pin", "snooze", "archive"],
  archive: ["settle", "pin", "snooze"],
  unarchive: ["archive"],
};

function dropOutdatedUndos(threadId: ThreadId, action: ThreadActionKind): void {
  for (const kind of OUTDATED[action] ?? []) dropThreadUndo(kind, threadId);
}

/** Sends a pin, at the top of the pinned run unless an order key is given. */
function sendPin(
  threadId: ThreadId,
  orderKey?: string,
  sectionKeys?: ThreadOrderKey[],
  how: SendHow = {},
): Promise<Answer> {
  if (!how.step) dropOutdatedUndos(threadId, "pin");
  if (!threadLifecycleFor(threadId)) {
    return placeThread(
      threadId,
      "pin",
      { type: "set_thread_tab", thread_id: threadId, tab: "working", pinned: true },
      how,
    );
  }
  const key = orderKey ?? topPinKey() ?? undefined;
  return placeThread(
    threadId,
    "pin",
    {
      type: "pin_thread",
      thread_id: threadId,
      ...(key ? { order_key: key } : {}),
      ...(sectionKeys ? { section_keys: sectionKeys } : {}),
    },
    how,
  );
}

function sendUnsettle(
  threadId: ThreadId,
  restoreUnsettledAt?: string | null,
  placement?: ActivePlacement,
  how: SendHow = {},
): Promise<Answer> {
  if (!how.step) dropOutdatedUndos(threadId, "unsettle");
  if (!threadLifecycleFor(threadId)) {
    return placeThread(
      threadId,
      "unsettle",
      { type: "set_thread_tab", thread_id: threadId, tab: "done", pinned: false },
      how,
    );
  }
  return placeThread(
    threadId,
    "unsettle",
    {
      type: "unsettle_thread",
      thread_id: threadId,
      restore: restoreUnsettledAt !== undefined,
      ...(restoreUnsettledAt ? { restore_unsettled_at: restoreUnsettledAt } : {}),
      ...(placement ? { placement } : {}),
    },
    how,
  );
}

/** Snoozes until a time, or wakes with `null`. */
function sendSnooze(
  threadId: ThreadId,
  until: string | null,
  placement?: ActivePlacement,
  how: SendHow = {},
): Promise<Answer> {
  const action = until ? "snooze" : "wake";
  if (!how.step) dropOutdatedUndos(threadId, action);
  return placeThread(
    threadId,
    action,
    { type: "snooze", thread_id: threadId, until, ...(placement ? { placement } : {}) },
    how,
  );
}

/** The action a step of an Undo is, for the other Undos it takes down. */
function actionOfStep(step: ThreadUndoStep): ThreadActionKind {
  switch (step.action) {
    case "unsettle":
      return "unsettle";
    case "unsnooze":
      return "wake";
    case "pin":
      return "pin";
    case "reorderActive":
      return "reorder";
    case "snooze":
      return "snooze";
    case "legacyMove":
      return step.pinned ? "pin" : "unsettle";
  }
}

/** Runs one step of an Undo plan; it never raises a notice of its own. */
function runUndoStep(threadId: ThreadId, step: ThreadUndoStep, pressedAt: number): Promise<Answer> {
  const how: SendHow = { step: { pressedAt } };
  switch (step.action) {
    case "unsettle":
      return sendUnsettle(threadId, step.restoreUnsettledAt, undefined, how);
    case "unsnooze":
      return sendSnooze(threadId, null, undefined, how);
    case "pin":
      return sendPin(threadId, step.orderKey, undefined, how);
    case "reorderActive":
      // An older daemon has no order keys to restore.
      if (!threadLifecycleFor(threadId)) return Promise.resolve("accepted");
      return placeThread(
        threadId,
        "reorder",
        { type: "reorder_active_thread", thread_id: threadId, order_key: step.orderKey },
        how,
      );
    case "snooze":
      return sendSnooze(threadId, step.snoozedUntil, undefined, how);
    case "legacyMove":
      if (step.pinned) return sendPin(threadId, undefined, undefined, how);
      return placeThread(
        threadId,
        "unsettle",
        { type: "set_thread_tab", thread_id: threadId, tab: step.tab, pinned: false },
        how,
      );
  }
}

/**
 * An Undo that shows the thread back in its place at the press. It may be
 * pressed while the action it undoes is still on its way: it takes its place
 * in the thread's line, so it follows that action's answer and goes before
 * anything pressed after it. A refused action leaves nothing to undo.
 */
function undoWith(
  threadId: ThreadId,
  before: ThreadSummary | undefined,
  plan: ThreadUndoPlan,
  sent: Promise<Answer>,
): () => Promise<boolean> {
  return () => {
    const pressedAt = Date.now();
    // At the press, not as each step goes: by then a later action has an Undo of its own.
    for (const step of plan) dropOutdatedUndos(threadId, actionOfStep(step));
    return accepted(
      showEarly(restorePlan(threadId, before), () =>
        inThreadTurn([threadId], async () => {
          let answer = await sent;
          if (answer === "refused") return answer;
          await executeThreadUndo(plan, async (step) => {
            answer = await runUndoStep(threadId, step, pressedAt);
            return answer === "accepted";
          });
          return answer;
        }),
      ),
    );
  };
}

/** Pins a thread at the top of Pinned. */
export async function pinThread(threadId: ThreadId): Promise<boolean> {
  const key = topPinKey() ?? undefined;
  return accepted(showEarly(pinPlan(threadId, key), () => sendPin(threadId, key)));
}

/**
 * One action on each thread, all of them pressed now: every row shows its
 * change, every Undo is planned from the thread as it was, and every request
 * has its place in its thread's line. The requests themselves go out a few at
 * a time per computer. `collect` gathers the failures instead of raising a
 * notice for each.
 */
async function actTogether(
  given: readonly ThreadId[],
  start: (id: ThreadId, how: SendHow) => { sent: Promise<Answer>; undo?: UndoEntry },
  plan: (id: ThreadId) => PatchPlan,
  { collect = false, atOnce = BULK_AT_ONCE }: { collect?: boolean; atOnce?: number } = {},
): Promise<{ outcome: BulkOutcome; undos: UndoEntry[] }> {
  // Once each: a second start would hold the thread's line at a gate nobody opens.
  const threadIds = [...new Set(given)];
  const undos: UndoEntry[] = [];
  const started = new Map(
    threadIds.map((id) => {
      let open: () => void = () => undefined;
      const gate = new Promise<void>((resolve) => {
        open = resolve;
      });
      const said: { message?: string } = {};
      const report: ActionReport = (message) => {
        said.message = message;
      };
      return [id, { ...start(id, { gate, ...(collect ? { report } : {}) }), open, said }];
    }),
  );
  const patches = layPatches(threadIds.map(plan));
  const patchOf = new Map(threadIds.map((id, index) => [id, patches[index] ?? null]));
  const outcome = await runPerComputer(
    threadIds,
    (id) => threadTarget(id).key,
    async (id) => {
      const action = started.get(id);
      if (!action) return { ok: false };
      action.open();
      const answer = await action.sent;
      endPatch(patchOf.get(id) ?? null, answer);
      if (action.undo) {
        if (answer !== "accepted") action.undo.claim.finish();
        else if (action.undo.claim.isCurrent()) undos.push(action.undo);
      }
      return {
        ok: answer === "accepted",
        ...action.said,
        ...(answer === "unclear" ? { unclear: true } : {}),
      };
    },
    atOnce,
  );
  return { outcome, undos };
}

/** Pins without keys land in the order they are sent, so those go one by one. */
function pinsAtOnce(keys: ReadonlyMap<ThreadId, string>, threadIds: readonly ThreadId[]): number {
  return keys.size < threadIds.length ? 1 : BULK_AT_ONCE;
}

/**
 * Pins several threads of a group, each above the one before; every one shows
 * at once. A refusal raises its own notice. Resolves to the threads pinned.
 */
export async function pinThreadsQuietly(threadIds: readonly ThreadId[]): Promise<Set<ThreadId>> {
  const keys = pinKeysFor([...threadIds].reverse());
  const { outcome } = await actTogether(
    threadIds,
    (id, how) => ({ sent: sendPin(id, keys.get(id), undefined, how) }),
    (id) => pinPlan(id, keys.get(id)),
    { atOnce: pinsAtOnce(keys, threadIds) },
  );
  return new Set(outcome.done);
}

/**
 * A key for each new pin, picked now: on top in the order given, the last one
 * just above today's top pin and each one before it above that. So pins on
 * several computers interleave by the list's order however they land. A
 * computer without order keys (`thread_lifecycle` 1) ignores its key.
 */
function pinKeysFor(threadIds: readonly ThreadId[]): Map<ThreadId, string> {
  const keys = new Map<ThreadId, string>();
  let next = topPinKey();
  for (const id of [...threadIds].reverse()) {
    if (next === null) break;
    keys.set(id, next);
    next = orderKeyBetween(null, next);
  }
  return keys;
}

/**
 * Unpins a thread and offers Undo. With "Confirm before unpinning" on, the
 * menus ask first (`requestUnpin`); this always unpins.
 */
export async function unpinThread(threadId: ThreadId): Promise<boolean> {
  return accepted(runUndoable(unpinPlan(threadId), () => sendUnpin(threadId)));
}

/**
 * Unpins several threads (Unpin group, ADR-145) and offers one Undo for all
 * of them once they are done, as `settleThreads` does. Resolves to the
 * threads the daemon unpinned.
 */
export async function unpinThreads(threadIds: readonly ThreadId[]): Promise<Set<ThreadId>> {
  const { unpinned, undos } = await unpinThreadsQuietly(threadIds);
  showUndoNotices(undos);
  return unpinned;
}

/**
 * `unpinThreads` without the notice: the threads unpinned and the Undo for
 * each, for a caller that offers one Undo for more than these (Unpin group
 * also undoes the unpins still waiting for an offline computer).
 */
export async function unpinThreadsQuietly(
  threadIds: readonly ThreadId[],
): Promise<{ unpinned: Set<ThreadId>; undos: UndoEntry[] }> {
  const { outcome, undos } = await actTogether(
    threadIds,
    (id, how) => sendUnpin(id, undefined, how),
    unpinPlan,
  );
  return { unpinned: new Set(outcome.done), undos };
}

/** Unpins one thread, with the Undo that pins it back where it was. */
function sendUnpin(
  threadId: ThreadId,
  placement?: ActivePlacement,
  how: SendHow = {},
): UndoableAction {
  // Undo pins it back on this computer, whichever one is in front by then.
  const fixed = fixedThreadId(threadId);
  const before = summaryOf(threadId);
  const plan = planThreadUndo("unpin", undoState(threadId, before));
  const claim = claimThreadUndo("pin", threadId);
  const sent = placeThread(
    threadId,
    "unpin",
    threadLifecycleFor(threadId)
      ? { type: "unpin_thread", thread_id: threadId, ...(placement ? { placement } : {}) }
      : { type: "set_thread_tab", thread_id: threadId, tab: "working", pinned: false },
    how,
  );
  return { sent, undo: { action: "unpinned", claim, undo: undoWith(fixed, before, plan, sent) } };
}

/** Unpins from a menu: asks first when this device wants a confirmation. */
export function requestUnpin(threadId: ThreadId): void {
  if (getThreadSettings().confirmUnpin) {
    const state = getState();
    setState({ ...state, ui: { ...state.ui, unpinConfirm: threadId } });
    return;
  }
  void unpinThread(threadId);
}

/**
 * Unpins several selected threads (ADR-146), asking once first when this
 * device wants a confirmation, as one thread's menu does. Says whether it is
 * asking, so the selection can wait for the answer.
 */
export function requestUnpinMany(threadIds: readonly ThreadId[]): "asking" | "sent" {
  if (threadIds.length === 0) return "sent";
  if (getThreadSettings().confirmUnpin) {
    const state = getState();
    setState({ ...state, ui: { ...state.ui, unpinConfirm: [...threadIds] } });
    return "asking";
  }
  void runBulkThreadAction("unpin", threadIds);
  return "sent";
}

/** Pins an unpinned thread; unpins a pinned one (asking first when set to). */
export function togglePin(threadId: ThreadId): void {
  const summary = summaryOf(threadId);
  if (!summary) return;
  if (summary.pinned) requestUnpin(threadId);
  else void pinThread(threadId);
}

/** Settles a thread and offers Undo, which puts it back where it was. */
export async function settleThread(threadId: ThreadId, onRefused?: OnRefused): Promise<boolean> {
  return accepted(runUndoable(settlePlan(threadId), () => sendSettle(threadId, { onRefused })));
}

/**
 * Settles several threads, as the range action does (T3's `settleThreads`),
 * and offers one Undo for all of them once they are done, rather than a
 * notice that recounts with every row. Resolves to the threads the daemon
 * accepted the settle for; their projections arrive separately.
 */
export async function settleThreads(
  threadIds: readonly ThreadId[],
  onRefused?: OnRefused,
): Promise<Set<ThreadId>> {
  return runBulkThreadAction("settle", threadIds, { onRefused });
}

/**
 * One action on many threads (ADR-146): the range action, a multi-select's
 * menu and the phone's Select bar. Every row shows its change at the press
 * (ADR-296). Each computer gets its own threads' requests in order, a few at
 * a time, and the computers run side by side (`runPerComputer`), so one that
 * is slow or gone never holds up the rest. Settle, Snooze and Unpin offer
 * one Undo for every thread they moved, as one thread's would; Pin keeps the
 * threads in the order given, at the top of Pinned. A failure raises no toast
 * of its own: one notice says how many did not change, on which computer, and
 * why. Resolves to the threads the daemons accepted.
 */
export async function runBulkThreadAction(
  action: BulkThreadAction,
  threadIds: readonly ThreadId[],
  options: { until?: string; onRefused?: OnRefused | undefined } = {},
): Promise<Set<ThreadId>> {
  const state = getState();
  // Every target fixed to its computer before anything is sent: a queued
  // request, and the Undo it leaves, keep going to that computer when another
  // one comes to the front meanwhile. The answer keeps the ids as given.
  const asked = new Map<ThreadId, ThreadId>();
  for (const id of threadIds) {
    const fixed = fixedThreadId(id, state);
    if (!asked.has(fixed)) asked.set(fixed, id);
  }
  const targets = [...asked.keys()];
  const { until } = options;
  if (action === "snooze" && !until) return new Set();
  const pinKeys = action === "pin" ? pinKeysFor(targets) : new Map<ThreadId, string>();
  const { outcome, undos } = await actTogether(
    targets,
    (id, how) => bulkSend(action, id, until, pinKeys.get(id), how),
    (id) => bulkPlan(action, id, until, pinKeys.get(id)),
    { collect: true, atOnce: action === "pin" ? pinsAtOnce(pinKeys, targets) : BULK_AT_ONCE },
  );
  showUndoNotices(undos);
  const names = (machine: string | null) =>
    (machine === null ? null : getState().machines[machine]?.name) ||
    i18n.t("shell:threadActions.theHost");
  // Written, but no answer came back: they may have changed, and show it if
  // they did. Said as a note, never as threads that did not change (ADR-210).
  if (outcome.unclear.length > 0) {
    pushToast({
      variant: "info",
      title: i18n.t("shell:bulk.unclear", { count: outcome.unclear.length }),
      description: joinSentences([
        ...failuresByComputer(outcome.unclear).map((entry) =>
          i18n.t("shell:bulk.unclearOn", { count: entry.count, computer: names(entry.machine) }),
        ),
        i18n.t("shell:threadActions.mayNotHaveSentHint"),
      ]),
    });
  }
  if (outcome.failed.length > 0) {
    // By the ids as given, like the answer.
    const offered = outcome.failed
      .map(({ id }) => options.onRefused?.(asked.get(id) ?? id))
      .find((offer) => offer !== undefined);
    pushToast({
      variant: "error",
      ...(offered ? { action: offered, id: `refused ${targets.join(" ")}` } : {}),
      title: i18n.t(`shell:bulk.failed_${action}`, {
        count: targets.length,
        done: outcome.done.length,
      }),
      description: joinSentences(
        failuresByComputer(outcome.failed).flatMap((entry) => [
          i18n.t("shell:bulk.failedOn", { count: entry.count, computer: names(entry.machine) }),
          entry.message,
        ]),
      ),
    });
  }
  return new Set(outcome.done.map((id) => asked.get(id) ?? id));
}

/** Starts one thread of a bulk action, with its Undo where it has one. */
function bulkSend(
  action: BulkThreadAction,
  id: ThreadId,
  until: string | undefined,
  pinKey: string | undefined,
  how: SendHow,
): { sent: Promise<Answer>; undo?: UndoEntry } {
  switch (action) {
    case "settle":
      return sendSettle(id, how);
    case "unsettle":
      return { sent: sendUnsettle(id, undefined, undefined, how) };
    case "snooze":
      return startSnooze(id, until ?? "", how);
    case "wake":
      return { sent: sendSnooze(id, null, undefined, how) };
    case "pin":
      return { sent: sendPin(id, pinKey, undefined, how) };
    case "unpin":
      return sendUnpin(id, undefined, how);
  }
}

/** What one thread of a bulk action shows at the press. */
function bulkPlan(
  action: BulkThreadAction,
  id: ThreadId,
  until: string | undefined,
  pinKey: string | undefined,
): PatchPlan {
  switch (action) {
    case "settle":
      return settlePlan(id);
    case "unsettle":
      return unsettlePlan(id);
    case "snooze":
      return until ? snoozePlan(id, until) : { changes: [] };
    case "wake":
      return snoozePlan(id, null);
    case "pin":
      return pinPlan(id, pinKey);
    case "unpin":
      return unpinPlan(id);
  }
}

/** Settles one thread, with the Undo that puts it back where it was. */
function sendSettle(threadId: ThreadId, how: SendHow = {}): UndoableAction {
  // Undo un-settles it on this computer, whichever one is in front by then.
  const fixed = fixedThreadId(threadId);
  const before = summaryOf(threadId);
  const plan = planThreadUndo("settle", undoState(threadId, before));
  dropOutdatedUndos(threadId, "settle");
  const claim = claimThreadUndo("settle", threadId);
  const sent = placeThread(
    threadId,
    "settle",
    threadLifecycleFor(threadId)
      ? { type: "settle_thread", thread_id: threadId }
      : { type: "set_thread_tab", thread_id: threadId, tab: "settled", pinned: false },
    how,
  );
  return { sent, undo: { action: "settled", claim, undo: undoWith(fixed, before, plan, sent) } };
}

/** Brings a settled thread back to Active. */
export async function unsettleThread(threadId: ThreadId): Promise<boolean> {
  return accepted(showEarly(unsettlePlan(threadId), () => sendUnsettle(threadId)));
}

/** Archives a thread and says where it went, with an Undo that restores it (ADR-274). */
export async function archiveThread(threadId: ThreadId, onRefused?: OnRefused): Promise<boolean> {
  const fixed = fixedThreadId(threadId);
  return accepted(
    runUndoable(archivePlan(threadId), () => {
      dropOutdatedUndos(threadId, "archive");
      const claim = claimThreadUndo("archive", threadId);
      const sent = placeThread(
        threadId,
        "archive",
        { type: "archive_thread", thread_id: threadId },
        { onRefused },
      );
      const undo = () =>
        accepted(
          showEarly(unarchivePlan(fixed), () =>
            inThreadTurn([fixed], async () =>
              (await sent) === "refused"
                ? "refused"
                : sendUnarchive(fixed, { step: { pressedAt: Date.now() } }),
            ),
          ),
        );
      return { sent, undo: { action: "archived", claim, undo } };
    }),
  );
}

function sendUnarchive(threadId: ThreadId, how: SendHow = {}): Promise<Answer> {
  if (!how.step) dropOutdatedUndos(threadId, "unarchive");
  return placeThread(threadId, "unarchive", { type: "unarchive_thread", thread_id: threadId }, how);
}

/** Restores an archived thread to Active, or to Settled if it was settled before. */
export function unarchiveThread(threadId: ThreadId): Promise<boolean> {
  return accepted(showEarly(unarchivePlan(threadId), () => sendUnarchive(threadId)));
}

/**
 * Settles an unsettled thread; un-settles a settled one (T3's Settle shortcut).
 * An archived thread is settled too, but un-settling it would forget that it
 * was settled before the archive, so it is restored instead (ADR-274).
 */
export function toggleSettle(threadId: ThreadId): void {
  const summary = summaryOf(threadId);
  if (!summary) return;
  if (isArchived(summary)) void unarchiveThread(threadId);
  else if (isSettled(summary)) void unsettleThread(threadId);
  else void settleThread(threadId);
}

/** Snoozes a thread until `until` and offers Undo. */
export async function snoozeThread(threadId: ThreadId, until: string): Promise<boolean> {
  return accepted(runUndoable(snoozePlan(threadId, until), () => startSnooze(threadId, until)));
}

/** Snoozes one thread, with the Undo that wakes it or restores its earlier snooze. */
function startSnooze(threadId: ThreadId, until: string, how: SendHow = {}): UndoableAction {
  const fixed = fixedThreadId(threadId);
  const before = summaryOf(threadId);
  const claim = claimThreadUndo("snooze", threadId);
  const plan = planThreadUndo("snooze", undoState(threadId, before));
  const sent = sendSnooze(threadId, until, undefined, how);
  return { sent, undo: { action: "snoozed", claim, undo: undoWith(fixed, before, plan, sent) } };
}

/** Ends a snooze now. */
export async function wakeThread(threadId: ThreadId): Promise<boolean> {
  return accepted(showEarly(snoozePlan(threadId, null), () => sendSnooze(threadId, null)));
}

/** Auto-settle behavior: `true` follows the machine settings, `false` is Never. */
export async function setThreadAutoSettle(threadId: ThreadId, enabled: boolean): Promise<boolean> {
  if (!threadLifecycleFor(threadId)) return false;
  return runThreadAction(threadId, "autoSettle", {
    type: "set_thread_auto_settle",
    thread_id: threadId,
    enabled,
  });
}

/**
 * Whether the connected daemon keeps turns a restart cut short and answers
 * Continue for them (ADR-117).
 */
export function restartContinueSupported(state: AppState = getState()): boolean {
  return state.continueAfterRestart !== null;
}

/**
 * Keeps the connected daemon's **Continue threads after restarts** answer
 * current after a save, so an update's question words it right without a
 * reconnect. An older daemon (`null`) stays as it is.
 */
export function noteContinueAfterRestart(enabled: boolean | undefined): void {
  const state = getState();
  if (state.continueAfterRestart === null) return;
  const next = enabled !== false;
  if (state.continueAfterRestart !== next) setState({ ...state, continueAfterRestart: next });
}

/**
 * Continue: picks up the turn a restart of rein cut short (ADR-117). The
 * daemon sends the continuation once, however many devices ask.
 */
export async function continueThread(threadId: ThreadId, turnId: string): Promise<boolean> {
  if (!restartContinueSupported()) return false;
  return runThreadAction(threadId, "continue", {
    type: "continue_thread",
    thread_id: threadId,
    turn_id: turnId,
  });
}

/**
 * A new user message, never an answer into the lost provider session. `unclear` when
 * no reply came: the thread shows whether it was taken, and a second try cannot be
 * taken as well.
 */
export async function answerInterruptedQuestion(
  threadId: ThreadId,
  turnId: string,
  approvalId: string,
  answers: Array<[string[], string]>,
): Promise<Answer> {
  if (!threadTarget(threadId).client?.restartQuestions) return "refused";
  return askThread(threadId, "continue", {
    type: "answer_interrupted_question",
    thread_id: threadId,
    turn_id: turnId,
    approval_id: approvalId,
    answers,
  });
}

/** Whether one thread continues on its own after a restart (ADR-117). */
export async function setThreadContinueAfterRestart(
  threadId: ThreadId,
  enabled: boolean,
): Promise<boolean> {
  if (!restartContinueSupported()) return false;
  return runThreadAction(threadId, "continueAfterRestart", {
    type: "set_thread_continue_after_restart",
    thread_id: threadId,
    enabled,
  });
}

// ---------------------------------------------------------------------------
// Dragging and moving threads (ADR-056, T3's drop and Move up/down)
// ---------------------------------------------------------------------------

/** Whether a drag or move is still being applied; the list holds new drags until it is. */
export function dropInFlight(state: AppState = getState()): boolean {
  return Object.values(state.pendingPatches ?? {}).some((own) =>
    own.some((patch) => patch.drop && !patch.done),
  );
}

/**
 * The one request that applies a planned drop (T3's `handleThreadDragEnd`,
 * sent whole): the moved thread's change and its neighbours' new keys
 * together, so a refusal leaves every thread where it was. `null` when the
 * plan has no key to write.
 */
function dropRequest(
  thread: ThreadSummary,
  plan: Exclude<DropPlan, { kind: "none" }>,
): (() => Promise<Answer>) | null {
  const threadId = thread.thread_id;
  const assignments = planAssignments(plan, threadId);
  const own = assignments.find((assignment) => assignment.id === threadId)?.orderKey;
  const sectionKeys: ThreadOrderKey[] = assignments
    .filter((assignment) => assignment.id !== threadId)
    .map((assignment) => ({ thread_id: assignment.id, order_key: assignment.orderKey }));
  // Their places change with this request, so it stands in their lines too.
  const how: SendHow = { also: sectionKeys.map((key) => key.thread_id) };
  const neighbours = sectionKeys.length > 0 ? { section_keys: sectionKeys } : {};
  switch (plan.kind) {
    case "settle":
      // The drop shows itself (`dropThread`), so what it sends does not.
      return () => runUndoable(null, () => sendSettle(threadId, how));
    case "pin":
      // Neighbour keys (even none) also tell the daemon to move a thread
      // that is already pinned, which a plain pin leaves in place.
      return () => sendPin(threadId, own ?? plan.orderKey, sectionKeys, how);
    case "reorder-pinned": {
      const key = own ?? thread.pin_order_key;
      if (!key) return null;
      return () =>
        placeThread(
          threadId,
          "reorder",
          {
            type: "reorder_pinned_thread",
            thread_id: threadId,
            order_key: key,
            ...neighbours,
          },
          how,
        );
    }
    case "move-active": {
      if (plan.unpin || plan.unsettle || plan.unsnooze) {
        // The placement brings it all the way into Active (unpinned,
        // un-settled and awake) in one write; dragging never asks first.
        const placement: ActivePlacement = { ...(own ? { order_key: own } : {}), ...neighbours };
        if (plan.unsnooze) return () => sendSnooze(threadId, null, placement, how);
        if (plan.unsettle) return () => sendUnsettle(threadId, undefined, placement, how);
        return () => runUndoable(null, () => sendUnpin(threadId, placement, how));
      }
      const key = own ?? thread.active_order_key;
      if (!key) return null;
      return () =>
        placeThread(
          threadId,
          "reorder",
          {
            type: "reorder_active_thread",
            thread_id: threadId,
            order_key: key,
            ...neighbours,
          },
          how,
        );
    }
  }
}

/**
 * Applies a planned drop: the list shows it at once, then one request goes
 * out (`thread_lifecycle` 3). A refused request changed nothing on the
 * daemon, so the list just lets go of the drop and shows every thread back.
 */
export async function dropThread(
  threadId: ThreadId,
  plan: DropPlan,
  section: DropSection,
): Promise<boolean> {
  if (plan.kind === "none" || !threadArrangeSupported()) return false;
  const state = getState();
  const thread = shownThread(state, threadId);
  if (!thread || dropInFlight(state)) return false;
  const request = dropRequest(thread, plan);
  if (!request) return false;
  const now = stampNow();
  const assignments = planAssignments(plan, threadId);
  const own = assignments.find((assignment) => assignment.id === threadId)?.orderKey;
  const keyField = section === "pinned" ? "pin_order_key" : "active_order_key";
  const settles = section === "settled";
  const answer = await showEarly(
    {
      changes: [
        { threadId, change: (shown) => applyDrop(shown, section, now, own) },
        ...assignments
          .filter(({ id }) => id !== threadId)
          .map(({ id, orderKey }) => ({
            threadId: id,
            change: (shown: ThreadSummary) => ({ ...shown, [keyField]: orderKey }),
          })),
      ],
      drop: true,
      ...(settles ? { allowed: canPutAway } : {}),
    },
    request,
  );
  return answer === "accepted";
}

/** A thread's place for Move up and Move down: its keyed section and the rows in it. */
export type MoveContext = {
  section: "pinned" | "active";
  orderedIds: ThreadId[];
  keysById: Map<ThreadId, string | null | undefined>;
};

/**
 * Where Move up and Move down can take a thread, or `null` when its section
 * keeps no order: Working, Snoozed and Settled, and Active while it is
 * ordered by return time (the Working section on) or grouped by project.
 */
export function moveContext(
  state: AppState,
  threadId: ThreadId,
  now: number,
  layout: { workingSection: boolean; groupByProject: boolean },
): MoveContext | null {
  if (!threadArrangeSupported(state)) return null;
  const parts = partitionThreads(Object.values(shownThreads(state)), {
    now,
    workingSection: layout.workingSection && !layout.groupByProject,
    sortActiveBySend: layout.groupByProject,
  });
  const section = parts.pinned.some((thread) => thread.thread_id === threadId)
    ? "pinned"
    : parts.active.some((thread) => thread.thread_id === threadId)
      ? "active"
      : null;
  if (section === null) return null;
  if (section === "active" && (layout.workingSection || layout.groupByProject)) return null;
  const rows = parts[section];
  return {
    section,
    orderedIds: rows.map((thread) => thread.thread_id),
    keysById: new Map(
      rows.map((thread) => [
        thread.thread_id,
        section === "pinned" ? thread.pin_order_key : thread.active_order_key,
      ]),
    ),
  };
}

/** Moves a thread one place up or down in Pinned or Active (T3's Move up and Move down). */
export async function moveThread(
  threadId: ThreadId,
  destination: Extract<MoveDestination, string>,
  layout: { workingSection: boolean; groupByProject: boolean },
): Promise<boolean> {
  const context = moveContext(getState(), threadId, Date.now(), layout);
  if (!context) return false;
  const planned = planMove({ ...context, movedId: threadId, destination });
  if (!planned) return false;
  const plan: DropPlan =
    context.section === "pinned"
      ? { kind: "reorder-pinned", ...planned }
      : { kind: "move-active", ...planned, unpin: false, unsettle: false, unsnooze: false };
  return dropThread(threadId, plan, context.section);
}

export async function interruptThread(threadId: ThreadId): Promise<void> {
  const { key, threadId: own } = threadTarget(threadId);
  const slice = sliceFor(key);
  if (slice?.pendingActions[own] === "interrupt" || slice?.threads[own]?.turn_controls?.stopping)
    return;
  // The Stop names the turn the person saw, so one resent after a dropped
  // connection never stops the turn that took its place (ADR-210).
  const turnId = observedTurn(threadId);
  // One that names no turn (it only ends a wait) would wait for the reconnect
  // and then stop whatever runs by then (ADR-297): it is not kept.
  if (turnId === null && !connectionOnline(key)) {
    pushToast({
      variant: "error",
      title: i18n.t("shell:threadActions.interrupt", { host: threadHost(threadId) }),
      description: i18n.t("shell:errors.notConnected.hint"),
    });
    return;
  }
  await runThreadAction(threadId, "interrupt", {
    type: "interrupt",
    thread_id: threadId,
    ...(turnId ? { turn_id: turnId } : {}),
  });
}

export async function forceStopTurn(threadId: ThreadId, target: string): Promise<void> {
  await runThreadAction(threadId, "interrupt", {
    type: "force_stop_agent",
    thread_id: threadId,
    agent_id: target,
  });
}

/** Changes a thread's permission mode; the daemon applies it in place or next turn. */
export async function setThreadRuntimeMode(
  threadId: ThreadId,
  mode: RuntimeMode,
): Promise<boolean> {
  if (!threadTarget(threadId).client) {
    pushToast({
      variant: "error",
      title: i18n.t("shell:threadActions.mode", { host: threadHost(threadId) }),
      description: i18n.t("shell:errors.notConnected.hint"),
    });
    return false;
  }
  return runThreadAction(threadId, "mode", {
    type: "set_thread_runtime_mode",
    thread_id: threadId,
    mode,
  });
}

/** Changes a thread's model; the conversation is kept. */
export async function setThreadModel(threadId: ThreadId, model: string): Promise<boolean> {
  return runThreadAction(threadId, "model", {
    type: "set_thread_model",
    thread_id: threadId,
    model,
  });
}

/** Changes a thread's reasoning effort; `null` returns to the harness default. */
export async function setThreadReasoningEffort(
  threadId: ThreadId,
  effort: string | null,
): Promise<boolean> {
  return runThreadAction(threadId, "effort", {
    type: "set_thread_reasoning_effort",
    thread_id: threadId,
    effort,
  });
}

/** Turns a thread's fast tier on or off. */
export async function setThreadFast(threadId: ThreadId, fast: boolean): Promise<boolean> {
  return runThreadAction(threadId, fast ? "fastOn" : "fastOff", {
    type: "set_thread_fast",
    thread_id: threadId,
    fast,
  });
}

/** What a harness switch did, including the settings the new harness dropped. */
export type SwitchHarnessResult =
  | { ok: true; dropped: DroppedSetting[] }
  | { ok: false; message: string; hint: string | null };

/**
 * Moves a thread to another harness between turns.
 *
 * A successful answer is acked through the event stream like every other
 * thread change; this returns the dropped settings so the caller can say which
 * ones the new harness could not keep. A refusal is a toast plus a returned
 * error, so the control that made the request can also show it in place.
 */
export async function switchThreadHarness(
  threadId: ThreadId,
  harness: HarnessKind,
  model: string,
  agentId: string | null = null,
): Promise<SwitchHarnessResult> {
  const { key, threadId: own, client: app } = threadTarget(threadId);
  setPendingAction(key, own, "switchHarness");
  try {
    if (!app) {
      const message = i18n.t("shell:threadActions.switchHarness", { host: threadHost(threadId) });
      return { ok: false, message, hint: null };
    }
    const response = await app.request({
      type: "switch_thread_harness",
      thread_id: own,
      harness,
      agent_id: agentId,
      model,
    });
    return {
      ok: true,
      dropped: response.type === "thread_switched" ? response.dropped : [],
    };
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      variant: "error",
      title: i18n.t("shell:threadActions.switchHarness", { host: threadHost(threadId) }),
      description: proto.hint ?? proto.message,
    });
    return { ok: false, message: proto.message, hint: proto.hint ?? null };
  } finally {
    setPendingAction(key, own, undefined);
  }
}

/** Renames a thread by hand. The daemon never replaces a name you typed. */
export async function renameThread(threadId: ThreadId, title: string): Promise<boolean> {
  const trimmed = title.trim();
  if (!trimmed) return false;
  return accepted(
    showEarly(
      { changes: [{ threadId, change: (thread) => ({ ...thread, title: trimmed }) }] },
      () =>
        placeThread(threadId, "rename", {
          type: "rename_thread",
          thread_id: threadId,
          title: trimmed,
        }),
    ),
  );
}

/** The first approval of a thread that still needs an answer, if any. */
export function pendingApprovalIn(log: ThreadLog | undefined): string | null {
  if (!log) return null;
  for (const turn of log.turns) {
    for (const item of turn.items) {
      if (item.kind !== "approval") continue;
      const status = log.approvals[item.approvalId]?.status ?? "pending";
      if (status === "pending" || status === "error" || status === "unclear")
        return item.approvalId;
    }
  }
  return null;
}

/**
 * The approval a shortcut or the palette may answer: only the one whose card
 * is on screen. While its answer is on the way the card stays, so the next
 * request behind it is not offered: nobody has seen it yet. A saved copy
 * leaves the command out of its card, so it is not answerable either.
 */
export function answerableApprovalIn(log: ThreadLog | undefined): string | null {
  if (!log || log.cached) return null;
  for (const turn of log.turns) {
    for (const item of turn.items) {
      if (item.kind !== "approval") continue;
      const status = log.approvals[item.approvalId]?.status ?? "pending";
      if (status === "sending") return null;
      if (status === "pending" || status === "error" || status === "unclear")
        return item.approvalId;
    }
  }
  return null;
}

/** The kind of the approval `approvalId` in `log`, when it is there. */
export function pendingApprovalKind(
  log: ThreadLog | undefined,
  approvalId: string,
): ApprovalKind | null {
  for (const turn of log?.turns ?? []) {
    for (const item of turn.items) {
      if (item.kind === "approval" && item.approvalId === approvalId) return item.approvalKind;
    }
  }
  return null;
}

/** Sends an answer; true once the daemon has taken it, false when it failed or may not have arrived. */
export async function respondApproval(
  threadId: ThreadId,
  approvalId: string,
  decision: ApprovalDecision,
  optionId?: string | null,
): Promise<boolean> {
  // The answer goes to the thread's own computer and its card is marked
  // there (ADR-115), whichever computer is in front when the answer lands.
  const { key, threadId: own, client: app } = threadTarget(threadId);
  const markApproval = (status: "sending" | "error" | "unclear") =>
    patchMachine(key, (slice) => {
      const log = slice.logs[own];
      // The daemon's `approval_resolved` may already have settled the card
      // (an answer that arrived although its reply was lost): it stays so.
      if (!log || log.approvals[approvalId]?.status === "resolved") return null;
      return {
        logs: {
          ...slice.logs,
          [own]: { ...log, approvals: { ...log.approvals, [approvalId]: { status } } },
        },
      };
    });
  if (!app || !sliceFor(key)?.logs[own]) return false;
  markApproval("sending");

  try {
    // The daemon broadcasts `approval_resolved` once the harness accepted the
    // answer, so every client (including this one) resolves from the stream.
    await app.request({
      type: "respond_approval",
      thread_id: own,
      approval_id: approvalId,
      decision,
      option_id: optionId ?? null,
    });
    return true;
  } catch (error) {
    // Written, but no reply came back: the answer may have arrived. The card
    // says so and stays answerable, and the replayed `approval_resolved`
    // settles it if it did, so no failure is reported (ADR-210).
    if (outcomeUnknown(error) && !neverDispatched(error)) {
      markApproval("unclear");
      return false;
    }
    const proto = toProtoError(error);
    // The daemon sent it to the agent and no confirmation came back (an
    // OpenCode reply whose response timed out): the same unknown outcome.
    if (proto.code === "delivery_unclear") {
      markApproval("unclear");
      return false;
    }
    // The replayed `approval_resolved` already settled the card (an answer
    // that landed before a daemon restart forgot it): nothing failed that the
    // person can still act on, so nothing is said.
    if (sliceFor(key)?.logs[own]?.approvals[approvalId]?.status === "resolved") return false;
    markApproval("error");
    pushToast({
      variant: "error",
      title: i18n.t(
        decision === "approve" ? "shell:approval.approveFailed" : "shell:approval.denyFailed",
        { host: threadHost(threadId) },
      ),
      // A card the daemon no longer has is not "still pending".
      description: joinSentences([
        proto.message,
        i18n.t(
          proto.code === "not_found"
            ? "shell:approval.noLongerPending"
            : "shell:approval.stillPending",
        ),
      ]),
    });
    return false;
  }
}

let localCounter = 0;
/** History outlives a reload, so an id from before it must not name a start after it. */
const LOCAL_THREADS = `${LOCAL_THREAD_PREFIX}${Date.now().toString(36)}-`;

let composerRestoreToken = 0;

/**
 * What rewinding one prompt would really do.
 *
 * The thread row only says what the harness *can* do. A prompt recorded before
 * its provider boundary was kept, and a conversation with no provider session,
 * can only use a handoff, so the dialog asks the daemon for the selected
 * prompt's plan instead of promising the thread-wide method.
 *
 * Throws when the plan cannot be read; the dialog shows the reason.
 */
export async function planRewind(threadId: ThreadId, beforeItemId: string): Promise<RewindPlan> {
  const { threadId: own, client: app } = threadTarget(threadId);
  if (!app) throw new Error(i18n.t("shell:errors.notConnected.message"));
  const response = await app.request({
    type: "rewind_plan",
    thread_id: own,
    before_item_id: beforeItemId,
  });
  if (response.type !== "rewind_plan") {
    // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
    throw new Error("The daemon answered a rewind plan with the wrong shape.");
  }
  return response.plan;
}

function rewindFailedTitle(title: string | undefined): string {
  return title ? i18n.t("shell:rewind.failed", { title }) : i18n.t("shell:rewind.failedUntitled");
}

/**
 * Edits an earlier prompt: the daemon removes it and everything after it.
 *
 * On success the prompt and its attachments wait in `ui.composerRestores`, and
 * the composer keeps whatever draft was already there above them.
 */
export async function rewindThread(
  threadId: ThreadId,
  beforeItemId: string,
  restoreFiles: boolean,
): Promise<RewoundPrompt | null> {
  const { key, threadId: own, client: app } = threadTarget(threadId);
  setPendingAction(key, own, "rewind");
  try {
    if (!app) return null;
    const response = await app.request({
      type: "rewind_thread",
      thread_id: own,
      before_item_id: beforeItemId,
      restore_files: restoreFiles,
    });
    if (response.type !== "rewound") return null;
    const prompt = response.prompt;
    // Another computer may be in front by now: the thread is still this one.
    handToComposer(key === null ? own : idOn(key, own), prompt.prompt, prompt.attachments);
    const current = getState();
    setUi({ focusComposerNonce: current.ui.focusComposerNonce + 1 });
    // Say what the harness really did, not what the thread row advertises: the
    // answer names the method the daemon recorded for this cut.
    const harness = current.threads[threadId]?.harness;
    const leftAlone = leftAloneList(prompt.left_alone);
    pushToast({
      title: i18n.t("shell:rewind.done"),
      description: joinSentences([
        prompt.method === "native" && harness
          ? nativeRewindSentence(harness)
          : i18n.t("shell:rewind.handoff"),
        leftAlone ? i18n.t("shell:rewind.leftAlone", { files: leftAlone }) : null,
      ]),
    });
    return prompt;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      variant: "error",
      title: rewindFailedTitle(getState().threads[threadId]?.title),
      description: proto.hint ?? proto.message,
    });
    return null;
  } finally {
    setPendingAction(key, own, undefined);
  }
}

/**
 * Hands words and files to a thread's composer, which adopts them once. With
 * no composer on screen for it, the words go to the stored draft at once, so
 * a reload or a second hand-over loses none; only files wait for the composer.
 * True when its composer takes them now.
 */
function handToComposer(threadId: ThreadId, prompt: string, attachments: Attachment[]): boolean {
  const thread = summaryOf(threadId);
  const own = splitThreadId(threadId).threadId;
  // By the id that names its computer too: another one's thread can have the same.
  const shown = thread === undefined || composerShown(thread.host, threadId);
  if (!shown && prompt) {
    drafts.writeThreadDraft(
      thread.host,
      threadId,
      belowDraft(drafts.readThreadDraft(thread.host, threadId), prompt),
    );
    prompt = "";
  }
  if (prompt || attachments.length > 0) {
    composerRestoreToken += 1;
    const owner = pageOwner(threadTarget(threadId).key ?? frontMachine());
    const waiting = { threadId: own, owner, token: composerRestoreToken, prompt, attachments };
    setUi({ composerRestores: [...getState().ui.composerRestores, waiting] });
  }
  return shown;
}

/**
 * Adds `text` below a thread's draft, through the same hand-off a rewind uses:
 * its composer adopts it, focused with the caret after it. "Quote in composer"
 * puts a quoted selection there this way (ADR-110). Where no composer shows
 * the thread (the IDE), a toast says where the words went.
 */
export function appendToComposer(threadId: ThreadId, text: string): void {
  if (!handToComposer(threadId, text, [])) toastAddedToDraft();
}

/** Says that words went to a draft that is not on screen. */
export function toastAddedToDraft(): void {
  pushToast({
    title: i18n.t("shell:composerToasts.addedToDraft.title"),
    description: i18n.t("shell:composerToasts.addedToDraft.description"),
  });
}

/** Marks one hand-over as adopted by its composer. */
export function consumeComposerRestore(token: number): void {
  const waiting = getState().ui.composerRestores;
  const left = waiting.filter((restore) => restore.token !== token);
  if (left.length !== waiting.length) setUi({ composerRestores: left });
}

/** The prompt and everything after it leave the active thread. */
export function rewindRefusal(
  summary: ThreadSummary | undefined,
  log: ThreadLog | undefined,
  queued?: QueuedMessage[] | undefined,
): string | null {
  if (!summary) return i18n.t("threadShell:rewind.notLoaded");
  if (summary.rewind === "unsupported") {
    // A generic agent gets its own sentence, not a name slotted into the
    // named one: "该智能体 无法" would carry the space a Latin name needs.
    const name = harnessName(summary.harness);
    return name
      ? i18n.t("threadShell:rewind.unsupported", { harness: name })
      : i18n.t("threadShell:rewind.unsupportedUnnamed");
  }
  if (summary.agent_state === "awaiting_approval" || pendingApprovalIn(log)) {
    return i18n.t("threadShell:rewind.approval");
  }
  // A message the daemon is unsure it delivered may already be in the
  // provider conversation, and the rewind would remove the turn that holds it.
  if (queued?.some((message) => message.delivery_unknown)) {
    return i18n.t("threadShell:rewind.delivery");
  }
  if (summary.agent_state === "queued") {
    return i18n.t("threadShell:rewind.queued");
  }
  if (
    summary.agent_state === "thinking" ||
    summary.agent_state === "searching" ||
    summary.agent_state === "reading" ||
    summary.agent_state === "editing" ||
    summary.agent_state === "running_tool"
  ) {
    return i18n.t("threadShell:rewind.running");
  }
  // Only a real armed resume blocks the edit. A cancelled resume can leave the
  // thread's last state saying "rate_limited" with nothing scheduled.
  if (summary.resume_at != null || summary.agent_state === "scheduled") {
    return i18n.t("threadShell:rewind.resume");
  }
  return null;
}

/**
 * Whether every removed turn has a complete pre-turn file checkpoint.
 *
 * The checkpoint, not the diff list, decides whether "Revert files too" can
 * cover a shell command or another change no tool call named. A turn without
 * one refuses the file choice rather than quietly restoring a partial set.
 */
export function filesRewindAvailable(
  log: ThreadLog | undefined,
  beforeItemId: string | null,
): boolean {
  if (!log || !beforeItemId) return false;
  const index = log.turns.findIndex((turn) =>
    turn.items.some((item) => item.kind === "message" && item.itemId === beforeItemId),
  );
  if (index < 0) return false;
  // The row holding the message is its cue, a synthetic row that never carries
  // a change set (`changes: null`), and its own daemon turn usually started
  // before it. The removed turns are that daemon turn and every real turn
  // after the cue; only they can report a checkpoint.
  const cue = log.turns[index];
  const removed = log.turns.slice(index).filter(isRealTurn);
  const own = cue?.forkTurnId
    ? log.turns.find((turn) => turn.id === cue.forkTurnId && isRealTurn(turn))
    : undefined;
  if (own && !removed.includes(own)) removed.unshift(own);
  return removed.length > 0 && removed.every((turn) => turn.changes?.complete === true);
}

function nativeRewindSentence(harness: ThreadSummary["harness"]): string {
  const name = harnessName(harness);
  return name
    ? i18n.t("shell:rewind.native", { harness: name })
    : i18n.t("shell:rewind.nativeUnnamed");
}

/** The product name a sentence can start with; a generic ACP agent has none. */
function harnessName(harness: ThreadSummary["harness"]): string | null {
  switch (harness) {
    case "claude_code":
      return "Claude Code";
    case "codex":
      return "Codex";
    case "opencode":
      return "OpenCode";
    case "antigravity":
      return "Antigravity";
    case "acp":
      return null;
  }
}
export type SendOptions = {
  /** Deliver into the running turn instead of queuing for the next one. */
  steer?: boolean;
  /**
   * The turn the person saw when they pressed Send, for a steer. A composer
   * that waits (it checks its files first) passes it so a turn that ended in
   * the meantime is refused rather than a newer one caught. Read from the
   * store at the call when left out.
   */
  observedTurnId?: string | null;
  /**
   * Whether the box still has all that was sent, asked when the message is
   * refused. If it does, the box is the copy that stays; if not (the person
   * wrote something else meanwhile), the message is kept in the thread as Not
   * sent (ADR-315). Without it the caller keeps the words itself.
   */
  inBox?: () => boolean;
  /**
   * Told the id the computer's queue will name this message by, where it does
   * (ADR-325), so its row is recognised without comparing words.
   */
  queuedAs?: (clientMessageId: string) => void;
};

/**
 * What the daemon could say about a send.
 *
 * `unclear` means the frame was written and the adapter never answered: the
 * turn may hold the text, so the composer keeps the draft instead of clearing
 * it while the person decides. `queued` means the outbox holds the message
 * (its row shows it) and sends it when the host is reachable (ADR-093), so
 * the composer clears as for a sent message: the outbox keeps the words, on
 * this device across a reload too (`heldReplies`). `kept` means it was refused
 * when the box had other words already (`SendOptions.inBox`), so the thread
 * keeps it as Not sent.
 */
export type SendResult = "sent" | "queued" | "unclear" | "failed" | "kept";

/**
 * How long a message waits in the outbox for its host before it is kept as
 * Not sent (ADR-093). Long enough for a reconnect after a sleep or a network
 * change; short enough that a message never lands minutes after the person
 * stopped expecting it.
 */
export const OUTBOX_GIVE_UP_MS = 2 * 60_000;

/** Most messages one thread's outbox holds at once. */
export const OUTBOX_MAX_PER_THREAD = 20;

/** Pause before asking again when a send timed out on a live connection. */
export const OUTBOX_RETRY_PAUSE_MS = 1_500;

/** How long storage may take to say whether a waiting reply is this window's to send. */
const REPLY_CLAIM_WAIT_MS = 5_000;

/** One message the outbox owns until the daemon answers it (ADR-093). */
type OutboxEntry = {
  /**
   * The computer the thread is on (ADR-115): the message is sent through its
   * own connection and its row lives on its own log, whichever computer is in
   * front. `null` only for a reply kept from before computers were told
   * apart with none in front to adopt it: the computer in front.
   */
  machine: MachineKey | null;
  /** The thread's id on that computer. */
  threadId: ThreadId;
  /** The optimistic row's id. */
  localId: string;
  /** Sent as `client_message_id`; the same on every resend. */
  clientMessageId: string;
  text: string;
  attachments: Attachment[];
  steer: boolean;
  observedTurn: string | null | undefined;
  /** It waited for a connection, so the turn a steer was for may be over. */
  waited?: boolean;
  /** When the message first waited; the give-up clock runs from here. */
  since: number;
  /** Its place among its thread's messages (`HeldReply.order`). */
  order: number;
  /** The daemon the message was written for, when the client knew it. */
  daemonMachineId: string | null;
  /** The computer it was written for, as its connection named it. */
  identity: ComputerIdentity;
  /**
   * Whether an earlier attempt may have reached a daemon: its answer was
   * lost after the frame was written. See [`mayResend`].
   */
  maybeSent: boolean;
  /**
   * Whether one of those attempts went to a daemon that does not
   * deduplicate. Such a daemon may have appended the message under an id of
   * its own, which no later daemon can recognise, so the message is never
   * resent under its id again (ADR-093).
   */
  maybeSentUnkeyed: boolean;
  /** The thread's host, the key its stored copy is kept under. */
  host: string;
  /** When the person sent it, for the row. */
  at: string;
  /**
   * Whether the outbox holds it for the person (the composer cleared): it is
   * then kept on this device until the daemon accepts it or the person
   * discards it, so a reload brings it back (`heldReplies`).
   */
  held: boolean;
  /** The run of the daemon its first copy went to (`ReinClient.history`). */
  sentTo?: string | undefined;
  /** This window claimed it, for a daemon that knows no repeats (`mayReplyGo`). */
  claimed?: boolean;
  /**
   * It may go now, to a daemon that takes repeats or to one that must get it once:
   * the pump's own, from the answer to the send in the same step.
   */
  leave?: "repeats" | "once" | undefined;
  /** Its stored copy was written or read here: where that is gone, another window settled it. */
  stored?: boolean;
  /** The stored copy says that it may have been sent because this window put that there. */
  marked?: boolean;
  /**
   * A copy with this id was stored at some time, so another window can have it, now
   * or later. One that never was is this window's alone.
   */
  known?: boolean;
  /** An earlier run of the app, or another window, had it. */
  restored?: boolean;
  /** Its stored copy could not be read at the last look, so nobody knows whether it left. */
  isUnread?: boolean;
  /** It got its id just now, in this very step: nothing else can have sent it. */
  pressed?: boolean;
  /** The person sent it again under the id it had: another window may have it as well. */
  byHand?: boolean;
  /** The person pressed Retry or Send again: it goes at that press, under whichever id. */
  asked?: boolean;
  /**
   * The composer waiting on this send's first answer. A refusal it hears
   * leaves the draft in the composer; one heard later keeps the row instead.
   */
  report?: ((result: SendResult) => void) | undefined;
  /** See [`SendOptions.inBox`]; it only matters while `report` waits. */
  inBox?: (() => boolean) | undefined;
  /**
   * Ends the wait for the answer of the attempt on its way, because the
   * transcript has the message (`settleArrived`). Only for an attempt whose
   * item can be told by its id: never a steer, which can be in the transcript
   * while the daemon does not know yet whether the agent read it.
   */
  arrived?: (() => void) | undefined;
  /** An attempt is out, and its answer decides. */
  inFlight?: boolean;
};

/** What one attempt learned. */
type SendAttempt =
  | { kind: "accepted"; queuedId: string | null; unrecorded: boolean; steerPending?: boolean }
  | { kind: "unclear"; proto: ProtoError }
  | { kind: "refused"; proto: ProtoError }
  | { kind: "unknown"; proto: ProtoError; neverSent: boolean };

/**
 * Why a message left the outbox without an answer.
 *
 * - `gaveUp`: the host stayed out of reach. Retry sends it again under the
 *   same id, which is safe: the daemon answers a repeat once.
 * - `refused`: the daemon said no. It remembers that under the old id, so
 *   Retry sends a new message.
 * - `uncertain`: it may already be in the thread, and the daemon reached now
 *   cannot recognise a repeat. Only an explicit Send again (a new message)
 *   sends it.
 */
type UnsentReason = "gaveUp" | "refused" | "uncertain";

/** A message kept as a row; `why` is what the computer said when it refused it. */
type UnsentEntry = OutboxEntry & { reason: UnsentReason; why?: string | undefined };

/**
 * The one rule for sending a message again under its id (ADR-093): fine if
 * no attempt may have arrived; otherwise only to a daemon that deduplicates
 * now, and only if every attempt that may have arrived went to one too. It also
 * has to have what the run it went to had: another one may stand on a backup
 * without the id (ADR-321).
 */
function mayResend(entry: OutboxEntry, deduplicates: boolean): boolean {
  if (!entry.maybeSent) return true;
  if (!deduplicates || entry.maybeSentUnkeyed) return false;
  return outboxClient(entry.machine)?.goesOnFrom(entry.sentTo) === true;
}

/** Another window noted on the stored copy that the reply may have arrived. */
function takeNoted(entry: OutboxEntry, copy: Exclude<HeldCopy, "over" | "unread">): void {
  if (copy.maybeSent && !entry.maybeSent) entry.sentTo = copy.sentTo;
  entry.maybeSent ||= copy.maybeSent;
  entry.maybeSentUnkeyed ||= copy.maybeSentUnkeyed;
}

/**
 * Whether the connection to an entry's computer still reaches that computer. A
 * direct pairing is `local` whichever computer it is with, so its pinned key and
 * its journal say; where the pairing is pinned, not knowing is a no.
 */
function reachesItsComputer(entry: OutboxEntry): boolean {
  const id = entry.daemonMachineId;
  // The daemon that computer's own connection reached, from its hello.
  const reached = sliceFor(entry.machine)?.daemonMachineId ?? null;
  const { target, hostKey } = entry.identity;
  const now = identityOf(entry.machine);
  const slice = sliceFor(entry.machine);
  const says = (machineId: string | null, at: string | null, hostId: string | null) => ({
    machineId,
    journalId: at?.startsWith("journal:") ? at : null,
    hostId,
  });
  // The host counts only where a daemon says nothing better: its name can have changed.
  const host = entry.host || null;
  const nowHost = host && slice?.hosts[host] ? host : (slice?.localHostId ?? null);
  if (!isSameComputer(says(id, hostKey, host), says(reached, now.hostKey, nowHost))) return false;
  const isJournal = hostKey !== null && hostKey === now.hostKey;
  if (target === now.target) return true;
  // An older build noted no more than the daemon's own id.
  return (target === null || now.target === null) && (isJournal || (id !== null && id === reached));
}

/**
 * Whether the journal says that another computer took the place of an entry's. It can
 * have a thread of the same id, and the row stands there like one of its own.
 */
function isOfAnother({ machine, identity }: OutboxEntry): boolean {
  const [had, has] = [identity.hostKey, identityOf(machine).hostKey];
  return [had, has].every((key) => key?.startsWith("journal:")) && had !== has;
}

const otherComputer = (): string => i18n.t("shell:composerToasts.otherComputer");

/**
 * Whether the daemon there said nothing that tells it from another one of the same host
 * name: too old to name its journal, and at a plain address. One that this device added
 * over SSH, runs in WSL or is itself is told by its way in.
 */
function isUnnamed(machine: MachineKey | null): boolean {
  if ((proofsOf(machine ?? getState().focus ?? frontKey()) ?? []).length > 0) return false;
  const app = outboxClient(machine);
  const reached = app ? reachedBy.get(app) : undefined;
  return reached !== undefined && reached.target === null && reached.hostKey === null;
}

/** `app` said which computer it is: each row that was written for another one says so. */
function sayWhoseRepliesAre(app: ReinClient): void {
  for (const entry of unsent.values()) {
    if (outboxClient(entry.machine) !== app) continue;
    const said = otherComputer();
    const isOther = isOfAnother(entry);
    if (isOther === (entry.why === said)) continue;
    entry.why = isOther ? said : undefined;
    patchPending(entry.machine, entry.threadId, entry.localId, { why: entry.why });
  }
}

/** Messages waiting for an answer, oldest first, across threads. */
const outbox: OutboxEntry[] = [];
/** Threads whose outbox is being worked through now (`pumpKey`). */
const pumping = new Set<string>();

/** One thread on one computer, as the outbox tells them apart. */
function pumpKey(machine: MachineKey | null, threadId: ThreadId): string {
  return `${machine ?? ""}\u0000${threadId}`;
}

/** Whether an entry belongs to this thread on this computer. */
function sameThread(entry: OutboxEntry, machine: MachineKey | null, threadId: ThreadId): boolean {
  return entry.machine === machine && entry.threadId === threadId;
}
/** The place of the message written last, here or in a run before this one. */
let lastOrder = 0;
/** The place of one written now: after every other, also of the same millisecond. */
function nextOrder(): number {
  lastOrder = Math.max(Date.now(), lastOrder + 1);
  return lastOrder;
}

/** Bumped by a reset, so a pump from before it stops. */
let outboxGeneration = 0;
/** Messages kept as Not sent (or May have been delivered), by row id. */
const unsent = new Map<string, UnsentEntry>();

/**
 * The transcript item id a message sent with `clientMessageId` is journaled
 * under (ADR-093). The optimistic row carries it, so the transcript row that
 * arrives replaces exactly that row rather than the first with equal text.
 */
export function clientItemId(clientMessageId: string): string {
  return `item_client_${clientMessageId}`;
}

/**
 * Writes a held reply's stored copy, as it stands now. `inFlight` marks an
 * attempt that is about to leave: the stored copy then says it may have
 * arrived (to a daemon that does or does not deduplicate), so a run that dies
 * before the answer never resends it blindly. The attempt's outcome rewrites
 * or removes the copy. False when the stored copy does not say so.
 */
function persistHeld(
  entry: OutboxEntry,
  status: HeldStatus,
  inFlight?: { deduplicates: boolean },
): boolean {
  if (!entry.held) return true;
  // What another window noted there is never written over: that it was sent is taken
  // over, and a copy that cannot be read stays as it is.
  const isAsked = entry.known && !entry.marked;
  const there = isAsked ? copyOf(entry) : "over";
  // One that stops is written all the same: left as waiting, it would go by itself after
  // a restart. As nobody can say what another window noted, it may have arrived.
  const isBlind = there === "unread";
  if (isBlind && status === "waiting") return false;
  // Another window is done with it: written again, it would come back and go twice.
  if (isAsked && entry.stored && there === "over") return false;
  if (there !== "over" && there !== "unread") takeNoted(entry, there);
  // A daemon has it, which says more than that it waits or stopped, and is no refusal.
  if (isHeldReplyAccepted(entry.host, entry.threadId, entry.clientMessageId)) return false;
  const stored = saveHeldReply(entry.host, entry.threadId, {
    clientMessageId: entry.clientMessageId,
    text: entry.text,
    attachments: entry.attachments,
    at: entry.at,
    since: entry.since,
    order: entry.order,
    daemonMachineId: entry.daemonMachineId,
    ...(entry.machine !== null ? { machine: entry.machine } : {}),
    identity: entry.identity,
    maybeSent: entry.maybeSent || inFlight !== undefined || isBlind,
    maybeSentUnkeyed: entry.maybeSentUnkeyed || (inFlight !== undefined && !inFlight.deduplicates),
    ...(entry.sentTo === undefined ? {} : { sentTo: entry.sentTo }),
    status,
    ...(entry.steer ? { steer: true, observedTurn: entry.observedTurn ?? null } : {}),
  });
  if (stored) {
    entry.stored = entry.known = true;
    entry.marked = inFlight !== undefined;
  } else if (inFlight && entry.known) {
    // Its own copy can say it all the same, where only an older build's list does not.
    const now = copyOf(entry);
    if (now !== "over" && now !== "unread" && now.maybeSent) entry.marked = true;
  }
  if (stored || memoryOnlySaid) return stored;
  memoryOnlySaid = true;
  pushToast({
    variant: "info",
    title: i18n.t("shell:composerToasts.memoryOnly.title"),
    description: i18n.t("shell:composerToasts.memoryOnly.description"),
  });
  return false;
}

/** Whether the person was told that this device refuses to store replies; once is enough. */
let memoryOnlySaid = false;

/** Holds a reply for the person: it is theirs to see until it is answered. */
function hold(entry: OutboxEntry): void {
  if (entry.held) return;
  entry.held = true;
  persistHeld(entry, "waiting");
}

/**
 * Whether another window accepted an answer for the reply, or discarded it, by its
 * stored copy. Asked right before anything is sent or stored for it, or it would
 * go, or come back, after all. Between two windows only the database decides
 * (`mayReplyGo`, `isReplyOver`); this is all there is without one.
 */
function isOverElsewhere(entry: OutboxEntry): boolean {
  return entry.held && entry.stored === true && copyOf(entry) === "over";
}

const copyOf = ({ host, threadId, clientMessageId }: OutboxEntry): HeldCopy =>
  heldReplyCopy(host, threadId, clientMessageId);

/** Takes a reply out of this window that is over with in another one. */
function dropSettled(entry: OutboxEntry): void {
  dequeue(entry);
  unsent.delete(entry.localId);
  entry.held = false;
  // This window may have stored it again since.
  removeHeldReply(entry.host, entry.threadId, entry.clientMessageId);
  report(entry, "sent");
  patchPending(entry.machine, entry.threadId, entry.localId, null);
}

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("storage", ({ key }) => {
    const id = key === null ? null : heldReplyIdIn(key);
    if (id === null) return;
    // One on its way here waits for its own answer.
    const entry = [...outbox, ...unsent.values()].find((each) => each.clientMessageId === id);
    if (entry && !entry.arrived && isOverElsewhere(entry)) dropSettled(entry);
  });
}

// A reply this device did not store goes with the page.
addBusyCheck(() => [...outbox, ...unsent.values()].some(({ held, stored }) => held && !stored));

/** Forgets a reply's stored copy once nothing more can happen to it. */
function release(entry: OutboxEntry, how: "discarded" | "accepted" = "discarded"): void {
  if (entry.held) {
    const { host, threadId, clientMessageId } = entry;
    void endReply(clientMessageId, how).then((isNoted) => {
      if (!isNoted && how === "accepted") noteHeldReplyAccepted(host, threadId, clientMessageId);
    });
  }
  removeHeldReply(entry.host, entry.threadId, entry.clientMessageId);
  entry.held = false;
}

/** Whether the thread's queue has the message: its row names the send it came from (ADR-325). */
function isQueued(entry: OutboxEntry): boolean {
  const rows = sliceFor(entry.machine)?.queues[entry.threadId]?.queued;
  return rows?.some((row) => row.client_message_id === entry.clientMessageId) ?? false;
}

/**
 * Whether the transcript already holds a message whose answer was lost, or is
 * still on its way: its item carries the id it was sent with (`clientItemId`).
 */
function delivered(entry: OutboxEntry): boolean {
  const log =
    entry.maybeSent || entry.arrived ? sliceFor(entry.machine)?.logs[entry.threadId] : undefined;
  return log !== undefined && messageExists(log, entry.localId);
}

/** It arrived after all: nothing of it is waiting, shown or stored any more. */
function settleDelivered(entry: OutboxEntry): void {
  dequeue(entry);
  unsent.delete(entry.localId);
  release(entry, "accepted");
  report(entry, "sent");
  patchPending(entry.machine, entry.threadId, entry.localId, null);
  entry.arrived?.();
}

/** Each doubtful message's log when it was last looked through for it. */
const searched = new WeakMap<OutboxEntry, ThreadLog>();

/**
 * Settles messages once their transcript or their queue shows them, by an event or
 * when the thread is read. One kept as maybe delivered must not come back as "May have
 * been delivered" (ADR-297), and one whose answer is slower than its row must
 * not hold back the next send (ADR-315).
 */
function settleArrived(): void {
  if (unsent.size === 0 && !outbox.some((entry) => entry.maybeSent || entry.arrived)) return;
  for (const entry of [...outbox, ...unsent.values()]) {
    if (!entry.maybeSent && !entry.arrived) continue;
    if (isQueued(entry)) {
      settleDelivered(entry);
      continue;
    }
    const log = sliceFor(entry.machine)?.logs[entry.threadId];
    if (!log || searched.get(entry) === log) continue;
    // Its item takes the row away, so while a reply streams nothing is searched.
    if (!entry.maybeSent && log.pending.some((row) => row.id === entry.localId)) continue;
    searched.set(entry, log);
    if (delivered(entry)) settleDelivered(entry);
  }
}
store.subscribe(settleArrived);

/** Whether a computer's own connection is up; a computer not connected is not. */
function connectionOnline(machine: MachineKey | null): boolean {
  return sliceFor(machine)?.connection.status === "online";
}

/** The client the outbox sends through for a computer, or null when it is gone. */
function outboxClient(machine: MachineKey | null): ReinClient | null {
  return machine === null || machine === getState().focus ? getClient() : clientFor(machine);
}

/**
 * Changes one optimistic row, or removes it with `null`, on the log of the
 * thread's own computer (ADR-115).
 */
function patchPending(
  machine: MachineKey | null,
  threadId: ThreadId,
  localId: string,
  patch: Partial<PendingMessage> | null,
): void {
  patchMachine(machine, (slice) => {
    const log = slice.logs[threadId];
    if (!log?.pending.some((message) => message.id === localId)) return null;
    return {
      logs: {
        ...slice.logs,
        [threadId]: {
          ...log,
          pending:
            patch === null
              ? log.pending.filter((message) => message.id !== localId)
              : log.pending.map((message) =>
                  message.id === localId ? { ...message, ...patch } : message,
                ),
        },
      },
    };
  });
}

function dequeue(entry: OutboxEntry): void {
  const index = outbox.indexOf(entry);
  if (index >= 0) outbox.splice(index, 1);
}

/** Answers the composer once, if it is still waiting. */
function report(entry: OutboxEntry, result: SendResult): boolean {
  const waiting = entry.report;
  if (!waiting) return false;
  entry.report = undefined;
  if (result === "queued") hold(entry);
  waiting(result);
  return true;
}

function hostLabel(machine: MachineKey | null, threadId: ThreadId): string | undefined {
  return sliceFor(machine)?.threads[threadId]?.host;
}

function waitingIn(machine: MachineKey | null, threadId: ThreadId): number {
  return outbox.filter((entry) => sameThread(entry, machine, threadId)).length;
}

/** Sends one outbox message once and sorts the answer. */
async function attemptSend(entry: OutboxEntry, deduplicates: boolean): Promise<SendAttempt> {
  // Through the thread's own computer: its connection went between the check
  // and the send, so nothing left and the message waits for it again.
  const app = outboxClient(entry.machine);
  if (!app) {
    return { kind: "unknown", proto: toProtoError(new Error("offline")), neverSent: true };
  }
  try {
    const response = await app.request(
      {
        type: "send_message",
        thread_id: entry.threadId,
        text: entry.text,
        attachments: entry.attachments.map((attachment) => attachment.id),
        steer: entry.steer,
        ...(entry.observedTurn ? { turn_id: entry.observedTurn } : {}),
        client_message_id: entry.clientMessageId,
      },
      {
        // A stored reply can be for another computer than the one this app knew last, and
        // whether it may go at all was decided by what the daemon does with a repeat.
        isForDaemon: () =>
          reachesItsComputer(entry) &&
          app.clientMessageIds === deduplicates &&
          mayResend(entry, deduplicates),
      },
    );
    if (response.type !== "message_accepted") {
      return { kind: "accepted", queuedId: null, unrecorded: false };
    }
    return {
      kind: "accepted",
      queuedId: response.queued_message_id ?? null,
      unrecorded: response.unrecorded,
      // The row is the steer waiting for the agent to read it, not a fallback.
      steerPending: response.steer_pending === true,
    };
  } catch (error) {
    const proto = toProtoError(error);
    if (proto.code === "delivery_unclear") return { kind: "unclear", proto };
    if (outcomeUnknown(error)) return { kind: "unknown", proto, neverSent: neverDispatched(error) };
    // A daemon that deduplicates forgets an internal failure on purpose (it
    // changed nothing), so it is asked again under the same id rather than
    // shown as a refusal.
    if (proto.code === "internal" && clientSource(proto) === null && app.clientMessageIds) {
      return { kind: "unknown", proto, neverSent: false };
    }
    return { kind: "refused", proto };
  }
}

/**
 * [`attemptSend`], or null once the transcript has the message, whichever
 * comes first. Whatever the answer says after that changes nothing.
 */
async function answerOrArrival(
  entry: OutboxEntry,
  deduplicates: boolean,
): Promise<SendAttempt | null> {
  const arrival = new Promise<null>((resolve) => {
    if (!entry.steer) entry.arrived = () => resolve(null);
  });
  entry.inFlight = true;
  const attempt = await Promise.race([attemptSend(entry, deduplicates), arrival]);
  entry.inFlight = false;
  entry.arrived = undefined;
  return attempt;
}

/**
 * Keeps a message as a row with its text: Not sent, or May have been
 * delivered when it may already be in the thread. `why` is said with a row the
 * computer refused. Where another computer answers there by now, that is said instead,
 * as that is where the next press sends it.
 */
function keepUnsent(entry: OutboxEntry, reason: UnsentReason, why?: string): void {
  if (delivered(entry)) {
    settleDelivered(entry);
    return;
  }
  if (isOverElsewhere(entry)) {
    dropSettled(entry);
    return;
  }
  dequeue(entry);
  entry.held = true;
  const isNoted = persistHeld(entry, reason);
  if (!isNoted && entry.known) void stopReply(entry.clientMessageId);
  const said = isOfAnother(entry) ? otherComputer() : why;
  const { report: _waiting, inBox: _box, ...kept } = entry;
  unsent.set(entry.localId, { ...kept, reason, why: said });
  patchPending(entry.machine, entry.threadId, entry.localId, {
    sending: false,
    waiting: false,
    unsent: true,
    uncertain: reason === "uncertain",
    why: said,
  });
  if (!entry.stored) return;
  // Another window may have discarded it just as it was stored here.
  void isReplyOver(entry.clientMessageId).then((isOver) => {
    const shown = unsent.get(entry.localId);
    if (isOver && shown?.clientMessageId === entry.clientMessageId) dropSettled(shown);
  });
}

/** Resolves when the computer's connection is online, or after `ms`. */
function untilOnline(machine: MachineKey | null, ms: number): Promise<void> {
  return untilState(() => connectionOnline(machine), ms);
}

/** Whether the thread list held for a computer is its own, from this connection. */
function listIsLive(machine: MachineKey | null): boolean {
  const slice = sliceFor(machine);
  if (!slice || slice.savedData !== null || slice.lastSyncAt === null) return false;
  if (machine === null || machine === getState().focus) return !slice.loadingThreads;
  return background.get(machine)?.listed === true;
}

/** Resolves once that list is there, the connection went again, or `ms` passed. */
function untilListIsLive(machine: MachineKey | null, ms: number): Promise<void> {
  return untilState(() => listIsLive(machine) || !connectionOnline(machine), ms);
}

function untilState(reached: () => boolean, ms: number): Promise<void> {
  if (reached() || ms <= 0) return Promise.resolve();
  return new Promise((resolve) => {
    const finish = () => {
      clearTimeout(timer);
      unsubscribe();
      resolve();
    };
    const timer = setTimeout(finish, ms);
    const unsubscribe = store.subscribe(() => {
      if (reached()) finish();
    });
  });
}

function pause(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** The refusal toast, worded for whether the composer still has the draft. */
function refusalToast(
  machine: MachineKey | null,
  threadId: ThreadId,
  proto: ProtoError,
  draftInComposer: boolean,
): void {
  const host = hostLabel(machine, threadId);
  pushToast({
    variant: "error",
    title: host
      ? i18n.t("shell:composerToasts.sendFailed.title", { host })
      : i18n.t("shell:composerToasts.sendFailed.titleAnyHost"),
    description: draftInComposer
      ? i18n.t("shell:composerToasts.sendFailed.description", { message: proto.message })
      : i18n.t("shell:composerToasts.sendFailed.kept", { message: proto.message }),
  });
}

/**
 * Works through one thread's outbox in order (ADR-093).
 *
 * Each message is sent with its client message id. A drop, timeout or
 * missing connection leaves it waiting; it is sent again with the same id
 * when the connection is back, and the daemon answers a repeat with the first
 * answer, so it is shown once.
 *
 * One rule guards every resend: a message that may already have reached a
 * daemon is sent again only to a daemon whose own, current hello says it
 * deduplicates. Otherwise it stays as May have been delivered, never sent
 * twice on its own and never reported as failed.
 *
 * Only a real refusal, or a host that stays unreachable past
 * [`OUTBOX_GIVE_UP_MS`], ends a message as a Not sent row that keeps the
 * text.
 */
async function pumpOutbox(
  machine: MachineKey | null,
  threadId: ThreadId,
  steer = false,
): Promise<void> {
  const pump = (steer ? "steer:" : "queue:") + pumpKey(machine, threadId);
  if (pumping.has(pump)) return;
  pumping.add(pump);
  const generation = outboxGeneration;
  try {
    for (;;) {
      if (generation !== outboxGeneration) return;
      const entry = outbox.find(
        (candidate) => candidate.steer === steer && sameThread(candidate, machine, threadId),
      );
      if (!entry) return;
      if (isRecovering(threadId)) {
        // One written before it may still be missing (`takeBackHeld`).
        report(entry, "queued");
        patchPending(machine, threadId, entry.localId, { waiting: true });
        await new Promise<void>((resolve) => recoveryWaits.add(resolve));
        entry.waited = true;
        continue;
      }
      const { leave } = entry;
      entry.leave = undefined;
      const left = entry.since + OUTBOX_GIVE_UP_MS - Date.now();
      if (left <= 0) {
        // The host stayed out of reach. The message is kept, never dropped.
        const deduplicates = outboxClient(machine)?.clientMessageIds ?? false;
        const uncertain = entry.isUnread === true || !mayResend(entry, deduplicates);
        const host = hostLabel(machine, threadId);
        if (!report(entry, "queued")) {
          pushToast({
            variant: "error",
            title: i18n.t("shell:composerToasts.notSent.title"),
            description: host
              ? i18n.t("shell:composerToasts.notSent.description", { host })
              : i18n.t("shell:composerToasts.notSent.descriptionAnyHost"),
          });
        }
        keepUnsent(entry, uncertain ? "uncertain" : "gaveUp");
        continue;
      }
      if (!connectionOnline(machine)) {
        // Nothing can be sent now; answer the composer so it clears, and
        // show the row as waiting rather than failed.
        report(entry, "queued");
        patchPending(machine, threadId, entry.localId, { waiting: true });
        await untilOnline(machine, left);
        for (const each of outbox) if (sameThread(each, machine, threadId)) each.waited = true;
        continue;
      }
      if (entry.steer && entry.waited) {
        // With no turn running the daemon would take it as an ordinary message,
        // so whether its turn still runs is settled here, on the live list.
        if (!listIsLive(machine)) {
          await untilListIsLive(machine, left);
          continue;
        }
        flushEvents();
        // Delivered before its answer was lost: there is nothing to decide.
        if (!outbox.includes(entry)) continue;
        const running = sliceFor(machine)?.threads[threadId]?.active_turn_id ?? null;
        if (!entry.observedTurn || running !== entry.observedTurn) {
          report(entry, "queued");
          const title = i18n.t("shell:composerToasts.steerOver.title");
          if (entry.maybeSent) keepUnsent(entry, "uncertain");
          else keepUnsent(entry, "refused", title);
          pushToast({
            variant: "info",
            title,
            description: i18n.t("shell:composerToasts.steerOver.description"),
          });
          continue;
        }
      }
      // The computer's connection is online, so the flag below is its
      // socket's hello.
      const deduplicates = outboxClient(machine)?.clientMessageIds ?? false;
      if (!mayResend(entry, deduplicates)) {
        // What the connection just brought can have it: then there is nothing to ask.
        flushEvents();
        if (!outbox.includes(entry)) continue;
        report(entry, "queued");
        // It would have gone again to a daemon that can say what it still has.
        const isTooOld =
          deduplicates && !entry.maybeSentUnkeyed && !outboxClient(machine)?.tellsRuns;
        const host = hostLabel(machine, threadId) || entry.host;
        const why = isTooOld ? i18n.t("shell:composerToasts.tooOldForRepeat", { host }) : undefined;
        keepUnsent(entry, "uncertain", why);
        continue;
      }
      if (entry.waited && !entry.asked && isUnnamed(machine)) {
        // The connection was away meanwhile, and nobody can say that it is the same one.
        const host = hostLabel(machine, threadId) || entry.host;
        report(entry, "queued");
        const why = i18n.t("shell:composerToasts.tooOldToName", { host });
        keepUnsent(entry, entry.maybeSent ? "uncertain" : "gaveUp", why);
        continue;
      }
      if (!reachesItsComputer(entry)) {
        // That way in now reaches another daemon, which has no such thread.
        report(entry, "queued");
        keepUnsent(entry, entry.maybeSent ? "uncertain" : "gaveUp");
        continue;
      }
      // Another window is done with it, which a storage that answers again can say now.
      if (isOverElsewhere(entry)) {
        dropSettled(entry);
        continue;
      }
      // Another window sent it, and could not say so in the database.
      const copy = entry.held && entry.known && !entry.maybeSent ? copyOf(entry) : "over";
      if (copy === "unread" && !deduplicates) {
        // It may say that it left already, and this daemon would take it twice. It
        // waits for the answer, and is the person's to decide where none comes.
        report(entry, "queued");
        patchPending(machine, threadId, entry.localId, { waiting: true });
        await pause(Math.min(OUTBOX_RETRY_PAUSE_MS, left));
        entry.isUnread = true;
        continue;
      }
      entry.isUnread = false;
      if (copy !== "over" && copy !== "unread" && copy.maybeSent) {
        takeNoted(entry, copy);
        continue;
      }
      // Every window that read the stored copy has the reply. One of them may have
      // discarded it, and a daemon without message ids takes a repeat as a second
      // message: the database says whether it may go, for each attempt anew, also
      // when the person asked for it. Only a reply no other window can know needs
      // no such leave: one that got its id just now, once the copy says that it
      // left, and one that no storage ever took.
      const mayGo =
        leave === (deduplicates ? "repeats" : "once") ||
        (deduplicates && !keepsReplyClaims()) ||
        !entry.known;
      if (entry.held && !mayGo) {
        const isMarked = entry.pressed && persistHeld(entry, "waiting", { deduplicates });
        if (!isMarked) {
          const answer = await leaveToSend(entry, deduplicates);
          if (generation !== outboxGeneration) return;
          // Discarded meanwhile.
          if (!outbox.includes(entry)) continue;
          // No database to ask. The person did ask, and other windows look at the
          // copy then, which says that it left right before it does (`heldReplyCopy`).
          const isAsked = answer === "none" && entry.byHand === true;
          if (answer === "mine" || (isAsked && persistHeld(entry, "waiting"))) {
            // The connection may be another one by now. Else it goes in this very
            // step, so nothing comes between the answer and the send.
            entry.leave = deduplicates ? "repeats" : "once";
            if (!deduplicates && answer === "mine") entry.claimed = true;
          } else if (answer === "over") dropSettled(entry);
          // What stopped it is not known here: whether it may have arrived is, by its copy.
          else if (answer === "stopped")
            keepUnsent(entry, entry.maybeSent ? "uncertain" : "gaveUp");
          else keepUnsent(entry, answer === "none" ? "gaveUp" : "uncertain");
          continue;
        }
      }
      // The last look at the stored copy, which is all there is without a database.
      if (isOverElsewhere(entry)) {
        dropSettled(entry);
        continue;
      }
      // A daemon that names its own item ids leaves equal text as the only
      // way to match the transcript row to this one.
      patchPending(machine, threadId, entry.localId, { waiting: false, legacy: !deduplicates });
      if (!entry.maybeSent) entry.sentTo = outboxClient(machine)?.history;
      const isNoted = persistHeld(entry, "waiting", { deduplicates });
      if (!isNoted && !deduplicates && entry.known && !entry.asked) {
        // Its copy still says that it never left. An older build asks nothing else, and
        // would send it to such a daemon once more.
        report(entry, "queued");
        keepUnsent(
          entry,
          entry.maybeSent ? "uncertain" : "gaveUp",
          i18n.t("shell:composerToasts.memoryOnly.title"),
        );
        continue;
      }
      const attempt = await answerOrArrival(entry, deduplicates);
      // It is in the thread and settled; the next message can go. Or it was
      // discarded on its way: no answer brings it back.
      if (attempt === null || !outbox.includes(entry)) continue;
      switch (attempt.kind) {
        case "accepted": {
          dequeue(entry);
          if (
            entry.steer &&
            attempt.queuedId &&
            !attempt.steerPending &&
            entry.observedTurn &&
            sliceFor(machine)?.threads[threadId]?.turn_controls?.steer_mode !== "restart"
          ) {
            pushToast({ variant: "info", title: i18n.t("shell:composerToasts.steerFallback") });
          }
          if (attempt.unrecorded) {
            // The agent has the words but the transcript row was not saved.
            // The send succeeded, so the row stays sent and nothing invites a
            // resend.
            const host = hostLabel(machine, threadId);
            pushToast({
              variant: "info",
              title: i18n.t("shell:composerToasts.unrecorded.title"),
              description: host
                ? i18n.t("shell:composerToasts.unrecorded.description", { host })
                : i18n.t("shell:composerToasts.unrecorded.descriptionAnyHost"),
            });
          }
          // A queued message has no transcript item yet: the durable queue row
          // from `thread_upserted` replaces the optimistic one.
          patchPending(
            machine,
            threadId,
            entry.localId,
            attempt.queuedId &&
              sliceFor(machine)?.queues[threadId]?.queued.some(
                (row) => row.message_id === attempt.queuedId,
              )
              ? null
              : {
                  sending: false,
                  waiting: false,
                  ...(attempt.queuedId ? { queuedId: attempt.queuedId } : {}),
                },
          );
          release(entry, "accepted");
          report(entry, "sent");
          break;
        }
        case "unclear": {
          // The daemon wrote the steer before the connection failed, so the
          // turn may already hold it. The row stays sent so the transcript
          // never invites a resend automatically.
          dequeue(entry);
          patchPending(machine, threadId, entry.localId, { sending: false, waiting: false });
          release(entry, "accepted");
          const composer = report(entry, "unclear");
          pushToast({
            variant: "info",
            title: i18n.t("shell:composerToasts.unclear.title"),
            description: composer
              ? i18n.t("shell:composerToasts.unclear.draft", { message: attempt.proto.message })
              : i18n.t("shell:composerToasts.unclear.queue", { message: attempt.proto.message }),
          });
          break;
        }
        case "refused": {
          const why = attempt.proto.message;
          if (entry.report && entry.inBox?.() !== false) {
            // The composer still has the draft, so the row goes.
            dequeue(entry);
            patchPending(machine, threadId, entry.localId, null);
            if (entry.inBox) noteRefusedSend(machine, threadId, { id: entry.localId, why });
            report(entry, "failed");
            refusalToast(machine, threadId, attempt.proto, true);
          } else {
            // The composer cleared when the message was queued, or has other
            // words by now, so the row is the only copy: it stays, marked Not
            // sent.
            keepUnsent(entry, "refused", why);
            report(entry, "kept");
            refusalToast(machine, threadId, attempt.proto, false);
          }
          break;
        }
        case "unknown": {
          // The answer was lost. Ask again with the same id: after the
          // reconnect, or after a pause when the connection itself is up and
          // only this answer was slow. The rule above decides at that point
          // whether the daemon reached then may receive it again.
          entry.waited = true;
          if (isOverElsewhere(entry)) {
            dropSettled(entry);
            break;
          }
          if (!attempt.neverSent) {
            entry.maybeSent = true;
            if (!deduplicates) entry.maybeSentUnkeyed = true;
          } else if (entry.claimed) {
            entry.claimed = false;
            void unclaimReply(entry.clientMessageId);
          }
          report(entry, "queued");
          persistHeld(entry, "waiting");
          if (connectionOnline(machine)) await pause(OUTBOX_RETRY_PAUSE_MS);
          break;
        }
      }
    }
  } finally {
    if (generation === outboxGeneration) pumping.delete(pump);
  }
}

/**
 * Whether this window may send a waiting reply by itself. `none` where that
 * cannot be known: storage refuses, or does not answer. For a reply written in
 * this very window, to a daemon that knows repeats, that is no reason to hold it.
 */
function leaveToSend(entry: OutboxEntry, deduplicates: boolean): Promise<ReplyLeave | "none"> {
  const unknown = deduplicates && !entry.restored ? "mine" : "none";
  return Promise.race([
    mayReplyGo(entry.clientMessageId, !deduplicates).catch(() => unknown),
    pause(REPLY_CLAIM_WAIT_MS).then(() => unknown),
  ]);
}

/** Puts one message in its thread's outbox and starts working through it. */
function enqueueSend(entry: OutboxEntry): void {
  persistHeld(entry, "waiting");
  outbox.push(entry);
  // Only until the pump waits for anything: it runs on its own from then on.
  entry.pressed = entry.byHand !== true;
  void pumpOutbox(entry.machine, entry.threadId, entry.steer);
  entry.pressed = false;
}

/** Says the outbox is full; the message itself stays where it is. */
function outboxFullToast(
  machine: MachineKey | null,
  threadId: ThreadId,
  draftInComposer: boolean,
): void {
  const host = hostLabel(machine, threadId);
  pushToast({
    variant: "error",
    title: host
      ? i18n.t("shell:composerToasts.sendFailed.title", { host })
      : i18n.t("shell:composerToasts.sendFailed.titleAnyHost"),
    description: draftInComposer
      ? i18n.t("shell:composerToasts.outboxFull")
      : i18n.t("shell:composerToasts.outboxFullRetry"),
  });
}

/**
 * Sends a message, through the outbox (ADR-093).
 *
 * The optimistic row appears at once. When the connection is up and nothing
 * of this thread waits ahead of it, the first answer comes back here as
 * before: `sent`, `unclear`, or `failed` for a real refusal (the composer
 * keeps its draft). Otherwise, and whenever the answer is lost to a drop, the
 * outbox holds the message (`queued`) and sends it with the same id once the
 * host is reachable.
 */
export async function sendMessage(
  threadId: ThreadId,
  text: string,
  attachments: Attachment[] = [],
  options: SendOptions = {},
): Promise<SendResult> {
  const body = trimMessage(text);
  if (!body && attachments.length === 0) return "failed";
  // Over the daemon's frame limit it would only be refused: say so, keep the draft.
  if (messageTooLong(body)) {
    const words = tooLongError(body);
    pushToast({ variant: "error", title: words.message, description: words.hint });
    return "failed";
  }
  // The thread's own computer (ADR-115): the message is sent through it and
  // its row is kept on its log, even after another computer comes to the
  // front (a send-and-next does that at once).
  const { key: machine, threadId: own } = threadTarget(threadId);
  threadId = own;
  const slice = sliceFor(machine);
  if (!slice) return "failed";
  const phase = slice.threads[threadId]?.computer_move?.phase.state;
  if (phase === "departing" || phase === "departed") return "failed";
  const waitingAhead = waitingIn(machine, threadId);
  if (waitingAhead >= OUTBOX_MAX_PER_THREAD) {
    // The outbox is bounded; the composer keeps this draft.
    outboxFullToast(machine, threadId, true);
    return "failed";
  }
  // What the box sends now takes the place of what was refused before.
  if (options.inBox) forgetRefusedSend(machine, threadId);
  const clientMessageId = newStartId();
  const localId = clientItemId(clientMessageId);
  const at = new Date().toISOString();
  const online = connectionOnline(machine);
  if (outboxClient(machine)?.queueRevisions) options.queuedAs?.(clientMessageId);
  patchMachine(machine, (current) => {
    const log = current.logs[threadId] ?? createThreadLog();
    return {
      logs: {
        ...current.logs,
        [threadId]: {
          ...log,
          pending: [
            ...log.pending,
            { id: localId, text: body, attachments, at, sending: true, waiting: !online },
          ],
        },
      },
    };
  });

  // A steer names the turn the client saw, so a turn that ended in the
  // meantime is refused instead of catching a newer one.
  const observedTurn = options.steer
    ? options.observedTurnId !== undefined
      ? options.observedTurnId
      : slice.threads[threadId]?.active_turn_id
    : undefined;
  const entry: OutboxEntry = {
    machine,
    threadId,
    localId,
    clientMessageId,
    text: body,
    attachments,
    steer: options.steer ?? false,
    observedTurn,
    since: Date.now(),
    order: nextOrder(),
    daemonMachineId: slice.daemonMachineId,
    identity: identityOf(machine),
    maybeSent: false,
    maybeSentUnkeyed: false,
    host: slice.threads[threadId]?.host ?? "",
    at,
    held: false,
    inBox: options.inBox,
  };
  if (
    !online ||
    outbox.some(
      (previous) => sameThread(previous, machine, threadId) && previous.steer === entry.steer,
    )
  ) {
    hold(entry);
    enqueueSend(entry);
    return "queued";
  }
  return new Promise<SendResult>((resolve) => {
    entry.report = resolve;
    enqueueSend(entry);
  });
}

/**
 * Sends a Not sent or May have been delivered message again (ADR-093).
 *
 * A message whose host stayed out of reach keeps its id, so if it did arrive
 * after all the daemon answers with that and it is still shown once. One the
 * daemon refused, or one that may already be in the thread (Send again), is
 * sent as a new message. A steer is retried as an ordinary send: the turn it
 * was meant for may be over. When the thread's outbox is full the row stays
 * as it is and a toast says so; returns whether it was taken.
 */
export function retryUnsentMessage(threadId: ThreadId, localId: string): boolean {
  const kept = unsent.get(localId);
  if (!kept || !sameThreadId(kept, threadId)) return false;
  const machine = kept.machine;
  threadId = kept.threadId;
  if (waitingIn(machine, threadId) >= OUTBOX_MAX_PER_THREAD) {
    outboxFullToast(machine, threadId, false);
    return false;
  }
  // Without a database only its stored copy says that a daemon has it by now.
  if (isHeldReplyAccepted(kept.host, threadId, kept.clientMessageId)) {
    dropSettled(kept);
    return true;
  }
  unsent.delete(localId);
  const { reason, why: _said, ...entry } = kept;
  const fresh = reason !== "gaveUp";
  // A new id is a new message: the old stored copy goes, the new one is held.
  if (fresh) release(entry);
  // Before anything the outbox asks about it: this press comes after a discard. One that
  // a daemon has stays over, whichever window had the answer.
  else void reviveReply(entry.clientMessageId);
  const clientMessageId = fresh ? newStartId() : entry.clientMessageId;
  const nextLocalId = fresh ? clientItemId(clientMessageId) : localId;
  patchPending(machine, threadId, localId, {
    id: nextLocalId,
    sending: true,
    unsent: false,
    uncertain: false,
    why: undefined,
    waiting: !connectionOnline(machine),
  });
  enqueueSend({
    ...entry,
    localId: nextLocalId,
    clientMessageId,
    // A new id has never been sent anywhere.
    maybeSent: fresh ? false : entry.maybeSent,
    maybeSentUnkeyed: fresh ? false : entry.maybeSentUnkeyed,
    claimed: fresh ? false : (entry.claimed ?? false),
    // One that is gone at the press goes again: the person asks. One that is there, or
    // cannot be read now, still says for all windows whether one of them is done with it.
    stored: !fresh && entry.stored === true && copyOf(entry) !== "over",
    marked: false,
    known: fresh ? false : (entry.known ?? false),
    byHand: !fresh,
    asked: true,
    restored: false,
    steer: false,
    observedTurn: undefined,
    since: Date.now(),
    order: nextOrder(),
    daemonMachineId: sliceFor(machine)?.daemonMachineId ?? entry.daemonMachineId,
    // The person asks for it on the computer they look at now.
    identity: identityOf(machine),
    held: true,
  });
  return true;
}

/** A reply that did not reach its computer, for offering its words elsewhere. */
export type UndeliveredReply = { id: string; text: string; at: string };

/**
 * What the person sent to `computer` and it has not taken, oldest first. `target`
 * is what its data is kept under: a pairing's name alone is also the next one's.
 */
export function undeliveredReplies(
  computer: MachineKey,
  target: string = keptDataTarget(computer),
): UndeliveredReply[] {
  const now = heldFor(computer, target)
    .sort((a, b) => a.order - b.order)
    .map(({ localId, text, at }) => ({ id: localId, text, at }));
  const name = JSON.stringify([computer, target]);
  const before = offeredReplies.get(name) ?? NO_REPLIES;
  const isSame =
    before.length === now.length &&
    now.every(({ id, text, at }, index) => {
      const old = before[index];
      return old?.id === id && old.text === text && old.at === at;
    });
  if (!isSame) offeredReplies.set(name, now);
  return isSame ? before : now;
}

const NO_REPLIES: UndeliveredReply[] = [];
/** The last answers of {@link undeliveredReplies}: asked with every change of the state. */
const offeredReplies = new Map<string, UndeliveredReply[]>();

/** Throws away one of {@link undeliveredReplies}: the person asked. */
export function discardUndeliveredReply(
  computer: MachineKey,
  id: string,
  target: string = keptDataTarget(computer),
): void {
  const entry = heldFor(computer, target).find((each) => each.localId === id);
  if (!entry) return;
  dequeue(entry);
  unsent.delete(id);
  release(entry);
  patchPending(entry.machine, entry.threadId, id, null);
}

function heldFor(computer: MachineKey, target: string): OutboxEntry[] {
  const key = computer === getState().focus ? null : computer;
  return [...outbox, ...unsent.values()].filter(({ held, machine, identity }) => {
    if (!held || identity.target !== null) return held && identity.target === target;
    return machine === computer || (key === null && machine === null);
  });
}

/** Removes a Not sent message the person no longer wants (ADR-093). */
export function discardUnsentMessage(threadId: ThreadId, localId: string): void {
  const kept = unsent.get(localId);
  if (kept && !sameThreadId(kept, threadId)) return;
  unsent.delete(localId);
  if (kept) release(kept);
  const { key, threadId: own } = threadTarget(threadId);
  patchPending(kept ? kept.machine : key, kept ? kept.threadId : own, localId, null);
}

/**
 * Whether an outbox entry is the thread a merged-list id names: the same id
 * on the same computer (a plain id names the computer in front's thread).
 */
function sameThreadId(entry: OutboxEntry, id: string): boolean {
  const { key, threadId } = threadTarget(id);
  if (entry.threadId !== threadId) return false;
  return entry.machine === null || entry.machine === key;
}

/** The row an outbox entry shows: waiting to be sent, or kept as Not sent. */
function heldRow(entry: OutboxEntry | UnsentEntry): PendingMessage {
  const reason = "reason" in entry ? entry.reason : null;
  return {
    id: entry.localId,
    text: entry.text,
    attachments: entry.attachments,
    at: entry.at,
    sending: reason === null,
    waiting: reason === null,
    ...("reason" in entry
      ? { unsent: true, uncertain: reason === "uncertain", why: entry.why }
      : {}),
  };
}

/**
 * `logs` with a row for each held reply of `machine` it does not show yet:
 * restored replies of a computer that connects after the start are shown
 * on its own log once it is kept (ADR-115).
 */
function withHeldRows(
  machine: MachineKey | null,
  logs: Record<ThreadId, ThreadLog>,
): Record<ThreadId, ThreadLog> {
  const key = machine ?? getState().focus;
  const target = key === null ? null : cacheTargetFor(key);
  // A direct pairing has one key whichever computer it is with. What was written for the
  // one before is offered apart (`undeliveredReplies`), never on a thread of this one.
  const isOther = ({ identity }: OutboxEntry) =>
    target !== null && identity.target !== null && identity.target !== target;
  const held = [...outbox, ...unsent.values()].filter(
    (entry) => entry.machine === machine && !isOther(entry),
  );
  if (held.length === 0) return logs;
  // Oldest first, in the order the replies were written.
  held.sort((a, b) => a.order - b.order);
  const places = new Map(held.map(({ localId, order }) => [localId, order]));
  let next = logs;
  for (const entry of held) {
    const log = next[entry.threadId] ?? createThreadLog();
    if (log.pending.some((message) => message.id === entry.localId)) continue;
    if (next === logs) next = { ...logs };
    // One that was read only later goes above those written after it.
    const later = log.pending.findIndex(({ id }) => (places.get(id) ?? 0) > entry.order);
    const at = later < 0 ? log.pending.length : later;
    const pending = [...log.pending.slice(0, at), heldRow(entry), ...log.pending.slice(at)];
    next[entry.threadId] = { ...log, pending };
  }
  return next;
}

let heldRestored = false;
/** When replies the browser refused to read are asked for again, in ms. */
const HELD_READ_RETRY_MS = [500, 5_000, 30_000];
/**
 * The threads whose replies are not all read yet, null for any thread. Nothing goes
 * out for one meanwhile: a reply that is still missing may have been written first.
 */
let recovering: ReadonlySet<ThreadId | null> = new Set();
/** Wakes the pumps that wait for that to change. */
const recoveryWaits = new Set<() => void>();

const isRecovering = (threadId: ThreadId) => recovering.has(null) || recovering.has(threadId);

/**
 * Brings back the replies a previous run held (ADR-093): waiting ones as
 * waiting rows the outbox sends again under the same id where the resend
 * rule allows, and Not sent or May have been delivered ones as those rows.
 * Runs once per page load, before the first connection.
 */
export function restoreHeldReplies(): void {
  if (heldRestored) return;
  heldRestored = true;
  takeBackHeld(0);
}

function takeBackHeld(tries: number): void {
  const unread = new Set<ThreadId | null>();
  const restored = readAllHeldReplies(Date.now(), (threadId) => unread.add(threadId));
  recovering = unread;
  // Those that could be read are back at once, and wait; what comes later joins
  // them, since a reply that is back already is left alone.
  putBack(restored);
  const wait = HELD_READ_RETRY_MS[tries];
  if (unread.size > 0 && wait !== undefined) {
    const generation = outboxGeneration;
    setTimeout(() => {
      if (generation === outboxGeneration) takeBackHeld(tries + 1);
    }, wait);
  } else {
    for (const threadId of unread) stopAfterUnread(threadId);
    recovering = new Set();
  }
  wakeRecovery();
}

function wakeRecovery(): void {
  const waiting = [...recoveryWaits];
  recoveryWaits.clear();
  for (const wake of waiting) wake();
}

/**
 * A reply of this thread stays unreadable, or null: not even which threads have any
 * could be read, so it can be any. It is where it was, and the next start asks
 * for it again. What waited behind it is not sent past it, nor held any longer: it is
 * kept as Not sent, for the person to decide. What they write from now on goes.
 */
function stopAfterUnread(threadId: ThreadId | null): void {
  // One on its way already waits for its own answer.
  const behind = outbox.filter(
    (entry) => !entry.inFlight && (threadId === null || entry.threadId === threadId),
  );
  for (const entry of behind) {
    report(entry, "queued");
    const deduplicates = outboxClient(entry.machine)?.clientMessageIds ?? false;
    keepUnsent(entry, mayResend(entry, deduplicates) ? "gaveUp" : "uncertain");
  }
  if (threadId === null) {
    pushToast({
      variant: "error",
      title: i18n.t("shell:composerToasts.unread.unknown"),
      description:
        behind.length > 0
          ? i18n.t("shell:composerToasts.unread.unknownBehind")
          : i18n.t("shell:composerToasts.unread.unknownHint"),
    });
    return;
  }
  pushToast({
    variant: "error",
    title: i18n.t("shell:composerToasts.unread.title"),
    description:
      behind.length > 0
        ? i18n.t("shell:composerToasts.unread.behind")
        : i18n.t("shell:composerToasts.unread.alone"),
  });
}

/** Puts a reply back before those of its thread that were written after it. */
function enqueueInOrder(entry: OutboxEntry): void {
  const later = outbox.findIndex(
    (each) => sameThread(each, entry.machine, entry.threadId) && each.order > entry.order,
  );
  outbox.splice(later < 0 ? outbox.length : later, 0, entry);
}

function putBack(restored: readonly HeldThread[]): void {
  if (restored.length === 0) return;
  // Time with the app closed doesn't count toward giving up: a reply whose
  // window already ran out gets a fresh one from now, so it is still sent
  // on its own once the computer is reachable.
  const now = Date.now();
  const state = getState();
  // A reply kept before computers were told apart was written for the one
  // in front then, which the start brings to the front again; the hello
  // check in the pump keeps it from reaching any other daemon.
  const legacy = state.focus;
  const shown = new Set<string>();
  for (const message of Object.values(state.logs)) {
    for (const row of message.pending) shown.add(row.id);
  }
  const waitingThreads = new Map<
    string,
    { machine: MachineKey | null; threadId: ThreadId; steer: boolean }
  >();
  const machines = new Set<MachineKey | null>();
  for (const { host, threadId, replies } of restored) {
    // Oldest first, so replies are sent again in the order they were written.
    for (const reply of replies) {
      const order = heldOrder(reply);
      lastOrder = Math.max(lastOrder, order);
      const machine = reply.machine ?? legacy;
      const localId = clientItemId(reply.clientMessageId);
      if (
        shown.has(localId) ||
        outbox.some((entry) => entry.localId === localId) ||
        unsent.has(localId)
      ) {
        continue;
      }
      const entry: OutboxEntry = {
        machine,
        threadId,
        localId,
        clientMessageId: reply.clientMessageId,
        text: reply.text,
        attachments: reply.attachments,
        steer: reply.steer === true,
        observedTurn: reply.steer ? reply.observedTurn : undefined,
        waited: true,
        since:
          reply.status === "waiting" && reply.since + OUTBOX_GIVE_UP_MS <= now ? now : reply.since,
        order,
        daemonMachineId: reply.daemonMachineId,
        // An account's computer is named by its key already.
        identity: reply.identity ?? {
          target: machine !== null && machineIdOf(machine) ? machine : null,
          hostKey: null,
        },
        maybeSent: reply.maybeSent,
        maybeSentUnkeyed: reply.maybeSentUnkeyed,
        sentTo: reply.sentTo,
        host,
        at: reply.at,
        held: true,
        stored: true,
        known: true,
        restored: true,
      };
      machines.add(machine);
      if (reply.status === "waiting") {
        enqueueInOrder(entry);
        const { steer } = entry;
        waitingThreads.set(`${steer} ${pumpKey(machine, threadId)}`, { machine, threadId, steer });
      } else {
        // Storage can answer only after the hello that said which computer is there.
        const why = isOfAnother(entry) ? otherComputer() : undefined;
        unsent.set(localId, { ...entry, reason: reply.status as UnsentReason, why });
      }
    }
  }
  // Each reply's row goes on its own computer's log: the one in front at
  // once, a connected one in the background on its copy, and one that is
  // not connected yet when it is kept (`keepMachine`).
  for (const machine of machines) {
    patchMachine(machine, (slice) => {
      const logs = withHeldRows(machine, slice.logs);
      return logs === slice.logs ? null : { logs };
    });
  }
  for (const { machine, threadId, steer } of waitingThreads.values()) {
    void pumpOutbox(machine, threadId, steer);
  }
}

/** Empties the outbox; for tests. */
export function resetOutboxForTests(): void {
  heldRestored = false;
  memoryOnlySaid = false;
  resetRefusedSendsForTests();
  outboxGeneration += 1;
  recovering = new Set();
  wakeRecovery();
  outbox.length = 0;
  pumping.clear();
  unsent.clear();
}

/**
 * Applies one queue change and reflects the daemon's answer immediately.
 *
 * The daemon also broadcasts a new summary; using the response keeps the row
 * from flickering while that event travels. A reply can, however, arrive after
 * a newer summary (or after another client's change): it names the revision it
 * came from, and anything older than what this client already holds is ignored
 * rather than putting back a message whose turn has started.
 *
 * `revision` is the version of the message that was on screen. A computer that
 * compares it (ADR-325) refuses the action on a message somebody changed since. The
 * queue is read again then, nothing is asked a second time, and the message is
 * returned as it is now: the person looks at it and presses again. A row from before
 * such a computer named versions is read again first, and goes on if it is the same.
 */
async function runQueueAction(
  threadId: ThreadId,
  messageId: string,
  action: QueueAction,
  verb: "edit" | "remove" | "move" | "send" | "steer",
  revision: number | undefined,
): Promise<boolean | QueuedMessage> {
  // The thread's own computer (ADR-115): asked there, and its rows kept there.
  const { key, threadId: own, client: app } = threadTarget(threadId);
  let expected = app?.queueRevisions ? revision : undefined;
  const rowNow = () =>
    sliceFor(key)?.queues[own]?.queued.find((row) => row.message_id === messageId);
  // Send means Send again on one that may have arrived meanwhile.
  const wordsOf = ({ text, attachments, delivery_unknown }: QueuedMessage) =>
    JSON.stringify([text, attachments.map(({ id }) => id), delivery_unknown === true]);
  const refuse = (now: QueuedMessage): QueuedMessage => {
    // One's own words, whose first Save was not answered, are no news.
    if (action.type !== "edit" || action.text !== now.text) {
      pushToast({
        variant: "info",
        title: i18n.t("shell:composerToasts.queueChanged.title"),
        description: i18n.t(
          `shell:composerToasts.queueChanged.${verb === "edit" ? "edit" : "other"}`,
        ),
      });
    }
    return now;
  };
  try {
    if (!app) throw new Error(i18n.t("shell:errors.notConnected.message"));
    if (app.queueRevisions && expected === undefined) {
      const seen = rowNow();
      await loadThreadQueue(idOn(key, own));
      const now = rowNow();
      // Without a version still, it could not be read.
      if (now && now.revision === undefined) {
        throw new Error(i18n.t("shell:errors.notConnected.message"));
      }
      if (now && (seen?.revision !== undefined || !seen || wordsOf(seen) !== wordsOf(now))) {
        return refuse(now);
      }
      expected = now?.revision;
    }
    const response = await app.request({
      type: "queue_message",
      thread_id: own,
      message_id: messageId,
      ...(expected === undefined ? {} : { expected_revision: expected }),
      action,
    });
    if (response.type === "queue_updated") {
      // The agent turned the steer away and the message is first in the queue
      // (ADR-183): a quiet note, not a failure.
      if (response.steer_declined)
        pushToast({ variant: "info", title: i18n.t("shell:composerToasts.steerFallback") });
      // A no-op (a move at the end of the queue) changed nothing and carries no
      // event; replacing newer rows with it would only lose state.
      if (response.seq === 0) return true;
      const slice = sliceFor(key);
      if (!slice) return true;
      const latest = slice.threadSeqs[own] ?? 0;
      const held = slice.queues[own]?.revision ?? 0;
      if (response.seq < latest || response.revision < held) return true;
      if (response.queued.length < response.total) {
        // More messages wait than one reply can carry: it is the first page,
        // not the queue. Fetch every page rather than replacing the cached
        // rows with a short list.
        void loadThreadQueue(idOn(key, own));
        return true;
      }
      applyQueue(key, own, response.queued, response.total, response.revision);
    }
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    if (expected !== undefined && proto.code === "conflict") {
      await loadThreadQueue(idOn(key, own));
      const now = rowNow();
      if (now && now.revision !== expected) return refuse(now);
    }
    const unclear = proto.code === "delivery_unclear";
    pushToast(
      unclear
        ? {
            variant: "info",
            title: i18n.t("shell:composerToasts.unclear.title"),
            description: i18n.t("shell:composerToasts.unclear.queue", { message: proto.message }),
          }
        : {
            variant: "error",
            title: i18n.t(`shell:composerToasts.queueFailed.${verb}`),
            description: proto.message,
          },
    );
    return false;
  }
}

/**
 * Replaces the cached queue rows for one thread.
 *
 * A reply older than the rows already held, or older than the summary daemon's
 * own revision, is dropped: the queue it describes has already moved on.
 */
function applyQueue(
  key: MachineKey | null,
  threadId: ThreadId,
  queued: QueuedMessage[],
  total: number,
  revision: number,
): void {
  patchMachine(key, (slice) => {
    const held = slice.queues[threadId];
    if (held && revision < held.revision) return null;
    if (revision < (slice.threads[threadId]?.queue_revision ?? 0)) return null;
    const log = slice.logs[threadId];
    const ids = new Set(queued.map((row) => row.message_id));
    // A send whose answer said nothing certain is found by the id it was sent with.
    const sent = new Set(
      queued.flatMap((row) => (row.client_message_id ? [clientItemId(row.client_message_id)] : [])),
    );
    const pending = log?.pending.filter(
      (row) => !(row.queuedId && ids.has(row.queuedId)) && !sent.has(row.id),
    );
    return {
      queues: { ...slice.queues, [threadId]: { queued, total, revision } },
      ...(log && pending && pending.length !== log.pending.length
        ? { logs: { ...slice.logs, [threadId]: { ...log, pending } } }
        : {}),
    };
  });
}

/**
 * A thread on `key` named so that it keeps naming it whichever computer is
 * in front later: scoped with its computer (ADR-115).
 */
function idOn(key: MachineKey | null, threadId: ThreadId): ThreadId {
  return key === null ? threadId : scopedThreadId(key, threadId);
}

/**
 * Fetches a thread's queue, following pages until `total` is covered.
 *
 * A queue larger than one frame comes back in bounded pages. Pages are only
 * joined while every one names the same revision: a message that started or was
 * edited between two pages would otherwise be stitched into a queue that never
 * existed, so the read restarts from the first page.
 */
export async function loadThreadQueue(threadId: ThreadId): Promise<void> {
  const { key, threadId: own, client: app } = threadTarget(threadId);
  if (!app) return;
  threadId = own;
  // The queue's revisions start over with a new run of the daemon, so pages of two
  // runs are never joined; a reconnect reads the queue by itself.
  const boot = sliceFor(key)?.daemonBootId;
  let offset = 0;
  let rows: QueuedMessage[] = [];
  let revision: number | null = null;
  let restarts = 0;
  for (;;) {
    let page: { queued: QueuedMessage[]; total: number; next_offset: number; revision: number };
    try {
      const response = await app.request({
        type: "get_thread_queue",
        thread_id: threadId,
        offset,
      });
      if (response.type !== "thread_queue" || refusesNow(app)) return;
      if (sliceFor(key)?.daemonBootId !== boot) return;
      page = response;
    } catch {
      // The next summary with a newer revision retries this; a toast for a
      // queue nobody is looking at would be noise.
      return;
    }
    if (revision !== null && page.revision !== revision) {
      // The queue changed between two pages. Start over with the revision it
      // has now; a few restarts in a row means the queue is churning, and the
      // latest summary will ask again.
      if (restarts >= 2) return;
      restarts += 1;
      offset = 0;
      rows = [];
      revision = null;
      continue;
    }
    revision = page.revision;
    rows = rows.concat(page.queued);
    if (page.next_offset <= offset || page.next_offset >= page.total) {
      applyQueue(key, threadId, rows, page.total, page.revision);
      return;
    }
    offset = page.next_offset;
  }
}

/**
 * Keeps the cached rows in step with a summary.
 *
 * The summary only counts the queue. A count that does not match what this
 * client holds, or a revision it has not applied, means the rows are stale.
 * A count of zero keeps an empty entry at the summary's revision rather than
 * dropping the entry: a reply still in flight must be recognised as older than
 * the summary and dropped, instead of putting back a message that has started.
 *
 * Exposed for tests; the live path calls it for each `thread_upserted`.
 */
export function syncQueueWithSummary(
  summary: ThreadSummary,
  key: MachineKey | null = getState().focus,
): void {
  const id = summary.thread_id;
  const held = sliceFor(key)?.queues[id];
  if (held && summary.queue_revision < held.revision) return;
  if (held && held.revision === summary.queue_revision && held.total === summary.queued_count)
    return;
  if (summary.queued_count === 0) {
    applyQueue(key, id, [], 0, summary.queue_revision);
    return;
  }
  const promoted = summary.turn_controls?.promoted;
  if (promoted && held?.queued.some((row) => row.message_id === promoted)) {
    patchMachine(key, (slice) => ({
      queues: {
        ...slice.queues,
        [id]: {
          ...held,
          queued: held.queued.filter((row) => row.message_id !== promoted),
          total: held.total - 1,
        },
      },
    }));
  }
  void loadThreadQueue(idOn(key, id));
}

/**
 * Saves an edit. True once saved; the message as it is now when somebody else changed
 * it since `revision`, which the edit was begun from; false for any other refusal.
 */
export function editQueuedMessage(
  threadId: ThreadId,
  messageId: string,
  text: string,
  attachments: Attachment[],
  revision?: number,
): Promise<boolean | QueuedMessage> {
  return runQueueAction(
    threadId,
    messageId,
    { type: "edit", text, attachments: attachments.map((attachment) => attachment.id) },
    "edit",
    revision,
  );
}

export async function removeQueuedMessage(
  threadId: ThreadId,
  messageId: string,
  revision?: number,
): Promise<boolean> {
  const action = { type: "remove" } as const;
  return (await runQueueAction(threadId, messageId, action, "remove", revision)) === true;
}

export async function moveQueuedMessage(
  threadId: ThreadId,
  messageId: string,
  direction: "up" | "down",
  revision?: number,
): Promise<boolean> {
  const action = { type: "move", direction } as const;
  return (await runQueueAction(threadId, messageId, action, "move", revision)) === true;
}

/** Sends a queued message now: steer it in, or move it to the front. */
export async function sendQueuedNow(
  threadId: ThreadId,
  messageId: string,
  revision?: number,
): Promise<boolean> {
  const action = { type: "send_now", turn_id: observedTurn(threadId) } as const;
  return (await runQueueAction(threadId, messageId, action, "send", revision)) === true;
}

/** Steers one queued message, refusing rather than queuing it again. */
export async function steerQueuedMessage(
  threadId: ThreadId,
  messageId: string,
  revision?: number,
): Promise<boolean> {
  const action = { type: "steer", turn_id: observedTurn(threadId) } as const;
  return (await runQueueAction(threadId, messageId, action, "steer", revision)) === true;
}

/**
 * The turn this client last saw running for a thread.
 *
 * A queue action names it so the daemon steers only into the turn the person
 * meant; a turn that ended in the meantime is refused or moved instead of
 * catching whatever runs next.
 */
function observedTurn(threadId: ThreadId): TurnId | null {
  return summaryOf(threadId)?.active_turn_id ?? null;
}

/**
 * Steers the oldest queued message into the running turn.
 *
 * The shortcut leaves the composer's draft alone. It needs both a running turn
 * and a harness that really takes mid-turn input: without either, "steer" would
 * refuse or mean something else, so the key does nothing instead of guessing.
 */
export function steerOldestQueued(threadId: ThreadId): boolean {
  const { key, threadId: own } = threadTarget(threadId);
  const slice = sliceFor(key);
  const summary = slice?.threads[own];
  if (
    !summary?.steer ||
    !isTurnRunning(summary) ||
    summary.turn_controls?.steer_ready === false ||
    slice?.pendingActions[own] === "interrupt"
  )
    return false;
  const oldest = slice?.queues[own]?.queued[0];
  if (!oldest?.steerable) return false;
  void steerQueuedMessage(threadId, oldest.message_id, oldest.revision);
  return true;
}

export type CreateThreadInput = {
  host: HostId;
  harness: HarnessKind;
  /** Configured ACP agent instance, when `harness` is `acp`. */
  agentId?: string | null;
  workspacePath: string;
  model: string;
  prompt: string;
  attachments?: Attachment[];
  runtimeMode?: RuntimeMode;
  /** Reasoning effort in the harness's vocabulary, when it has one. */
  reasoningEffort?: string | null;
  /** Ask for a harness's fast tier (Codex). */
  fast?: boolean;
  worktree?: WorktreeRequest | null;
  /** Base a new worktree's branch on the remote's fetched default branch. */
  startFromOrigin?: boolean;
  /** The pull request to start on, in its own worktree at its head (ADR-266). */
  pull?: PullRequestStart;
  /** A chat: no project; the daemon makes its folder and ignores `workspacePath`. */
  chat?: boolean;
  /** The thread group the thread starts in (ADR-145, **New thread in group**). */
  group?: ThreadGroup;
  /**
   * The computer the start is for (ADR-134): a draft's own, captured with
   * its text. `create_thread` is sent on that computer's client, never on
   * whichever is in front; absent (a start saved before it was recorded),
   * the one in front.
   */
  machine?: MachineKey;
  /**
   * The agent runs in a folder of its own (an ACP agent's fixed directory),
   * so `workspacePath` is not the draft's project folder.
   */
  fixedWorkspace?: boolean;
  /**
   * It was sent before, to this run of the daemon (`ReinClient.history`): a start
   * saved with its draft. Only one that goes on from there is sent it again. Empty
   * where nobody noted the run: it is only looked for.
   */
  sentTo?: string;
  /**
   * Leave the new-thread draft on screen until the start succeeds, and let
   * the caller handle a refusal it can recover from in place.
   */
  fromDraft?: boolean;
  /**
   * Started with "start in background" from the draft (ADR-119): the view
   * stays where it is and the draft stays open for the next task. A refusal
   * is a toast, never a jump.
   */
  background?: boolean;
  /**
   * Client start id (ADR-062). A draft passes the one it saved, so a start
   * sent again after a reload or a reopen is the same start. Generated here
   * when absent and the daemon supports it.
   */
  startId?: string;
};

/** What a start did: ok, or the daemon's refusal. */
export type StartThreadResult = { ok: true } | { ok: false; error: ProtoError };

/**
 * Replaces the optimistic row with the ids the daemon returned.
 *
 * The response may arrive after `thread_upserted` already reconciled the row,
 * so every step tolerates a missing temp entry.
 */
function reconcileCreatedThread(
  key: MachineKey | null,
  tempId: ThreadId,
  threadId: ThreadId,
  created: ThreadSummary,
): void {
  // The start's computer left the front meanwhile (ADR-115): its row is
  // replaced on its own copy; the screen is the front's and stays as it is.
  if (key !== null && key !== getState().focus) {
    let adopted = false;
    patchMachine(key, (slice) => {
      const known = slice.threads[threadId] !== undefined;
      adopted = !known;
      const threads = omitKey(slice.threads, tempId);
      threads[threadId] = slice.threads[threadId] ?? created;
      const logs = omitKey(slice.logs, tempId);
      const tempLog = slice.logs[tempId];
      if (!known) {
        logs[threadId] = tempLog
          ? { ...tempLog, loaded: true, loading: false }
          : { ...createThreadLog(), loaded: true };
      }
      return {
        threads,
        logs,
        pendingCreates: slice.pendingCreates.filter((pending) => pending.tempId !== tempId),
      };
    });
    // As in front below: its computer followed none of it by this id yet.
    if (adopted) rereadInFront(key, threadId);
    moveStartedDraft(key, created.host, tempId, threadId);
    renameOpened(tempId, threadId, key);
    return;
  }
  const state = getState();
  const tempLog = state.logs[tempId];
  // A start sent again (after a reload, a reopen or a reconnect) can name a
  // thread this client already lists, with a history the empty optimistic
  // log knows nothing of.
  const known = state.threads[threadId] !== undefined;
  const threads = omitKey(state.threads, tempId);
  // The create reply carries no sequence, and it was written before the first
  // event. A summary already here — an upsert (a generated title can land
  // this fast) or the thread list — is the newer one and stays.
  threads[threadId] = state.threads[threadId] ?? created;
  const logs = omitKey(state.logs, tempId);
  // A thread already known keeps its log, or has none and loads its history
  // when shown; only a thread new to this client takes the optimistic one.
  if (!known) {
    logs[threadId] = tempLog
      ? { ...tempLog, loaded: true, loading: false }
      : { ...createThreadLog(), loaded: true };
  }
  const pendingCreates = state.pendingCreates.filter((pending) => pending.tempId !== tempId);

  moveStartedDraft(null, created.host, tempId, threadId);
  renameOpened(tempId, threadId);

  let ui = state.ui;
  if (ui.route.kind === "thread" && ui.route.threadId === tempId) {
    ui = {
      ...ui,
      route: { kind: "thread", threadId },
      selectedThreadId: threadId,
    };
    replaceRoute(ui.route);
  }

  setState({ ...state, threads, logs, pendingCreates, ui });
  // The reply beat the first summary: as when the summary adopts the log
  // (`adoptedStarts`), a connection that follows only its threads did not
  // name this one until now, so it is read once more, whole (ADR-114). The
  // `setState` above already sent the set with the real id.
  if (!known && client?.threadWatch) void loadThread(threadId, 0, { fresh: true });
  if (ui.route.kind === "thread" && ui.route.threadId === threadId) ensureThread(threadId);
}

export async function createThread(input: CreateThreadInput): Promise<boolean> {
  return (await startThread(input)).ok;
}

/**
 * How long one wait for a worktree start's reply lasts: a generous wait, sized
 * well above the git steps a typical start runs (`worktrees/create.rs` gives
 * each step two minutes), not a bound on the whole start, which also waits on
 * the harness and on anything else the daemon is doing. Correctness comes from
 * the start id: a start that outlives this wait is asked again with the same
 * id, and the daemon answers with the one start it ran, so the resend is safe.
 */
export const WORKTREE_START_TIMEOUT_MS = 900_000;

/**
 * Pause before a start whose answer was lost is sent again on a connection
 * that is already back, so a socket that keeps failing is not hammered.
 */
export const START_RESEND_PAUSE_MS = 500;
/**
 * How long a start whose id may be forgotten waits for the thread list, to look for its
 * thread, before it says so and goes on waiting.
 */
const START_LOOK_MS = 10_000;

/** Starts this client is running, by start id; a second caller joins. */
const activeStarts = new Map<string, Promise<StartThreadResult>>();

/** A new client start id. */
export function newStartId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  const hex = (count: number) =>
    Array.from({ length: count }, () => Math.floor(Math.random() * 16).toString(16)).join("");
  return `${hex(8)}-${hex(4)}-4${hex(3)}-a${hex(3)}-${hex(12)}`;
}

/** Whether this client is still running the start with this id. */
export function startRunning(startId: string): boolean {
  return activeStarts.has(startId);
}

/**
 * Waits after a start lost its answer: resolves `true` once the daemon's
 * `thread_upserted` has replaced the row, or `false` when the start can be
 * asked again (the connection is up, and to the start's own computer; after a
 * disconnect, after a short pause).
 */
function untilStartCanResend(
  key: MachineKey | null,
  tempId: ThreadId,
  immediate: boolean,
  isItsComputer: () => boolean = () => true,
): Promise<boolean> {
  const settled = () =>
    !(sliceFor(key)?.pendingCreates ?? []).some((pending) => pending.tempId === tempId);
  const online = () => sliceFor(key)?.connection.status === "online" && isItsComputer();
  if (settled()) return Promise.resolve(true);
  if (immediate && online()) return Promise.resolve(false);
  return new Promise((resolve) => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let unsubscribe: () => void = () => undefined;
    const finish = (reconciled: boolean) => {
      unsubscribe();
      if (timer !== undefined) clearTimeout(timer);
      resolve(reconciled);
    };
    const check = () => {
      if (settled()) {
        finish(true);
        return;
      }
      if (online() && timer === undefined) {
        timer = setTimeout(() => finish(settled()), START_RESEND_PAUSE_MS);
      } else if (!online() && timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
      }
    };
    unsubscribe = store.subscribe(check);
    check();
  });
}

/**
 * Resolves once the daemon's `thread_upserted` has replaced the optimistic
 * row `tempId` (see [`applyEvent`]), which is how a start whose reply never
 * reached this client still ends on a daemon without start ids.
 */
function untilCreateReconciled(key: MachineKey | null, tempId: ThreadId): Promise<void> {
  const settled = () =>
    !(sliceFor(key)?.pendingCreates ?? []).some((pending) => pending.tempId === tempId);
  if (settled()) return Promise.resolve();
  return new Promise((resolve) => {
    const unsubscribe = store.subscribe(() => {
      if (!settled()) return;
      unsubscribe();
      resolve();
    });
  });
}

/**
 * Starts a thread and opens it, like [`createThread`], returning the daemon's
 * refusal when there is one.
 *
 * From the new-thread draft (`fromDraft`), the draft stays on screen while
 * the start runs (a worktree that fetches its remote first can take a few
 * seconds) and closes only once the thread exists. A start-from-origin that
 * cannot reach its remote is left to the draft, which offers to start from
 * the local branch instead; every other refusal is a toast.
 *
 * A reply that does not come in time, or a connection that drops while the
 * start runs, is not a failure: the daemon may still be fetching, and
 * dropping the row would invite a second start (and a second worktree). The
 * optimistic row stays and a toast says the start is still running. With a
 * start id (ADR-062) the same `create_thread` is then sent again, on this
 * connection or the next one, and the daemon answers with the one start it
 * ran: the thread, or the real refusal. A daemon without start ids is left to
 * announce the thread instead.
 *
 * A second call with a start id that is already running joins it.
 */
export function startThread(input: CreateThreadInput): Promise<StartThreadResult> {
  // Over the daemon's frame limit the start would only be refused.
  if (messageTooLong(input.prompt)) {
    const words = tooLongError(input.prompt);
    pushToast({ variant: "error", title: words.message, description: words.hint });
    return Promise.resolve({
      ok: false,
      error: { code: "invalid_request", message: words.message, hint: words.hint },
    });
  }
  const startId = input.startId ?? (startIdsOn(input.machine ?? null) ? newStartId() : undefined);
  if (startId === undefined) return runStart(input, undefined);
  const running = activeStarts.get(startId);
  if (running) return running;
  const run = runStart(input, startId).finally(() => activeStarts.delete(startId));
  activeStarts.set(startId, run);
  return run;
}

/**
 * Where a start goes (ADR-134): its draft's computer and that computer's own
 * client, checked against the draft on screen before anything is sent. A
 * start from a draft is refused, not sent, when that draft is no longer
 * bound to the same computer, host and folder (it moved meanwhile), or when
 * its computer is no longer connected. `machine` is null only while no
 * computer is in front (a single connection), where the store's own fields
 * are the start's.
 */
export function startRoute(
  input: CreateThreadInput,
  draft: NewThreadTarget | null,
  state: AppState = getState(),
): { machine: MachineKey | null; client: ReinClient } | { error: ProtoError } {
  const moved = () => ({
    error: clientProto("conflict", "draftMoved") as ProtoError,
  });
  if (state.focus === null) {
    return { machine: null, client: getClient() };
  }
  const machine = input.machine ?? draft?.machine ?? state.focus;
  // The draft view reads the front's hosts, folders and harnesses, and the
  // start's row is put in the front's list: a start for a computer that is
  // not in front was typed for one that has since moved away.
  if (machine !== state.focus) return moved();
  if (input.fromDraft && draft !== null) {
    if ((draft.machine ?? state.focus) !== machine) return moved();
    if (
      !input.chat &&
      !input.fixedWorkspace &&
      draft.workspace !== undefined &&
      draft.workspace !== input.workspacePath
    ) {
      return moved();
    }
  }
  const slice = sliceFor(machine, state);
  const ref = machineRef(machine);
  if (!slice || ref === null) return { error: clientProto("internal", "notConnected") };
  const ownsHost =
    slice.localHostId === input.host ||
    input.host in slice.hosts ||
    slice.daemonHosts.some((entry) => entry.host_id === input.host);
  if (!ownsHost) return moved();
  return { machine, client: ref.client };
}

async function runStart(
  input: CreateThreadInput,
  startId: string | undefined,
): Promise<StartThreadResult> {
  const state = getState();
  const keep = { keepNewThread: input.fromDraft === true };
  // The draft this start came from; another one opened meanwhile stays open.
  const draftTarget = input.fromDraft ? state.ui.newThreadPreset : null;
  // A start belongs to its draft's computer, captured when it is made
  // (ADR-115, ADR-134): it is asked, asked again and settled there even if
  // another comes to the front meanwhile.
  const route = startRoute(input, draftTarget, state);
  if ("error" in route) {
    pushToast({
      variant: "error",
      title: route.error.message,
      ...(route.error.hint ? { description: route.error.hint } : {}),
    });
    return { ok: false, error: route.error };
  }
  const { machine: key, client: app } = route;
  // At a plain address another computer can answer later. It knows nothing of this
  // start, and would run it a second time (ADR-062). One made before the first hello
  // is for whoever answers that.
  let startedOn = app.computer;
  const isItsComputer = () => {
    startedOn ||= app.computer;
    return app.computer === startedOn;
  };
  // Where new chats and this project start next is decided by choices the
  // person makes, at the moment they make them (ADR-134), never by a reply:
  // pressing Start is one only for the start screen's own draft (or no
  // draft), whose computer nobody chose before. A placed draft already
  // recorded its computer when it was placed.
  if (key !== null) {
    if (!draftTarget || draftTarget.auto === true) writeLastNewThreadMachine(key);
    const started: StartedThread = {
      machine: key,
      host: input.host,
      workspace: input.workspacePath,
      chat: input.chat === true,
      ...(draftTarget?.project ? { project: draftTarget.project } : {}),
    };
    for (const listener of [...threadStartedListeners]) listener(started);
  }
  const tempId = `${LOCAL_THREADS}${++localCounter}`;
  // Shown until the daemon names the thread; the prompt's own words win.
  const title = input.prompt.split("\n")[0]?.slice(0, 56) || i18n.t("sidebar:untitledThread");
  const now = new Date().toISOString();
  const optimistic: ThreadSummary = {
    thread_id: tempId,
    parent_thread_id: null,
    host: input.host,
    harness: input.harness,
    ...(input.agentId ? { agent_id: input.agentId } : {}),
    title,
    ...(input.chat ? { chat: true } : {}),
    workspace_path: input.workspacePath,
    model: input.model,
    runtime_mode: input.runtimeMode ?? "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    ...(input.reasoningEffort ? { reasoning_effort: input.reasoningEffort } : {}),
    fast: input.fast ?? false,
    tab: "working",
    section: "working",
    working: true,
    created_at: now,
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: now,
    agent_state: "thinking",
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
      generation_ms: 0,
      tps: 0,
    },
    needs_attention: false,
    pending_guest_requests: 0,
    unread: false,
    resume_at: null,
    rewind: "handoff",
    file_rewind: false,
    limit: null,
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    queued_count: 0,
    queue_revision: 0,
    steer: false,
  };

  setState({
    ...state,
    threads: { ...state.threads, [tempId]: optimistic },
    logs: { ...state.logs, [tempId]: { ...createThreadLog(), loaded: true } },
    pendingCreates: [
      ...state.pendingCreates,
      { tempId, prompt: input.prompt, at: Date.now(), ...(startId ? { startId } : {}) },
    ],
  });
  if (!input.background) navigate({ kind: "thread", threadId: tempId }, keep);

  const hostName = () => getState().hosts[input.host]?.name ?? input.host;
  let warned = false;
  const stillStarting = (timedOut: boolean) => {
    if (warned) return;
    warned = true;
    pushToast({
      variant: "info",
      title: i18n.t("shell:start.stillStarting", { host: hostName() }),
      description: i18n.t(
        timedOut ? "shell:start.stillStartingHint" : "shell:start.stillStartingOfflineHint",
      ),
    });
  };
  let saidOther = false;
  const waitsForItsComputer = () => {
    if (saidOther) return;
    saidOther = true;
    pushToast({
      variant: "info",
      title: i18n.t("shell:start.stillStarting", { host: hostName() }),
      description: i18n.t("shell:start.otherComputerHint"),
    });
  };
  const done = (): StartThreadResult => {
    if (
      input.fromDraft &&
      !input.background &&
      sameNewThreadTarget(getState().ui.newThreadPreset, draftTarget)
    ) {
      setUi({ newThreadOpen: false });
    }
    return { ok: true };
  };

  // The run of the daemon the first copy may have gone to. One that does not go on from it
  // may have forgotten the id with the rest, and would start it a second time (ADR-321).
  let sentTo = input.sentTo ?? null;
  let going = app.history;
  const isForgotten = () => sentTo !== null && !app.goesOnFrom(sentTo);
  /**
   * The thread may be there all the same: a gap that was only too long looks alike. The
   * computer's list says so, however long that takes to come.
   */
  const lookForIt = async (why: ProtoError): Promise<StartThreadResult> => {
    for (let isFirst = true; !listIsLive(key); isFirst = false) {
      if (!isFirst) stillStarting(false);
      await untilOnline(key, START_LOOK_MS);
      await untilListIsLive(key, START_LOOK_MS);
      // The computer is not kept here any more: no list will come.
      if (!sliceFor(key)) break;
    }
    const { threads = {}, pendingCreates = [] } = sliceFor(key) ?? {};
    if (!pendingCreates.some((pending) => pending.tempId === tempId)) return done();
    const made = Object.values(threads).find((thread) => thread.start_id === startId);
    if (!made) return failStart(key, input, tempId, why, keep, true);
    reconcileCreatedThread(key, tempId, made.thread_id, made);
    return done();
  };
  let lastError: ProtoError = clientProto("internal", "closed");
  // Whether its computer knew the id. What the one in front knows says nothing of it, nor
  // does what answers there later.
  let isKeyed = false;

  for (;;) {
    if (!isItsComputer()) {
      waitsForItsComputer();
      if (await untilStartCanResend(key, tempId, false, isItsComputer)) return done();
      continue;
    }
    // Nobody has answered yet, so nobody can say which run it is: the first hello does.
    if (sentTo !== null && app.history === "") {
      if (await untilStartCanResend(key, tempId, true)) return done();
    }
    if (isForgotten()) return lookForIt(lastError);
    try {
      const create: ClientRequest = {
        type: "create_thread",
        host: input.host,
        harness: input.harness,
        agent_id: input.agentId ?? null,
        workspace_path: input.workspacePath,
        model: input.model,
        prompt: input.prompt,
        attachments: (input.attachments ?? []).map((attachment) => attachment.id),
        runtime_mode: input.runtimeMode ?? "approval_required",
        reasoning_effort: input.reasoningEffort ?? null,
        fast: input.fast ?? false,
        worktree: input.worktree ?? null,
        ...(input.startFromOrigin ? { start_from_origin: true } : {}),
        ...(input.chat ? { chat: true } : {}),
        ...(startId ? { start_id: startId } : {}),
        ...(input.group ? { group: input.group } : {}),
      };
      const response = await app.request(
        input.pull
          ? {
              type: "start_on_pull_request",
              account_id: input.pull.accountId ?? null,
              repo: input.pull.repo,
              number: input.pull.number,
              head_sha: input.pull.headSha,
              thread: create,
            }
          : create,
        {
          ...(input.worktree || input.pull ? { timeoutMs: WORKTREE_START_TIMEOUT_MS } : {}),
          isForDaemon: () => {
            going = app.history;
            return !isForgotten();
          },
        },
      );
      if (response.type === "thread_created") {
        reconcileCreatedThread(key, tempId, response.thread_id, response.summary);
      }
      return done();
    } catch (error) {
      const proto = toProtoError(error);
      const timedOut = clientSource(proto)?.kind === "requestTimeout";
      isKeyed ||= startId !== undefined && (startIdsOn(key) || !isItsComputer());
      if (isKeyed && outcomeUnknown(error)) {
        if (!neverDispatched(error)) sentTo ??= going;
        lastError = proto;
        if (isForgotten()) continue;
        // The daemon may have the start, or may finish it later: ask again
        // with the same id rather than guess. It joins or answers it.
        stillStarting(timedOut);
        if (await untilStartCanResend(key, tempId, timedOut)) return done();
        continue;
      }
      if (timedOut) {
        stillStarting(true);
        await untilCreateReconciled(key, tempId);
        return done();
      }
      // A daemon without start ids: it can have the start all the same.
      const isUnknown = outcomeUnknown(error) && !neverDispatched(error);
      return failStart(key, input, tempId, proto, keep, isUnknown);
    }
  }
}

/** Removes a start that failed and says so, keeping the draft's text. */
function failStart(
  key: MachineKey | null,
  input: CreateThreadInput,
  tempId: ThreadId,
  proto: ProtoError,
  keep: { keepNewThread: boolean },
  /** Nobody can say whether it runs: not the run of the daemon that got it. */
  isUnknown = false,
): StartThreadResult {
  // Removed from the start's own computer, wherever it is now (ADR-115).
  const onFront = key === null || key === getState().focus;
  patchMachine(key, (slice) => ({
    threads: omitKey(slice.threads, tempId),
    logs: omitKey(slice.logs, tempId),
    pendingCreates: slice.pendingCreates.filter((pending) => pending.tempId !== tempId),
  }));
  // The optimistic thread never existed, so nothing will ever ask for its
  // draft again. Drop the memory-only text typed into it rather than leaving
  // it under a temporary id that another session could reuse.
  drafts.clearThreadDraft(input.host, tempId);
  // Only from the thread that never was: another screen may be open by now.
  const { route } = getState().ui;
  if (onFront && route.kind === "thread" && route.threadId === tempId) {
    navigate({ kind: "inbox" }, { ...keep, replace: true });
  }
  if (!(input.fromDraft && !input.background && proto.code === "origin_unavailable")) {
    pushToast({
      variant: "error",
      title: i18n.t(isUnknown ? "shell:start.unknown" : "shell:start.failed", {
        host: sliceFor(key)?.hosts[input.host]?.name ?? input.host,
      }),
      description: isUnknown
        ? i18n.t("shell:start.unknownHint")
        : joinSentences([proto.message, i18n.t("shell:start.nothingRunning")]),
    });
  }
  return { ok: false, error: proto };
}

/**
 * Forks one thread at a finished turn and opens the new thread.
 *
 * The daemon copies the source transcript; the client only records the row it
 * returns (an event for the same thread may already have arrived) and loads the
 * fork's history through the ordinary thread route. A refusal — a turn still
 * running or queued — names its recovery in the toast.
 */
export async function forkThread(threadId: ThreadId, turnId: string): Promise<boolean> {
  // A fork is made on the thread's own computer and opens there (ADR-115).
  const { key, threadId: own, client: app } = threadTarget(threadId);
  // One press makes one fork: a second press (or the menu and the palette at
  // once) while the first is still copying the transcript asks nothing more.
  const flight = `${key ?? ""}\u0000${own}\u0000${turnId}`;
  if (forksInFlight.has(flight)) return false;
  forksInFlight.add(flight);
  // Over the relay a fork can take seconds; a person who opened something
  // else meanwhile stays there.
  const mark = screenMark();
  try {
    if (!app) throw new Error(i18n.t("shell:errors.notConnected.message"));
    const response = await app.request({
      type: "fork_thread",
      thread_id: own,
      turn_id: turnId,
    });
    if (response.type !== "thread_forked") return false;
    upsertThreadOn(key, response.summary);
    openWhereStarted(mark, idOn(key, response.thread_id), {
      title: i18n.t("shell:fork.ready"),
      openLabel: i18n.t("shell:fork.open"),
    });
    return true;
  } catch (error) {
    const proto = toProtoError(error);
    pushToast({
      variant: "error",
      title: i18n.t("shell:fork.failed"),
      description: joinSentences([proto.message, proto.hint]),
    });
    return false;
  } finally {
    forksInFlight.delete(flight);
  }
}

/** The forks still being made, by computer, thread and turn. */
const forksInFlight = new Set<string>();

/**
 * Where the person is: the computer in front, the route, and the new-thread
 * draft they have open over it (the start screen's own follows the route),
 * and how much they have typed: a message box keeps the focus when the thread
 * changes under it. A result that arrives late compares it with the mark taken
 * when the action started.
 */
export function screenMark(state: AppState = getState()): string {
  const { route, newThreadOpen, newThreadPreset } = state.ui;
  const draft = newThreadOpen && newThreadPreset?.auto !== true ? (newThreadPreset ?? true) : null;
  return JSON.stringify([state.focus ?? null, route, draft, typedCount()]);
}

/** {@link screenMark}, and that the person has pressed or scrolled nothing since. */
export function untouchedMark(): string {
  return `${screenMark()} ${pressCount()}`;
}

/**
 * Opens what a slow action made, if the person is still where they started
 * it and wrote nothing since. Otherwise it waits in the list, and a toast
 * offers to open it: a late result never pulls the person out of what they
 * opened, or are writing, meanwhile.
 */
export function openWhereStarted(
  mark: string,
  threadId: ThreadId,
  words: { title: string; openLabel: string },
  open?: () => void,
): void {
  // Another computer may be in front once the toast is pressed.
  const made = fixedThreadId(threadId);
  open ??= () => openThread(made);
  if (screenMark() === mark) {
    open();
    return;
  }
  pushToast({
    variant: "success",
    title: words.title,
    action: { label: words.openLabel, onClick: open },
  });
}

export async function refreshHosts(): Promise<void> {
  try {
    const asked = getClient();
    const response = await asked.request({ type: "list_hosts" });
    // Another computer came to the front meanwhile: these are the last one's.
    if (response.type !== "hosts" || asked !== client) return;
    const state = getState();
    setState({ ...state, ...hostsFrom(state, response.hosts, state.daemonMachineId) });
  } catch {
    // Presence is refreshed again on reconnect.
  }
}

/** A new daemon host list, with Connect's switches for that daemon applied. */
function hostsFrom(
  state: Pick<AppState, "hostSwitches">,
  daemonHosts: HostSummary[],
  machineId: string | null,
): Pick<AppState, "hosts" | "daemonHosts"> {
  return {
    daemonHosts,
    hosts: withConnectSwitches(
      daemonHosts,
      machineId === null ? undefined : state.hostSwitches[machineId],
    ),
  };
}

onHostSwitchNews((news) => {
  if (news.kind === "switches") {
    setConnectHostSwitches(news.switches);
  } else if (client && started) {
    void refreshHosts();
  }
});

/**
 * Takes Connect's host switches for every machine on the account (ADR-057).
 *
 * The remote store calls this whenever its machine list changes, from this
 * device's own toggle or a re-read after one made elsewhere. The hosts on
 * offer follow at once, before the daemon has caught up with the change.
 */
export function setConnectHostSwitches(hostSwitches: Record<string, HostSwitches>): void {
  const state = getState();
  if (JSON.stringify(state.hostSwitches) === JSON.stringify(hostSwitches)) return;
  setState({
    ...state,
    hostSwitches,
    ...hostsFrom({ hostSwitches }, state.daemonHosts, state.daemonMachineId),
  });
}
