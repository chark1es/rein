import { createCommandController } from "@ui-sdk/react/command";
import {
  AlarmClockIcon,
  AlarmClockOffIcon,
  ArchiveIcon,
  ArchiveRestoreIcon,
  ArrowLeftRightIcon,
  BookMarkedIcon,
  ChartNoAxesColumnIcon,
  CircleCheckIcon,
  CircleDotIcon,
  Code2Icon,
  FileDiffIcon,
  FolderInputIcon,
  FolderPlusIcon,
  GitForkIcon,
  GitPullRequestIcon,
  HistoryIcon,
  KeyboardIcon,
  Layers2Icon,
  LibraryIcon,
  LinkIcon,
  MessageCircleQuestionIcon,
  MessageSquareTextIcon,
  PanelLeftIcon,
  PanelRightIcon,
  PinIcon,
  PinOffIcon,
  PlusIcon,
  RefreshCwIcon,
  RotateCcwIcon,
  ServerIcon,
  SettingsIcon,
  Share2Icon,
  ShieldCheckIcon,
  SmartphoneIcon,
  SquareIcon,
  SunMoonIcon,
  TerminalIcon,
  TimerIcon,
  UngroupIcon,
  WorkflowIcon,
  XIcon,
} from "lucide-react";
import {
  type KeyboardEvent,
  type ReactNode,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { useTranslation } from "react-i18next";
import { AgentGlyph } from "@/components/agent/AgentGlyph";
import { snoozeLabelText, snoozeWhen } from "@/components/inbox/snoozeText";
import {
  Command,
  CommandDialog,
  CommandEmpty,
  CommandFooter,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command";
import { ESC, Kbd, KbdGroup } from "@/components/ui/kbd";
import { openGuestShare } from "@/features/guest/guestStore";
import { openMemory } from "@/features/memory/routes";
import { useMemoryOn } from "@/features/memory/store";
import { openSideChatAsk } from "@/features/sideChats/sideChatStore";
import { openThreadFind } from "@/features/threadFind/store";
import { openCustomSnooze } from "@/features/threads/customSnooze";
import {
  canTurnIntoProject,
  openMoveThread,
  regenerateTitle,
  turnChatIntoProject,
  useThreadExtras,
} from "@/features/threads/extras";
import { archiveAndAdvance, toggleSettleAndAdvance } from "@/features/threads/flow";
import { openGroupAssign, openGroupRename } from "@/features/threads/groupDialogs";
import {
  groupById,
  setThreadsGroup,
  startThreadInGroup,
  ungroupThreadGroup,
  useGroupsFor,
} from "@/features/threads/groups";
import { useSnoozePresets } from "@/features/threads/lifecycleSettings";
import type { ThreadSummary } from "@/gen";
import { useMessageSearch } from "@/hooks/use-message-search";
import { isTurnRunning } from "@/lib/agent";
import { glyphForThread } from "@/lib/agentGlyph";
import { answerApproval } from "@/lib/answerApproval";
import { harnessLabel } from "@/lib/entities";
import { latestForkableTurn } from "@/lib/fork";
import { hostEnabled } from "@/lib/host-switch";
import { formatList, i18n } from "@/lib/i18n";
import type enCommands from "@/lib/i18n/locales/en/commands.json";
import { isWorking } from "@/lib/inbox";
import { commandName } from "@/lib/keybindingLabels";
import type { CommandId } from "@/lib/keybindings";
import { paletteScorer } from "@/lib/palette";
import { recentThreads } from "@/lib/recentThreads";
import { threadUrl } from "@/lib/router";
import { askRowReveal } from "@/lib/rowReveal";
import { pickSnoozePreset, resolveSnoozePresets } from "@/lib/snooze";
import {
  type AppState,
  answerableApprovalIn,
  closePalette,
  forkThread,
  getClient,
  interruptThread,
  navigate,
  openLinkPullRequest,
  openNewThread,
  openShortcuts,
  openThread,
  pendingApprovalKind,
  setPanelTab,
  setThreadAutoSettle,
  snoozeThread,
  threadArchiveFor,
  threadDaemonNow,
  threadLifecycleSupported,
  togglePanel,
  togglePin,
  toggleSidebar,
  toggleTerminal,
  toggleTheme,
  toggleView,
  unarchiveThread,
  useApp,
  wakeThread,
} from "@/lib/store/appStore";
import { mergedRows } from "@/lib/store/machines";
import type { StreamTurn } from "@/lib/store/projection";
import type { FindTarget } from "@/lib/threadFind";
import { moveClosed, settleRefused, threadMenuModel } from "@/lib/threadMenu";
import {
  findTextForHit,
  readSearchHistory,
  rememberSearch,
  searchThreads,
  subscribeSearchHistory,
  targetOfHit,
} from "@/lib/threadSearchHits";

const NO_TURNS: StreamTurn[] = [];

/**
 * Reads the store like `useApp`, but only while the palette is open. Closed,
 * it keeps the last value, so a streamed token or a list change redraws
 * nothing the person cannot see, and the closing animation still shows what
 * was there.
 */
function useWhileOpen<T>(selector: (state: AppState) => T): T {
  const last = useRef<{ value: T } | null>(null);
  return useApp((state) => {
    if (!state.ui.paletteOpen && last.current !== null) return last.current.value;
    const value = selector(state);
    last.current = { value };
    return value;
  });
}

/** Threads a search lists by their own fields. */
const THREAD_RESULTS = 12;
/** Further threads listed for a match in their messages or pull requests. */
const MESSAGE_RESULTS = 8;
/** Recent searches offered while the box is empty. */
const RECENT_SEARCHES = 3;

type PaletteItemKey = keyof (typeof enCommands)["palette"]["items"];

/** English text for a palette row, searched alongside the shown name. */
const english = i18n.getFixedT("en", "commands");
const englishSidebar = i18n.getFixedT("en", "sidebar");

function projectName(path: string): string {
  return path.split("/").filter(Boolean).pop() ?? path;
}

type RowName = { name: string; english: string };

/** A command's one name, shown in the active language and searched in English too. */
function named(id: CommandId): RowName {
  return { name: commandName(id), english: commandName(id, "en") };
}

type PaletteRow = {
  key: string;
  /** What the search matches, with `keywords`. */
  value: string;
  keywords?: string[];
  label: ReactNode;
  icon?: ReactNode;
  trailing?: ReactNode;
  command?: CommandId | undefined;
  disabled?: boolean | undefined;
  /**
   * Already matched and ordered by the thread search, which knows fields
   * and phrases the palette's own scoring does not: kept as is, ahead of the
   * group's other rows.
   */
  preRanked?: boolean;
  onSelect: () => void;
};

type PaletteGroup = { key: string; heading: string; rows: PaletteRow[] };

/**
 * One palette row. The search matches the shown name, the English name and
 * the English synonyms, so someone who learned the palette in English still
 * finds "settle" or "diff" after switching language.
 *
 * A row that opens a dialog ends in "…", the menu convention for "asks for
 * more first". The command's shared name stays without it, because Settings →
 * Shortcuts and the Keyboard shortcuts dialog list the same name.
 */
function paletteRow({
  key,
  row,
  synonyms,
  command,
  icon,
  trailing,
  disabled,
  opensDialog,
  onSelect,
}: {
  key: string;
  row: RowName;
  synonyms: string;
  command?: CommandId | undefined;
  icon?: ReactNode;
  trailing?: ReactNode;
  disabled?: boolean;
  opensDialog?: boolean;
  onSelect: () => void;
}): PaletteRow {
  return {
    key,
    value: row.name,
    keywords: [row.english, synonyms],
    label: opensDialog ? `${row.name}…` : row.name,
    icon,
    trailing,
    command,
    disabled,
    onSelect,
  };
}

/**
 * Orders a search the way cmdk 1.1.1 did: rows that score 0 hide, and each
 * group's enabled rows sort by score, with disabled matches left at the
 * group's top. Groups keep their order: cmdk's group sort looked groups up by
 * id in a `data-value` that holds the heading, so it never moved one.
 */
export function rankGroups(groups: PaletteGroup[], query: string): PaletteGroup[] {
  if (!query.trim()) return groups;
  const scoreOf = paletteScorer(query);
  return groups
    .map((group) => {
      const kept = group.rows.filter((row) => row.preRanked);
      const shown = group.rows
        .filter((row) => !row.preRanked)
        .map((row) => ({ row, score: scoreOf(row.value, row.keywords) }))
        .filter((entry) => entry.score > 0);
      const rows = [
        ...kept,
        ...[
          ...shown.filter((entry) => entry.row.disabled),
          ...shown.filter((entry) => !entry.row.disabled).sort((a, b) => b.score - a.score),
        ].map((entry) => entry.row),
      ];
      return { ...group, rows };
    })
    .filter((group) => group.rows.length > 0);
}

/** Opens a thread and shows its row in the list, which the person was not looking at. */
function openFromPalette(threadId: string): void {
  askRowReveal(threadId);
  openThread(threadId);
}

export function CommandPalette({
  seen = null,
}: {
  /** The approval on screen when this was asked for (`approvalOnScreen`), before anything covered it. */
  seen?: { id: string; read: boolean } | null;
}) {
  const open = useApp((state) => state.ui.paletteOpen);
  const route = useWhileOpen((state) => state.ui.route);
  const localThreads = useWhileOpen((state) => state.threads);
  const localHosts = useWhileOpen((state) => state.hosts);
  const elsewhere = useWhileOpen((state) => state.elsewhere);
  const pendingPatches = useWhileOpen((state) => state.pendingPatches);
  const { threads, hosts } = useMemo(
    () => mergedRows({ threads: localThreads, hosts: localHosts, elsewhere, pendingPatches }),
    [localThreads, localHosts, elsewhere, pendingPatches],
  );
  const focus = useWhileOpen((state) => state.focus);
  const memoryOn = useMemoryOn();
  const connection = useWhileOpen((state) => state.connection.status);
  const sidebarOpen = useWhileOpen((state) => state.ui.layout.sidebarOpen);
  const panelOpen = useWhileOpen((state) => state.ui.layout.panelOpen);
  const terminalOpen = useWhileOpen((state) => state.ui.layout.terminalOpen);
  const answerableId = useWhileOpen((state) =>
    state.ui.route.kind === "thread"
      ? answerableApprovalIn(state.logs[state.ui.route.threadId])
      : null,
  );
  // The one that was on screen when the palette was asked for. Once it is
  // settled both commands go: the next one was seen by nobody (ADR-322).
  const approvalId = seen !== null && answerableId === seen.id ? answerableId : null;
  // A question is answered in its own fields (ADR-156).
  const isQuestion = useWhileOpen(
    (state) =>
      approvalId !== null &&
      state.ui.route.kind === "thread" &&
      pendingApprovalKind(state.logs[state.ui.route.threadId], approvalId) === "question",
  );
  const { t } = useTranslation("commands");
  const { t: sidebarT } = useTranslation("sidebar");
  const [query, setQuery] = useState("");
  const [controller] = useState(createCommandController);

  const currentId = route.kind === "thread" ? route.threadId : null;
  const selectedId = useWhileOpen((state) => state.ui.selectedThreadId);
  const excludeId = route.kind === "ide" ? selectedId : currentId;
  const current = currentId ? threads[currentId] : undefined;
  const currentTurns = useWhileOpen((state) =>
    currentId ? (state.logs[currentId]?.turns ?? NO_TURNS) : NO_TURNS,
  );
  const forkTurn = latestForkableTurn(currentTurns);
  const threadExtras = useThreadExtras();
  // Thread groups (ADR-145), while the thread's computer lists them.
  const groupsHere =
    useGroupsFor(currentId) &&
    current !== undefined &&
    !moveClosed(current) &&
    current.side_chat_of == null &&
    current.parent_thread_id == null;
  const currentGroup = groupsHere ? (current?.group ?? null) : null;
  const lifecycle = useWhileOpen((state) => threadLifecycleSupported(state));
  const archives = useWhileOpen((state) =>
    state.ui.route.kind === "thread" ? threadArchiveFor(state.ui.route.threadId, state) : false,
  );
  const now = Date.now();
  const currentMenu = current
    ? threadMenuModel(current, {
        now,
        lifecycle,
        daemonNow: threadDaemonNow(current.thread_id, now),
      })
    : null;
  const configuredSnooze = useSnoozePresets();
  const snoozePresets = resolveSnoozePresets(new Date(now), configuredSnooze);

  // Reset the filter each time the palette opens so it always starts at the
  // prototype's short list rather than a stale search.
  useEffect(() => {
    if (open) setQuery("");
  }, [open]);

  const searching = query.trim().length > 0;

  // Jump back across computers by visit, even when background agents are busy.
  const visits = useMemo(
    () => (open ? recentThreads(threads, excludeId, focus) : undefined),
    [threads, excludeId, focus, open],
  );
  const recent = visits?.last;
  const found = useMemo(() => {
    if (!visits) return [];
    if (!searching) return visits.rows;
    const all = Object.values(threads).filter((thread) => thread.side_chat_of == null);
    // A search lists the open thread too: leaving it out reads as "no match".
    return searchThreads(all, query, (thread) => hosts[thread.host]?.name).slice(0, THREAD_RESULTS);
  }, [threads, hosts, searching, query, visits]);
  const messages = useMessageSearch(query, open && searching);
  const messageHits = useMemo(() => {
    const listed = new Set(found.map((thread) => thread.thread_id));
    return messages.hits
      .filter(
        (hit) =>
          !listed.has(hit.thread_id) &&
          threads[hit.thread_id] &&
          threads[hit.thread_id]?.side_chat_of == null,
      )
      .slice(0, MESSAGE_RESULTS);
  }, [messages.hits, found, threads]);
  const history = useSyncExternalStore(
    subscribeSearchHistory,
    readSearchHistory,
    readSearchHistory,
  );

  /** Opens a thread a search found, remembering the search. */
  const openFound = (threadId: string, findText?: string, target?: FindTarget) =>
    close(() => {
      rememberSearch(query);
      openFromPalette(threadId);
      if (findText !== undefined) openThreadFind(threadId, findText, target);
    });

  const threadRow = (thread: ThreadSummary): PaletteRow => ({
    key: `thread:${thread.thread_id}`,
    value: `${thread.title} ${thread.host} ${harnessLabel(thread.harness)}`,
    preRanked: searching,
    label: <bdi>{thread.title}</bdi>,
    command: !searching && recent === thread ? "thread.recent" : undefined,
    icon: (
      <AgentGlyph glyph={glyphForThread(thread, hosts[thread.host]?.online ?? false)} size={14} />
    ),
    trailing: `${hosts[thread.host]?.name ?? thread.host} · ${harnessLabel(thread.harness)}`,
    onSelect: () =>
      searching ? openFound(thread.thread_id) : close(() => openFromPalette(thread.thread_id)),
  });

  const close = (action: () => void) => {
    closePalette();
    action();
  };

  const currentGlyph = current
    ? glyphForThread(current, hosts[current.host]?.online ?? false)
    : null;

  const item = (key: PaletteItemKey): RowName => ({
    name: t(`palette.items.${key}`),
    english: english(`palette.items.${key}`),
  });

  const hostNames = [
    ...new Set(
      Object.values(hosts)
        .filter(hostEnabled)
        .map((host) => host.name),
    ),
  ].slice(0, 3);

  const go = (path: string, surface: "settings" | "library" | "usage" | "issues" | "pulls") =>
    close(() => navigate({ kind: "placeholder", surface, path }));

  // The resting palette mirrors the prototype: three groups, ten rows, which
  // fit the resting list exactly. The long tail appears once the person starts
  // typing.
  const groups: PaletteGroup[] = [];
  if (!searching && history.length > 0) {
    groups.push({
      key: "recentSearches",
      heading: t("palette.groups.recentSearches"),
      rows: history.slice(0, RECENT_SEARCHES).map((entry) => ({
        key: `recentSearch:${entry}`,
        value: entry,
        label: entry,
        icon: <HistoryIcon aria-hidden />,
        onSelect: () => setQuery(entry),
      })),
    });
  }
  if (current) {
    groups.push({
      key: "thread",
      heading: t("palette.groups.thisThread"),
      rows: [
        ...(approvalId
          ? [
              // Nor is one approved from here whose last lines nobody scrolled to.
              ...(isQuestion || !seen?.read
                ? []
                : [
                    paletteRow({
                      key: "approve",
                      row: named("approval.approve"),
                      synonyms: "approve pending action go",
                      icon: <ShieldCheckIcon aria-hidden />,
                      command: "approval.approve",
                      onSelect: () =>
                        close(() => void answerApproval(current.thread_id, approvalId, "approve")),
                    }),
                  ]),
              paletteRow({
                key: "deny",
                row: named("approval.deny"),
                synonyms: "deny pending action refuse",
                icon: <XIcon aria-hidden />,
                command: "approval.deny",
                onSelect: () =>
                  close(() => void answerApproval(current.thread_id, approvalId, "deny")),
              }),
            ]
          : []),
        paletteRow({
          key: "changes",
          row: named("panel.changes"),
          synonyms: "open changes diff files",
          icon: <FileDiffIcon aria-hidden />,
          command: "panel.changes",
          onSelect: () => close(() => setPanelTab("changes")),
        }),
        paletteRow({
          key: "subagents",
          row: named("panel.subagents"),
          synonyms: "open subagents agents tree",
          icon: <WorkflowIcon aria-hidden />,
          command: "panel.subagents",
          onSelect: () => close(() => setPanelTab("subagents")),
        }),
        paletteRow({
          key: "switchHarness",
          row: item("switchHarness"),
          synonyms: "switch harness provider model",
          icon: <ArrowLeftRightIcon aria-hidden />,
          onSelect: () => close(() => window.dispatchEvent(new CustomEvent("rein:switch-harness"))),
        }),
        // A chat has no repository, so no pull request to link.
        ...(current.chat
          ? []
          : [
              paletteRow({
                key: "linkPullRequest",
                row: item("linkPullRequest"),
                synonyms: "link pull request pr url",
                icon: <GitPullRequestIcon aria-hidden />,
                onSelect: () => close(() => openLinkPullRequest()),
              }),
            ]),
        paletteRow({
          key: "fork",
          row: item("fork"),
          synonyms: "fork branch copy latest turn",
          icon: <GitForkIcon aria-hidden />,
          disabled: !forkTurn,
          onSelect: () => {
            if (forkTurn) close(() => void forkThread(current.thread_id, forkTurn));
          },
        }),
        // Thread extras (ADR-112), on a daemon that answers them.
        ...(threadExtras
          ? [
              paletteRow({
                key: "regenerateTitle",
                row: item("regenerateTitle"),
                synonyms: "regenerate rename title name write again",
                icon: <RefreshCwIcon aria-hidden />,
                disabled: current.title_generating === true,
                onSelect: () => close(() => void regenerateTitle(current.thread_id)),
              }),
              ...(current.side_chat_of == null
                ? [
                    paletteRow({
                      key: "sideChat",
                      row: item("sideChat"),
                      synonyms: "side chat btw question aside",
                      opensDialog: true,
                      icon: <MessageCircleQuestionIcon aria-hidden />,
                      onSelect: () => close(() => openSideChatAsk(current.thread_id)),
                    }),
                  ]
                : []),
              ...(current.side_chat_of == null && current.parent_thread_id == null
                ? [
                    paletteRow({
                      key: "moveToProject",
                      row: item("moveToProject"),
                      synonyms: "move project folder relocate",
                      opensDialog: true,
                      icon: <FolderInputIcon aria-hidden />,
                      disabled: settleRefused(current),
                      onSelect: () => close(() => openMoveThread(current.thread_id)),
                    }),
                  ]
                : []),
              ...(canTurnIntoProject(current)
                ? [
                    paletteRow({
                      key: "turnIntoProject",
                      row: item("turnIntoProject"),
                      synonyms: "turn chat into project promote folder",
                      icon: <FolderPlusIcon aria-hidden />,
                      onSelect: () => close(() => void turnChatIntoProject(current.thread_id)),
                    }),
                  ]
                : []),
            ]
          : []),
        ...(groupsHere
          ? [
              paletteRow({
                key: "addToGroup",
                row: currentGroup ? item("moveToGroup") : item("addToGroup"),
                synonyms: "group add move join organize",
                opensDialog: true,
                icon: <Layers2Icon aria-hidden />,
                onSelect: () => close(() => openGroupAssign([current.thread_id])),
              }),
            ]
          : []),
        ...(currentGroup
          ? [
              paletteRow({
                key: "removeFromGroup",
                row: item("removeFromGroup"),
                synonyms: "group remove leave take out",
                icon: <UngroupIcon aria-hidden />,
                onSelect: () => close(() => void setThreadsGroup([current.thread_id], null)),
              }),
              paletteRow({
                key: "newThreadInGroup",
                row: item("newThreadInGroup"),
                synonyms: "group new thread start",
                icon: <Layers2Icon aria-hidden />,
                onSelect: () =>
                  close(() => {
                    const group = groupById(currentGroup.id);
                    if (group) startThreadInGroup(group);
                  }),
              }),
              paletteRow({
                key: "renameGroup",
                row: item("renameGroup"),
                synonyms: "group rename name",
                opensDialog: true,
                icon: <Layers2Icon aria-hidden />,
                onSelect: () => close(() => openGroupRename(currentGroup.id)),
              }),
              paletteRow({
                key: "ungroup",
                row: item("ungroup"),
                synonyms: "group ungroup dissolve",
                icon: <UngroupIcon aria-hidden />,
                onSelect: () =>
                  close(() => {
                    const group = groupById(currentGroup.id);
                    if (group) void ungroupThreadGroup(group);
                  }),
              }),
            ]
          : []),
        ...(currentMenu?.share
          ? [
              paletteRow({
                key: "share",
                row: named("guest.share"),
                synonyms: "share guest teammate link",
                opensDialog: true,
                command: "guest.share",
                icon: <Share2Icon aria-hidden />,
                onSelect: () => close(() => openGuestShare(current.thread_id)),
              }),
            ]
          : []),
        ...(!moveClosed(current)
          ? [
              paletteRow({
                key: "pin",
                row: currentMenu?.pin === "unpin" ? item("unpin") : item("pin"),
                synonyms: "pin unpin keep top",
                icon:
                  currentMenu?.pin === "unpin" ? (
                    <PinOffIcon aria-hidden />
                  ) : (
                    <PinIcon aria-hidden />
                  ),
                command: "thread.pin",
                onSelect: () => close(() => togglePin(current.thread_id)),
              }),
            ]
          : []),
        // Restore replaces the settle row on an archived thread, as in the menu.
        currentMenu?.archive === "unarchive"
          ? paletteRow({
              key: "unarchive",
              row: item("unarchive"),
              synonyms: "restore unarchive archive settle un-settle unsettle reopen",
              icon: <ArchiveRestoreIcon aria-hidden />,
              command: "thread.settle",
              onSelect: () => close(() => void unarchiveThread(current.thread_id)),
            })
          : paletteRow({
              key: "settle",
              row: currentMenu?.settle === "unsettle" ? item("unsettle") : item("settle"),
              synonyms: "settle un-settle unsettle reopen done archive",
              icon:
                currentMenu?.settle === "unsettle" ? (
                  <RotateCcwIcon aria-hidden />
                ) : (
                  <CircleCheckIcon aria-hidden />
                ),
              command: "thread.settle",
              onSelect: () => close(() => toggleSettleAndAdvance(current.thread_id)),
            }),
        ...(archives && currentMenu?.archive === "archive"
          ? [
              paletteRow({
                key: "archive",
                row: item("archive"),
                synonyms: "archive put away hide",
                icon: <ArchiveIcon aria-hidden />,
                disabled: settleRefused(current),
                onSelect: () => close(() => void archiveAndAdvance(current.thread_id)),
              }),
            ]
          : []),
        // Snooze offers T3's presets, as the thread menu does; Wake replaces
        // them while the thread is snoozed.
        ...(currentMenu?.snooze === "wake"
          ? [
              paletteRow({
                key: "wake",
                row: item("wake"),
                synonyms: "wake unsnooze snooze",
                icon: <AlarmClockOffIcon aria-hidden />,
                command: "thread.snooze",
                onSelect: () => close(() => void wakeThread(current.thread_id)),
              }),
            ]
          : snoozePresets.map((preset, index) =>
              paletteRow({
                key: `snooze:${preset.id}`,
                row: {
                  name: t("palette.items.snooze", { choice: snoozeLabelText(sidebarT, preset) }),
                  english: english("palette.items.snooze", {
                    choice: snoozeLabelText(englishSidebar, preset),
                  }),
                },
                synonyms: "snooze later remind",
                icon: <AlarmClockIcon aria-hidden />,
                trailing: snoozeWhen(preset),
                disabled: currentMenu?.snoozeDisabled ?? false,
                command: index === 0 ? "thread.snooze" : undefined,
                onSelect: () =>
                  close(() => {
                    const picked = pickSnoozePreset(
                      snoozePresets,
                      preset.id,
                      new Date(),
                      configuredSnooze,
                    );
                    if (picked) void snoozeThread(current.thread_id, picked.wake.toISOString());
                  }),
              }),
            )),
        ...(currentMenu?.snooze === "snooze"
          ? [
              paletteRow({
                key: "snooze:custom",
                row: item("snoozeCustom"),
                synonyms: "snooze later remind custom date time duration",
                icon: <AlarmClockIcon aria-hidden />,
                disabled: currentMenu.snoozeDisabled,
                command: snoozePresets.length === 0 ? "thread.snooze" : undefined,
                onSelect: () => close(() => openCustomSnooze([current.thread_id])),
              }),
            ]
          : []),
        ...(currentMenu?.autoSettle
          ? [
              paletteRow({
                key: "autoSettle",
                row:
                  currentMenu.autoSettle === "never"
                    ? item("autoSettleFollow")
                    : item("autoSettleNever"),
                synonyms: "auto-settle auto settle never follow settings",
                icon: <TimerIcon aria-hidden />,
                onSelect: () =>
                  close(
                    () =>
                      void setThreadAutoSettle(
                        current.thread_id,
                        currentMenu.autoSettle === "never",
                      ),
                  ),
              }),
            ]
          : []),
        ...(isWorking(current) || isTurnRunning(current)
          ? [
              paletteRow({
                key: "interrupt",
                row: named("turn.interrupt"),
                synonyms: "interrupt turn stop",
                icon: <SquareIcon aria-hidden />,
                command: "turn.interrupt",
                onSelect: () => close(() => void interruptThread(current.thread_id)),
              }),
            ]
          : []),
      ],
    });
  }
  groups.push({
    key: "threads",
    heading: t("palette.groups.threads"),
    rows: [
      ...found.map(threadRow),
      ...(searching && recent
        ? [
            paletteRow({
              key: "recent",
              row: named("thread.recent"),
              synonyms: "recent previous switch back last thread",
              icon: <HistoryIcon aria-hidden />,
              command: "thread.recent",
              onSelect: () => close(() => openFromPalette(recent.thread_id)),
            }),
          ]
        : []),
      paletteRow({
        key: "new",
        row: named("thread.new"),
        synonyms: "new thread start",
        opensDialog: true,
        icon: <PlusIcon aria-hidden />,
        command: "thread.new",
        onSelect: () => close(openNewThread),
      }),
    ],
  });
  const messageRows = (): PaletteRow[] =>
    messageHits.flatMap((hit): PaletteRow[] => {
      const thread = threads[hit.thread_id];
      if (!thread) return [];
      const pull = hit.kind === "pull_request";
      return [
        {
          key: `message:${hit.thread_id}`,
          value: `${thread.title} ${hit.snippet}`,
          preRanked: true,
          label: (
            <>
              <bdi>{thread.title}</bdi>
              <span className="ms-2 text-muted-foreground">{hit.snippet}</span>
            </>
          ),
          icon: pull ? <GitPullRequestIcon aria-hidden /> : <MessageSquareTextIcon aria-hidden />,
          // A message match opens find on that very message, with a term
          // find can match in it (ADR-314).
          onSelect: () =>
            pull
              ? openFound(hit.thread_id)
              : openFound(
                  hit.thread_id,
                  findTextForHit(query, hit.snippet),
                  targetOfHit(query, hit),
                ),
        },
      ];
    });
  if (messageHits.length > 0 || messages.more || messages.failed) {
    groups.push({
      key: "messages",
      heading: t("palette.groups.inMessages"),
      rows: [
        ...messageRows(),
        ...(messages.more || messages.failed
          ? [
              {
                key: "messages:older",
                value: query,
                preRanked: true,
                label: messages.failed ? t("palette.searchAgain") : t("palette.searchOlder"),
                icon: <HistoryIcon aria-hidden />,
                trailing: messages.failed ? t("palette.searchFailed") : t("palette.searchedNewest"),
                disabled: messages.loading,
                // Stays open: what it finds joins this list.
                onSelect: messages.searchOlder,
              } satisfies PaletteRow,
            ]
          : []),
      ],
    });
  }
  groups.push({
    key: "goTo",
    heading: t("palette.groups.goTo"),
    rows: [
      paletteRow({
        key: "pair",
        row: item("pairDevice"),
        synonyms: "pair a device phone qr code",
        icon: <SmartphoneIcon aria-hidden />,
        onSelect: () => go("/settings/devices", "settings"),
      }),
      ...(searching
        ? [
            paletteRow({
              key: "hosts",
              row: item("hosts"),
              synonyms: "hosts machines",
              icon: <ServerIcon aria-hidden />,
              onSelect: () => close(() => navigate({ kind: "hosts" })),
            }),
            paletteRow({
              key: "library",
              row: named("nav.tools"),
              synonyms: "library mcp servers skills",
              icon: <LibraryIcon aria-hidden />,
              command: "nav.tools",
              onSelect: () => go("/library", "library"),
            }),
            paletteRow({
              key: "usage",
              row: named("nav.usage"),
              synonyms: "usage limits",
              icon: <ChartNoAxesColumnIcon aria-hidden />,
              command: "nav.usage",
              onSelect: () => go("/usage", "usage"),
            }),
            ...(memoryOn
              ? [
                  paletteRow({
                    key: "memory",
                    row: item("memory"),
                    synonyms: "memory memories remember notes",
                    icon: <BookMarkedIcon aria-hidden />,
                    // A search result, not a button of its own: it lands on
                    // the list under Settings → Memory (ADR-166).
                    onSelect: () => close(() => openMemory()),
                  }),
                ]
              : []),
            paletteRow({
              key: "ide",
              row: item("ide"),
              synonyms: "ide editor",
              icon: <Code2Icon aria-hidden />,
              onSelect: () => close(() => navigate({ kind: "ide" })),
            }),
            paletteRow({
              key: "issues",
              row: named("nav.issues"),
              synonyms: "open issues trackers",
              icon: <CircleDotIcon aria-hidden />,
              command: "nav.issues",
              onSelect: () => go("/issues", "issues"),
            }),
            paletteRow({
              key: "pulls",
              row: named("nav.pulls"),
              synonyms: "pull requests prs",
              icon: <GitPullRequestIcon aria-hidden />,
              command: "nav.pulls",
              onSelect: () => go("/pulls", "pulls"),
            }),
            paletteRow({
              key: "default-model",
              row: item("defaultModel"),
              synonyms: "settings default fallback model favorites provider preferences",
              icon: <SettingsIcon aria-hidden />,
              onSelect: () => go("/settings/threads", "settings"),
            }),
            paletteRow({
              key: "settings",
              row: named("settings.open"),
              synonyms: "settings preferences",
              icon: <SettingsIcon aria-hidden />,
              command: "settings.open",
              onSelect: () => go("/settings", "settings"),
            }),
          ]
        : []),
    ],
  });
  groups.push({
    key: "view",
    heading: t("palette.groups.view"),
    rows: [
      ...(current
        ? [
            paletteRow({
              key: "openInIde",
              row: {
                name: t("palette.items.openInIde", {
                  project: projectName(current.workspace_path),
                }),
                english: english("palette.items.openInIde", {
                  project: projectName(current.workspace_path),
                }),
              },
              synonyms: `open ide editor project ${commandName("view.toggle", "en")}`,
              icon: <Code2Icon aria-hidden />,
              command: "view.toggle",
              onSelect: () => close(toggleView),
            }),
          ]
        : []),
      paletteRow({
        key: "panel",
        row: panelOpen ? item("hideRightPanel") : item("showRightPanel"),
        synonyms: `toggle right panel ${commandName("panel.toggle", "en")}`,
        icon: <PanelRightIcon aria-hidden />,
        command: "panel.toggle",
        onSelect: () => close(togglePanel),
      }),
      paletteRow({
        key: "terminal",
        row: terminalOpen ? item("hideTerminal") : item("showTerminal"),
        synonyms: "toggle terminal shell",
        icon: <TerminalIcon aria-hidden />,
        command: "terminal.toggle",
        onSelect: () => close(toggleTerminal),
      }),
      paletteRow({
        key: "sidebar",
        row: sidebarOpen ? item("hideSidebar") : item("showSidebar"),
        synonyms: "toggle sidebar",
        icon: <PanelLeftIcon aria-hidden />,
        command: "sidebar.toggle",
        onSelect: () => close(toggleSidebar),
      }),
      ...(searching
        ? [
            paletteRow({
              key: "theme",
              row: named("theme.toggle"),
              synonyms: "toggle theme dark light",
              icon: <SunMoonIcon aria-hidden />,
              command: "theme.toggle",
              onSelect: () => close(toggleTheme),
            }),
            paletteRow({
              key: "shortcuts",
              row: named("shortcuts.open"),
              synonyms: "keyboard shortcuts help",
              opensDialog: true,
              icon: <KeyboardIcon aria-hidden />,
              command: "shortcuts.open",
              onSelect: () => close(openShortcuts),
            }),
            paletteRow({
              key: "copyLink",
              row: item("copyLink"),
              synonyms: "copy thread link",
              icon: <LinkIcon aria-hidden />,
              disabled: !current,
              onSelect: () =>
                close(() => {
                  if (!current) return;
                  void navigator.clipboard?.writeText(threadUrl(current.thread_id));
                }),
            }),
            ...(connection !== "online"
              ? [
                  paletteRow({
                    key: "reconnect",
                    row: item("reconnect"),
                    synonyms: "reconnect connection",
                    icon: <RefreshCwIcon aria-hidden />,
                    onSelect: () => close(() => getClient().reconnectNow()),
                  }),
                ]
              : []),
          ]
        : []),
    ],
  });

  const ranked = rankGroups(groups, query);

  // cmdk's keys, which UI SDK's Command leaves to the field: Escape closes even
  // with text typed, Home and End jump to the first and last result, ⌘ with an
  // arrow jumps to an end, Alt with an arrow to the next group. Ctrl+J/K/N/P stay
  // off, as on main, so Ctrl+K still reaches the global shortcut that closes us.
  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    const rows = ranked.flatMap((group) => group.rows).filter((row) => !row.disabled);
    const at = rows.findIndex((row) => row.key === controller.getValue());
    const jump = (index: number) => {
      event.preventDefault();
      const row = rows[index];
      if (row) controller.setValue(row.key);
    };
    const toGroup = (step: 1 | -1) => {
      const groupAt = ranked.findIndex((group) =>
        group.rows.some((row) => row.key === rows[at]?.key),
      );
      for (let i = groupAt + step; groupAt >= 0 && i >= 0 && i < ranked.length; i += step) {
        const first = ranked[i]?.rows.find((row) => !row.disabled);
        if (first) return jump(rows.indexOf(first));
      }
      jump(at + step);
    };
    const move = (step: 1 | -1) => {
      if (event.metaKey) return jump(step > 0 ? rows.length - 1 : 0);
      if (event.altKey) return toGroup(step);
      jump(at + step);
    };
    const key = event.key;
    if (key === "Escape") {
      event.preventDefault();
      closePalette();
    } else if (key === "Home") jump(0);
    else if (key === "End") jump(rows.length - 1);
    else if (key === "ArrowDown") move(1);
    else if (key === "ArrowUp") move(-1);
  };

  return (
    <CommandDialog
      open={open}
      onOpenChange={(value) => (value ? undefined : closePalette())}
      title={t("palette.title")}
      description={t("palette.description")}
    >
      <Command
        filter={false}
        autoHighlight
        loop={false}
        controller={controller}
        query={query}
        onQueryChange={setQuery}
      >
        <CommandInput
          aria-label={t("palette.title")}
          onKeyDown={onKeyDown}
          placeholder={t("palette.placeholder")}
          trailing={
            current ? (
              <span className="inline-flex h-5.5 max-w-60 shrink-0 items-center gap-1.5 rounded-md bg-fill px-2 text-xs text-fg-2">
                {currentGlyph ? <AgentGlyph glyph={currentGlyph} size={12} /> : null}
                <span className="truncate">{current.title}</span>
              </span>
            ) : null
          }
        />
        <CommandEmpty>
          {messages.loading ? t("palette.searching") : t("palette.empty")}
        </CommandEmpty>
        <CommandList>
          {ranked.map((group) => (
            <CommandGroup key={group.key} heading={group.heading}>
              {group.rows.map((row) => (
                <CommandItem
                  key={row.key}
                  value={row.key}
                  icon={row.icon}
                  trailing={row.trailing}
                  command={row.command}
                  disabled={row.disabled}
                  onSelect={row.onSelect}
                >
                  {row.label}
                </CommandItem>
              ))}
            </CommandGroup>
          ))}
        </CommandList>
      </Command>
      <CommandFooter>
        <span className="hidden items-center gap-1.5 sm:inline-flex">
          <KbdGroup>
            <Kbd>↑</Kbd>
            <Kbd>↓</Kbd>
          </KbdGroup>
          {t("palette.footer.move")}
        </span>
        <span className="hidden items-center gap-1.5 sm:inline-flex">
          <Kbd>↵</Kbd> {t("palette.footer.run")}
        </span>
        <span className="hidden items-center gap-1.5 sm:inline-flex">
          <Kbd>{ESC}</Kbd> {t("palette.footer.close")}
        </span>
        <span className="hidden flex-1 sm:inline" />
        <span>
          {hostNames.length > 0
            ? t("palette.footer.searchesHosts", {
                hosts: formatList(hostNames, "conjunction", "narrow"),
              })
            : t("palette.footer.searchesThisMachine")}
        </span>
      </CommandFooter>
    </CommandDialog>
  );
}
