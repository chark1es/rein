import "@/styles/conversation.css";
import "@/styles/viewParts.css";

import {
  ArchiveRestoreIcon,
  AtSignIcon,
  ChevronLeftIcon,
  FolderGit2Icon,
  FolderIcon,
  GitPullRequestIcon,
  Layers2Icon,
  MessageSquareDashedIcon,
  MonitorIcon,
  PaperclipIcon,
  PlusIcon,
  RefreshCwIcon,
  XIcon,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { useTranslation } from "react-i18next";
import { SwapLabel } from "@/components/common/SwapLabel";
import { CompactPicker } from "@/components/thread/CompactPicker";
import { chipsToSend, composerMessage } from "@/components/thread/composerMessage";
import { PermissionPicker } from "@/components/thread/PermissionPicker";
import { useComposerBox, useComposerEditor } from "@/components/thread/useComposerEditor";
import { FileDropOverlay, useFileDrop } from "@/components/thread/useFileDrop";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { SpotTip } from "@/components/ui/tips";
import { Tip } from "@/components/ui/tooltip";
import { AttachMenu, offersCamera } from "@/features/attachments/AttachMenu";
import { AttachmentTray } from "@/features/attachments/AttachmentTray";
import { newThreadTrayKey } from "@/features/attachments/persistence";
import { useAttachmentDrafts, useAttachShortcut } from "@/features/attachments/use-attachments";
import { useCaptureSlot } from "@/features/capture/target";
import {
  bringBack,
  type DraftSlot,
  draftTitle,
  isAsLoaded,
  isSlotOccupied,
  keepApart,
  keepShown,
  newThreadSlot,
  openSlot,
  putDraft,
  readSlot,
  returnDraft,
  type SlotDraft,
  setAside,
  slotMoves,
  slotStashKey,
  subscribeSlots,
  takeDraft,
  takeOldDraft,
  takeSent,
} from "@/features/drafts/slot";
import { acpEffortChoices, acpModeChoices, acpModelChoices } from "@/features/harnesses/acpChoices";
import {
  probeAcpAgent,
  useAcpAgents,
  useHarnesses,
  useHarnessVersions,
} from "@/features/harnesses/harnessStore";
import {
  defaultProviders,
  BUILT_INS as HARNESSES,
  modelHostKey,
  resolveDefault,
  setDefaultModel,
  useDefaultModels,
} from "@/features/models/defaults";
import { useEffortChoice } from "@/features/models/effortChoice";
import { ModelStatus, useModelStatus } from "@/features/models/ModelField";
import { modelOptions } from "@/features/models/ModelPicker";
import { type ModelProvider, ModelSelector } from "@/features/models/ModelSelector";
import {
  agentNamesNoModels,
  isNativeList,
  modelToSend,
  useModelChoice,
} from "@/features/models/modelChoice";
import {
  catalogKey,
  detectedModel,
  listDetecting,
  listProgress,
  useHarnessModels,
  useModels,
} from "@/features/models/modelStore";
import { useDraftFolders } from "@/features/projectFolders/DraftFolders";
import { shortPath, useProjects } from "@/features/projects/store";
import { CopyPromptLinkButton } from "@/features/promptLinks/CopyPromptLinkButton";
import { useAcceptedPromptLink } from "@/features/promptLinks/useAcceptedPromptLink";
import { useProxy, useProxyCatalog } from "@/features/proxy/proxyStore";
import { EnhancePromptButton } from "@/features/text-generation/EnhancePromptButton";
import { takeDraftSeed } from "@/features/threads/draftGroupDrop";
import {
  draftGroupOf,
  dropDraftGroup,
  groupsOnDraft,
  moveDraftTo,
} from "@/features/threads/groups";
import { useThreadSettings } from "@/features/threads/settings";
import { DictationButton } from "@/features/voice/DictationButton";
import { wslDistroFromPlatform } from "@/features/wsl/wslPaths";
import type {
  HarnessKind,
  HarnessModel,
  HostId,
  ProtoError,
  RuntimeMode,
  WorktreeRequest,
} from "@/gen";
import { useIsPhone, useMediaQuery } from "@/hooks/use-media-query";
import { usePress } from "@/hooks/use-press";
import { draftPrompts } from "@/lib/composerHistory";
import { type ComposerPicker, useComposerPicker } from "@/lib/composerPickers";
import {
  type ComposerReference,
  readReferences,
  referencesKey,
  subscribeReferences,
  writeReferences,
} from "@/lib/composerReferences";
import { cutText } from "@/lib/cutText";
import { DEFAULT_NEW_THREAD_WORKSPACE, drafts, normalizeWorkspace } from "@/lib/drafts";
import { HARNESS_LABELS } from "@/lib/entities";
import { projectName } from "@/lib/grouping";
import { hostEnabled } from "@/lib/host-switch";
import { mayGoTo, newThreadHost } from "@/lib/keptHost";
import { shortcutText } from "@/lib/keybindings";
import { trimMessage } from "@/lib/messageText";
import {
  detectedHarnesses,
  HARNESS_DEFAULT_MODEL,
  HARNESS_THINKING,
  isModelPlaceholder,
} from "@/lib/models";
import {
  NewThreadDraftSession,
  type NewThreadDraftSnapshot,
  slotHostOf,
} from "@/lib/newThreadDraft";
import {
  clearPendingDraftStart,
  type PendingDraftStart,
  readPendingDraftStart,
  writePendingDraftStart,
} from "@/lib/pendingStarts";
import { useBackLayer } from "@/lib/platform/backStack";
import {
  isOccupied,
  MAX_STASHES,
  pushStash,
  readStashes,
  stashAction,
  stashKey,
  useStashes,
} from "@/lib/promptStash";
import { type PullRequestStart, samePullStart } from "@/lib/pullStart";
import { settingsPath } from "@/lib/settings";
import {
  clientFor,
  closeNewThread,
  getState,
  machineRef,
  navigate,
  newStartId,
  pushToast,
  startIdsOn,
  startRunning,
  startThread,
  useApp,
} from "@/lib/store/appStore";
import { focusedComputerName, LOCAL_MACHINE } from "@/lib/store/machines";
import { defaultThreadHostId, localOnlyHostOptions } from "@/lib/thread-hosts";
import {
  isDefaultModelChoice,
  modeLabel,
  modelEffortsOf,
  newThreadFastSupported,
  threadEffortChoices,
  threadModeChoices,
} from "@/lib/threadControls";
import { cn } from "@/lib/utils";
import {
  DraftHero,
  type DraftHeroMode,
  PhoneDraftHero,
  PhoneProjectChip,
  useDockTransition,
} from "./DraftHero";
import { DraftMachineChip, machineTrigger } from "./DraftMachineChip";
import {
  CHAT_DRAFT_SLOT,
  readStartFromOrigin,
  writeHomeTarget,
  writeStartFromOrigin,
} from "./prefs";

/** A draft has no thread yet, so `/` lists only the harness's own commands. */
const NO_ACTIONS = [] as const;

/** What a prompt link's model is looked up in before this computer's list is read. */
const NO_LINK_MODELS: readonly HarnessModel[] = [];

/** Every picker chord the draft answers. */
const DRAFT_PICKERS: readonly ComposerPicker[] = [
  "model",
  "effort",
  "branch",
  "workspaceMode",
  "host",
];

/** How each harness names its thinking control, under the model field. */
const THINKING_KEYS = {
  claude_code: "newThread.thinking.effort",
  codex: "newThread.thinking.reasoningEffort",
  antigravity: "newThread.thinking.modelLevel",
} as const;

/** The draft a start was sent from, for `takeSent`: what it sent, and no more. */
function sentDraft({
  submission,
  input,
  pickedMode,
  attachmentKeys = [],
  references = [],
}: Omit<PendingDraftStart, "startId" | "at">): SlotDraft {
  return {
    draft: {
      text: submission.text,
      ...(pickedMode ? { pickedMode } : {}),
      ...(input.pull ? { pull: input.pull } : {}),
      attachments: input.attachments ?? [],
      references,
    },
    // A recalled prompt leaves the slot's own words where they are.
    revision: submission.keepDraft ? undefined : submission.revision,
    keys: attachmentKeys,
  };
}

const slotOf = (submission: PendingDraftStart["submission"]) =>
  newThreadSlot(slotHostOf(submission), submission.slotWorkspace);

/** A saved start's first line, short enough for one note. */
function savedStartPrompt(start: PendingDraftStart): string {
  const line = start.input.prompt.split("\n")[0]?.trim() ?? "";
  return line.length > 80 ? `${cutText(line, 79)}…` : line;
}

/** A path with one separator style and no trailing separators, for comparison. */
function folderKey(path: string): string {
  return path.trim().replace(/\\/g, "/").replace(/\/+$/, "");
}

/**
 * A path with a leading `~` expanded against the host's home folder, the way
 * the daemon expands it. An unknown home leaves the path alone: guessing
 * could offer a worktree for a folder that is not the project.
 */
function expandHome(path: string, home: string | null): string {
  const trimmed = path.trim();
  if (!home) return trimmed;
  if (trimmed === "~") return folderKey(home);
  if (trimmed.startsWith("~/")) return folderKey(`${home}/${trimmed.slice(2)}`);
  return trimmed;
}

/** Sizes the draft's box to its text: two lines (44 px on a phone, 52 px) up to 208 px. */
function fitDraftBox(element: HTMLTextAreaElement, phone: boolean): void {
  const min = phone ? 44 : 52;
  element.style.height = "auto";
  element.style.height = `${Math.max(min, Math.min(element.scrollHeight, 208))}px`;
}

/** The phone heading's padding above and below (T3's hero scroll view). */
const PHONE_HERO_PADDING = 24;
/**
 * The row under the phone heading (machine, a chat's "No project") and the
 * gap above it, until it is measured: one 44 px row under a 20 px gap.
 */
const PHONE_HERO_ROW = 44 + 20;
/** How much more room than it needs the heading wants before it comes back. */
const PHONE_HERO_HYSTERESIS = 16;

/**
 * Whether the phone draft shows its heading (T3 Code's new-task screen) or
 * goes compact, from the room the heading has: the height between the nav
 * bar and the dock, measured, as T3 measures the room left after its header
 * and keyboard. The heading needs its own lines, the row under them and its
 * padding; with less, the draft goes compact and the project and machine
 * row joins the dock. Coming back needs that room plus a margin, counting
 * the row the dock gives up, so the two never alternate. `initial` is the
 * first paint's guess, before anything is measured.
 */
function usePhoneHeroRoom(initial: boolean, active: boolean) {
  const roomRef = useRef<HTMLDivElement | null>(null);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const contextRef = useRef<HTMLDivElement | null>(null);
  /** The row under the heading as last measured (it can wrap to two lines). */
  const rowRef = useRef(PHONE_HERO_ROW);
  const [compact, setCompact] = useState(initial);
  useLayoutEffect(() => {
    const room = roomRef.current;
    const body = bodyRef.current;
    if (!active || !room || !body) return;
    const decide = () => {
      const heading = body.querySelector("h1");
      const available = room.clientHeight;
      const lines = heading?.offsetHeight ?? 0;
      // Nothing laid out yet (hidden, or no layout engine): keep the guess.
      if (available === 0 && lines === 0) return;
      // The row is shown only with the heading: measure it then (with the
      // gap above it), and keep that while compact.
      const row = body.querySelector<HTMLElement>(".q-ph-hero-row");
      if (row && row.offsetHeight > 0) {
        const hero = body.querySelector<HTMLElement>(".q-ph-hero");
        const gap = hero ? Number.parseFloat(getComputedStyle(hero).rowGap) || 0 : 0;
        rowRef.current = row.offsetHeight + gap;
      }
      const need = lines + rowRef.current + 2 * PHONE_HERO_PADDING;
      setCompact((current) => {
        if (!current) return available < need;
        // The row over the composer (and its gap) comes back to the heading.
        const freed = (contextRef.current?.offsetHeight ?? 44) + 6;
        return available + freed < need + PHONE_HERO_HYSTERESIS;
      });
    };
    decide();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(decide);
    observer.observe(room);
    observer.observe(body);
    return () => observer.disconnect();
  }, [active]);
  return { compact, roomRef, bodyRef, contextRef };
}

/** Something outside the draft that takes typing has the cursor. */
function editableOutsideDraft(): boolean {
  const active = document.activeElement;
  if (!(active instanceof HTMLElement) || active === document.body) return false;
  if (active.closest("[data-testid=new-thread-view]")) return false;
  return active.isContentEditable || active.matches("input, textarea, select");
}

/** Where the thread runs: the project's own checkout, or a new worktree. */
type EnvMode = "local" | "worktree";

/**
 * The new-thread draft, in the main view like T3 Code's draft chat: the
 * project it starts in at the top, an empty conversation, and the composer
 * with its controls, followed by the branch toolbar (Local or New worktree,
 * the branch, and whether a new worktree starts from the remote's default
 * branch). A chat has no project: it runs in its own new folder and has no
 * branch toolbar.
 *
 * The text is saved per host and folder as it is typed (see
 * `NewThreadDraftSession`), so leaving the draft and coming back keeps it.
 * The draft stays on screen while the start runs and closes once the thread
 * exists; a start-from-origin that cannot reach its remote stays here and
 * offers to start from the local branch instead.
 */
export function NewThreadView() {
  const { t } = useTranslation(["dialogs", "common", "composer", "threadShell"]);
  const open = useApp((state) => state.ui.newThreadOpen);
  const onStartScreen = useApp((state) => state.ui.route.kind === "inbox");
  const press = usePress();
  const hosts = useApp((state) => state.hosts);
  const localHostId = useApp((state) => state.localHostId);
  // The computer's own host goes by the computer's name (ADR-141).
  const computerName = useApp(focusedComputerName);
  const connection = useApp((state) => state.connection.status);
  const isPhone = useIsPhone();
  // The phone's heading or T3 Code's compact draft, decided by the room the
  // heading really has (see `usePhoneHeroRoom`); a window of 440 px or less
  // (T3's 380 px plus rein's nav bar) is only the first paint's guess.
  const shortWindow = useMediaQuery("(max-height: 440px)");
  const heroRoom = usePhoneHeroRoom(shortWindow, open && isPhone);
  const short = heroRoom.compact;
  // Where this draft was opened. A start that fails moves the route to the
  // start screen under the draft; one opened over a thread still closes.
  const [openedOnStart, setOpenedOnStart] = useState<boolean | null>(null);
  if (open && openedOnStart === null) setOpenedOnStart(onStartScreen);
  if (!open && openedOnStart !== null) setOpenedOnStart(null);
  // On the desktop start screen the draft is the home view (T3 Code's):
  // there is nothing under it to close back to. A phone's inbox is its
  // thread list, so a draft there always closes back to it.
  const home = (openedOnStart ?? onStartScreen) && onStartScreen && !isPhone;
  useProxyCatalog();
  useHarnessVersions();
  useAcpAgents();
  const agents = useHarnesses((value) => value.agents);
  const probes = useHarnesses((value) => value.probes);
  const probeErrors = useHarnesses((value) => value.probeErrors);
  const probingAgents = useHarnesses((value) => value.probing);
  const harnessRows = useHarnesses((value) => (value.loaded ? value.rows : null));
  const threadList = useApp((state) => state.threads);
  const threadValues = useMemo(() => Object.values(threadList), [threadList]);
  const installed = useMemo(
    () => harnessRows?.filter((row) => row.installed !== null).map((row) => row.harness) ?? null,
    [harnessRows],
  );
  useProxy((state) => state.profiles);
  useProxy((state) => state.catalogs);

  const onlineHosts = useMemo(
    () =>
      Object.values(hosts)
        .filter((host) => host.online && hostEnabled(host))
        .sort((a, b) => a.name.localeCompare(b.name)),
    [hosts],
  );

  const preset = useApp((state) => state.ui.newThreadPreset);
  // **New thread in group** (ADR-145): the person can still start it outside
  // the group, and a move to another computer or project keeps that; a new
  // draft asks again. On a computer that does not list groups, it starts
  // outside the group and says so.
  const [groupDropped, setGroupDropped] = useState<object | null>(null);
  const groupsHere = useApp((state) => groupsOnDraft(preset?.machine, state));
  const ownGroup = groupDropped === preset ? null : draftGroupOf(preset);
  const draftGroup = ownGroup && groupsHere ? ownGroup : null;
  const skippedGroup = ownGroup && !groupsHere ? ownGroup : null;
  /** **Work on this PR** (ADR-266), as the saved draft on screen says. */
  const [pull, setPull] = useState<PullRequestStart>();
  const chooserOpen = useApp((state) => state.ui.newThreadChooserOpen);
  const chat = preset?.chat === true;
  const [host, setHost] = useState<HostId | "">("");
  /** The host the draft session is bound to; empty until one resolves. */
  const [boundHost, setBoundHost] = useState<HostId | "">("");
  /** The same host as its draft is kept under: it names the computer, too (ADR-323). */
  const [slotHost, setSlotHost] = useState("");
  const [baseHarness, setHarness] = useState<HarnessKind>("claude_code");
  const [baseAgent, setAgentId] = useState<string | null>(null);
  // A manual pick (including a reviewed prompt link) wins as lists arrive
  // and as the project changes. Another computer has its own catalogues.
  const focus = useApp((state) => state.focus);
  const modelHost = modelHostKey(focus, boundHost);
  const [manualHost, setManualHost] = useState("");
  if (manualHost && (!open || manualHost !== modelHost)) setManualHost("");
  const modelState = useModels((value) => value);
  const { catalogs, loaded: modelsLoaded, error: modelsError } = modelState;
  const isDetecting = (kind: HarnessKind, agent: string | null) =>
    listDetecting(catalogs[catalogKey(kind, agent)], { loaded: modelsLoaded, error: modelsError });
  const [workspace, setWorkspace] = useState(DEFAULT_NEW_THREAD_WORKSPACE);
  const threadSettings = useThreadSettings();
  const [pickedMode, setPickedMode] = useState<RuntimeMode>();
  const [fast, setFast] = useState(false);
  /** Run in a new checkout instead of the project's main folder. */
  const [envMode, setEnvMode] = useState<EnvMode>("local");
  /** Optional branch name; empty lets the daemon generate one. */
  /** Base a new worktree on the remote's fetched default branch. */
  const [fromOrigin, setFromOrigin] = useState(readStartFromOrigin);
  /** A start-from-origin the daemon could not do, offered again from local. */
  const [originError, setOriginError] = useState<ProtoError | null>(null);
  // The box's text and its recall live together: anything that puts text in
  // the box goes through `box.show`, which closes an open recall (ADR-119).
  const box = useComposerBox("");
  const prompt = box.text;
  const showText = box.show;
  /**
   * The start this draft is waiting on, by start id; `null` when Start is
   * free. It is restored from the slot's saved start on every open, so a
   * close and reopen never re-enables Start while that start runs.
   */
  const [activeStart, setActiveStart] = useState<{ id: string; mode: RuntimeMode } | null>(null);
  const starting = activeStart !== null;
  /**
   * A start saved for this slot that this window is not running (it was
   * sent before a reload, or from another tab). It is shown, and sent again
   * only when the person presses Start: opening the draft never jumps away.
   */
  const [savedStart, setSavedStart] = useState<PendingDraftStart | null>(null);
  /** Host + folder slot the prompt box is showing; one per open. */
  const sessionRef = useRef<NewThreadDraftSession | null>(null);
  /** The preset is applied once per target; later host-list refreshes must not reset the form. */
  const appliedPreset = useRef<typeof preset>(null);
  /** The first host and its draft are adopted once per open. */
  const hostResolved = useRef(false);
  /** The user picked the host; the view must not rebind it underneath them. */
  const hostChosen = useRef(false);
  /** Start is confirming its files with the daemon; a second press waits for it. */
  const preparing = useRef(false);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  /** The next project change came from "or start without a project". */
  const focusPickerNext = useRef(false);
  const originSwitchId = useId();
  /** The phone's sideways-scrolling model and permission row. */
  const controlsRef = useRef<HTMLDivElement | null>(null);
  /** The origin error's Retry / Start from local branch row. */
  const originActionsRef = useRef<HTMLDivElement | null>(null);
  const workspaceHintId = useId();
  const workspaceWhereId = useId();

  /** Drafts of an older build that the box took over as it opened; one can have a saved start. */
  const [takenOver, setTakenOver] = useState(0);
  const takeOld = useCallback((slotHost: string, folder: string) => {
    const isTaken = takeOldDraft(newThreadSlot(slotHost, folder));
    if (isTaken) setTakenOver((count) => count + 1);
    return isTaken;
  }, []);

  const presetWorkspace = chat ? CHAT_DRAFT_SLOT : (preset?.workspace ?? undefined);

  const draftSession = useCallback((): NewThreadDraftSession => {
    sessionRef.current ??= new NewThreadDraftSession(drafts, {
      workspace: presetWorkspace,
      slotHost: newThreadHost,
      takeOld,
    });
    return sessionRef.current;
  }, [presetWorkspace, takeOld]);

  /** The slot this box has opened; its files and chips are loaded with it, once. */
  const openedSlot = useRef("");
  const showDraft = useCallback(
    (draft: NewThreadDraftSnapshot) => {
      const slot = newThreadSlot(slotHostOf(draft), draft.workspace);
      if (draft.host && openedSlot.current !== slotStashKey(slot)) {
        openedSlot.current = slotStashKey(slot);
        openSlot(slot);
      }
      setHost(draft.host);
      setBoundHost(draft.host);
      setSlotHost(slotHostOf(draft));
      setWorkspace(draft.workspace);
      setPickedMode(draft.pickedMode);
      setPull(draft.pull);
      showText(draft.text);
    },
    [showText],
  );

  const { history, keepDraft } = box;
  /** Whether this view shows `slot` now; one that is gone shows none. */
  const mounted = useRef(false);
  const onScreen = useCallback((slot: DraftSlot) => {
    const shown = mounted.current ? sessionRef.current?.snapshot() : undefined;
    return (
      shown !== undefined && slotHostOf(shown) === slot.host && shown.workspace === slot.target
    );
  }, []);
  // Whatever puts a draft into the slot on screen or takes it out (a refused
  // start, a share, the stash), it is shown here, also when a view that is gone
  // asked for it. What another window writes is not (ADR-270).
  useEffect(() => {
    mounted.current = true;
    const unsubscribe = subscribeSlots((slot, change) => {
      if (!onScreen(slot)) return;
      const draft = draftSession().reloadSlot();
      if (change !== "take" || history.current.index < 0) return showDraft(draft);
      // A prompt recalled over a draft that was sent or put aside stays.
      keepDraft(draft.text);
      setPickedMode(draft.pickedMode);
      setPull(draft.pull);
    });
    return () => {
      mounted.current = false;
      unsubscribe();
    };
  }, [draftSession, history, keepDraft, onScreen, showDraft]);

  /** A host is usable only while it is online and this daemon allows it. */
  const hostEligible = useCallback(
    (hostId: HostId | "") =>
      hostId !== "" &&
      onlineHosts.some((candidate) => candidate.host_id === hostId) &&
      (localHostId === null || hostId === localHostId),
    [onlineHosts, localHostId],
  );

  useEffect(() => {
    if (!open) {
      sessionRef.current = null;
      openedSlot.current = "";
      appliedPreset.current = null;
      hostResolved.current = false;
      hostChosen.current = false;
      // Nothing is bound until a host resolves again, so the box and Start
      // must not stay enabled from the previous open.
      setHost("");
      setBoundHost("");
      setSlotHost("");
      setWorkspace(DEFAULT_NEW_THREAD_WORKSPACE);
      setPickedMode(undefined);
      setPull(undefined);
      showText("");
      setEnvMode("local");
      setOriginError(null);
      // The slot's saved start (if any) keeps running; the next open shows it.
      setActiveStart(null);
      setSavedStart(null);
      return;
    }
    if (sessionRef.current === null) {
      sessionRef.current = new NewThreadDraftSession(drafts, {
        workspace: presetWorkspace,
        slotHost: newThreadHost,
        takeOld,
      });
    }
    // A new thread can only run on this daemon's host for now; prefer it even
    // when another online host sorts first. Recompute it whenever the host
    // list or the daemon's own host changes, so Start never points at a host
    // this daemon would reject.
    const defaultId = defaultThreadHostId(onlineHosts, localHostId);
    const first = defaultId
      ? onlineHosts.find((candidate) => candidate.host_id === defaultId)
      : undefined;
    if (first) {
      const session = draftSession();
      if (!hostResolved.current) {
        hostResolved.current = true;
        showDraft(session.adoptHost(first.host_id));
        const nextHarness =
          detectedHarnesses(HARNESSES, installed, first.harnesses)[0] ?? "claude_code";
        setHarness(nextHarness);
        setAgentId(null);
      } else if (
        // A host the user picked stays only while it is still a valid choice;
        // when it is gone (another daemon, or the host went offline) fall back
        // to the default host and show that slot's draft.
        !hostEligible(session.snapshot().host) ||
        // Another computer that goes by the same name is in front now.
        newThreadHost(session.snapshot().host) !== slotHostOf(session.snapshot()) ||
        (!hostChosen.current && session.snapshot().host !== first.host_id)
      ) {
        hostChosen.current = false;
        const before = slotHostOf(session.snapshot());
        showDraft(session.rebindHost(first.host_id));
        // A start that still runs is the other slot's, and goes on: this one is free.
        if (slotHostOf(session.snapshot()) !== before) setActiveStart(null);
      }
    }
    // For the slot it was, `starting` is never reset here: a host list or harness
    // refresh during a slow start must not re-enable Start (a second click would
    // start twice).
  }, [
    open,
    onlineHosts,
    localHostId,
    installed,
    presetWorkspace,
    draftSession,
    showDraft,
    hostEligible,
    showText,
    takeOld,
  ]);

  // A project's own "New thread" (or the chooser) names the host and folder.
  // Choosing another project while the draft is open moves the box to that
  // project's own saved text.
  useEffect(() => {
    if (!open || !preset) return;
    const session = draftSession();
    // The computer picker moves the open draft in one transition (ADR-134),
    // and **Work on this PR** opens one: what they bring goes into the slot's
    // saved draft, once, as soon as there is a slot.
    const seed = () => {
      const held = session.snapshot();
      if (held.host === "") return;
      const { carry, aside } = takeDraftSeed(preset);
      if (!carry) return;
      const { filesLeft = 0, references = [], ...words } = carry;
      const next = { ...words, attachments: [], references };
      const slot = newThreadSlot(slotHostOf(held), held.workspace);
      // Two drafts never mix (ADR-270): neither gets the other's words, files
      // or pull request. One that moved here stays where it was too; one the
      // person chose (**Work on this PR**) takes the place of the other.
      if (!isAsLoaded(slot)) {
        keepApart(slot, next);
        return;
      }
      if (isSlotOccupied(slot, next)) {
        if (!aside) {
          pushToast({ variant: "info", title: t("newThread.moveKept") });
          return;
        }
        const there = readSlot(slot);
        const { pull: itsPull, text, ...rest } = there.draft;
        // The pull request has its draft here already.
        if (samePullStart(itsPull, next.pull)) return;
        if (readPendingDraftStart(slotHostOf(held), held.workspace)) {
          pushToast({ variant: "info", title: t("newThread.pull.starting") });
          return;
        }
        // Another one as rein left it, with the button's own prompt or, after a
        // start in the background, with none, is nobody's work.
        const untouched =
          itsPull !== undefined &&
          (text === next.text || !text) &&
          !rest.pickedMode &&
          !isOccupied({ ...rest, text: "", attachments: there.keys });
        const taken = untouched ? takeDraft(slot, there) : null;
        if (taken) {
          taken.receipt.safe();
        } else if (setAside(slot)) {
          pushToast({
            variant: "info",
            title: t("newThread.pull.aside", { shortcut: shortcutText("composer.stash") }),
          });
        } else {
          pushToast({
            variant: "error",
            title: t("newThread.pull.notReplaced"),
            ...(there.keys.length > there.draft.attachments.length
              ? { description: t("composer:stash.files") }
              : {}),
          });
          return;
        }
      }
      putDraft(slot, next);
      if (filesLeft > 0) {
        pushToast({
          variant: "info",
          title: t("newThread.filesStayed"),
        });
      }
    };
    if (appliedPreset.current === preset) {
      seed();
      return;
    }
    appliedPreset.current = preset;
    if (hosts[preset.host]?.online && preset.host !== session.snapshot().host) {
      hostChosen.current = true;
      showDraft(session.selectHost(preset.host));
    }
    // A chat's slot is shown, never remembered as the last folder used.
    showDraft(
      chat
        ? session.showWorkspace(CHAT_DRAFT_SLOT)
        : session.commitWorkspace(preset.workspace ?? ""),
    );
    seed();
    // The start screen reopens on the last project (or chat) the person chose
    // here; its own fallback never overwrites that.
    if (!preset.auto) {
      writeHomeTarget(
        chat
          ? { chat: true }
          : { workspace: preset.workspace ?? "", host: newThreadHost(preset.host) },
      );
    }
    setEnvMode("local");
    setOriginError(null);
    // "or start without a project" leaves the cursor on the heading's picker,
    // as T3 Code does, so the keyboard stays where it was.
    if (focusPickerNext.current) {
      focusPickerNext.current = false;
      requestAnimationFrame(() =>
        document
          .querySelector<HTMLElement>("[data-testid=new-thread-view] [data-draft-project-trigger]")
          ?.focus(),
      );
      return;
    }
    textareaRef.current?.focus();
  }, [open, preset, chat, hosts, draftSession, showDraft, t]);

  const selectedHost = boundHost ? hosts[boundHost] : undefined;
  const hostDetecting = selectedHost?.harnesses_detecting === true;
  const harnessChoices = useMemo(
    () => detectedHarnesses(HARNESSES, hostDetecting ? null : installed, selectedHost?.harnesses),
    [installed, hostDetecting, selectedHost?.harnesses],
  );
  const projects = useProjects((value) => value.projects);
  const hostHome = useProjects((value) => value.home);
  const draftFolder = folderKey(expandHome(workspace, hostHome));
  const draftProject = chat
    ? undefined
    : projects.find((p) => p.host === boundHost && folderKey(p.path) === draftFolder);
  const defaults = useDefaultModels(modelHost);
  const projectsLoading = useProjects((state) => state.loaded === false && !state.failed);
  const pendingProject =
    !manualHost &&
    !chat &&
    projectsLoading &&
    !draftProject &&
    defaults.some((row) => row.scope.startsWith("project:"));
  const available = useMemo(
    () => defaultProviders(harnessChoices, modelState, { agents, probes, probeErrors }),
    [harnessChoices, modelState, agents, probes, probeErrors],
  );
  const agentsLoading = useHarnesses((state) => state.agentsLoading);
  const preference =
    manualHost || !open
      ? null
      : resolveDefault(defaults, draftProject?.id, available, (key) => {
          if (key.startsWith("acp:")) {
            const id = key.slice(4);
            if (probingAgents[id] || agentsLoading) return true;
          } else if (hostDetecting || installed === null) return true;
          return false;
        });
  const harness = preference?.provider?.harness ?? baseHarness;
  const agentId = preference?.provider ? preference.provider.agentId : baseAgent;
  const modelTarget = (nextHarness: HarnessKind, nextAgent: string | null) =>
    `${open ? "open" : "closed"}|${modelHost}|${nextHarness}|${nextAgent ?? ""}`;
  const choice = useModelChoice(harness, agentId, modelTarget(harness, agentId));
  const detected = useHarnessModels(harness, agentId);
  const pendingDefault = pendingProject || preference?.pending;
  const model = pendingDefault ? "" : (preference?.applied?.model ?? choice.model);
  // A saved default must be sent by id just like a pick. Only Auto lets a
  // native CLI resolve its project configuration at launch.
  const modelPicked = choice.picked || !!preference?.applied;
  function chooseModel(next: string, kind = harness, agent = agentId) {
    setManualHost(modelHost);
    setHarness(kind);
    setAgentId(agent);
    choice.pick(next.trim(), modelTarget(kind, agent));
  }
  const selectedAgent = agentId ? agents.find((agent) => agent.id === agentId) : undefined;
  const probe = agentId ? probes[agentId] : undefined;
  const probeError = agentId ? probeErrors[agentId] : undefined;
  const probing = agentId ? probingAgents[agentId] === true : false;
  // Built-in harnesses and configured agents share one picker. A value is a
  // harness kind, or `acp:<instance>` for a local command.
  const harnessValue = harness === "acp" && agentId ? `acp:${agentId}` : harness;

  // If detection settles and the chosen harness is not among those found,
  // move to one that is rather than leave an undetected harness selected.
  const firstChoice = harnessChoices[0];
  // A configured agent whose command is missing is no choice either.
  const agentGone = harness === "acp" && !selectedAgent?.installed;
  // An agent with a fixed folder always runs there, so the daemon refuses it
  // for a chat (which gets a new folder of its own).
  const agentCannotChat = (agent: { working_dir: { kind: string } }) =>
    chat && agent.working_dir.kind === "fixed_path";
  const agentRefused =
    harness === "acp" && selectedAgent !== undefined && agentCannotChat(selectedAgent);
  // Start needs a harness that is actually installed: a detected built-in, or
  // a configured agent whose command was found (and that may run here).
  const harnessReady =
    harness === "acp" ? !agentGone && !agentRefused : harnessChoices.includes(harness);
  // Until a host is bound the view has not chosen a harness yet, so the
  // first host's harness (picked above) is not "missing".
  const harnessMissing =
    boundHost !== "" &&
    harness !== "acp" &&
    harnessChoices.length > 0 &&
    !harnessChoices.includes(harness);
  // With no built-in harness installed, a configured agent that can run here
  // is the choice: the draft starts on it rather than on nothing.
  const firstAgent = agents.find((agent) => agent.installed && !agentCannotChat(agent))?.id;
  const noBuiltIn = installed !== null && !hostDetecting && harnessChoices.length === 0;
  useEffect(() => {
    if (!open) return;
    // Also when the agent in use stops being one (removed, or it cannot
    // start a chat and the draft became one).
    if (
      noBuiltIn &&
      firstAgent &&
      (harness !== "acp" || ((agentGone || agentRefused) && agentId !== firstAgent))
    ) {
      setHarness("acp");
      setAgentId(firstAgent);
      return;
    }
    if (!harnessMissing && !agentGone && !agentRefused) return;
    if (!firstChoice) return;
    setHarness(firstChoice);
    setAgentId(null);
  }, [
    open,
    noBuiltIn,
    harness,
    agentId,
    firstAgent,
    harnessMissing,
    agentGone,
    agentRefused,
    firstChoice,
  ]);

  // The model list comes from the agent's own handshake. Probe once when the
  // picker selects it; the daemon starts the command once and stops it. A
  // device without admin cannot probe, and the failure is remembered so the
  // picker does not retry on every render or selection. One probe at a time.
  useEffect(() => {
    if (!open || !agentId || probes[agentId] || probeErrors[agentId]) return;
    if (probingAgents[agentId] === true) return;
    void probeAcpAgent(agentId);
  }, [open, agentId, probes, probeErrors, probingAgents]);

  // A failed probe falls back to the result the daemon stored in the list.
  const probeFailed = Boolean(probeError) || Boolean(probe?.error);
  const agentModels = acpModelChoices(probe, probeFailed, selectedAgent?.models);
  const modelIds = [
    ...new Set([...detected.map((entry) => entry.id), ...(harness === "acp" ? agentModels : [])]),
  ].filter((id) => !isModelPlaceholder(id));
  // A configured agent that names no models picks its own: it can still be
  // chosen and started, with no model sent (no row stands in for one). Only a
  // read that succeeded proves it; a failed one keeps the search, the error
  // and Refresh.
  const agentPicksModel =
    harness === "acp" &&
    selectedAgent?.installed === true &&
    !probing &&
    modelIds.length === 0 &&
    agentNamesNoModels(catalogs[catalogKey("acp", agentId)], probe);
  const modelStatus = useModelStatus(
    harness,
    harness === "acp" ? agentId : null,
    harness === "acp"
      ? (selectedAgent?.name ?? t("newThread.agent.theAgent"))
      : HARNESS_LABELS[harness],
  );
  // Keep the raw catalogue too: an empty list and unmappable ids lead to
  // different start rules in the ACP adapter.
  const agentModes = acpModeChoices(probe, probeFailed, selectedAgent?.modes);
  const runtimeModeChoices =
    harness === "acp" ? threadModeChoices("acp", agentModes) : threadModeChoices(harness);
  // Only a pick belongs to the draft. A fallback is specific to this
  // catalogue, which can change on a probe, reconnect or harness switch.
  const preferredMode = pickedMode ?? threadSettings.defaultPermissionMode;
  const offered = runtimeModeChoices.some((choice) => choice.value === preferredMode);
  // A saved start is replayed verbatim, even after a change of default.
  const fixedMode =
    activeStart?.mode ??
    (savedStart ? (savedStart.input.runtimeMode ?? "approval_required") : null);
  const newAgentStart = !fixedMode && harness === "acp";
  const waitingForModes = newAgentStart && !offered && !probe && !probeFailed;
  // With no catalogue a fresh session can request Approval required (no
  // mode change). With a nonempty catalogue the daemon requires a match.
  const incompatibleModes =
    newAgentStart && !waitingForModes && agentModes.length > 0 && runtimeModeChoices.length === 0;
  const uncheckedModes = newAgentStart && probeFailed && agentModes.length === 0;
  const modeBlock = waitingForModes
    ? t("newThread.checkingModes")
    : incompatibleModes
      ? t("newThread.noCompatibleMode")
      : null;
  const runtimeMode =
    fixedMode ??
    (offered || waitingForModes
      ? preferredMode
      : (runtimeModeChoices[0]?.value ?? "approval_required"));
  const modeNote =
    modeBlock ??
    (uncheckedModes
      ? t("newThread.uncheckedModes", { actual: modeLabel(runtimeMode) })
      : !fixedMode && runtimeMode !== preferredMode
        ? t(runtimeModeChoices.length ? "newThread.modeFallback" : "newThread.agentMode", {
            requested: modeLabel(preferredMode),
            actual: modeLabel(runtimeMode),
          })
        : null);
  // The levels come from the chosen model as the harness listed it. A
  // configured agent's probe names the levels of its session's default model
  // only.
  const modelEfforts = modelEffortsOf(detectedModel(detected, model.trim()));
  const agentEfforts =
    harness === "acp" && isDefaultModelChoice(model, detected)
      ? acpEffortChoices(probe, probeFailed, selectedAgent?.efforts)
      : undefined;
  const efforts = threadEffortChoices(harness, undefined, modelEfforts, agentEfforts);
  // The level starts on the one the chosen model reports as its default.
  const [reasoningEffort, setReasoningEffort, effortPicked] = useEffortChoice(
    efforts,
    detectedModel(detected, model.trim())?.default_effort ?? null,
  );
  const effortKey = efforts.join(",");
  // biome-ignore lint/correctness/useExhaustiveDependencies: a new set of levels is a new model or harness, whose fast tier is its own.
  useEffect(() => {
    setFast(false);
  }, [effortKey]);
  // Fast belongs to the chosen model: the threads on this host are the only
  // per-model answers this device has, so an unknown model shows no switch.
  const fastAvailable = newThreadFastSupported(harness, boundHost, model, threadValues);
  useEffect(() => {
    if (!fastAvailable) setFast(false);
  }, [fastAvailable]);
  // A fixed working directory is where the agent runs, whatever the project:
  // show it and use it.
  const fixedWorkspace =
    harness === "acp" && selectedAgent?.working_dir.kind === "fixed_path"
      ? selectedAgent.working_dir.path
      : null;
  const effectiveWorkspace = fixedWorkspace ?? workspace;
  // A worktree needs a repository, so it is offered only for a registered git
  // project on this host. The daemon still checks again.

  const workspacePath = expandHome(effectiveWorkspace, hostHome);
  const project = chat
    ? undefined
    : projects.find(
        (candidate) =>
          candidate.host === boundHost && folderKey(candidate.path) === folderKey(workspacePath),
      );
  const projectsHere =
    chat || fixedWorkspace !== null
      ? []
      : projects.filter((candidate) => {
          if (candidate.host !== boundHost) return false;
          // The daemon resolves the folder to its repository's top level, so a
          // subfolder of a registered project is a valid place to start one too.
          const projectPath = folderKey(candidate.path);
          const folder = folderKey(workspacePath);
          return folder === projectPath || folder.startsWith(`${projectPath}/`);
        });
  const gitProject = projectsHere.some((candidate) => candidate.git);
  useEffect(() => {
    if (!gitProject) {
      setEnvMode("local");
    }
  }, [gitProject]);
  const worktree = pull !== undefined || (gitProject && envMode === "worktree");
  // The project's other repositories and folders (ADR-278); the innermost
  // project's, as the daemon reads it.
  const draftFolders = useDraftFolders({
    client: clientFor(preset?.machine ?? getState().focus),
    project: projectsHere.reduce<(typeof projectsHere)[number] | undefined>(
      (inner, candidate) =>
        inner && inner.path.length >= candidate.path.length ? inner : candidate,
      undefined,
    ),
    // PR starts check out just the repository at the reviewed commit.
    worktree: worktree && !pull,
    disabled: starting,
  });
  const offline = connection !== "online";
  // The draft keeps the pull request on a computer that cannot start on one,
  // and does not start: without it, the agent would work in the project's own
  // checkout.
  const pullBlock =
    pull && !offline && machineRef(preset?.machine)?.client.prActions !== true
      ? t("newThread.pull.unsupported", { number: pull.number })
      : null;
  // One tray per host and draft slot, like the text: uploads made for one
  // daemon or project never travel to another.
  // Switching computers can render the previous draft until the host effect
  // rebinds it. Never resume that tray against the newly focused client.
  // Another one can go by the same host name, so the slot's owner counts, too.
  const isOwnSlot = newThreadHost(boundHost) === slotHost;
  const canAttach = open && !offline && hostEligible(boundHost) && isOwnSlot;
  const attachments = useAttachmentDrafts(newThreadTrayKey(slotHost, workspace), {
    enabled: canAttach,
    disabledReason: offline ? t("newThread.reconnectToAttach") : t("newThread.pickHostFirst"),
  });

  useAttachShortcut(attachments.openPicker, open);
  // A window capture (ADR-154) goes to this draft while it is open. One
  // waiting on the chooser takes it only once the draft shows the picked
  // project's own host and folder, never the placeholder of its first render.
  const captureReady =
    boundHost !== "" &&
    (preset === null ||
      (boundHost === preset.host &&
        workspace === (normalizeWorkspace(presetWorkspace ?? "") || DEFAULT_NEW_THREAD_WORKSPACE)));
  useCaptureSlot(
    newThreadTrayKey(slotHost, workspace),
    boundHost,
    open,
    canAttach,
    offline ? t("newThread.reconnectToAttach") : t("newThread.pickHostFirst"),
    {
      selection: preset,
      ready: captureReady,
      slotHost,
      workspace,
    },
  );
  // Files dragged onto the draft attach, as in a thread's composer. Dropped
  // folders/Windows paths translate to WSL paths when targeting a WSL host.
  const boundHostWslDistro = wslDistroFromPlatform(selectedHost?.platform);
  const fileDrop = useFileDrop(canAttach, attachments.addFiles, {
    onRefused: attachments.refuseFiles,
    wslDistro: boundHostWslDistro,
    onDropPaths: (paths) => {
      const joined = paths.join(" ");
      updatePrompt(prompt ? `${prompt.trimEnd()} ${joined}` : joined);
    },
  });

  const rootRef = useRef<HTMLFieldSetElement | null>(null);
  const [hostPickerOpen, setHostPickerOpen] = useState(false);
  // Chips and the stash belong to the draft's slot, like its text.
  const draftRefsKey = referencesKey("new-thread", slotHost, workspace);
  const references = useSyncExternalStore(
    // The same function each time: the last one that leaves lets go of an empty list.
    useCallback((listener) => subscribeReferences(draftRefsKey, listener), [draftRefsKey]),
    () => readReferences(draftRefsKey),
    () => readReferences(draftRefsKey),
  );
  const setReferences = useCallback(
    (next: ComposerReference[]) => writeReferences(draftRefsKey, next),
    [draftRefsKey],
  );
  const draftStashKey = slotHost ? stashKey("new-thread", slotHost, workspace) : null;
  const stashes = useStashes(draftStashKey);
  const filesTarget = useMemo(
    () => (!boundHost || chat ? null : { host: boundHost, workspace: workspacePath }),
    [boundHost, chat, workspacePath],
  );
  const commandAgent = harness === "acp" ? agentId : null;
  const commandTarget = useMemo(
    () =>
      boundHost
        ? {
            host: boundHost,
            harness,
            agentId: commandAgent,
            workspace: chat ? null : workspacePath,
            threadId: null,
          }
        : null,
    [boundHost, harness, commandAgent, chat, workspacePath],
  );
  const updatePrompt = (value: string) => {
    showText(value);
    draftSession().setText(value);
  };
  const editor = useComposerEditor({
    box,
    onTextChange: updatePrompt,
    inputRef: textareaRef,
    prompts: () => {
      const state = getState();
      return draftPrompts(
        Object.values(state.threads),
        state.logs,
        boundHost,
        chat ? null : workspacePath,
      );
    },
    undo: {
      key: JSON.stringify(["new", slotHost, workspace]),
      host: boundHost,
      computer: preset?.machine ?? getState().focus ?? LOCAL_MACHINE,
    },
    menusEnabled: !offline && Boolean(boundHost),
    isPhone,
    listId: "new-thread-menu",
    workspace: filesTarget,
    commandTarget,
    actions: NO_ACTIONS,
    currentThreadId: null,
    references,
    onReferencesChange: setReferences,
    attachments,
    onSubmit: () => void submit(),
    onStash: () => toggleStash(),
    onBackground: () => void submit({ background: true }),
    dropRoot: rootRef,
  });
  // Another slot is another draft: recall starts over there.
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs when the slot changes.
  useEffect(() => {
    editor.reset();
  }, [boundHost, workspace, editor.reset]);

  // The front's computer may have just changed with this draft: a link's model
  // is looked up in this computer's list only, never the last one's.
  const linkModels = useModels((value) =>
    listProgress(harness, harness === "acp" ? agentId : null, value),
  );
  // A prompt link the person reviewed fills this draft in; Start stays theirs.
  useAcceptedPromptLink({
    target: preset,
    ready: open && captureReady && !starting && savedStart === null,
    text: prompt,
    setText: (value) => {
      editor.reset();
      updatePrompt(value);
    },
    harness,
    harnesses: harnessChoices,
    harnessesKnown: harnessRows !== null && !hostDetecting,
    harnessReady,
    setHarness: (next) => {
      setManualHost(modelHost);
      setHarness(next);
      setAgentId(null);
    },
    models: linkModels === "settled" || linkModels === "detecting" ? detected : NO_LINK_MODELS,
    modelsKnown: linkModels === "settled" || linkModels === "absent",
    pickedModel: choice.picked ? model : null,
    setModel: (next) => chooseModel(next),
  });

  // Leaving the draft (Back, navigating, Escape) keeps its attachments, like
  // its text: they come back with the draft, even after a reload (ADR-075).
  // Only a finished start or a removal empties a tray.

  // The start screen chose this draft's project for its host. When the
  // daemon's host changes under it (not a host the person picked), that
  // folder means nothing there: close, and the start screen picks again from
  // that host's own projects. The draft's attachments stay saved under the old
  // host, like its text, and come back when it is opened there (ADR-075).
  useEffect(() => {
    if (!open || !preset?.auto || hostChosen.current) return;
    if (boundHost === "" || boundHost === preset.host) return;
    closeNewThread();
  }, [open, preset, boundHost]);

  // Straight into typing, like T3: once the chooser has closed (its modal
  // keeps the page inert while it animates out, and then returns focus to
  // where it was opened), the task box takes focus. A few tries cover the
  // exit animation; nothing is taken from a field the person moved to.
  useEffect(() => {
    if (!open || chooserOpen || !preset) return;
    const box = textareaRef.current;
    if (!box) return;
    const timers = [0, 60, 180, 360].map((delay) =>
      window.setTimeout(() => {
        const active = document.activeElement;
        if (active === box) return;
        // Inside the draft, a field or the heading's picker keeps the cursor
        // (the person, or "or start without a project", put it there). A
        // button the closing chooser handed focus back to does not.
        if (
          active instanceof HTMLElement &&
          active.closest("[data-testid=new-thread-view]") &&
          (active.isContentEditable ||
            active.matches("input, textarea, select, [data-draft-project-trigger]"))
        )
          return;
        // A field the person is already typing in elsewhere keeps the cursor.
        if (editableOutsideDraft()) return;
        box.focus();
      }, delay),
    );
    // Once the person clicks or types anywhere (the model panel, say, which
    // renders outside the view), the cursor is theirs: stop putting it back.
    const stop = () => {
      for (const timer of timers) window.clearTimeout(timer);
    };
    document.addEventListener("pointerdown", stop, true);
    document.addEventListener("keydown", stop, true);
    return () => {
      stop();
      document.removeEventListener("pointerdown", stop, true);
      document.removeEventListener("keydown", stop, true);
    };
  }, [open, chooserOpen, preset]);

  // Escape leaves the draft (its text stays saved), unless a popup or the
  // chooser is on top: those handle Escape themselves first.
  useEffect(() => {
    if (!open || home) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      if (document.querySelector("[role=dialog], [role=listbox], [role=menu]")) return;
      closeNewThread();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, home]);
  useBackLayer(open && !home, closeNewThread);

  const target = (): string => (chat ? "" : (fixedWorkspace ?? workspace));
  // A saved start is sent again exactly as it was saved, so the draft's
  // current chips (a failed or swept one, an upload still running) do not
  // gate it; they gate only a fresh start.
  const disabledReason =
    (savedStart ? null : attachments.blockedReason) ??
    modeBlock ??
    (savedStart ? null : pullBlock) ??
    (offline
      ? t("newThread.reconnectToStart")
      : !boundHost || !hostEligible(boundHost)
        ? t("newThread.noHostAvailable")
        : savedStart
          ? null
          : !harnessReady
            ? installed === null || hostDetecting
              ? t("newThread.detectingHarnesses")
              : t("newThread.installHarnessFirst")
            : !preset
              ? t("newThread.chooseFirst")
              : pendingDefault
                ? t("common:models.refreshing")
                : !model.trim() && !agentPicksModel
                  ? t("common:models.chooseFirst")
                  : !prompt.trim() &&
                      attachments.attachments.length === 0 &&
                      references.length === 0
                    ? t("newThread.describeFirst")
                    : null);
  const canStart = !starting && disabledReason === null;
  // What a press of a Start button is for: the draft that was there as it began, where
  // it was to run, by which agent and with which permissions. A probe can change the
  // last, and another device the folder an agent is fixed to.
  const startPress = JSON.stringify([
    [slotHost, workspace, effectiveWorkspace, preset?.machine, savedStart?.startId],
    [worktree, fromOrigin, pull],
    [harness, agentId, runtimeMode],
  ]);

  /**
   * Sends one start and settles the draft when the daemon answers. A start
   * that is already running in this window is joined, not sent twice.
   */
  const runStart = useCallback(
    async (
      pending: PendingDraftStart | null,
      input: PendingDraftStart["input"] & Pick<PendingDraftStart, "sentTo">,
      key: string,
    ) => {
      setActiveStart({ id: key, mode: input.runtimeMode ?? "approval_required" });
      setOriginError(null);
      const result = await startThread({
        ...input,
        ...(pending ? { startId: pending.startId } : {}),
        fromDraft: true,
      });
      if (pending) clearPendingDraftStart(pending);
      setActiveStart((current) => (current?.id === key ? null : current));
      return result;
    },
    [],
  );

  /**
   * The draft comes back in the place of a recalled prompt that was started,
   * unless the person recalled another one since: `historyIndex` is where
   * recall stood at the press.
   */
  const showAfterStart = useCallback(
    (historyIndex: number) => {
      if (historyIndex < 0 || history.current.index !== historyIndex) return;
      showText(sessionRef.current?.snapshot().text ?? "");
    },
    [history, showText],
  );

  /**
   * The daemon took this start: exactly what it sent leaves its slot. Newer
   * text, and chips and files added while it ran, stay.
   */
  const settleStarted = useCallback(
    (sent: Omit<PendingDraftStart, "startId" | "at">, historyIndex = -1) => {
      const { submission, input } = sent;
      takeSent(slotOf(submission), sentDraft(sent)).receipt.safe();
      showAfterStart(historyIndex);
      if (!input.chat) drafts.writeLastWorkspace(slotHostOf(submission), submission.workspace);
    },
    [showAfterStart],
  );

  /**
   * Sends a saved start again under its own start id, which the daemon runs
   * at most once: it answers with the thread that start made, or its refusal.
   */
  const resendSaved = useCallback(
    async (pending: PendingDraftStart) => {
      setSavedStart(null);
      // An older build did not note who got it: then it is only looked for.
      const again = { ...pending.input, sentTo: pending.sentTo ?? "" };
      const result = await runStart(pending, again, pending.startId);
      if (result.ok) settleStarted(pending);
      else if (result.error.code === "origin_unavailable") setOriginError(result.error);
    },
    [runStart, settleStarted],
  );

  // A start saved for the slot on screen has not answered yet. One this
  // window is still running is joined, so Start stays busy. Any other (sent
  // before a reload, or from another tab) is only shown: Start sends it
  // again, never the open itself.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `takenOver` says that one came to the slot.
  useEffect(() => {
    if (!open || !slotHost) return;
    const pending = readPendingDraftStart(slotHost, workspace);
    if (pending && startRunning(pending.startId)) {
      setSavedStart(null);
      void resendSaved(pending);
      return;
    }
    setSavedStart(pending);
  }, [open, slotHost, workspace, resendSaved, takenOver]);

  const submit = async (options: { fromOrigin?: boolean; background?: boolean } = {}) => {
    if (starting) return;
    // Before the computer's first answer the button is off, and so are the keys.
    if (clientFor(preset?.machine ?? getState().focus)?.history === "") return;
    if (savedStart) {
      // Sent again exactly as saved: the draft's current chips do not gate it.
      await resendSaved(savedStart);
      return;
    }
    if (modeBlock !== null || pullBlock !== null || attachments.blockedReason) return;
    if (!preset) return;
    // Cmd+Enter with no host yet: nothing has been committed or saved.
    const session = draftSession();
    const draft = session.submission(target() || CHAT_DRAFT_SLOT);
    if (!draft || !hostEligible(draft.host)) return;
    if (pendingDefault || (!model.trim() && !agentPicksModel)) return;
    // Send what is on screen. A recalled prompt is shown without touching the
    // slot's draft (recall never writes it), so the slot keeps the person's
    // in-progress text and a successful start must not clear it.
    const historyIndex = box.history.current.index;
    const recalled = historyIndex >= 0;
    const typed = recalled ? prompt : draft.text;
    const submission: PendingDraftStart["submission"] = recalled
      ? { ...draft, text: typed, keepDraft: true }
      : draft;
    if (!typed.trim() && attachments.attachments.length === 0 && references.length === 0) return;
    // The press's snapshot: the slot (`draft`, above) and the tray's chips,
    // confirmed with the daemon (awaited: a draft left idle past the recheck
    // window has not rendered since) and narrowed to the chips still there.
    // A second press while it checks is ignored.
    if (preparing.current) return;
    preparing.current = true;
    const moves = slotMoves(slotOf(draft));
    const pressedReferences = readSlot(slotOf(draft)).draft.references;
    const pressedMark = drafts.slots.mark(slotOf(draft));
    let sent: Awaited<ReturnType<typeof attachments.prepareSubmit>>;
    let worktreeRequest: WorktreeRequest | null = null;
    try {
      sent = await attachments.prepareSubmit();
      if (sent !== null && pull) {
        worktreeRequest = true;
      } else if (sent !== null && worktree) {
        worktreeRequest = await draftFolders.request();
        // The project's folders could not be read, and a notice says so.
        if (worktreeRequest === null) return;
      }
    } finally {
      preparing.current = false;
    }
    if (sent === null) return;
    // The person put another draft in its place meanwhile: the words from the
    // press and the files there now are of two.
    if (slotMoves(slotOf(draft)) !== moves) return;
    // Nor may another computer have taken the place of the one it was written for: it can
    // go by the same name, and the start would be bound to it from here on (ADR-323).
    const computer = clientFor(preset.machine ?? getState().focus);
    if (computer && !mayGoTo(slotHostOf(draft), computer)) {
      pushToast({ variant: "info", title: t("newThread.otherComputer") });
      return;
    }
    // A pull request's words belong to its worktree. When another window
    // changed the draft, what is on screen may be about another one.
    if (pull && !isAsLoaded(slotOf(draft))) {
      pushToast({ variant: "info", title: t("composer:stash.changed") });
      return;
    }
    // The slot's chips as they are now, not as the press rendered them: one
    // added during the check goes with this start (and leaves the draft with
    // it), one removed during it stays out. No chip looks sent without being sent.
    // Words typed since the press begin another task, and so does a chip added.
    const sentReferences = chipsToSend(
      pressedReferences,
      readSlot(slotOf(draft)).draft.references,
      drafts.slots.mark(slotOf(draft)) !== pressedMark,
    );
    if (!typed.trim() && sent.attachments.length === 0 && sentReferences.length === 0) return;
    const origin = options.fromOrigin ?? fromOrigin;
    const input: PendingDraftStart["input"] = {
      host: draft.host,
      harness,
      agentId: harness === "acp" ? agentId : null,
      // A fixed directory replaces the thread workspace: the thread row and
      // Files/Changes must name where the agent really runs. A chat's folder
      // is made by the daemon.
      workspacePath: chat ? "" : (fixedWorkspace ?? draft.workspace),
      ...(fixedWorkspace ? { fixedWorkspace: true } : {}),
      // The computer this draft is bound to (ADR-134): the start goes to its
      // client, and is refused if the draft moved since the press.
      ...(preset.machine ? { machine: preset.machine } : {}),
      // **New thread in group** (ADR-145): it joins the group when it starts.
      ...(draftGroup ? { group: draftGroup } : {}),
      // Only what the person picked is sent; an untouched form leaves the
      // model and level to the harness's own configuration (see
      // `modelToSend`), as does an agent that names no models.
      model:
        agentPicksModel && !model.trim()
          ? HARNESS_DEFAULT_MODEL
          : modelToSend(
              model,
              modelPicked,
              isNativeList(catalogs[catalogKey(harness, harness === "acp" ? agentId : null)]),
            ),
      // Chips go along as plain lines after the text (ADR-119).
      prompt: trimMessage(composerMessage(trimMessage(typed), sentReferences)),
      attachments: sent.attachments,
      runtimeMode,
      reasoningEffort: effortPicked ? reasoningEffort : null,
      fast,
      // The daemon names the worktree's branch.
      worktree: worktreeRequest,
      startFromOrigin: worktree && !pull && origin,
      ...(pull ? { pull } : {}),
      chat,
    };
    const start = {
      input,
      submission,
      ...(pickedMode ? { pickedMode } : {}),
      attachmentKeys: sent.keys,
      references: sentReferences,
    };
    if (options.background) {
      await startInBackground(start, historyIndex);
      return;
    }
    // Saved with the draft's slot before it is sent, so a lost answer is
    // asked for again under the same id instead of starting twice.
    const pending: PendingDraftStart | null = startIdsOn(preset.machine ?? null)
      ? {
          ...start,
          startId: newStartId(),
          at: Date.now(),
          ...(computer?.history === undefined ? {} : { sentTo: computer.history }),
        }
      : null;
    if (pending) writePendingDraftStart(pending);
    const result = await runStart(pending, input, pending?.startId ?? "local");
    if (result.ok) {
      settleStarted(start, historyIndex);
      return;
    }
    if (result.error.code === "origin_unavailable") setOriginError(result.error);
  };

  /**
   * T3's "start in background": the thread starts while the draft is cleared
   * for the next task, keeping the project, host, harness, workspace mode and
   * branch. The start keeps its client start id (ADR-062), so while this
   * window is open a lost answer is asked again (by `startThread`) rather than
   * starting twice. It is not saved with the slot, which stays free for the
   * next draft: after a reload before the answer, a thread that started still
   * shows in the sidebar, but a refusal is not put back. A refusal this window
   * hears gives the whole draft back (`returnDraft`).
   */
  const startInBackground = async (
    start: Omit<PendingDraftStart, "startId" | "at">,
    historyIndex: number,
  ) => {
    const { input, submission } = start;
    const slot = slotOf(submission);
    const sent = takeSent(slot, sentDraft(start));
    if (!input.chat) drafts.writeLastWorkspace(slotHostOf(submission), submission.workspace);
    showAfterStart(historyIndex);
    // The next task starts where this one did, not in the project's checkout.
    if (input.pull && onScreen(slot) && !isSlotOccupied(slot)) {
      sessionRef.current?.setPull(input.pull);
      setPull(input.pull);
    }
    textareaRef.current?.focus();
    const result = await startThread({ ...input, fromDraft: true, background: true });
    const title = draftTitle(sent);
    if (result.ok) {
      sent.receipt.safe();
      pushToast({ variant: "info", title: t("newThread.startedInBackground", { title }) });
      return;
    }
    const stashed = { title, shortcut: shortcutText("composer.stash") };
    if (!returnDraft(slot, sent, t("newThread.backgroundStashed", stashed))) return;
    if (!onScreen(slot)) {
      pushToast({ variant: "info", title: t("newThread.backgroundReturned", { title }) });
    } else if (result.error.code === "origin_unavailable") {
      // The refused prompt is back in the box, so the offer to start it from
      // the local branch starts this prompt, as it does after a plain Start.
      setOriginError(result.error);
    }
  };

  const sayNotStashed = (key: string, uploading = false) => {
    const full = readStashes(key).length >= MAX_STASHES;
    pushToast({
      variant: "error",
      title: uploading
        ? t("composer:stash.files")
        : full
          ? t("composer:stash.full", { count: MAX_STASHES })
          : t("composer:stash.failed"),
    });
  };

  /**
   * Cmd/Ctrl+S: puts the draft's text, files and chips aside, or brings them
   * back into an empty draft (T3 Code's prompt stash).
   */
  const toggleStash = () => {
    if (!draftStashKey || starting) return;
    const session = draftSession();
    if (box.history.current.index >= 0) {
      // A recalled prompt is on screen, not the draft: stash the recalled
      // text alone. The draft recall preserved in the slot comes back whole.
      const recalled = { text: prompt, attachments: [], references: [], at: Date.now() };
      if (pushStash(draftStashKey, recalled)) showText(session.snapshot().text);
      else sayNotStashed(draftStashKey);
      return;
    }
    const slot = newThreadSlot(slotHost, workspace);
    const { draft, keys } = readSlot(slot);
    if (!isAsLoaded(slot)) {
      // Another window changed the draft. An empty box, or one with a pull
      // request only, shows it; one with something takes its place, once the
      // stash has what is on screen.
      const {
        host: _host,
        slotHost: _slotHost,
        workspace: _workspace,
        ...words
      } = session.snapshot();
      const { attachments, references } = draft;
      const mine = { ...words, attachments, references, at: Date.now() };
      const uploading = keys.length > attachments.length;
      if (!isOccupied({ ...mine, attachments: keys }, mine)) {
        openSlot(slot);
        showDraft(session.reloadSlot());
      } else if (uploading || !pushStash(draftStashKey, mine)) {
        sayNotStashed(draftStashKey, uploading);
      } else {
        session.setText(words.text);
        keepShown(slot);
        takeDraft(slot, readSlot(slot))?.receipt.safe();
      }
      return;
    }
    const action = stashAction({ ...draft, attachments: keys }, readStashes(draftStashKey).length);
    if (action === "none") return;
    if (action === "stash") {
      if (!setAside(slot)) sayNotStashed(draftStashKey, keys.length > draft.attachments.length);
      return;
    }
    const saved = bringBack(slot);
    if (saved === "stays") sayNotStashed(draftStashKey);
    if (saved === null || saved === "stays") return;
    requestAnimationFrame(() => {
      const element = textareaRef.current;
      if (!element) return;
      element.focus();
      element.setSelectionRange(saved.text.length, saved.text.length);
    });
  };

  // The picker chords, while this draft is what is on screen.
  useComposerPicker(DRAFT_PICKERS, open && !chooserOpen, (picker) => {
    if (picker === "host") {
      if (onlineHosts.length === 0) return false;
      setHostPickerOpen(true);
      return true;
    }
    // Where the agent works is locked while a start runs, keys too.
    if (picker === "workspaceMode") {
      if (!gitProject || pull || starting) return false;
      setEnvMode((current) => (current === "local" ? "worktree" : "local"));
      setOriginError(null);
      return true;
    }
    if (picker === "branch") {
      if (!gitProject || pull || starting) return false;
      setEnvMode("worktree");
      requestAnimationFrame(() => document.getElementById("new-thread-worktree-branch")?.focus());
      return true;
    }
    // The model and effort pickers answer through `ModelSelector`.
    return false;
  });

  // The desktop composer docks to the bottom while its start runs, as T3
  // Code's does when a message is sent; a failed start brings the heading back.
  const docked = starting && !isPhone;
  const dockRef = useDockTransition(docked);

  // The phone's controls row scrolls sideways when it is wider than its
  // room (a 320 px screen). It says so: its trailing edge fades while more
  // is hidden there (phone.css), and stops fading at the end.
  useEffect(() => {
    const row = controlsRef.current;
    if (!open || !isPhone || !row) return;
    const update = () => {
      const overflow = row.scrollWidth > row.clientWidth + 1;
      row.toggleAttribute("data-overflow", overflow);
      row.toggleAttribute(
        "data-at-end",
        overflow && row.scrollLeft + row.clientWidth >= row.scrollWidth - 1,
      );
    };
    update();
    row.addEventListener("scroll", update, { passive: true });
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(update);
    observer?.observe(row);
    for (const child of row.children) observer?.observe(child);
    return () => {
      row.removeEventListener("scroll", update);
      observer?.disconnect();
    };
  }, [open, isPhone]);

  // A refused start's notice can land out of sight: in the phone's scroll
  // area, or under a tall desktop composer in a short window. Bring its
  // Retry / Start from local branch into view. On a desktop it waits for the
  // composer's slide back from the dock (200 ms) to end, so it scrolls to
  // where the actions come to rest. Scrolling moves no focus: the cursor
  // stays in the box, as after any start (T3 keeps focus in its composer).
  useEffect(() => {
    if (!originError) return;
    const timer = window.setTimeout(
      () => originActionsRef.current?.scrollIntoView?.({ block: "nearest" }),
      isPhone ? 0 : 260,
    );
    return () => window.clearTimeout(timer);
  }, [originError, isPhone]);

  // The box grows with its text, from two lines to about nine, as T3's does.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `prompt` is what changes the height.
  useLayoutEffect(() => {
    const element = textareaRef.current;
    if (element) fitDraftBox(element, isPhone);
  }, [prompt, open, isPhone]);
  // A narrower or wider box wraps the same text into more or fewer lines, so
  // a width change measures it again. Only the width counts: the height this
  // sets must not set it off again.
  useEffect(() => {
    const element = textareaRef.current;
    if (!open || !element || typeof ResizeObserver === "undefined") return;
    let width = element.clientWidth;
    const observer = new ResizeObserver(() => {
      if (element.clientWidth === width) return;
      width = element.clientWidth;
      fitDraftBox(element, isPhone);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, [open, isPhone]);

  if (!open) return null;

  const title = chat ? t("newThread.chatTitle") : t("newThread.title");
  const targetName = chat
    ? t("newThread.chooser.noProject")
    : preset
      ? (project?.name ?? projectName(effectiveWorkspace))
      : t("newThread.chooseProject");
  const shownPath = shortPath(effectiveWorkspace, hostHome);
  const hostOptions = localOnlyHostOptions(
    onlineHosts,
    localHostId,
    t("newThread.hostLocalOnly"),
    computerName,
  );

  // The host starts the row under the composer, as T3 Code's machine picker.
  const hostChip =
    onlineHosts.length > 0 ? (
      <CompactPicker
        kind="host"
        label={t("fields.host")}
        placeholder={t("fields.noOnlineHosts")}
        value={host}
        groups={[{ key: "hosts", label: t("fields.host"), options: hostOptions }]}
        side="top"
        align="start"
        open={hostPickerOpen}
        onOpenChange={setHostPickerOpen}
        triggerClassName="q-model"
        {...machineTrigger(isPhone, t)}
        onChange={(value) => {
          if (value === "") return;
          const nextHost = hosts[value];
          const nextHarness = detectedHarnesses(HARNESSES, installed, nextHost?.harnesses)[0];
          // Reselecting the bound host changes nothing: the harness and
          // model chosen there must survive it.
          const hostChanged = value !== boundHost;
          hostChosen.current = true;
          showDraft(draftSession().selectHost(value));
          if (nextHarness && harness !== "acp" && hostChanged) {
            setHarness(nextHarness);
            setAgentId(null);
          }
        }}
      />
    ) : null;

  // Every detected harness and configured agent, with its models, for the
  // picker's rail. The chosen one's list includes what a probe from this
  // device found; the others show what the daemon has listed.
  const providers: ModelProvider[] = [
    ...harnessChoices.map((kind): ModelProvider => {
      const list = kind === harness ? detected : (catalogs[catalogKey(kind)]?.models ?? []);
      const ids = kind === harness ? modelIds : list.map((entry) => entry.id);
      return {
        key: kind,
        harness: kind,
        label: HARNESS_LABELS[kind],
        groups: [{ key: "harness", label: "", options: modelOptions(ids, list) }],
        loading: isDetecting(kind, null),
        status: <ModelStatus harness={kind} name={HARNESS_LABELS[kind]} quietWhileDetecting />,
      };
    }),
    ...agents.map((agent): ModelProvider => {
      const key = `acp:${agent.id}`;
      const list = catalogs[catalogKey("acp", agent.id)]?.models ?? [];
      const agentProbe = probes[agent.id];
      const failed = Boolean(probeErrors[agent.id]) || Boolean(agentProbe?.error);
      const ids = [
        ...new Set([
          ...list.map((entry) => entry.id),
          ...acpModelChoices(agentProbe, failed, agent.models),
        ]),
      ];
      const disabledHint = !agent.installed
        ? t("composer:picker.notInstalled", { name: agent.name })
        : agentCannotChat(agent)
          ? t("newThread.agentFixedNoChat")
          : undefined;
      const options = modelOptions(ids, list);
      // Its handshake names its models: placeholder rows while it is read.
      const loading =
        agent.installed && (probingAgents[agent.id] === true || isDetecting("acp", agent.id));
      return {
        key,
        harness: "acp",
        label: agent.name,
        groups: [{ key: "harness", label: "", options }],
        ...(disabledHint ? { disabled: true, disabledHint } : {}),
        loading,
        ...(agent.installed &&
        !loading &&
        options.length === 0 &&
        agentNamesNoModels(catalogs[catalogKey("acp", agent.id)], agentProbe)
          ? { picksOwnModel: t("newThread.agent.picksOwnModel", { name: agent.name }) }
          : {
              status: (
                <ModelStatus
                  harness="acp"
                  agentId={agent.id}
                  name={agent.name}
                  quietWhileDetecting
                />
              ),
            }),
      };
    }),
  ];

  // The permission mode. T3 Code shows a draft's in the row under the
  // composer; a phone keeps it beside the model, as in a thread's composer.
  const permission = incompatibleModes ? null : (
    <PermissionPicker
      allowReselect
      modes={runtimeModeChoices}
      value={runtimeMode}
      disabled={fixedMode !== null || waitingForModes || uncheckedModes}
      onChange={(mode) => {
        draftSession().pickMode(mode);
        setPickedMode(mode);
      }}
      // Quiet unless it differs from the mode new threads start in, as in
      // a thread's composer.
      showLabel={runtimeMode !== threadSettings.defaultPermissionMode && !(isPhone && modeNote)}
    />
  );

  // T3 Code's one model control (the harness, its model, the reasoning level
  // and the speed tier), at the composer's trailing edge before Send.
  const controls = (
    <div
      ref={controlsRef}
      className={cn(
        "q-tctrls",
        // One row on a phone that scrolls sideways, so the box keeps its height
        // and Start stays in thumb reach.
        isPhone && "flex-1 overflow-x-auto [scrollbar-width:none] [&>*]:shrink-0",
      )}
    >
      <ModelSelector
        label={t("fields.model")}
        placeholder={
          agentPicksModel
            ? t("newThread.agent.agentPicks")
            : providers.length > 0
              ? t("common:models.choose")
              : t("newThread.noHarness")
        }
        // While the harnesses are read (or initial daemon CLI detection is
        // still running in the background, ADR-178), a skeleton stands in for
        // the model instead of flashing "No harness".
        loading={installed === null || hostDetecting}
        providers={providers}
        // With no harness installed there is nothing to choose.
        disabled={providers.length === 0}
        provider={harnessValue}
        value={model}
        onPick={(key, next) => {
          if (key.startsWith("acp:")) chooseModel(next, "acp", key.slice(4));
          else chooseModel(next, key as HarnessKind, null);
        }}
        defaultActions={
          available.some((p) => p.key === harnessValue && p.ids.includes(model)) &&
          !isModelPlaceholder(model) &&
          boundHost ? (
            <div className="flex shrink-0 flex-wrap gap-1 border-t border-border p-1.5">
              {(
                [
                  "primary",
                  ...(draftProject?.id ? [`project:${draftProject.id}` as const] : []),
                ] as const
              ).map((scope) => {
                const active = defaults.some(
                  (row) =>
                    row.scope === scope && row.provider === harnessValue && row.model === model,
                );
                const name =
                  scope === "primary" ? (computerName ?? selectedHost?.name) : draftProject?.name;
                const Icon = scope === "primary" ? MonitorIcon : FolderIcon;
                return (
                  <Button
                    key={scope}
                    size="sm"
                    variant={active ? "secondary" : "ghost"}
                    className="min-w-0 max-w-full"
                    aria-pressed={active}
                    onClick={() => {
                      chooseModel(model);
                      setDefaultModel(
                        modelHost,
                        scope,
                        active ? null : { provider: harnessValue, model },
                      );
                    }}
                  >
                    <Icon aria-hidden className="size-3.5 shrink-0" />
                    <span className="truncate">
                      {t(active ? "composer:picker.clearDefault" : "composer:picker.setDefault", {
                        name,
                      })}
                    </span>
                  </Button>
                );
              })}
            </div>
          ) : null
        }
        onBrowse={(key) => {
          // A configured agent names its models in its handshake: probe it
          // once when its tab opens, as choosing it would.
          if (!key.startsWith("acp:")) return;
          const id = key.slice(4);
          if (probes[id] || probeErrors[id] || probingAgents[id] === true) return;
          if (!agents.some((agent) => agent.id === id && agent.installed)) return;
          void probeAcpAgent(id);
        }}
        efforts={efforts}
        effort={reasoningEffort}
        onEffort={setReasoningEffort}
        chordActive={open && !chooserOpen}
        fast={{
          offered: fastAvailable,
          value: fast,
          onChange: setFast,
          note: t("newThread.fastHint"),
        }}
      />
      {isPhone ? permission : null}
    </div>
  );

  // Only a problem with the model list needs words here; the picker shows
  // the rest.
  const modelProblem = modelStatus.line?.tone === "error" ? modelStatus.line.text : null;
  const defaultNotice =
    preference &&
    !preference.pending &&
    preference.applied !== preference.wanted &&
    !isDetecting(harness, agentId) &&
    !hostDetecting &&
    model &&
    !savedStart
      ? t("composer:picker.defaultUnavailable", {
          wanted: preference.wanted.model,
          model,
          provider: selectedAgent?.name ?? HARNESS_LABELS[harness],
        })
      : null;
  const note = modelProblem
    ? modelProblem
    : harness === "acp" && !probing && (probe?.error || probeError)
      ? (probe?.error ?? t("newThread.agent.probeFailed", { error: probeError }))
      : harness !== "acp" &&
          HARNESS_THINKING[harness] &&
          efforts.length === 0 &&
          // A model whose CLI says it has no effort control gets no note.
          modelEfforts !== null &&
          harness in THINKING_KEYS
        ? t(THINKING_KEYS[harness as keyof typeof THINKING_KEYS])
        : null;

  // Where the agent works, offered for a git project; otherwise a quiet line
  // names the folder. On a phone it is T3 Code's one-tap toggle (its icon and
  // the mode, no chevron; the name says the mode, the description what a tap
  // does); on a desktop, T3's Local / New worktree menu.
  const workspacePicker =
    !gitProject || pull ? null : isPhone ? (
      // Named by the word it shows, which is its state (WCAG 2.5.3); no
      // pressed state, which would read Local as "off". Its description says
      // what it is and what a tap does. Locked while a start runs, as T3 locks
      // its draft controls.
      <>
        <button
          type="button"
          className="q-model"
          data-picker="workspace"
          aria-describedby={`${workspaceWhereId} ${workspaceHintId}`}
          disabled={starting}
          onClick={() => {
            setEnvMode((current) => (current === "local" ? "worktree" : "local"));
            setOriginError(null);
          }}
        >
          {worktree ? (
            <FolderGit2Icon
              className="q-icon s14 shrink-0 text-fg-3"
              strokeWidth={1.5}
              aria-hidden
            />
          ) : (
            <FolderIcon className="q-icon s14 shrink-0 text-fg-3" strokeWidth={1.5} aria-hidden />
          )}
          <SwapLabel
            className="min-w-0"
            labels={[t("newThread.branch.local"), t("newThread.branch.worktree")]}
            on={worktree}
          />
        </button>
        <span id={workspaceWhereId} className="sr-only">
          {t("newThread.branch.where")}
        </span>
        <span id={workspaceHintId} className="sr-only">
          {worktree ? t("newThread.branch.toLocal") : t("newThread.branch.toWorktree")}
        </span>
      </>
    ) : (
      <CompactPicker
        kind="workspace"
        label={t("newThread.branch.where")}
        placeholder={t("newThread.branch.local")}
        value={envMode}
        disabled={starting}
        groups={[
          {
            key: "where",
            label: t("newThread.branch.where"),
            options: [
              { value: "local", label: t("newThread.branch.local") },
              { value: "worktree", label: t("newThread.branch.worktree") },
            ],
          },
        ]}
        side="top"
        align="start"
        triggerClassName="q-model"
        onChange={(value) => {
          if (value !== "local" && value !== "worktree") return;
          setEnvMode(value);
          setOriginError(null);
        }}
      />
    );
  const folderNote = chat ? (
    <span className="q-draft-strip-note">
      <MessageSquareDashedIcon className="size-3.5 shrink-0" aria-hidden />
      {t("newThread.branch.chatFolder")}
    </span>
  ) : fixedWorkspace ? (
    <span className="q-draft-strip-note">
      <FolderIcon className="size-3.5 shrink-0" aria-hidden />
      <span className="truncate">{t("newThread.branch.fixed", { path: shownPath })}</span>
    </span>
  ) : !gitProject && preset ? (
    <span className="q-draft-strip-note">
      <FolderIcon className="size-3.5 shrink-0" aria-hidden />
      <span className="truncate">{t("newThread.branch.plain", { path: shownPath })}</span>
    </span>
  ) : null;
  // Whether a new worktree starts from the remote's default branch: where T3
  // Code's branch picker sits (rein's draft names no branch, #248).
  const originSwitch =
    worktree && !pull ? (
      <label
        htmlFor={originSwitchId}
        className="inline-flex h-6 cursor-pointer items-center gap-1.5 px-1.5 text-xs"
      >
        <RefreshCwIcon className="size-3.5 shrink-0" aria-hidden />
        {t("newThread.branch.fromOrigin")}
        {/* On the switch itself: it takes focus, so the hint is read with its
          name and shows from the keyboard too. */}
        <Tip label={t("newThread.branch.fromOriginHint")} type="description">
          <Switch
            id={originSwitchId}
            checked={fromOrigin}
            aria-label={t("newThread.branch.fromOriginLabel")}
            onCheckedChange={(checked) => {
              setFromOrigin(checked);
              writeStartFromOrigin(checked);
              setOriginError(null);
            }}
          />
        </Tip>
      </label>
    ) : null;
  const machine = (
    <DraftMachineChip
      preset={preset}
      draft={{
        text: prompt,
        ...(pickedMode ? { pickedMode } : {}),
        ...(pull ? { pull } : {}),
        references,
        filesLeft: attachments.tasks.length,
      }}
      fallback={hostChip}
      phone={isPhone}
    />
  );

  // What T3 Code shows as banners: under the composer on a desktop, out of
  // the composer's way; over the controls on a phone.
  // Nothing here can run a thread: say so where a phone shows it too, with the
  // way on, instead of only on the button that stays off.
  const nothingToRun = boundHost !== "" && noBuiltIn && !firstAgent && !harnessReady;
  const notes =
    !selectedHost ||
    nothingToRun ||
    originError ||
    pull ||
    draftGroup ||
    skippedGroup ||
    (savedStart && !starting) ||
    note ||
    defaultNotice ||
    modeNote ||
    starting ? (
      <div className="q-draft-notes">
        {!selectedHost ? <p className="q-hero-hint">{t("newThread.pairHost")}</p> : null}
        {nothingToRun ? (
          <div
            role="status"
            className="flex flex-col gap-2 rounded-lg bg-warn-soft px-3 py-2.5 text-sm text-fg sm:flex-row sm:items-center"
          >
            <p className="m-0 min-w-0 flex-1">{t("newThread.installHarnessFirst")}</p>
            <Button
              size="sm"
              onClick={() =>
                navigate({
                  kind: "placeholder",
                  surface: "settings",
                  path: settingsPath("harnesses"),
                })
              }
            >
              {t("newThread.setUpHarness")}
            </Button>
          </div>
        ) : null}
        {originError ? (
          <div
            role="alert"
            className="flex flex-col gap-2 rounded-lg bg-warn-soft px-3 py-2.5 text-sm text-fg sm:flex-row sm:items-center"
          >
            <p className="m-0 min-w-0 flex-1">
              <span className="font-medium">{t("newThread.origin.title")}</span>{" "}
              <span className="text-fg-2">{originError.message}</span>
            </p>
            <div ref={originActionsRef} className="flex shrink-0 scroll-mb-4 gap-1.5">
              <Button
                size="sm"
                variant="ghost"
                {...press.button(startPress, { onClick: () => void submit() })}
              >
                {t("newThread.origin.retry")}
              </Button>
              <Button
                size="sm"
                {...press.button(startPress, {
                  onClick: () => void submit({ fromOrigin: false }),
                })}
              >
                {t("newThread.origin.local")}
              </Button>
            </div>
          </div>
        ) : null}
        {pull ? (
          <p className="q-nt-group">
            <GitPullRequestIcon
              className="q-icon s14 shrink-0 text-fg-3"
              strokeWidth={1.5}
              aria-hidden
            />
            <span className="min-w-0 truncate" title={pull.title}>
              {t("newThread.pull.note", { number: pull.number, title: pull.title })}
            </span>
            <Tip lazy label={t("newThread.pull.remove")}>
              <button
                type="button"
                className="q-ibtn"
                aria-label={t("newThread.pull.remove")}
                disabled={starting}
                onClick={() => {
                  draftSession().setPull(undefined);
                  setPull(undefined);
                }}
              >
                <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              </button>
            </Tip>
          </p>
        ) : null}
        {pullBlock ? (
          <p role="status" className="m-0 px-2 text-xs text-fg-2">
            {pullBlock}
          </p>
        ) : null}
        {draftGroup ? (
          <p className="q-nt-group">
            <Layers2Icon className="q-icon s14 q-tg-ic" strokeWidth={1.5} aria-hidden />
            <span className="min-w-0 truncate">
              {t("dialogs:groups.draft", { name: draftGroup.name })}
            </span>
            <Tip lazy label={t("dialogs:groups.draftRemove")}>
              <button
                type="button"
                className="q-ibtn"
                aria-label={t("dialogs:groups.draftRemove")}
                onClick={() => {
                  if (preset) dropDraftGroup(preset);
                  setGroupDropped(preset);
                }}
              >
                <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
              </button>
            </Tip>
          </p>
        ) : skippedGroup ? (
          // Two sentences: it wraps rather than cutting off the reason.
          <p className="q-nt-group items-start">
            <Layers2Icon
              className="q-icon s14 q-tg-ic mt-px shrink-0"
              strokeWidth={1.5}
              aria-hidden
            />
            <span className="min-w-0">
              {t("dialogs:groups.draftSkipped", { name: skippedGroup.name })}
            </span>
          </p>
        ) : null}
        {savedStart && !starting ? (
          <p role="status" className="m-0 px-2 text-xs text-fg-2">
            {t("newThread.savedStart", { prompt: savedStartPrompt(savedStart) })}
          </p>
        ) : null}
        {defaultNotice ? (
          <p role="status" className="m-0 px-2 text-xs text-fg-2">
            {defaultNotice}
          </p>
        ) : null}
        {modeNote ? (
          <p role="status" className="m-0 px-2 text-xs text-fg-2">
            {modeNote}
          </p>
        ) : null}
        {note ? (
          <p
            role={modelProblem ? "alert" : undefined}
            className={cn("m-0 px-2 text-xs", modelProblem ? "text-destructive" : "text-fg-3")}
          >
            {note}
          </p>
        ) : null}
        {starting ? (
          <p role="status" className="m-0 px-2 text-xs text-fg-3">
            {worktree && (fromOrigin || pull) ? t("newThread.fetching") : t("newThread.starting")}
          </p>
        ) : null}
      </div>
    ) : null;

  const tray = (
    <AttachmentTray
      tasks={attachments.tasks}
      onRemove={attachments.remove}
      onRetry={attachments.retry}
    />
  );
  // A plus on the phone, as T3's phone composer has.
  const AttachIcon = isPhone ? PlusIcon : PaperclipIcon;
  const attachIcon = <AttachIcon className="q-icon" strokeWidth={1.5} aria-hidden />;
  const composer = (
    <fieldset
      ref={rootRef}
      {...editor.dropTargetProps}
      aria-label={t("newThread.composer")}
      className="q-composer q-draft-comp"
      style={{ margin: 0, minWidth: 0, position: "relative" }}
      onBlur={(event) => {
        if (event.currentTarget.contains(event.relatedTarget as Node | null)) return;
        editor.closeMenu(false);
      }}
      {...fileDrop.handlers}
    >
      {isPhone ? null : tray}
      {fileDrop.dragging ? <FileDropOverlay label={t("composer:attach.drop")} /> : null}
      <input
        ref={attachments.inputRef}
        type="file"
        multiple
        aria-label={t("newThread.attachFiles")}
        className="sr-only"
        tabIndex={-1}
        onChange={(event) => attachments.onInputChange(event.target.files)}
      />
      <div className="q-comp-in">
        {isPhone ? null : editor.chips}
        <textarea
          ref={textareaRef}
          id="new-thread-task"
          // The start screen's draft can open while the person types
          // elsewhere (the sidebar search, say): it does not take over.
          // biome-ignore lint/a11y/noAutofocus: the draft exists to be typed in; T3 focuses it too.
          autoFocus={!editableOutsideDraft()}
          data-autofocus
          aria-label={t("fields.task")}
          disabled={!boundHost}
          value={prompt}
          rows={2}
          {...editor.textareaProps}
          placeholder={
            !boundHost
              ? t("newThread.connecting")
              : // T3's phone app and a chat ask just "Ask anything".
                chat || isPhone
                ? t("newThread.askAnything")
                : t("newThread.placeholder")
          }
        />
        {editor.desktopMenu}
      </div>
      {/* T3 Code's order: attach on the leading edge; the model, the mic and
          Send on the trailing edge. rein's mention and enhance sit with
          attach, the stash with the model. */}
      <div className="q-comp-f">
        {offersCamera() ? (
          <AttachMenu
            label={t("newThread.attachFiles")}
            className="q-ibtn"
            disabled={!canAttach}
            onFiles={attachments.openPicker}
            onPhoto={attachments.onPhoto}
          >
            {attachIcon}
          </AttachMenu>
        ) : (
          <Tip label={offline ? t("newThread.reconnectToAttach") : t("newThread.attachTitle")}>
            <button
              type="button"
              className="q-ibtn"
              disabled={!canAttach}
              onClick={attachments.openPicker}
              aria-label={t("newThread.attachFiles")}
            >
              {attachIcon}
            </button>
          </Tip>
        )}
        {isPhone ? null : (
          <Tip label={t("composer:mention")}>
            <button
              type="button"
              className="q-ibtn"
              disabled={offline || !boundHost}
              onClick={editor.insertMention}
              aria-label={t("composer:mention")}
            >
              <AtSignIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        )}
        <EnhancePromptButton
          key={JSON.stringify([open, boundHost, chat, workspace])}
          harness={harness}
          selection={modelPicked ? model : ""}
          model={model}
          text={prompt}
          target={textareaRef}
          disabled={!open || offline || !boundHost || starting || !!savedStart}
          onChange={(value) => {
            editor.reset();
            updatePrompt(value);
          }}
        />
        {isPhone ? null : (
          <CopyPromptLinkButton
            prompt={prompt}
            repo={project ? (project.repo ?? project.name) : null}
            harness={harness}
            model={modelPicked ? model : null}
          />
        )}
        {/* The trailing group keeps Start and the mic whole: when the box is
            too narrow for one row, the group moves to a second row on the
            right instead of squeezing them. */}
        <div className="q-comp-r">
          {/* Brings back the newest, like the chord in an empty draft. */}
          {stashes.length > 0 ? (
            <Tip lazy side="top" label={t("composer:stash.restoreTitle")} command="composer.stash">
              <button
                type="button"
                className="q-stash"
                onClick={toggleStash}
                disabled={isOccupied({ text: prompt, attachments: attachments.tasks, references })}
                aria-label={t("composer:stash.restoreTitle")}
              >
                <ArchiveRestoreIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                {isPhone ? null : (
                  <span className="q-stash-label">
                    <SwapLabel
                      labels={[
                        t("composer:stash.stashed"),
                        t("composer:stash.stashedCount", { count: Math.max(stashes.length, 2) }),
                      ]}
                      on={stashes.length > 1}
                    />
                  </span>
                )}
              </button>
            </Tip>
          ) : null}
          {controls}
          <DictationButton
            // The box follows the host and folder slot; a recording started
            // for one slot never lands in another.
            scope={open ? JSON.stringify([slotHost, workspace]) : ""}
            project={boundHost ? { host: boundHost, path: chat ? null : workspacePath } : null}
            target={textareaRef}
            onChange={updatePrompt}
            disabled={offline || !boundHost}
            active={open}
          />
          <SpotTip label={disabledReason ?? null}>
            <button
              type="button"
              className={cn("q-send", canStart && "ready")}
              disabled={!canStart}
              {...press.button(startPress, { onClick: () => void submit() })}
              aria-description={disabledReason ?? undefined}
              aria-label={
                starting
                  ? t("newThread.starting")
                  : savedStart
                    ? t("newThread.checkStart")
                    : t("newThread.start")
              }
            >
              <svg width="14" height="14" viewBox="0 0 14 14" fill="none" aria-hidden="true">
                <path
                  d="M7 11.5V2.5M7 2.5L3 6.5M7 2.5L11 6.5"
                  stroke="currentColor"
                  strokeWidth="1.8"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
            </button>
          </SpotTip>
        </div>
      </div>
      {editor.phoneMenu}
    </fieldset>
  );

  const hero = {
    mode: (chat ? "chat" : preset ? "project" : "choose") as DraftHeroMode,
    projectName: targetName,
  };
  // A chat on this draft's host, as the chooser's "No project" would start,
  // in the draft's group (ADR-145).
  const startWithoutProject =
    !chat && boundHost
      ? () => {
          const machine = preset?.machine ?? getState().focus ?? LOCAL_MACHINE;
          focusPickerNext.current = moveDraftTo({ machine, host: boundHost });
        }
      : undefined;

  if (isPhone) {
    // T3 Code's new-task screen: the heading centred in the space above, and
    // the workspace controls over the composer at the bottom, in thumb reach.
    return (
      <section
        aria-label={title}
        className="flex min-h-0 min-w-0 flex-1 flex-col bg-background"
        data-testid="new-thread-view"
      >
        <div className="q-ph-nav">
          {/* Names the screen it returns to: the inbox ("Back to inbox", as a
              thread's does), or over a thread just Back. Its name always
              holds the word it shows. */}
          <button
            type="button"
            className="navbtn"
            aria-label={onStartScreen ? t("threadShell:header.back") : undefined}
            onClick={closeNewThread}
          >
            <ChevronLeftIcon className="q-icon s22 -ms-1" strokeWidth={1.5} aria-hidden />
            {onStartScreen ? t("threadShell:header.inbox") : t("newThread.back")}
          </button>
          <span className="ttl">{title}</span>
          <span className="q-ph-nav-actions" />
        </div>
        {/* The room between the nav bar and the dock. The heading is laid
            out inside it without sizing it, so its height is the room the
            heading has; compact keeps the heading there unseen, to measure. */}
        <div ref={heroRoom.roomRef} className="q-draft-ph-room">
          <div
            className={cn("q-draft-ph-hero", short && "measuring")}
            aria-hidden={short || undefined}
            inert={short || undefined}
          >
            <div ref={heroRoom.bodyRef} className="q-ph-hero-body">
              <PhoneDraftHero mode={hero.mode} projectName={hero.projectName}>
                {short ? null : (
                  <>
                    {chat ? <PhoneProjectChip label={targetName} /> : null}
                    {machine}
                  </>
                )}
              </PhoneDraftHero>
            </div>
          </div>
        </div>
        <div className="q-draft-ph-dock">
          {/* Everything over the box scrolls in one area: the notices, the
              project and machine (compact), where the agent works, the files
              and the chips. It takes the room the box and its controls row
              leave, which never shrink, so Start is never covered. */}
          <div className="q-draft-ph-above" data-testid="draft-above">
            {notes}
            {short ? (
              <div ref={heroRoom.contextRef} className="q-draft-strip" data-testid="draft-context">
                <PhoneProjectChip label={targetName} />
                {machine}
              </div>
            ) : null}
            {workspacePicker || originSwitch || folderNote ? (
              <div className="q-draft-strip">
                {workspacePicker}
                {draftFolders.control}
                {folderNote}
                {originSwitch}
              </div>
            ) : null}
            {tray}
            {editor.chips}
          </div>
          {composer}
        </div>
      </section>
    );
  }

  return (
    <section
      aria-label={title}
      className="flex min-h-0 min-w-0 flex-1 flex-col bg-background"
      data-testid="new-thread-view"
    >
      {/* T3 Code's chat header on a draft: "‹project› / New thread". The
          project is chosen in the heading; a draft opened over a thread can
          be closed. */}
      <header className="q-th-head q-draft-head">
        <div className="flex min-w-0 flex-1 items-center gap-2">
          {chat || !preset ? null : (
            <>
              <span className="min-w-0 truncate text-fg-3">{targetName}</span>
              <span className="shrink-0 text-fg-3" aria-hidden>
                /
              </span>
            </>
          )}
          <h2 className="m-0 min-w-0 truncate text-[14px] leading-5 font-medium">{title}</h2>
        </div>
        {home ? null : (
          <Tip label={t("newThread.close")}>
            <button
              type="button"
              className="q-ibtn"
              aria-label={t("newThread.close")}
              onClick={closeNewThread}
            >
              <XIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        )}
      </header>

      {/* The composer's top sits 5rem above the middle, and the heading
          above it out of flow, so nothing around it moves the composer. */}
      <div className="q-draft-stage" data-docked={docked ? "" : undefined}>
        <div className="q-draft-lane">
          <div ref={dockRef} className="q-draft-stack">
            <div className="q-draft-hero">
              <DraftHero
                mode={hero.mode}
                projectName={hero.projectName}
                target={
                  chat || !preset
                    ? null
                    : { machine: preset.machine, host: preset.host, workspace: preset.workspace }
                }
                onStartWithoutProject={startWithoutProject}
              />
            </div>
            {composer}
            <div className="q-draft-strip">
              {machine}
              {workspacePicker ? (
                <>
                  <span className="q-draft-sep" aria-hidden />
                  {workspacePicker}
                  {draftFolders.control}
                </>
              ) : null}
              {folderNote}
              <span className="q-draft-strip-end">
                {originSwitch}
                {permission}
              </span>
            </div>
            {notes}
          </div>
        </div>
      </div>
    </section>
  );
}
