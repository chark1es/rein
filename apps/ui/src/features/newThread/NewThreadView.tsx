import {
  ArchiveRestoreIcon,
  ArrowUpIcon,
  AtSignIcon,
  ChevronDownIcon,
  FolderGit2Icon,
  FolderIcon,
  GitBranchIcon,
  MessageSquareDashedIcon,
  PaperclipIcon,
  RefreshCwIcon,
  XIcon,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { Trans, useTranslation } from "react-i18next";
import { CompactPicker } from "@/components/thread/CompactPicker";
import { composerMessage } from "@/components/thread/composerMessage";
import { PermissionPicker } from "@/components/thread/PermissionPicker";
import { useComposerBox, useComposerEditor } from "@/components/thread/useComposerEditor";
import { FileDropOverlay, useFileDrop } from "@/components/thread/useFileDrop";
import { Button } from "@/components/ui/button";
import { ENTER, Kbd, MOD, ShortcutCaps } from "@/components/ui/kbd";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { Switch } from "@/components/ui/switch";
import { Tip } from "@/components/ui/tooltip";
import { AttachmentTray } from "@/features/attachments/AttachmentTray";
import { newThreadTrayKey } from "@/features/attachments/persistence";
import { FILE_ACCEPT } from "@/features/attachments/picker";
import {
  discardAttachmentDrafts,
  useAttachmentDrafts,
  useAttachShortcut,
} from "@/features/attachments/use-attachments";
import { acpEffortChoices, acpModeChoices, acpModelChoices } from "@/features/harnesses/acpForm";
import {
  probeAcpAgent,
  useAcpAgents,
  useHarnesses,
  useHarnessVersions,
} from "@/features/harnesses/harnessStore";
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
  useHarnessModels,
  useModels,
} from "@/features/models/modelStore";
import { shortPath, useProjects } from "@/features/projects/store";
import { useProxy, useProxyCatalog } from "@/features/proxy/proxyStore";
import { EnhancePromptButton } from "@/features/text-generation/EnhancePromptButton";
import { useThreadSettings } from "@/features/threads/settings";
import { DictationButton } from "@/features/voice/DictationButton";
import type { HarnessKind, HostId, ProtoError, RuntimeMode } from "@/gen";
import { useIsPhone } from "@/hooks/use-media-query";
import { useMultilineEnter } from "@/lib/chatSettings";
import { draftPrompts } from "@/lib/composerHistory";
import { type ComposerPicker, useComposerPicker } from "@/lib/composerPickers";
import {
  type ComposerReference,
  mergeReferences,
  readReferences,
  referenceKey,
  referencesKey,
  subscribeReferences,
  writeReferences,
} from "@/lib/composerReferences";
import { DEFAULT_NEW_THREAD_WORKSPACE, drafts } from "@/lib/drafts";
import { HARNESS_LABELS } from "@/lib/entities";
import { projectName } from "@/lib/grouping";
import { hostEnabled } from "@/lib/host-switch";
import { shortcutText, titleWithShortcut } from "@/lib/keybindings";
import {
  detectedHarnesses,
  HARNESS_DEFAULT_MODEL,
  HARNESS_THINKING,
  isModelPlaceholder,
} from "@/lib/models";
import { NewThreadDraftSession, type NewThreadDraftSnapshot } from "@/lib/newThreadDraft";
import {
  clearPendingDraftStart,
  type PendingDraftStart,
  readPendingDraftStart,
  writePendingDraftStart,
} from "@/lib/pendingStarts";
import {
  MAX_STASHES,
  popStash,
  pushStash,
  readStashes,
  stashAction,
  stashKey,
  useStashes,
} from "@/lib/promptStash";
import {
  closeNewThread,
  getState,
  newStartId,
  openNewThread,
  pushToast,
  startIdsSupported,
  startRunning,
  startThread,
  useApp,
} from "@/lib/store/appStore";
import { defaultThreadHostId, localOnlyHostOptions } from "@/lib/thread-hosts";
import {
  isDefaultModelChoice,
  modelEffortsOf,
  newThreadFastSupported,
  threadEffortChoices,
  threadModeChoices,
} from "@/lib/threadControls";
import { cn } from "@/lib/utils";
import { DraftMachineChip } from "./DraftMachineChip";
import {
  CHAT_DRAFT_SLOT,
  readStartFromOrigin,
  writeHomeTarget,
  writeStartFromOrigin,
} from "./prefs";

const HARNESSES: HarnessKind[] = ["claude_code", "codex", "opencode", "antigravity"];

/** A draft has no thread yet, so `/` lists only the harness's own commands. */
const NO_ACTIONS = [] as const;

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

/** The chips of the slot a submission came from. */
function draftReferencesKey(draft: { host: string; slotWorkspace: string }): string {
  return referencesKey("new-thread", draft.host, draft.slotWorkspace);
}

/** Takes the chips a start sent out of their slot; one added meanwhile stays. */
function clearSentReferences(key: string, sent: readonly ComposerReference[]): void {
  if (sent.length === 0) return;
  const keys = new Set(sent.map(referenceKey));
  writeReferences(
    key,
    readReferences(key).filter((reference) => !keys.has(referenceKey(reference))),
  );
}

/** A saved start's first line, short enough for one note. */
function savedStartPrompt(start: PendingDraftStart): string {
  const line = start.input.prompt.split("\n")[0]?.trim() ?? "";
  return line.length > 80 ? `${line.slice(0, 79)}…` : line;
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
  const { t } = useTranslation(["dialogs", "common", "composer", "settings"]);
  const open = useApp((state) => state.ui.newThreadOpen);
  const onStartScreen = useApp((state) => state.ui.route.kind === "inbox");
  const hosts = useApp((state) => state.hosts);
  const localHostId = useApp((state) => state.localHostId);
  const connection = useApp((state) => state.connection.status);
  const isPhone = useIsPhone();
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
  const chooserOpen = useApp((state) => state.ui.newThreadChooserOpen);
  const chat = preset?.chat === true;
  const [host, setHost] = useState<HostId | "">("");
  /** The host the draft session is bound to; empty until one resolves. */
  const [boundHost, setBoundHost] = useState<HostId | "">("");
  const [harness, setHarness] = useState<HarnessKind>("claude_code");
  const [agentId, setAgentId] = useState<string | null>(null);
  // The model starts on the one the harness reports as its default (else its
  // first) and follows the detected list until the person picks one. A new
  // open, host, harness or agent starts over; rein never names a model
  // itself, and the picker offers no "Default" placeholder.
  const modelTarget = (nextHarness: HarnessKind, nextAgent: string | null) =>
    `${open ? "open" : "closed"}|${boundHost}|${nextHarness}|${nextAgent ?? ""}`;
  const {
    model,
    picked: modelPicked,
    pick: setModel,
  } = useModelChoice(harness, harness === "acp" ? agentId : null, modelTarget(harness, agentId));
  const catalogs = useModels((value) => value.catalogs);
  const modelsLoaded = useModels((value) => value.loaded);
  const modelsError = useModels((value) => value.error);
  const isDetecting = (kind: HarnessKind, agent: string | null) =>
    listDetecting(catalogs[catalogKey(kind, agent)], { loaded: modelsLoaded, error: modelsError });
  const detected = useHarnessModels(harness, harness === "acp" ? agentId : null);
  const [workspace, setWorkspace] = useState(DEFAULT_NEW_THREAD_WORKSPACE);
  const threadSettings = useThreadSettings();
  const [runtimeMode, setRuntimeMode] = useState<RuntimeMode>(threadSettings.defaultPermissionMode);
  const [fast, setFast] = useState(false);
  /** Run in a new checkout instead of the project's main folder. */
  const [envMode, setEnvMode] = useState<EnvMode>("local");
  /** Optional branch name; empty lets the daemon generate one. */
  const [worktreeBranch, setWorktreeBranch] = useState("");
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
  const [startingId, setStartingId] = useState<string | null>(null);
  const starting = startingId !== null;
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
  const originSwitchId = useId();

  const presetWorkspace = chat ? CHAT_DRAFT_SLOT : (preset?.workspace ?? undefined);

  const draftSession = useCallback((): NewThreadDraftSession => {
    sessionRef.current ??= new NewThreadDraftSession(drafts, { workspace: presetWorkspace });
    return sessionRef.current;
  }, [presetWorkspace]);

  const showDraft = useCallback(
    (draft: NewThreadDraftSnapshot) => {
      setHost(draft.host);
      setBoundHost(draft.host);
      setWorkspace(draft.workspace);
      showText(draft.text);
    },
    [showText],
  );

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
      appliedPreset.current = null;
      hostResolved.current = false;
      hostChosen.current = false;
      // Nothing is bound until a host resolves again, so the box and Start
      // must not stay enabled from the previous open.
      setHost("");
      setBoundHost("");
      setWorkspace(DEFAULT_NEW_THREAD_WORKSPACE);
      showText("");
      setEnvMode("local");
      setWorktreeBranch("");
      setOriginError(null);
      // The slot's saved start (if any) keeps running; the next open shows it.
      setStartingId(null);
      setSavedStart(null);
      return;
    }
    if (sessionRef.current === null) {
      sessionRef.current = new NewThreadDraftSession(drafts, { workspace: presetWorkspace });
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
        (!hostChosen.current && session.snapshot().host !== first.host_id)
      ) {
        hostChosen.current = false;
        showDraft(session.rebindHost(first.host_id));
      }
    }
    // `starting` is never reset here: a host list or harness refresh during a
    // slow start must not re-enable Start (a second click would start twice).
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
  ]);

  // A project's own "New thread" (or the chooser) names the host and folder.
  // Choosing another project while the draft is open moves the box to that
  // project's own saved text.
  useEffect(() => {
    if (!open || !preset || appliedPreset.current === preset) return;
    appliedPreset.current = preset;
    const session = draftSession();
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
    // Moved here from another computer's draft (ADR-134): what was typed
    // comes along when nothing is waiting in this one.
    if (preset.carry && session.snapshot().text === "") {
      session.setText(preset.carry);
      showText(preset.carry);
    }
    // The start screen reopens on the last project (or chat) the person chose
    // here; its own fallback never overwrites that.
    if (!preset.auto) {
      writeHomeTarget(
        chat ? { chat: true } : { workspace: preset.workspace ?? "", host: preset.host },
      );
    }
    setEnvMode("local");
    setWorktreeBranch("");
    setOriginError(null);
    textareaRef.current?.focus();
  }, [open, preset, chat, hosts, draftSession, showDraft, showText]);

  const selectedHost = boundHost ? hosts[boundHost] : undefined;
  const harnessChoices = detectedHarnesses(HARNESSES, installed, selectedHost?.harnesses);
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
  const noBuiltIn = installed !== null && harnessChoices.length === 0;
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
  // Only a mode rein can actually select is offered; an agent that names its
  // own modes is left alone.
  const agentModes = acpModeChoices(probe, probeFailed, selectedAgent?.modes);
  const runtimeModeChoices =
    harness === "acp" ? threadModeChoices("acp", agentModes) : threadModeChoices(harness);
  const modeManagedByAgent = harness === "acp" && runtimeModeChoices.length === 0;
  // Open on this device's default for new threads; a harness that cannot honour
  // it falls back to the first mode it offers below.
  useEffect(() => {
    if (!open) return;
    setRuntimeMode(threadSettings.defaultPermissionMode);
  }, [open, threadSettings.defaultPermissionMode]);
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
  useEffect(() => {
    if (!open) return;
    if (modeManagedByAgent) {
      if (runtimeMode !== "approval_required") setRuntimeMode("approval_required");
      return;
    }
    if (runtimeModeChoices.length === 0) return;
    if (runtimeModeChoices.some((choice) => choice.value === runtimeMode)) return;
    const first = runtimeModeChoices[0];
    if (first) setRuntimeMode(first.value);
  }, [open, modeManagedByAgent, runtimeMode, runtimeModeChoices]);
  // A fixed working directory is where the agent runs, whatever the project:
  // show it and use it.
  const fixedWorkspace =
    harness === "acp" && selectedAgent?.working_dir.kind === "fixed_path"
      ? selectedAgent.working_dir.path
      : null;
  const effectiveWorkspace = fixedWorkspace ?? workspace;
  // A worktree needs a repository, so it is offered only for a registered git
  // project on this host. The daemon still checks again.
  const projects = useProjects((value) => value.projects);
  const hostHome = useProjects((value) => value.home);
  const workspacePath = expandHome(effectiveWorkspace, hostHome);
  const project = chat
    ? undefined
    : projects.find(
        (candidate) =>
          candidate.host === boundHost && folderKey(candidate.path) === folderKey(workspacePath),
      );
  const gitProject =
    !chat &&
    fixedWorkspace === null &&
    projects.some((candidate) => {
      if (!candidate.git || candidate.host !== boundHost) return false;
      // The daemon resolves the folder to its repository's top level, so a
      // subfolder of a registered project is a valid place to start one too.
      const projectPath = folderKey(candidate.path);
      const folder = folderKey(workspacePath);
      return folder === projectPath || folder.startsWith(`${projectPath}/`);
    });
  useEffect(() => {
    if (!gitProject) {
      setEnvMode("local");
      setWorktreeBranch("");
    }
  }, [gitProject]);
  const worktree = gitProject && envMode === "worktree";
  const offline = connection !== "online";
  // One tray per host and draft slot, like the text: uploads made for one
  // daemon or project never travel to another.
  const attachments = useAttachmentDrafts(newThreadTrayKey(boundHost, workspace), {
    enabled: !offline && Boolean(boundHost),
    disabledReason: offline ? t("newThread.reconnectToAttach") : t("newThread.pickHostFirst"),
  });

  useAttachShortcut(attachments.openPicker, open && !offline && Boolean(boundHost));
  // Files dragged onto the draft attach, as in a thread's composer.
  const fileDrop = useFileDrop(!offline && Boolean(boundHost), attachments.addFiles);

  const multiline = useMultilineEnter();
  const rootRef = useRef<HTMLFieldSetElement | null>(null);
  const [hostPickerOpen, setHostPickerOpen] = useState(false);
  // Chips and the stash belong to the draft's slot, like its text.
  const draftRefsKey = referencesKey("new-thread", boundHost, workspace);
  const references = useSyncExternalStore(
    (listener) => subscribeReferences(draftRefsKey, listener),
    () => readReferences(draftRefsKey),
    () => readReferences(draftRefsKey),
  );
  const setReferences = useCallback(
    (next: ComposerReference[]) => writeReferences(draftRefsKey, next),
    [draftRefsKey],
  );
  const draftStashKey = boundHost ? stashKey("new-thread", boundHost, workspace) : null;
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
  /** Recall's place, for a start that settles after the press. */
  const editorHistory = box.history;
  // Another slot is another draft: recall starts over there.
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs when the slot changes.
  useEffect(() => {
    editor.reset();
  }, [boundHost, workspace, editor.reset]);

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
        if (active && active !== document.body && active.closest("[data-testid=new-thread-view]"))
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

  const target = (): string => (chat ? "" : (fixedWorkspace ?? workspace));
  // A saved start is sent again exactly as it was saved, so the draft's
  // current chips (a failed or swept one, an upload still running) do not
  // gate it; they gate only a fresh start.
  const disabledReason =
    (savedStart ? null : attachments.blockedReason) ??
    (offline
      ? t("newThread.reconnectToStart")
      : !boundHost || !hostEligible(boundHost)
        ? t("newThread.noHostAvailable")
        : savedStart
          ? null
          : !harnessReady
            ? installed === null
              ? t("newThread.detectingHarnesses")
              : t("newThread.installHarnessFirst")
            : !preset
              ? t("newThread.chooseFirst")
              : !model.trim() && !agentPicksModel
                ? t("common:models.chooseFirst")
                : !prompt.trim() && attachments.attachments.length === 0 && references.length === 0
                  ? t("newThread.describeFirst")
                  : null);
  const canStart = !starting && disabledReason === null;

  /**
   * Sends one start and settles the draft when the daemon answers. A start
   * that is already running in this window is joined, not sent twice.
   */
  const runStart = useCallback(
    async (pending: PendingDraftStart | null, input: PendingDraftStart["input"], key: string) => {
      setStartingId(key);
      setOriginError(null);
      const result = await startThread({
        ...input,
        ...(pending ? { startId: pending.startId } : {}),
        fromDraft: true,
      });
      if (pending) clearPendingDraftStart(pending);
      setStartingId((current) => (current === key ? null : current));
      return result;
    },
    [],
  );

  /**
   * Clears what a successful start sent, unless newer text replaced it. A
   * recalled prompt (`keepDraft`) leaves the slot's draft alone, and the box
   * shows that draft again. `historyIndex` is where recall stood at the press:
   * a newer recall the person made while it ran stays on screen.
   */
  const settleStarted = useCallback(
    (
      submission: PendingDraftStart["submission"],
      isChat: boolean,
      sentKeys: readonly string[],
      historyIndex = -1,
    ) => {
      const session = sessionRef.current;
      if (session) {
        // Only the text's own slot, and only while it still holds the
        // revision that was sent: newer text from another tab survives.
        if (!submission.keepDraft) session.clearSubmitted(submission);
        const recalledNow = editorHistory.current.index;
        if (recalledNow < 0 || recalledNow === historyIndex) {
          showText(session.snapshot().text);
        }
      } else if (!submission.keepDraft) {
        drafts.clearNewThreadDraftIfRevision(
          submission.host,
          submission.slotWorkspace,
          submission.revision,
        );
      }
      if (!isChat) drafts.writeLastWorkspace(submission.host, submission.workspace);
      // Only the chips this start sent (by item id), from the tray it sent
      // them from: chips added while it ran, here or in another project's
      // draft, stay, even one holding the same file.
      discardAttachmentDrafts(
        newThreadTrayKey(submission.host, submission.slotWorkspace),
        sentKeys,
      );
    },
    [editorHistory, showText],
  );

  /**
   * Sends a saved start again under its own start id, which the daemon runs
   * at most once: it answers with the thread that start made, or its refusal.
   */
  const resendSaved = useCallback(
    async (pending: PendingDraftStart) => {
      setSavedStart(null);
      const result = await runStart(pending, pending.input, pending.startId);
      if (result.ok) {
        settleStarted(
          pending.submission,
          pending.input.chat === true,
          pending.attachmentKeys ?? [],
        );
      } else if (result.error.code === "origin_unavailable") setOriginError(result.error);
    },
    [runStart, settleStarted],
  );

  // A start saved for the slot on screen has not answered yet. One this
  // window is still running is joined, so Start stays busy. Any other (sent
  // before a reload, or from another tab) is only shown: Start sends it
  // again, never the open itself.
  useEffect(() => {
    if (!open || !boundHost) return;
    const pending = readPendingDraftStart(boundHost, workspace);
    if (pending && startRunning(pending.startId)) {
      setSavedStart(null);
      void resendSaved(pending);
      return;
    }
    setSavedStart(pending);
  }, [open, boundHost, workspace, resendSaved]);

  const submit = async (options: { fromOrigin?: boolean; background?: boolean } = {}) => {
    if (starting) return;
    if (savedStart) {
      // Sent again exactly as saved: the draft's current chips do not gate it.
      await resendSaved(savedStart);
      return;
    }
    if (attachments.blockedReason) return;
    if (!preset) return;
    // Cmd+Enter with no host yet: nothing has been committed or saved.
    const session = draftSession();
    const draft = session.submission(target() || CHAT_DRAFT_SLOT);
    if (!draft || !hostEligible(draft.host)) return;
    if (!model.trim() && !agentPicksModel) return;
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
    let sent: Awaited<ReturnType<typeof attachments.prepareSubmit>>;
    try {
      sent = await attachments.prepareSubmit();
    } finally {
      preparing.current = false;
    }
    if (sent === null) return;
    // The slot's chips as they are now, not as the press rendered them: one
    // added during the check goes with this start (and leaves the draft with
    // it), one removed during it stays out. No chip looks sent without being sent.
    const sentReferences = readReferences(draftReferencesKey(draft));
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
      prompt: composerMessage(typed.trim(), sentReferences).trim(),
      attachments: sent.attachments,
      runtimeMode,
      reasoningEffort: effortPicked ? reasoningEffort : null,
      fast,
      worktree: worktree ? (worktreeBranch.trim() === "" ? true : worktreeBranch.trim()) : null,
      startFromOrigin: worktree && origin,
      chat,
    };
    if (options.background) {
      await startInBackground(input, submission, sent, sentReferences, historyIndex);
      return;
    }
    // Saved with the draft's slot before it is sent, so a lost answer is
    // asked for again under the same id instead of starting twice.
    const pending: PendingDraftStart | null = startIdsSupported()
      ? {
          startId: newStartId(),
          input,
          submission,
          attachmentKeys: sent.keys,
          at: Date.now(),
        }
      : null;
    if (pending) writePendingDraftStart(pending);
    const result = await runStart(pending, input, pending?.startId ?? "local");
    if (result.ok) {
      settleStarted(submission, chat, sent.keys, historyIndex);
      clearSentReferences(draftReferencesKey(draft), sentReferences);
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
   * hears puts the text, files and chips back into an empty draft.
   */
  const startInBackground = async (
    input: PendingDraftStart["input"],
    draft: PendingDraftStart["submission"],
    sent: { attachments: PendingDraftStart["input"]["attachments"]; keys: string[] },
    sentReferences: readonly ComposerReference[],
    historyIndex: number,
  ) => {
    const refsKey = draftReferencesKey(draft);
    settleStarted(draft, input.chat === true, sent.keys, historyIndex);
    clearSentReferences(refsKey, sentReferences);
    textareaRef.current?.focus();
    const result = await startThread({ ...input, fromDraft: true, background: true });
    if (result.ok) {
      pushToast({
        variant: "info",
        title: t("newThread.startedInBackground", {
          title: draft.text.trim().split("\n")[0]?.slice(0, 56) ?? "",
        }),
      });
      return;
    }
    // Back into the same slot when nothing new was typed there. Otherwise the
    // refused prompt goes onto that slot's stash, never over newer text.
    const session = sessionRef.current;
    const snapshot = session?.snapshot();
    if (
      session &&
      snapshot &&
      snapshot.host === draft.host &&
      snapshot.workspace === draft.slotWorkspace &&
      snapshot.text.trim().length === 0 &&
      // A recalled prompt left the slot's draft in storage; the box may be
      // showing the recall, but the slot is not free.
      !draft.keepDraft
    ) {
      session.setText(draft.text);
      // A recall the person opened while the start was in flight is closed:
      // the box now shows the slot's own text, and a retry must start it as
      // the draft (cleared on success), not as a recall that keeps it.
      showText(draft.text);
      attachments.restore(sent.attachments ?? []);
      writeReferences(refsKey, mergeReferences(sentReferences, readReferences(refsKey)));
      // The refused prompt is back in the box, so the offer to start it from
      // the local branch starts this prompt, as it does after a plain Start.
      if (result.error.code === "origin_unavailable") setOriginError(result.error);
      return;
    }
    const title = draft.text.trim().split("\n")[0]?.slice(0, 56) ?? "";
    const kept = pushStash(stashKey("new-thread", draft.host, draft.slotWorkspace), {
      text: draft.text,
      attachments: sent.attachments ?? [],
      references: [...sentReferences],
      at: Date.now(),
    });
    if (kept) {
      pushToast({
        variant: "info",
        title: t("newThread.backgroundStashed", {
          title,
          shortcut: shortcutText("composer.stash"),
        }),
      });
      return;
    }
    // A full stash: the prompt goes under the slot's text instead, so it is
    // never lost.
    const stored = drafts.readNewThreadDraft(draft.host, draft.slotWorkspace);
    const merged = stored.trim() ? `${stored.trimEnd()}\n\n${draft.text}` : draft.text;
    if (session && snapshot?.host === draft.host && snapshot.workspace === draft.slotWorkspace) {
      session.setText(merged);
      // The toast says the prompt is under the draft, so the box shows it,
      // after a recalled start too. A recall the person opened since is
      // closed: typing over it would replace the slot's text, and with it the
      // refused prompt the toast just promised was kept.
      showText(merged);
      attachments.restore(sent.attachments ?? []);
    } else {
      drafts.writeNewThreadDraft(draft.host, draft.slotWorkspace, merged);
    }
    writeReferences(refsKey, mergeReferences(sentReferences, readReferences(refsKey)));
    pushToast({ variant: "info", title: t("newThread.backgroundAppended", { title }) });
  };

  /**
   * Cmd/Ctrl+S: puts the draft's text, files and chips aside, or brings them
   * back into an empty draft (T3 Code's prompt stash).
   */
  const toggleStash = () => {
    if (!draftStashKey || starting) return;
    const action = stashAction(
      { text: prompt, attachments: attachments.attachments, references },
      readStashes(draftStashKey).length,
    );
    if (action === "none") return;
    if (action === "stash") {
      // A recalled prompt is on screen, not the draft: stash the recalled
      // text alone. The tray and chips belong to the draft recall preserved
      // in the slot, so they stay with it.
      const recalled = box.history.current.index >= 0;
      // Files still uploading or failed cannot be kept by reference.
      if (!recalled && (attachments.uploading || attachments.failed)) return;
      const kept = pushStash(draftStashKey, {
        text: prompt,
        attachments: recalled ? [] : attachments.attachments,
        references: recalled ? [] : [...references],
        at: Date.now(),
      });
      // A full list, or a stash that can't be read back, leaves the draft as it was.
      if (!kept) {
        const full = readStashes(draftStashKey).length >= MAX_STASHES;
        pushToast({
          variant: "error",
          title: full
            ? t("composer:stash.full", { count: MAX_STASHES })
            : t("composer:stash.failed"),
        });
        return;
      }
      if (recalled) {
        // The draft recall preserved in the slot comes back, with its files
        // and chips untouched.
        showText(draftSession().snapshot().text);
      } else {
        showText("");
        draftSession().setText("");
        attachments.clear();
        setReferences([]);
      }
      return;
    }
    const saved = popStash(draftStashKey);
    if (!saved) return;
    showText(saved.text);
    draftSession().setText(saved.text);
    attachments.restore(saved.attachments);
    setReferences(saved.references);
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
    if (picker === "workspaceMode") {
      if (!gitProject) return false;
      setEnvMode((current) => (current === "local" ? "worktree" : "local"));
      setOriginError(null);
      return true;
    }
    if (picker === "branch") {
      if (!gitProject) return false;
      setEnvMode("worktree");
      requestAnimationFrame(() => document.getElementById("new-thread-worktree-branch")?.focus());
      return true;
    }
    // The model and effort pickers answer through `ModelSelector`.
    return false;
  });

  if (!open) return null;

  const title = chat ? t("newThread.chatTitle") : t("newThread.title");
  const targetName = chat
    ? t("newThread.chooser.noProject")
    : preset
      ? (project?.name ?? projectName(effectiveWorkspace))
      : t("newThread.chooseProject");
  const shownPath = shortPath(effectiveWorkspace, hostHome);
  const hostOptions = localOnlyHostOptions(onlineHosts, localHostId, t("newThread.hostLocalOnly"));

  const targetButton = (
    <Tip label={t("newThread.changeProject")}>
      <button
        type="button"
        className="inline-flex h-7 min-w-0 items-center gap-1.5 rounded-md px-2 text-sm font-medium text-fg hover:bg-hover focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-1 focus-visible:outline-ring"
        aria-label={t("newThread.changeProjectNamed", { name: targetName })}
        onClick={() => openNewThread()}
      >
        {chat ? (
          <MessageSquareDashedIcon className="size-3.5 shrink-0 text-fg-3" aria-hidden />
        ) : gitProject ? (
          <FolderGit2Icon className="size-3.5 shrink-0 text-fg-3" aria-hidden />
        ) : (
          <FolderIcon className="size-3.5 shrink-0 text-fg-3" aria-hidden />
        )}
        <span className="truncate">{targetName}</span>
        <ChevronDownIcon className="size-3.5 shrink-0 text-fg-3" aria-hidden />
      </button>
    </Tip>
  );

  // The host sits with the branch toolbar, in the composer controls' style.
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
        triggerClassName="q-model -ms-1.5"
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
        ? t("settings:harnesses.acp.notInstalledOption", { name: agent.name })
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

  // T3 Code's one model control (the harness, its model, the reasoning level
  // and the speed tier), then the permission mode, as in a thread's composer.
  const controls = (
    <div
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
        // While the harnesses are read, a skeleton stands in for the model.
        loading={installed === null}
        providers={providers}
        // With no harness installed there is nothing to choose.
        disabled={providers.length === 0}
        provider={harnessValue}
        value={model}
        onPick={(key, next) => {
          const picked = next.trim();
          if (key === harnessValue) {
            setModel(picked);
            return;
          }
          if (key.startsWith("acp:")) {
            const id = key.slice(4);
            setHarness("acp");
            setAgentId(id);
            setModel(picked, modelTarget("acp", id));
            return;
          }
          const kind = key as HarnessKind;
          setHarness(kind);
          setAgentId(null);
          setModel(picked, modelTarget(kind, null));
        }}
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
      <PermissionPicker
        modes={runtimeModeChoices}
        value={runtimeMode}
        onChange={setRuntimeMode}
        // Quiet unless it differs from the mode new threads start in, as in
        // a thread's composer.
        showLabel={runtimeMode !== threadSettings.defaultPermissionMode}
      />
    </div>
  );

  // Only a problem with the model list needs words here; the picker shows
  // the rest.
  const modelProblem = modelStatus.line?.tone === "error" ? modelStatus.line.text : null;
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

  const branchToolbar = chat ? (
    <p className="m-0 flex min-w-0 items-center gap-1.5 text-xs text-fg-3">
      <MessageSquareDashedIcon className="size-3.5 shrink-0" aria-hidden />
      {t("newThread.branch.chatFolder")}
    </p>
  ) : fixedWorkspace ? (
    <p className="m-0 flex min-w-0 items-center gap-1.5 text-xs text-fg-3">
      <FolderIcon className="size-3.5 shrink-0" aria-hidden />
      <span className="truncate">{t("newThread.branch.fixed", { path: shownPath })}</span>
    </p>
  ) : gitProject ? (
    // Its parts join the row under the composer, so on a narrow screen they
    // wrap after the host as one flow instead of stacking beside it.
    <div className="contents">
      <SegmentedControl
        aria-label={t("newThread.branch.where")}
        value={envMode}
        onValueChange={(value) => {
          setEnvMode(value as EnvMode);
          setOriginError(null);
        }}
        size="sm"
      >
        <SegmentedControlItem value="local">{t("newThread.branch.local")}</SegmentedControlItem>
        <SegmentedControlItem value="worktree">
          {t("newThread.branch.worktree")}
        </SegmentedControlItem>
      </SegmentedControl>
      {worktree ? (
        <>
          <label className="inline-flex h-7 min-w-0 items-center gap-1.5 rounded-md bg-fill px-2 text-xs text-fg-2 focus-within:outline-2 focus-within:outline-solid focus-within:outline-ring">
            <GitBranchIcon className="size-3.5 shrink-0 text-fg-3" aria-hidden />
            <input
              id="new-thread-worktree-branch"
              value={worktreeBranch}
              onChange={(event) => setWorktreeBranch(event.target.value)}
              placeholder={t("newThread.worktree.branchPlaceholder")}
              aria-label={t("newThread.worktree.branchLabel")}
              spellCheck={false}
              className="w-36 min-w-0 bg-transparent font-mono text-xs text-fg outline-none placeholder:font-sans placeholder:text-fg-3"
            />
          </label>
          <label
            htmlFor={originSwitchId}
            className="inline-flex h-7 cursor-pointer items-center gap-1.5 text-xs text-fg-2"
          >
            <RefreshCwIcon className="size-3.5 shrink-0 text-fg-3" aria-hidden />
            {t("newThread.branch.fromOrigin")}
            {/* On the switch itself: it takes focus, so the hint is read
                with its name and shows from the keyboard too. */}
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
        </>
      ) : null}
    </div>
  ) : preset ? (
    <p className="m-0 flex min-w-0 items-center gap-1.5 text-xs text-fg-3">
      <FolderIcon className="size-3.5 shrink-0" aria-hidden />
      <span className="truncate">{t("newThread.branch.plain", { path: shownPath })}</span>
    </p>
  ) : null;

  return (
    <section
      aria-label={title}
      className="flex min-h-0 min-w-0 flex-1 flex-col bg-background"
      data-testid="new-thread-view"
    >
      {home ? (
        <div className="q-th-head q-draft-bar" aria-hidden />
      ) : (
        <header className="q-th-head" style={{ gap: 8 }}>
          <div className="flex min-w-0 flex-1 items-center gap-1">
            {targetButton}
            <span className="shrink-0 text-fg-3" aria-hidden>
              /
            </span>
            <h1 className="m-0 truncate ps-1.5 text-sm font-medium">{title}</h1>
          </div>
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
        </header>
      )}

      {/* The home draft has one project picker, in the centered prompt.
          An explicit draft keeps its picker in the header. */}
      <div className="flex min-h-0 flex-1 flex-col overflow-y-auto">
        <div
          className={cn(
            "flex min-h-full flex-col py-8",
            isPhone ? "justify-end pb-3" : "justify-center pb-[12vh]",
          )}
        >
          <div className="q-col flex w-full flex-col" style={{ gap: 8 }}>
            {home ? (
              <div className="mb-6 flex flex-col items-center gap-2 text-center">
                <h1 className="m-0 max-w-full text-2xl font-medium tracking-[-0.02em] text-balance text-fg wrap-anywhere sm:text-[28px] sm:leading-9">
                  {chat || !preset ? (
                    t("newThread.hero.chat")
                  ) : (
                    <Trans
                      t={t}
                      i18nKey="newThread.hero.project"
                      values={{ name: targetName }}
                      components={{
                        project: (
                          <button
                            type="button"
                            className="q-hero-project"
                            aria-label={t("newThread.changeProjectNamed", { name: targetName })}
                            onClick={() => openNewThread()}
                          />
                        ),
                      }}
                    />
                  )}
                </h1>
                {chat || !preset ? (
                  <button
                    type="button"
                    className="q-hero-pick"
                    data-target=""
                    aria-label={t("newThread.changeProjectNamed", { name: targetName })}
                    onClick={() => openNewThread()}
                  >
                    {targetName}
                    <ChevronDownIcon className="size-3.5 shrink-0 text-fg-3" aria-hidden />
                  </button>
                ) : boundHost ? (
                  <button
                    type="button"
                    className="q-hero-pick"
                    onClick={() => openNewThread({ host: boundHost, chat: true })}
                  >
                    {t("newThread.hero.withoutProject")}
                  </button>
                ) : null}
              </div>
            ) : null}
            {!selectedHost ? <p className="q-hero-hint">{t("newThread.pairHost")}</p> : null}
            {originError ? (
              <div
                role="alert"
                className="flex flex-col gap-2 rounded-lg bg-warn-soft px-3 py-2.5 text-sm text-fg sm:flex-row sm:items-center"
              >
                <p className="m-0 min-w-0 flex-1">
                  <span className="font-medium">{t("newThread.origin.title")}</span>{" "}
                  <span className="text-fg-2">{originError.message}</span>
                </p>
                <div className="flex shrink-0 gap-1.5">
                  <Button size="sm" variant="ghost" onClick={() => void submit()}>
                    {t("newThread.origin.retry")}
                  </Button>
                  <Button size="sm" onClick={() => void submit({ fromOrigin: false })}>
                    {t("newThread.origin.local")}
                  </Button>
                </div>
              </div>
            ) : null}
            {savedStart && !starting ? (
              <p role="status" className="m-0 px-1 text-xs text-fg-2">
                {t("newThread.savedStart", { prompt: savedStartPrompt(savedStart) })}
              </p>
            ) : null}

            <fieldset
              ref={rootRef}
              {...editor.dropTargetProps}
              aria-label={t("newThread.composer")}
              className="q-composer"
              style={{ margin: 0, minWidth: 0, position: "relative" }}
              onBlur={(event) => {
                if (event.currentTarget.contains(event.relatedTarget as Node | null)) return;
                editor.closeMenu(false);
              }}
              {...fileDrop.handlers}
            >
              <AttachmentTray
                tasks={attachments.tasks}
                onRemove={attachments.remove}
                onRetry={attachments.retry}
              />
              {fileDrop.dragging ? <FileDropOverlay label={t("composer:attach.drop")} /> : null}
              <input
                ref={attachments.inputRef}
                type="file"
                multiple
                accept={FILE_ACCEPT}
                aria-label={t("newThread.attachFiles")}
                className="sr-only"
                tabIndex={-1}
                onChange={(event) => attachments.onInputChange(event.target.files)}
              />
              <div className="q-comp-in">
                {editor.chips}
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
                  rows={isPhone ? 3 : 4}
                  style={{ height: "auto", minHeight: isPhone ? 63 : 84 }}
                  {...editor.textareaProps}
                  placeholder={
                    !boundHost
                      ? t("newThread.connecting")
                      : chat
                        ? t("newThread.chatPlaceholder")
                        : t("newThread.placeholder")
                  }
                />
                {editor.desktopMenu}
              </div>
              <div
                className={cn("q-comp-f", isPhone ? "flex-nowrap gap-1.5" : "flex-wrap")}
                style={{ rowGap: 6 }}
              >
                <Tip
                  label={offline ? t("newThread.reconnectToAttach") : t("newThread.attachTitle")}
                >
                  <button
                    type="button"
                    className="q-ibtn"
                    disabled={offline || !boundHost}
                    onClick={attachments.openPicker}
                    aria-label={t("newThread.attachFiles")}
                  >
                    <PaperclipIcon className="q-icon" strokeWidth={1.5} aria-hidden />
                  </button>
                </Tip>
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
                <DictationButton
                  // The box follows the host and folder slot; a recording
                  // started for one slot never lands in another.
                  scope={open ? `${boundHost}/${workspace}` : ""}
                  target={textareaRef}
                  onChange={updatePrompt}
                  disabled={offline || !boundHost}
                  active={open}
                />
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
                {isPhone ? null : <span className="grow" />}
                {/* Brings back the newest, like the chord in an empty draft. */}
                {stashes.length > 0 ? (
                  <button
                    type="button"
                    className="q-stash"
                    onClick={toggleStash}
                    disabled={
                      prompt.trim().length > 0 ||
                      attachments.attachments.length > 0 ||
                      references.length > 0
                    }
                    title={titleWithShortcut(t("composer:stash.restoreTitle"), "composer.stash")}
                    aria-label={t("composer:stash.restoreTitle")}
                  >
                    <ArchiveRestoreIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
                    {isPhone
                      ? null
                      : stashes.length > 1
                        ? t("composer:stash.stashedCount", { count: stashes.length })
                        : t("composer:stash.stashed")}
                  </button>
                ) : null}
                {controls}
                <button
                  type="button"
                  className={cn("q-send", canStart && "ready")}
                  disabled={!canStart}
                  onClick={() => void submit()}
                  title={disabledReason ?? undefined}
                  aria-label={
                    starting
                      ? t("newThread.starting")
                      : savedStart
                        ? t("newThread.checkStart")
                        : t("newThread.start")
                  }
                >
                  <ArrowUpIcon className="q-icon" strokeWidth={2} aria-hidden />
                </button>
              </div>
              {editor.phoneMenu}
            </fieldset>

            <div className="flex min-h-7 min-w-0 flex-wrap items-center gap-x-3 gap-y-2 px-1">
              <DraftMachineChip preset={preset} text={prompt} fallback={hostChip} />
              {branchToolbar}
              {note ? (
                <span
                  role={modelProblem ? "alert" : undefined}
                  className={cn("text-xs", modelProblem ? "text-destructive" : "text-fg-3")}
                >
                  {note}
                </span>
              ) : null}
              <span className="ms-auto hidden shrink-0 items-center gap-1.5 text-xs text-fg-3 sm:inline-flex">
                {/* The send key follows the "Enter sends" setting, as in a thread. */}
                <Kbd>{multiline ? `${MOD} ${ENTER}` : ENTER}</Kbd>
                {starting
                  ? worktree && fromOrigin
                    ? t("newThread.fetching")
                    : t("newThread.starting")
                  : t("newThread.startShortcut")}
                {starting ? null : (
                  <>
                    <ShortcutCaps command="composer.startInBackground" className="ms-2" />
                    {t("newThread.backgroundShortcut")}
                  </>
                )}
              </span>
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}
