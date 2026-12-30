import {
  ArchiveRestoreIcon,
  ArrowUpIcon,
  AtSignIcon,
  CheckIcon,
  CornerDownRightIcon,
  GoalIcon,
  ListEndIcon,
  PaperclipIcon,
  PlusIcon,
  SquareIcon,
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
import { KeyCaps, TAB } from "@/components/ui/kbd";
import { Menu, MenuContent, MenuContextTrigger } from "@/components/ui/menu";
import { HeldButton, SpotTip } from "@/components/ui/tips";
import { Tip } from "@/components/ui/tooltip";
import { AttachMenu, offersCamera } from "@/features/attachments/AttachMenu";
import { AttachmentTray } from "@/features/attachments/AttachmentTray";
import {
  beginSend,
  cancelUploadWait,
  endSend,
  isUnclearRow,
  noticeUnsent,
  type SendTarget,
  sendPhase,
  unclearSends,
  useSendPhase,
  waitForUploads,
} from "@/features/attachments/pendingSends";
import { threadTrayKey } from "@/features/attachments/persistence";
import {
  readTray,
  useAttachmentDrafts,
  useAttachShortcut,
} from "@/features/attachments/use-attachments";
import { useCaptureSlot } from "@/features/capture/target";
import { compactThread, parseCompactCommand } from "@/features/compaction/compaction";
import { focusOnOpen, typeInto } from "@/features/composer/autofocus";
import {
  cachedGoalSupport,
  loadHarnessCommandList,
  useCachedGoalSupport,
} from "@/features/composer/menuSources";
import {
  bringBack,
  isSlotOccupied,
  readSlot,
  setAside,
  slotStashKey,
} from "@/features/drafts/slot";
import { GoalChip } from "@/features/goals/GoalChip";
import {
  goalActionLabel,
  goalStopsTurn,
  parseGoalCommand,
  sendAsGoal,
} from "@/features/goals/goals";
import { isModelPlaceholder, shownModel } from "@/features/models/modelChoice";
import { useHarnessModels } from "@/features/models/modelStore";
import { sendAsSideChat } from "@/features/sideChats/composerSideChat";
import { parseSideChatCommand } from "@/features/sideChats/sideChats";
import {
  placeholderHeight,
  placeholderWidth,
  suggestionKeyAction,
  suggestionToAccept,
  useOfferedSuggestion,
  useSuggestionAnnouncement,
} from "@/features/suggestions/promptSuggestion";
import { EnhancePromptButton } from "@/features/text-generation/EnhancePromptButton";
import { useThreadExtras } from "@/features/threads/extras";
import { isOpenThread, planSendAndNext } from "@/features/threads/flow";
import { DictationButton } from "@/features/voice/DictationButton";
import { wslDistroFromPlatform } from "@/features/wsl/wslPaths";
import type { QueuedMessage, ThreadSummary } from "@/gen";
import { useLatest } from "@/hooks/use-latest";
import { useIsPhone } from "@/hooks/use-media-query";
import { isTurnRunning } from "@/lib/agent";
import { canStopTurn } from "@/lib/agentGlyph";
import { useFollowUpBehavior } from "@/lib/chatSettings";
import { composerCommands } from "@/lib/composerCommands";
import { sentPrompts } from "@/lib/composerHistory";
import {
  type ComposerReference,
  chipKey,
  readReferences,
  referenceKey,
  referencesKey,
  subscribeReferences,
  writeReferences,
} from "@/lib/composerReferences";
import {
  belowDraft,
  clearThreadDraftIfRevision,
  type DraftRevision,
  draftStorageKey,
  flushDrafts,
  readThreadDraft,
  readThreadDraftEntry,
  subscribeDraftChanges,
  threadDraftMark,
  writeThreadDraft,
} from "@/lib/drafts";
import { harnessLabel } from "@/lib/entities";
import { formatList, useActiveLocale } from "@/lib/i18n";
import { fixedThreadPlace, mayThreadGoTo } from "@/lib/keptHost";
import { chordFromEvent, matchCommand } from "@/lib/keybindings";
import { openPhonePanel } from "@/lib/phonePanels";
import {
  isOccupied,
  keepStash,
  MAX_STASHES,
  pushStash,
  readStashes,
  stashAction,
  useStashes,
} from "@/lib/promptStash";
import { showComposer } from "@/lib/shownComposers";
import { isSaidBy, type QueuedEdit, queuedEdits } from "@/lib/sideDrafts";
import {
  clientItemId,
  consumeComposerRestore,
  editQueuedMessage,
  forceStopTurn,
  getState,
  interruptThread,
  loadEarlierUntil,
  pushToast,
  sendMessage,
  setUi,
  sliceFor,
  store,
  threadTarget,
  toastAddedToDraft,
  useApp,
} from "@/lib/store/appStore";
import { useLinkDown } from "@/lib/store/linkDown";
import { LOCAL_MACHINE, scopedThreadId } from "@/lib/store/machines";
import { frontOwner } from "@/lib/store/pageOwner";
import { forgetRefusedSend, useRefusedSend } from "@/lib/store/refusedSends";
import { cn } from "@/lib/utils";
import { sizesItself } from "./AnswerField";
import { chipsToSend, composerMessage } from "./composerMessage";
import {
  boxMetrics,
  type PhoneBoxWidth,
  phoneBoxCap,
  phoneBoxLine,
  phoneRowExpanded,
  resizedCompactWidth,
  unwrappedWidth,
  wrapsByHeight,
} from "./phoneComposer";
import { PressButton, PressHeldButton, PressMenuItem } from "./pressed";
import { useTypedAnswersBack } from "./questionDraft";
import {
  beginEditSave,
  type EditBase,
  editSaveOf,
  endEditSave,
  onEditAnswer,
  tellEditAnswer,
  useSavingEdit,
} from "./queuedEditSave";
import { ThreadControls } from "./ThreadControls";
import { useComposerBox, useComposerEditor } from "./useComposerEditor";
import { FileDropOverlay, useFileDrop } from "./useFileDrop";

/**
 * Whether the composer holds something to send: the send button and Enter (or
 * the send chord) both ask this. Without a live daemon only text can wait in
 * the outbox; chips count, since they go as plain lines of text.
 */
export function hasSendable(input: {
  writable: boolean;
  editing: boolean;
  text: string;
  attachments: number;
  references: number;
}): boolean {
  // Editing a queued message saves its text. Emptied, it is still worth
  // saving only when the message keeps files (`attachments` is then the
  // message's own), or the queue would later start a turn with nothing in it.
  if (input.editing)
    return input.writable && (input.text.trim().length > 0 || input.attachments > 0);
  const words = input.text.trim().length > 0;
  const chips = input.references > 0;
  if (!input.writable) return input.attachments === 0 && (words || chips);
  return words || input.attachments > 0 || chips;
}

/** An empty queue: one list, so it keeps its identity between renders. */
const NO_ROWS: QueuedMessage[] = [];

/**
 * The version an edit of `message` replaces: the one it was begun from. For an edit that
 * notes none, begun on an older daemon or kept by an older build, the text says whether
 * it is still that one.
 */
function editBase(
  kept: { originalText: string; revision?: number | undefined } | null,
  message: QueuedMessage,
): Pick<EditBase, "revision" | "isChanged"> {
  if (kept?.revision !== undefined) return { revision: kept.revision };
  const { revision } = message;
  const isChanged = kept !== null && revision !== undefined && message.text !== kept.originalText;
  return { revision, ...(isChanged ? { isChanged } : {}) };
}

/** What people wrote in a thread, as far as it is loaded, oldest first. */
const saidIn = (threadId: string) =>
  (getState().logs[threadId]?.turns ?? [])
    .flatMap(({ items }) => items)
    .flatMap((item) => (item.kind === "message" && item.role === "user" ? [item] : []));

/** How long a message that started may take to show in the transcript, in ms. */
const STARTED_WAIT_MS = 5_000;

/**
 * How long a window that has an edit open has to hand it back, before one that only shows
 * the thread does, in ms: the typing goes on there.
 */
const OPEN_ELSEWHERE_MS = 1_000;

/**
 * Tells what the message of a Save without an answer said when it started. Undefined
 * where nothing says it: it was removed, or is not among what this app has read. At once
 * where there was no such Save, as nothing has to be known then.
 */
function whenSaid(
  threadId: string,
  sent: QueuedEdit["sent"],
  tell: (text: string | undefined) => void,
): () => void {
  const look = () => {
    const all = saidIn(threadId);
    if (sent?.item !== undefined) return all.find(({ itemId }) => itemId === sent.item);
    // An older computer names no id for it. There the saved words are it, but only where
    // they came after the Save: the same ones can have been said before.
    const before = all.findIndex(({ itemId }) => itemId === sent?.after);
    return before < 0 ? undefined : all.slice(before + 1).find(({ text }) => text === sent?.text);
  };
  const found = sent && look();
  if (!sent || found) {
    tell(found?.text);
    return () => undefined;
  }
  const finish = (text: string | undefined) => {
    stop();
    tell(text);
  };
  // Not counted while the thread itself is still being read.
  const giveUp = () => {
    if (getState().logs[threadId]?.loaded !== false) finish(undefined);
    else timer = setTimeout(giveUp, STARTED_WAIT_MS);
  };
  let timer: ReturnType<typeof setTimeout> = setTimeout(giveUp, STARTED_WAIT_MS);
  const unsubscribe = store.subscribe(() => {
    const said = look();
    if (said) finish(said.text);
  });
  const stop = () => {
    clearTimeout(timer);
    unsubscribe();
  };
  return stop;
}

/** Keeps the words of an open edit, with the version of its message they replace. */
function keepEdit(
  place: readonly string[],
  messageId: string,
  { originalText, revision }: EditBase,
  text: string,
  sent?: QueuedEdit["sent"],
  isSameWords = false,
): QueuedEdit {
  const base = { messageId, originalText, ...(revision === undefined ? {} : { revision }) };
  const edit = { ...base, text, ...(sent ? { sent } : {}) };
  queuedEdits.write(place, edit, isSameWords);
  return edit;
}

/** Whether an edit was undone to what it began from. It is stored for the other windows on it. */
const isUndone = (edit: QueuedEdit) => isSaidBy(edit, undefined);

/** Whether a message that still waits certainly says all of an edit. */
const isSaidInQueue = (edit: QueuedEdit, message: QueuedMessage) =>
  isSaidBy({ ...edit, originalText: message.text }, undefined);

/** The tallest the box grows: 132 px on a desktop, four lines on a phone. */
function boxCap(element: HTMLTextAreaElement, phone: boolean): number {
  return phone ? phoneBoxCap(element) : 132;
}

/**
 * Whether the stylesheet sizes the desktop's box to its text (`field-sizing`),
 * so a key press measures nothing. A height left by the phone's layout goes.
 */
function boxSizesItself(element: HTMLTextAreaElement, phone: boolean): boolean {
  if (phone || !sizesItself()) return false;
  if (element.style.height !== "") element.style.height = "";
  return true;
}

/**
 * Sets the box to the height `measure` reads from it at its natural one. The
 * room it had stays taken meanwhile: a shorter box makes the thread above
 * taller for a moment, and the browser would scroll it off its end.
 */
function resizeBox(element: HTMLTextAreaElement, measure: () => string): void {
  element.style.marginBottom = `${element.offsetHeight}px`;
  element.style.height = "auto";
  element.style.height = measure();
  element.style.marginBottom = "";
}

/** Takes the chips a send carried out of a draft; one added meanwhile stays. */
function removeSentReferences(key: string, sent: readonly ComposerReference[]): void {
  if (sent.length === 0) return;
  const sentKeys = new Set(sent.map(chipKey));
  writeReferences(
    key,
    readReferences(key).filter((reference) => !sentKeys.has(chipKey(reference))),
  );
}

export function Composer({ summary }: { summary: ThreadSummary }) {
  "use memo";
  const { t } = useTranslation(["composer", "common", "thread"]);
  const focusNonce = useApp((state) => state.ui.focusComposerNonce);
  const connection = useApp((state) => state.connection.status);
  const hostOnline = useApp((state) => state.hosts[summary.host]?.online ?? false);
  const hostName = useApp((state) => state.hosts[summary.host]?.name ?? summary.host);
  const hostWslDistro = useApp((state) =>
    wslDistroFromPlatform(state.hosts[summary.host]?.platform),
  );
  // The box's text and its recall live together: anything that puts text in
  // the box goes through `box.show`, which closes an open recall (ADR-119).
  const box = useComposerBox(() => readThreadDraft(summary.host, summary.thread_id));
  const text = box.text;
  const trayKey = threadTrayKey(summary.host, summary.thread_id);
  /**
   * This thread's send on its way, if any (ADR-260). It belongs to the tray,
   * not to this component: leaving and coming back neither loses nor repeats it.
   */
  const phase = useSendPhase(trayKey);
  const sending = phase !== null;
  /** It waits for its uploads; the box can still be typed in. */
  const waitingForUploads = phase === "uploads";
  /**
   * The queued message open for editing, with the text it replaced.
   *
   * Two texts stay separate: the box while editing (the edit buffer) and the
   * saved text of the message being edited. The thread's own draft stays in
   * storage untouched, so Cancel reads it back and restores whatever is really
   * saved — including text another tab wrote during the edit.
   */
  const [openEdit, setEditing] = useState<
    | (EditBase & {
        /** The thread it belongs to: a switch shows the next one before this clears. */
        threadId: string;
        messageId: string;
      })
    | null
  >(null);
  const editing = openEdit?.threadId === summary.thread_id ? openEdit : null;
  /** What is kept of the open edit, as this box shows it. */
  const ownEdit = useRef<QueuedEdit | null>(null);
  /** The edit on screen now, for what started before it. */
  const editingRef = useLatest(editing);
  const editSaving = useSavingEdit(trayKey);
  /** The thread whose unsaved edit was looked for, once each time it is shown. */
  const editLookedFor = useRef<string | null>(null);
  const followUp = useFollowUpBehavior();
  const running = isTurnRunning(summary);
  const pendingStop = useApp((state) => state.pendingActions?.[summary.thread_id] === "interrupt");
  const stopping = pendingStop || summary.turn_controls?.stopping;
  const forceTarget = summary.turn_controls?.force_stop;
  const restart = summary.turn_controls?.steer_mode === "restart";
  const canSteer =
    summary.steer &&
    !(summary.harness === "claude_code" && text.trimStart().startsWith("/")) &&
    !stopping &&
    !!summary.active_turn_id &&
    (summary.turn_controls?.steer_ready ?? true);
  // `defaultAction` is set below, once `reachable` is known: a reply written
  // while the daemon is out of reach always waits in the queue (ADR-093).
  // Rows come from the queue cache, which the daemon serves separately from
  // the summary; a bounded page is all this composer needs to act on.
  const queued = useApp((state) => state.queues[summary.thread_id]?.queued);
  /** The rows, or undefined while messages wait that are not loaded yet. */
  const queueRows = queued ?? (summary.queued_count === 0 ? NO_ROWS : undefined);
  const ref = useRef<HTMLTextAreaElement | null>(null);
  const rootRef = useRef<HTMLFieldSetElement | null>(null);
  const isPhone = useIsPhone();
  /**
   * The revision of the text this composer is showing: set when the draft is
   * loaded, when it is written, and when another tab's change is adopted.
   */
  const revision = useRef<DraftRevision | null>(null);
  /** The thread this component is showing now; a send started on another must not touch it. */
  const shownThread = useRef({ host: summary.host, threadId: summary.thread_id });
  /**
   * Whether the box shows that thread's own draft now: not another thread, and
   * not a queued message opened over the draft. Only then may a send that
   * landed empty it.
   */
  const showsDraftOf = (host: string, threadId: string) =>
    shownThread.current.host === host &&
    shownThread.current.threadId === threadId &&
    editingRef.current === null;

  const terminalOpen = useApp((state) => state.ui.layout.terminalOpen);
  const view = useApp((state) => state.ui.layout.view);
  // The labels are read from the catalogue when the list is built, so a
  // language switch must rebuild it.
  const language = useActiveLocale();
  const threadExtras = useThreadExtras();
  const commands = useMemo(
    () =>
      composerCommands(summary, {
        terminalOpen,
        view,
        phone: isPhone,
        openPhonePanel,
        sideChats: threadExtras,
        compact: true,
        language,
      }),
    [summary, terminalOpen, view, isPhone, language, threadExtras],
  );
  const workspaceTarget = useMemo(
    () => ({ host: summary.host, workspace: summary.workspace_path }),
    [summary.host, summary.workspace_path],
  );
  const commandTarget = useMemo(
    () => ({
      host: summary.host,
      harness: summary.harness,
      agentId: summary.agent_id ?? null,
      workspace: summary.workspace_path,
      threadId: summary.thread_id,
    }),
    [summary.host, summary.harness, summary.agent_id, summary.workspace_path, summary.thread_id],
  );
  const menuListId = `composer-menu-${summary.thread_id}`;
  const draftRefsKey = referencesKey("thread", summary.host, summary.thread_id);
  const references = useSyncExternalStore(
    (listener) => subscribeReferences(draftRefsKey, listener),
    () => readReferences(draftRefsKey),
    () => readReferences(draftRefsKey),
  );
  const draftSlot = useMemo(
    () => ({ scope: "thread" as const, host: summary.host, target: summary.thread_id }),
    [summary.host, summary.thread_id],
  );
  const draftStashKey = slotStashKey(draftSlot);
  const stashes = useStashes(draftStashKey);

  const online = connection === "online";
  // A connection that stays down can't confirm a Stop (the header's rule).
  const stale = useLinkDown();
  /** A request reaches the daemon now: what uploads and a capture need. */
  const writable = online && hostOnline;
  /**
   * What the box shows and offers. A drop that may be over in a moment changes
   * none of it (ADR-297): a Stop, a steer and an answer pressed meanwhile wait
   * for the reconnect, and each names the turn or question it is for.
   */
  const reachable = writable || (connection === "degraded" && !stale && hostOnline);
  // Steering needs the running turn's daemon now, so the button shows Steer
  // only when a press would really steer; offline it queues and says so.
  const stopNotice = forceTarget ? (
    <div className="q-stop-notice" role="status">
      <span>{t("queue.unresponsive")}</span>
      <button
        className="q-btn secondary"
        type="button"
        disabled={!reachable || pendingStop}
        onClick={() => void forceStopTurn(summary.thread_id, forceTarget)}
      >
        {t("queue.forceStop")}
      </button>
    </div>
  ) : stopping ? (
    // The Stop in Send's slot is only a glyph, so the words go here, on a
    // desktop as on a phone (ADR-180).
    <div className="q-stop-notice" role="status">
      {t("thread:header.stopping")}
    </div>
  ) : null;
  // Why the draft in the box did not go (ADR-315), for whoever comes back to it
  // after the toast went.
  const { key: ownMachine, threadId: ownId } = threadTarget(summary.thread_id);
  const refused = useRefusedSend(ownMachine, ownId);
  useEffect(() => {
    // Nothing is left of the draft it was about. A recalled prompt is no draft.
    if (refused === null || editing || box.history.current.index >= 0) return;
    if (text === "" && !isSlotOccupied(draftSlot)) forgetRefusedSend(ownMachine, ownId, refused.id);
  }, [refused, editing, text, draftSlot, ownMachine, ownId, box.history]);
  const refusedNotice =
    refused !== null && !editing ? (
      <div className="q-stop-notice" data-refused-send>
        <span>
          <b>{t("thread:stream.notSent")}</b> <bdi>{refused.why}</bdi>
        </span>
        <button
          type="button"
          className="q-ibtn"
          aria-label={t("common:close")}
          onClick={() => forgetRefusedSend(ownMachine, ownId, refused.id)}
        >
          <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </button>
      </div>
    ) : null;
  const defaultAction = running && canSteer && reachable ? followUp : "queue";
  // A text reply to a thread the daemon already has can be written and sent
  // while its host reconnects: the outbox holds it and sends it when the host
  // is back (ADR-093). Sending files, mentions, steering and queue edits still
  // need a live daemon, so they stay behind `reachable`.
  const typable = reachable || !summary.thread_id.startsWith("local-");
  /**
   * Why files cannot be added right now. Out of reach they can: they wait in
   * the tray and upload once the host is back, and Send waits with them. The
   * tray is the draft's, so while a queued message has the box it takes none;
   * that message keeps the files it was queued with.
   */
  const attachReason = editing
    ? t("edit.filesFixed")
    : typable
      ? null
      : t("disabled.attachOffline", { host: hostName });
  const canAttach = attachReason === null;
  // Nothing is said while the first connect is still under way either.
  const disabledReason = stale
    ? t("disabled.offline", { host: hostName })
    : !hostOnline
      ? t("disabled.unreachable", { host: hostName })
      : null;
  const attachments = useAttachmentDrafts(trayKey, {
    enabled: writable,
    // A thread still being created can't take the text alone either.
    disabledReason: writable
      ? null
      : t(typable ? "disabled.filesWait" : "disabled.attachOffline", { host: hostName }),
    accepts: canAttach,
    refusal: attachReason,
    // Picked for the draft, and an edit has the box by now: say where they went.
    onLateFiles: () => {
      if (editingRef.current) toastAddedToDraft();
    },
  });
  /** The draft's files now, for a row that shows up later. */
  const trayTasks = useLatest(attachments.tasks);
  const fileDrop = useFileDrop(typable, attachments.addFiles, {
    acceptsFiles: canAttach,
    onRefused: attachments.refuseFiles,
    wslDistro: hostWslDistro,
    onDropPaths: (paths) => {
      const joined = paths.join(" ");
      update(box.text ? `${box.text.trimEnd()} ${joined}` : joined);
    },
  });
  const setReferences = useCallback(
    (next: ComposerReference[]) => writeReferences(draftRefsKey, next),
    [draftRefsKey],
  );

  const editor = useComposerEditor({
    box,
    onTextChange: (value) => {
      // A phone has no Tab key: a space typed into the empty box takes the
      // offered suggestion, as T3 Code mobile does. A leading space has no
      // other use in an empty reply.
      if (isPhone && value === " " && text.length === 0 && suggestion.text !== null) {
        acceptSuggestion("");
        return;
      }
      update(value, true);
    },
    inputRef: ref,
    prompts: () => sentPrompts(getState().logs[summary.thread_id]),
    loadEarlierPrompts: (wanted) => {
      const threadId = summary.thread_id;
      if (getState().logs[threadId]?.earlier === undefined) return null;
      const count = () => sentPrompts(getState().logs[threadId]).length;
      const had = count();
      const found = () => count() > had;
      return loadEarlierUntil(threadId, found, wanted).then(found);
    },
    undo: {
      key: editing ? JSON.stringify([trayKey, editing.messageId]) : trayKey,
      host: summary.host,
      computer: threadTarget(summary.thread_id).key ?? LOCAL_MACHINE,
    },
    menusEnabled: reachable,
    isPhone,
    listId: menuListId,
    workspace: workspaceTarget,
    commandTarget,
    actions: commands,
    currentThreadId: summary.thread_id,
    // While a queued message is open the box holds it, not the draft: the
    // draft's chips wait for it.
    references: editing ? [] : references,
    // A chip added during the edit joins the draft's chips, never replaces them.
    storedReferences: () => readReferences(draftRefsKey),
    onReferencesChange: setReferences,
    attachments,
    enterAlwaysSends: editing !== null,
    // While a turn runs the other chord is the opposite of queue or steer;
    // with nothing running there is no opposite, so it sends and goes to the
    // next thread (T3's "Send and go to next", ADR-110).
    onSubmit: (opposite) => void (running ? submit(opposite) : submit(false, opposite)),
    onKeyDown: (event) => {
      // An offered suggestion (ADR-143): plain Tab or Right Arrow takes it,
      // Escape dismisses it. Only while the box is empty and showing one;
      // otherwise these keys do what they always do.
      if (suggestion.text !== null) {
        const action = suggestionKeyAction(event);
        if (action) {
          event.preventDefault();
          if (action === "accept") acceptSuggestion();
          else suggestion.dismiss();
          return true;
        }
      }
      // Alt/Option+Up with the caret at the very start edits the newest
      // queued message; the chord is rebindable in Settings → Shortcuts.
      if (editing || (queued?.length ?? 0) === 0) return false;
      const chord = chordFromEvent(event);
      const element = event.currentTarget;
      if (
        !chord ||
        matchCommand(chord) !== "thread.editQueuedMessage" ||
        (element.selectionStart ?? 0) !== 0 ||
        (element.selectionEnd ?? 0) !== 0
      ) {
        return false;
      }
      event.preventDefault();
      const newest = queued?.[(queued?.length ?? 0) - 1];
      if (newest) beginEdit(newest);
      return true;
    },
    onStash: () => toggleStash(),
    autosize: () => autosize(),
    dropRoot: rootRef,
  });

  // Before paint: the thread left must not show its words in this one.
  useLayoutEffect(() => {
    shownThread.current = { host: summary.host, threadId: summary.thread_id };
    const entry = readThreadDraftEntry(summary.host, summary.thread_id);
    box.show(entry.text);
    revision.current = entry.revision;
    editor.reset();
    // An edit left open here is kept (`queuedEdits`) and reopens below.
    editLookedFor.current = null;
    setEditing(null);
    setUi({ queuedEdit: null });
  }, [summary.host, summary.thread_id, editor.reset, box.show]);

  useEffect(() => showComposer(summary.host, summary.thread_id), [summary.host, summary.thread_id]);

  useEffect(() => {
    if (focusNonce > 0) ref.current?.focus();
  }, [focusNonce]);

  // Whoever opens a thread, or types with the focus nowhere, is writing to it.
  // Not on a thread that waits for an answer: they came to read what it asks.
  const waitsForAnswer = useLatest(summary.agent_state === "awaiting_approval");
  // biome-ignore lint/correctness/useExhaustiveDependencies: another thread is the trigger
  useEffect(() => {
    if (waitsForAnswer.current) return;
    return focusOnOpen(() => ref.current);
  }, [summary.host, summary.thread_id]);
  useEffect(
    () =>
      typeInto(
        () => ref.current,
        () => waitsForAnswer.current,
      ),
    [],
  );

  // Another tab may edit this thread's draft. Adopt its text only while this
  // composer has no unsaved edit of its own: an active queue edit owns the box,
  // and adopting a draft would silently replace the text being edited.
  useEffect(() => {
    return subscribeDraftChanges((change) => {
      if (change.scope !== "thread") return;
      // A change names the host as it is stored, with its computer (ADR-323).
      const key = draftStorageKey(change.scope, change.host, change.target);
      if (key !== draftStorageKey("thread", summary.host, summary.thread_id)) return;
      if (editing) return;
      editor.reset();
      revision.current = change.revision;
      box.show(change.text);
    });
  }, [summary.host, summary.thread_id, editing, editor.reset, box.show]);

  const { discard: discardFiles } = attachments;
  // A send the daemon could not confirm left its draft here as the only copy.
  // When the recovered **May have been delivered** row appears, the row holds
  // the words, so the copy goes instead of inviting a second send.
  useEffect(() => {
    const pending = unclearSends.get(trayKey);
    if (!pending || sending || editing) return;
    if (!queued?.some((message) => isUnclearRow(pending, message))) return;
    unclearSends.delete(trayKey);
    // The row has the files too. A chip whose file was changed since (drawn
    // on) holds something the row does not, so it stays, like one added since.
    const sentFiles = new Map(pending.files.map((file) => [file.key, file.id]));
    discardFiles(
      trayTasks.current
        .filter(({ key, snapshot }) => snapshot.blob && sentFiles.get(key) === snapshot.blob.id)
        .map((task) => task.key),
    );
    // The row carries the sent chips as text, so they leave like a confirmed
    // send's; a chip added since stays.
    removeSentReferences(draftRefsKey, pending.references);
    // A recalled prompt was never the stored draft: that one is still unsent,
    // and comes back to the box unless newer text has it.
    if (pending.recalled) {
      if (box.history.current.index < 0 || text.trim() !== pending.boxText) return;
      const stored = readThreadDraftEntry(summary.host, summary.thread_id);
      revision.current = stored.revision;
      box.show(stored.text);
      return;
    }
    // Newer typing is the person's own text: the row only replaces the copy
    // that was sent. The daemon's row and the remembered copy are trimmed, so
    // a draft that differs only in surrounding whitespace is the same send.
    const browsing = box.history.current.index >= 0;
    if ((browsing ? box.history.current.draft : text).trim() !== pending.boxText) return;
    if (!clearThreadDraftIfRevision(summary.host, summary.thread_id, pending.revision)) return;
    revision.current = null;
    if (browsing) box.keepDraft("");
    else box.show("");
  }, [
    queued,
    text,
    editing,
    sending,
    trayKey,
    draftRefsKey,
    discardFiles,
    summary.host,
    summary.thread_id,
    box.show,
    box.history,
    box.keepDraft,
  ]);

  // A send pressed before this composer was opened again clears the stored
  // draft when it lands; this box, loaded from it meanwhile, follows.
  useEffect(() => {
    if (sending || editing || revision.current === null) return;
    if (readThreadDraftEntry(summary.host, summary.thread_id).revision !== null) return;
    revision.current = null;
    if (box.history.current.index >= 0) box.keepDraft("");
    else box.show("");
  }, [sending, editing, summary.host, summary.thread_id, box.history, box.keepDraft, box.show]);

  const composerRestores = useApp((state) => state.ui.composerRestores);
  // A restored prompt is adopted exactly once. React StrictMode runs effects
  // twice in development; without this guard the second run would read the
  // draft the first one just wrote and append the prompt again. Tokens grow,
  // and a thread's hand-overs are adopted in order.
  const consumedRestore = useRef(0);
  const newThreadOpen = useApp((state) => state.ui.newThreadOpen);
  useAttachShortcut(attachments.openPicker, !newThreadOpen);
  // A window capture (ADR-154) goes to this draft unless New thread is open.
  // It needs the computer at once, so it never waits in the tray.
  useCaptureSlot(
    trayKey,
    summary.host,
    !newThreadOpen,
    writable && canAttach,
    attachReason ?? (writable ? null : t("disabled.attachOffline", { host: hostName })),
  );

  // The harness's prediction of the next message (ADR-143), offered only in an
  // empty box with nothing in the way: no running turn, no queued message open
  // for editing, a daemon in reach.
  // A message on its way is the next prompt: another is not offered for the
  // moment until its turn starts.
  const onItsWay = useApp(
    (state) => state.logs[summary.thread_id]?.pending?.some((message) => !message.unsent) ?? false,
  );
  const suggestion = useOfferedSuggestion(summary, {
    empty: text.length === 0 && attachments.attachments.length === 0 && references.length === 0,
    blocked: editing !== null || running || !reachable || sending || onItsWay || newThreadOpen,
  });
  /**
   * Why Send (or an edit's Save) is off although there is something to send,
   * in words a phone shows above the box: it has no hover for the button's
   * title. Not for a failed file, whose own notice stands in the tray, nor for
   * a check that is over in a moment.
   */
  const heldReason =
    editing !== null
      ? reachable
        ? null
        : t("edit.offline", { host: hostName })
      : attachments.tasks.length > 0 &&
          !sending &&
          !(writable && (attachments.failed || attachments.checking))
        ? attachments.sendBlockedReason
        : null;
  /**
   * What an empty box says out of reach. A reply of words sends by itself
   * later; one with files, and an edit, do not, so they never promise it.
   */
  const boxReason =
    disabledReason === null || (heldReason !== null && isPhone)
      ? null
      : (heldReason ?? disabledReason);
  /**
   * Whether the empty box's placeholder is words to read rather than a plain
   * "Reply to …": on a phone, why the box can't send now (offline, the reply
   * waits in the outbox). Those wrap and count for the phone's layout like
   * text; a plain placeholder and a suggested prompt stay on one line. A ref,
   * so a frame callback from an earlier render measures what is on screen now.
   */
  const placeholderWords = useLatest(isPhone && boxReason !== null);
  const placeholderIsWords = () => placeholderWords.current;

  /**
   * The phone's two layouts (ADR-165): one row while the text fits a line,
   * the text over a toolbar row once it wraps. The ref answers at once, the
   * state re-renders.
   */
  const [phoneExpanded, setPhoneExpanded] = useState(false);
  /** Names the current default in the phone's Queue / Steer menu. */
  const choiceDefaultId = useId();
  /** Tells a screen reader that holding the phone's Send offers the choice. */
  const choiceHoldId = useId();
  const phoneExpandedRef = useRef(false);
  /** The text's width in the one-row slot, measured while the row is one. */
  const compactWidth = useRef(0);
  /** The text (or the reason it can't send) that last expanded the row. */
  const expandedFor = useRef<string | null>(null);
  const layoutPhoneRow = (element: HTMLTextAreaElement) => {
    const { lineHeight, padX, padY } = boxMetrics(element);
    const expanded = phoneExpandedRef.current;
    if (!expanded) compactWidth.current = Math.max(0, element.clientWidth - padX);
    // Why the box can't send counts as text: cutting it would hide that the
    // reply is held. A plain placeholder and a suggested prompt never expand
    // the row: a prompt comes by itself, and nothing may move for it (ADR-295).
    const empty = element.value.length === 0;
    const reason = empty && placeholderIsWords() && element.placeholder.length > 0;
    const contentHeight = (reason ? placeholderHeight(element) : element.scrollHeight) - padY;
    // The unwrapped width only matters for one line in the expanded row:
    // text that wraps (or a long paste) is decided by its height alone, and
    // the measurement is skipped rather than run for nothing.
    const needsWidth = expanded && (!empty || reason) && !wrapsByHeight(contentHeight, lineHeight);
    const next = phoneRowExpanded({
      hasText: !empty || reason,
      expanded,
      lineHeight,
      contentHeight,
      naturalWidth: needsWidth ? (reason ? placeholderWidth(element) : unwrappedWidth(element)) : 0,
      compactWidth: compactWidth.current,
    });
    if (next === expanded) return;
    // Belt and braces: a text that just expanded the row never collapses it
    // again by itself, so a measurement that disagrees between the two
    // layouts can't make them trade places.
    const shown = empty ? (reason ? `\u0000${element.placeholder}` : "") : element.value;
    if (!next && expandedFor.current === shown) return;
    expandedFor.current = next ? shown : null;
    phoneExpandedRef.current = next;
    setPhoneExpanded(next);
  };

  /** The height its words ask for, read at its natural one; null when not laid out. */
  const naturalHeight = (element: HTMLTextAreaElement): string | null => {
    // An empty box is one line on a phone, however a browser measures a
    // placeholder that would wrap (it is cut with an ellipsis instead), unless
    // it says why the box can't send.
    const empty = element.value.length === 0;
    const shown =
      empty && placeholderIsWords()
        ? Math.max(element.scrollHeight, placeholderHeight(element))
        : empty && isPhone
          ? phoneBoxLine(element)
          : element.scrollHeight;
    if (isPhone) layoutPhoneRow(element);
    return element.scrollHeight === 0 ? null : `${Math.min(shown, boxCap(element, isPhone))}px`;
  };

  /**
   * Makes the box as tall as its text, up to its cap: the one rule for it,
   * whatever put the text there. Put away while a card over it is answered, or
   * for the terminal (quiet.css), it measures as nothing and keeps the height
   * it had.
   */
  const autosize = () => {
    const element = ref.current;
    if (!element || boxSizesItself(element, isPhone)) return;
    const before = element.style.height;
    resizeBox(element, () => naturalHeight(element) ?? before);
  };

  // On a phone the box's text decides its layout, however the text arrived
  // (typing, a send clearing it, a restore, another tab), and the box is
  // measured again once the layout changed its width.
  // biome-ignore lint/correctness/useExhaustiveDependencies: autosize reads the box itself; text and layout are what change it.
  useLayoutEffect(() => {
    if (isPhone) autosize();
  }, [isPhone, text, phoneExpanded, boxReason]);

  // The box's width changes without its text too: the screen turns, a window
  // is resized, the mic widens while it listens. The layout is decided again
  // at the new width, from measurements made for it. A width change that the
  // layout's own switch caused is only noted, so the two never chase each
  // other.
  const autosizeRef = useLatest(autosize);
  // The next thread's draft has its own height, once it is in the box.
  // biome-ignore lint/correctness/useExhaustiveDependencies: another thread is the trigger
  useLayoutEffect(() => {
    const frame = requestAnimationFrame(() => autosizeRef.current());
    return () => cancelAnimationFrame(frame);
  }, [summary.host, summary.thread_id]);
  /** The phone's mic, whose width changes while it listens (its timer). */
  const micRef = useRef<HTMLSpanElement | null>(null);
  useEffect(() => {
    const element = ref.current;
    if (!isPhone || !element || typeof ResizeObserver === "undefined") return;
    // One re-layout per frame, after the observers have all reported: laying
    // out inside their callback would resize what they watch in the same
    // frame and the browser reports an undelivered-notifications loop.
    let frame = 0;
    const relayout = () => {
      // A new width is a new decision: the text that expanded the row may
      // fit the wider one now.
      expandedFor.current = null;
      if (frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        autosizeRef.current();
      });
    };
    let last: PhoneBoxWidth | null = null;
    const boxObserver = new ResizeObserver((entries) => {
      const width = entries[entries.length - 1]?.contentRect.width ?? element.clientWidth;
      const current = { width, expanded: phoneExpandedRef.current };
      const resized = resizedCompactWidth(last, current, compactWidth.current);
      last = current;
      if (resized === null) return;
      compactWidth.current = resized;
      relayout();
    });
    boxObserver.observe(element);
    // Under wrapped text the box keeps the full width while the mic grows or
    // shrinks (dictation starting, then ending), so the box can't see it; the
    // out-of-sight one-row slot changes by the mic's change, the other way.
    // In the one row the box itself shrinks or grows and is measured afresh.
    const mic = micRef.current;
    let micWidth: number | null = null;
    const micObserver = new ResizeObserver((entries) => {
      const width = entries[entries.length - 1]?.contentRect.width ?? 0;
      const previous = micWidth;
      micWidth = width;
      if (previous === null || Math.abs(previous - width) < 0.5) return;
      if (!phoneExpandedRef.current || compactWidth.current <= 0) return;
      compactWidth.current = Math.max(0, compactWidth.current - (width - previous));
      relayout();
    });
    if (mic) micObserver.observe(mic);
    return () => {
      boxObserver.disconnect();
      micObserver.disconnect();
      if (frame) cancelAnimationFrame(frame);
    };
  }, [isPhone]);

  // A phone has no Tab or Escape key: it is told about the button instead.
  const announceWords = useCallback(
    (words: string) =>
      t(isPhone ? "suggestion.announcePhone" : "suggestion.announce", { text: words }),
    [t, isPhone],
  );
  const suggestionAnnouncement = useSuggestionAnnouncement(suggestion, announceWords);

  /**
   * Puts the offered suggestion in the box, ready to edit or send. `draft` is
   * what the box holds besides it: a phone's accepting space is not a draft.
   */
  const acceptSuggestion = (given?: string) => {
    const draft = given !== undefined ? given : (ref.current?.value ?? text);
    const accepted = suggestionToAccept(suggestion.text, draft);
    if (accepted === null) return;
    editor.reset();
    update(accepted);
    requestAnimationFrame(() => {
      const element = ref.current;
      if (!element) return;
      // A tap is not keyboard navigation: no focus ring for the box it fills.
      element.focus({ focusVisible: false } as FocusOptions);
      element.setSelectionRange(accepted.length, accepted.length);
      autosize();
    });
  };

  const showText = box.show;
  /** Puts the changed text of a queued message in the stash: another text has the box. */
  const stashEdit = useCallback(
    (edited: string, title: string) => {
      const entry = { text: edited, attachments: [], references: [], at: Date.now() };
      const stored = keepStash(draftStashKey, entry);
      pushToast({ variant: "info", title, ...(stored ? {} : { description: t("stash.held") }) });
    },
    [draftStashKey, t],
  );
  const keepEditAside = useCallback(
    (text: string) => {
      if (text.trim()) stashEdit(text, t("edit.stashedOther"));
    },
    [stashEdit, t],
  );

  const update = useCallback(
    (value: string, typed = false) => {
      showText(value, typed);
      // While editing a queued message the box holds that message, not the
      // thread's draft; the draft stays in storage untouched for Cancel.
      if (!editing) {
        revision.current = writeThreadDraft(summary.host, summary.thread_id, value);
      } else {
        const { messageId } = editing;
        const place = [summary.host, summary.thread_id, messageId];
        // Also the words from before: removed, it would close in every other window.
        ownEdit.current = keepEdit(place, messageId, editing, value, ownEdit.current?.sent);
      }
    },
    [summary.host, summary.thread_id, editing, showText],
  );

  /**
   * Adds words below the thread's draft. A queued message open for editing
   * keeps the box: the words wait in the stored draft for its end. True when
   * the box shows them.
   */
  const addToDraft = (words: string, gap?: string): boolean => {
    const merged = belowDraft(readThreadDraft(summary.host, summary.thread_id), words, gap);
    if (editing) writeThreadDraft(summary.host, summary.thread_id, merged);
    else update(merged);
    return !editing;
  };
  const addToDraftRef = useLatest(addToDraft);

  // A rewind (or a quote) hands back text. The draft that was already in the
  // box stays above it instead of being replaced, and a recall that was open
  // closes: the box is the draft again, so a send clears it.
  useEffect(() => {
    const mine = composerRestores.filter(
      (restore) =>
        restore.threadId === summary.thread_id &&
        (restore.owner === undefined || restore.owner === frontOwner()) &&
        restore.token > consumedRestore.current,
    );
    if (mine.length === 0) return;
    let inBox = true;
    for (const restore of mine) {
      consumedRestore.current = restore.token;
      if (restore.prompt) inBox = addToDraftRef.current(restore.prompt);
      // Files alone go to the draft's tray, which an edit keeps out of sight.
      else if (restore.attachments.length > 0) inBox = editingRef.current === null;
      attachments.restore(restore.attachments);
      consumeComposerRestore(restore.token);
    }
    if (!inBox) {
      toastAddedToDraft();
      return;
    }
    requestAnimationFrame(() => {
      const element = ref.current;
      if (!element) return;
      element.focus();
      element.setSelectionRange(element.value.length, element.value.length);
      autosizeRef.current();
    });
  }, [composerRestores, summary.thread_id, attachments.restore]);

  /**
   * Words dictated for a message that left the box before they were written
   * down (a queued message opened or closed meanwhile): they join the thread's
   * draft, and never land in the message that has the box now.
   */
  const dictatedElsewhere = (words: string) => {
    if (addToDraft(words, "\n")) requestAnimationFrame(() => autosizeRef.current());
    else toastAddedToDraft();
  };

  // A question or plan that ended before it was answered hands back what was
  // typed for it (ADR-260), and so does one answered without it (Skip, or a
  // suggestion picked instead). It joins the draft, never a queued message's edit.
  useTypedAnswersBack(summary.host, summary.thread_id, (typed) => {
    const current = readThreadDraft(summary.host, summary.thread_id);
    // Another window showing this thread may have put it there already.
    if (current.includes(typed)) return;
    if (addToDraft(typed, "\n")) requestAnimationFrame(() => autosizeRef.current());
  });

  // One rule for the send button and for Enter (or the send chord).
  const editedMessage = editing
    ? queued?.find((item) => item.message_id === editing.messageId)
    : undefined;
  const sendable = hasSendable({
    writable: reachable,
    editing: editing !== null,
    text,
    // Every file in the tray counts: one still uploading goes with the send
    // that waits for it.
    attachments: editing ? (editedMessage?.attachments.length ?? 0) : attachments.tasks.length,
    references: references.length,
  });
  // Only for the draft: its files and its send say nothing about an edit.
  const blocked = sending || attachments.sendBlockedReason !== null;

  /**
   * Sends the box. `opposite` is the other of queue and steer while a turn
   * runs; `next` then opens the next thread in the list, or a new draft after
   * the last (T3's "Send and go to next", ADR-110).
   */
  const submit = async (opposite = false, next = false) => {
    if (editing) {
      await saveEdit();
      return;
    }
    // `sendPhase` too: a second Enter can come before the render that blocks.
    if (!typable || blocked || sendPhase(trayKey) !== null || !sendable) return;
    beginSend(trayKey);
    // `.finally`, not try/finally, which the React Compiler cannot compile.
    await sendBox(opposite, next).finally(() => endSend(trayKey));
  };

  const sendBox = async (opposite: boolean, next: boolean) => {
    // What this press sends, read once, before anything waits: a `/goal`
    // lookup can take a moment, and a send that falls back to an ordinary
    // message must send and clear exactly this draft, never words typed
    // meanwhile. Send exactly what is on screen, under the revision it was
    // loaded or written under.
    const typed = text;
    const submitted = revision.current;
    const submittedHost = summary.host;
    const submittedThread = summary.thread_id;
    // Where its draft is, named before anything waits: another computer can have
    // a thread of this id, and be in front by then.
    const draftPlace = fixedThreadPlace(submittedHost, submittedThread);
    // Named at the press: another computer may be in front once a wait ends,
    // and the thread's own id names one of the computer in front.
    const { key: machine } = threadTarget(submittedThread);
    const ownThread = machine === null ? submittedThread : scopedThreadId(machine, submittedThread);
    // Planned now, while this thread still sits where the person saw it.
    // Phones never advance (ADR-110): the thread stays open after the send.
    const advance = next ? planSendAndNext(submittedThread) : null;
    // A recalled prompt is not the stored draft: recall left the user's
    // in-progress text in storage on purpose, so a successful send of the
    // recalled text must not clear it. Remember whether this send came from
    // history and what the box held before recall started.
    const recalled = box.history.current.index >= 0;
    const preservedDraft = box.history.current.draft;
    /** Where in history this send started; a newer recall replaces the restore. */
    const submittedHistoryIndex = box.history.current.index;
    /**
     * Empties the box of what was sent, once it has gone. If this tab typed
     * again, or another tab saved newer text, that text stays in the box and in
     * storage. A held reply (`queued`) goes like a sent one: the outbox keeps
     * its words, on this device across a reload too, so the draft is not a
     * second copy that could be sent again.
     */
    const leaveBox = () => {
      const cleared = recalled ? false : clearThreadDraftIfRevision(...draftPlace, submitted);
      // The pane may show another thread by now, whose box is its own, or a
      // queued message opened while the send waited (its unsaved edit came
      // back with the queue): the draft is read again at its end.
      if (!showsDraftOf(submittedHost, submittedThread)) return;
      const { index } = box.history.current;
      if (recalled && index >= 0 && index === submittedHistoryIndex) {
        // The recalled prompt was sent; the text from before recall is still
        // unsent. A newer recall stays on screen instead.
        box.show(preservedDraft);
      } else if (cleared) {
        revision.current = null;
        if (index >= 0) box.keepDraft("");
        else box.show("");
      }
      requestAnimationFrame(autosize);
    };
    // `/goal …` sets or changes the thread's goal where goals work (ADR-144).
    // Only the draft that was sent is cleared, so words typed while the
    // computer answers stay.
    const bare = attachments.tasks.length === 0 && references.length === 0;
    const goalCommand = bare ? parseGoalCommand(text) : null;
    if (goalCommand !== null) {
      // The queue or steer chord never stops a turn: a goal command that
      // would is sent with the button or Enter, which say so.
      // A computer that said goals don't work sends the words as a message.
      if (
        running &&
        opposite &&
        goalStopsTurn(goalCommand, summary.goal) &&
        (summary.goal != null || cachedGoalSupport(commandTarget) !== false)
      ) {
        pushToast({ variant: "info", title: t("goal.send.noQueue") });
        return;
      }
      editor.closeMenu(false);
      flushDrafts();
      const goal = await sendAsGoal(
        { ...summary, thread_id: ownThread },
        typed,
        async () => (await loadHarnessCommandList(commandTarget)).goals,
      );
      if (goal === "done") {
        leaveBox();
      }
      if (goal !== "none") return;
    }
    // `/compact [focus]` compacts the conversation (ADR-245): the harness's
    // own compaction where it has one, else rein's. Like `/goal`, only the
    // draft that was sent is cleared.
    const compactFocus = bare ? parseCompactCommand(typed) : null;
    if (compactFocus !== null) {
      editor.closeMenu(false);
      flushDrafts();
      const owner = await compactThread(summary.thread_id, compactFocus || null);
      if (owner !== null) {
        leaveBox();
      }
      return;
    }
    // `/btw <question>` and `/side <question>` ask in a side chat (ADR-112).
    // Like `/goal`, only the draft that was sent is cleared, in its own
    // thread, so a switch while the side chat starts leaves the thread now
    // shown (and words typed meanwhile) alone.
    if (bare && parseSideChatCommand(typed) !== null) {
      editor.closeMenu(false);
      flushDrafts();
      // No `try`/`finally`: React Compiler skips a component that has one.
      // A start that threw keeps the text, as a refused one does, and leaves
      // the error in the console (request errors already toast in
      // `startSideChat`, so this is a bug worth a trace).
      const side = await sendAsSideChat(summary, typed, threadExtras).catch(
        (error: unknown): Awaited<ReturnType<typeof sendAsSideChat>> => {
          console.error("side chat start failed", error);
          return "kept";
        },
      );
      if (side === "asked") {
        leaveBox();
      }
      if (side !== "none") return;
    }
    // After a `/goal` lookup the menu may be another thread's.
    if (goalCommand === null) editor.closeMenu(false);
    // A newer draft written elsewhere while this send waits must not be
    // cleared (`submitted`, above). Chips go along as plain lines after the
    // text, read again once the file check is done (below).
    const refsKey = referencesKey("thread", submittedHost, submittedThread);
    const pressedReferences = goalCommand === null ? readReferences(refsKey) : [];
    const pressedMark = threadDraftMark(...draftPlace);
    // This thread's tray: `prepareSubmit` and `discard` are bound to it, so
    // the files sent are the ones captured here, and they leave this tray even
    // if the pane shows another thread by the time the daemon answers.
    const { prepareSubmit, discard: discardSent } = attachments;
    // The button and the send shortcut agree: a running turn on a harness with
    // mid-turn input now gets Steer when the client's default says so; the
    // opposite shortcut always means the other action.
    let steer = false;
    if (running && reachable) {
      const action = opposite ? (defaultAction === "steer" ? "queue" : "steer") : defaultAction;
      steer = action === "steer" && canSteer;
    }
    // A steer belongs to the turn on screen at the press. The file check below
    // can take a moment; if that turn ends meanwhile, the daemon refuses the
    // steer instead of the words landing in a newer turn.
    const observedTurnId = steer ? (summary.active_turn_id ?? null) : null;
    // Store the draft before the send waits so a second tab's edit during the
    // request is not hidden behind this tab's pending write.
    flushDrafts();
    // The press's snapshot of the tray, confirmed with the daemon (a composer
    // idle past the recheck window has not rendered since) and narrowed to
    // the chips still there: one removed during the check is not sent. Files
    // still uploading are waited for first: the press is the send, and only
    // this thread's box waits with it.
    const target: SendTarget = {
      machine,
      host: submittedHost,
      threadId: submittedThread,
      title: summary.title,
    };
    const signal = attachments.uploading ? waitForUploads(trayKey, target) : undefined;
    // A `/goal` that goes as a message was sent with nothing beside it: files
    // and chips that came while the computer was asked are the next message's.
    const submission =
      goalCommand === null
        ? await prepareSubmit(signal ? { signal } : {})
        : { keys: [], attachments: [] };
    // Cancelled, out of reach, a failed upload or a file that is gone: the
    // draft stays, and a wait nobody may be watching says so.
    if (submission === null) {
      if (signal) noticeUnsent(signal, target, "uploads");
      return;
    }
    if (signal) beginSend(trayKey);
    // The chips as they are now, not as the press rendered them: one added
    // during the check goes with this send (and leaves the box with it), one
    // removed during it stays out. Words typed since the press begin the next
    // message, and a chip added since is that one's.
    const sentReferences = chipsToSend(
      pressedReferences,
      readReferences(refsKey),
      goalCommand !== null || threadDraftMark(...draftPlace) !== pressedMark,
    );
    const value = composerMessage(typed, sentReferences, sliceFor(machine) ?? undefined);
    if (!value.trim() && submission.attachments.length === 0) return;
    /**
     * The rows there before this send, on its own computer. Any of them can
     * turn unconfirmed later with the same words, and is still not this send's.
     */
    const earlierRows = (sliceFor(machine)?.queues[submittedThread]?.queued ?? []).map(
      (message) => message.message_id,
    );
    /**
     * Whether the draft that was sent is still all there, for a refusal: in
     * storage, which is where a box that shows another thread, and another
     * tab, have it. A recalled prompt is only on screen.
     */
    const inBox = () => {
      // The files themselves too: a picture drawn on again keeps its chip.
      const files = readTray(trayKey);
      if (!submission.keys.every((key) => files.keys.includes(key))) return false;
      const ids = files.attachments.map((file) => file.id);
      if (!submission.attachments.every((file) => ids.includes(file.id))) return false;
      const chips = readReferences(refsKey).map(chipKey);
      if (!sentReferences.every((chip) => chips.includes(chipKey(chip)))) return false;
      if (recalled) {
        return (
          showsDraftOf(submittedHost, submittedThread) &&
          box.history.current.index === submittedHistoryIndex &&
          ref.current?.value === typed
        );
      }
      const draft = readThreadDraftEntry(...draftPlace);
      return draft.revision === submitted || draft.text === typed;
    };
    // Another computer can answer there by now, and have a thread of this id as well.
    const { client: reached } = threadTarget(ownThread);
    if (reached && !mayThreadGoTo(...draftPlace, reached)) {
      pushToast({ variant: "info", title: t("otherComputer") });
      return;
    }
    const named: { id?: string } = {};
    const outcome = await sendMessage(ownThread, value, submission.attachments, {
      inBox,
      queuedAs: (id) => {
        named.id = id;
      },
      steer,
      ...(steer ? { observedTurnId } : {}),
    });
    // A send the daemon could not confirm may already be in the turn. Keep the
    // draft until the recovered "May have been delivered" row appears, so the
    // person's text is never lost while they decide.
    if (outcome === "failed") {
      if (signal) noticeUnsent(signal, target, "send");
      return;
    }
    if (outcome === "unclear") {
      // Remember the copy this send left behind: the row that restores it
      // clears exactly this draft, never newer typing.
      unclearSends.set(trayKey, {
        text: value.trim(),
        boxText: typed.trim(),
        recalled,
        revision: submitted,
        references: sentReferences,
        files: submission.keys.flatMap((key, index) => {
          const file = submission.attachments[index];
          return file ? [{ key, id: file.id }] : [];
        }),
        earlierRows,
        ...(named.id === undefined ? {} : { clientMessageId: named.id }),
      });
      return;
    }
    // The sent files leave their tray (and storage) whichever thread is on
    // screen now, so a reload cannot offer them as an unsent draft. Files
    // added while the send waited stay.
    discardSent(submission.keys, submission.attachments);
    // The chips that went with it leave too; one added meanwhile stays.
    removeSentReferences(refsKey, sentReferences);
    // Refused with other words in the box by now: the thread keeps this one as
    // Not sent, with its files and chips, and the box keeps what it shows.
    if (outcome === "kept") {
      if (!recalled) leaveBox();
      return;
    }
    leaveBox();
    if (advance && isOpenThread(submittedThread)) advance();
  };

  const beginEdit = (message: QueuedMessage) => {
    if (sending) return;
    // Changed text not saved yet: this message's own comes back with it, and that of
    // the one this box had open is kept aside. One whose Save is on its way waits for
    // the answer, which puts it aside if the Save fails.
    const place = [summary.host, summary.thread_id];
    if (editing && editing.messageId !== message.message_id) {
      // As it is stored now: another window can have typed on in it, unheard here.
      const left = queuedEdits.take([...place, editing.messageId]);
      ownEdit.current = null;
      const row = queued?.find((item) => item.message_id === editing.messageId);
      const saving = editSaveOf(trayKey);
      if (left && saving?.messageId === left.messageId && saving.text === left.text) {
        saving.displaced = true;
      } else if (left && !isUndone(left) && !(row && isSaidInQueue(left, row))) {
        keepEditAside(left.text);
      }
    }
    const kept = queuedEdits.readNow([...place, message.message_id]);
    ownEdit.current = kept;
    const own = kept && !isUndone(kept) ? kept : null;
    const shown = own?.text ?? message.text;
    // A second Edit while one is open only points the edit at the other
    // message: the thread's draft is in storage, so nothing is displaced.
    setEditing({
      threadId: summary.thread_id,
      messageId: message.message_id,
      originalText: own?.originalText ?? message.text,
      ...editBase(own, message),
    });
    // The box holds the queued message now; a recall that was open closes.
    box.show(shown);
    setUi({
      queuedEdit: { threadId: summary.thread_id, messageId: message.message_id },
    });
    requestAnimationFrame(() => {
      const element = ref.current;
      if (!element) return;
      element.focus();
      element.setSelectionRange(shown.length, shown.length);
      autosize();
    });
  };
  const beginEditRef = useLatest(beginEdit);

  /**
   * Hands back what is left of an edit whose message is gone (its turn started, or
   * another client removed it). The words become the draft when there is none, and are
   * stashed when there is one. True when they are the draft now.
   */
  const handBack = useCallback(
    (words: string, title = t("edit.stashed")): boolean => {
      if (!words.trim()) return false;
      if (isSlotOccupied(draftSlot)) {
        stashEdit(words, title);
        return false;
      }
      writeThreadDraft(summary.host, summary.thread_id, words);
      // Now: a letter typed in another window would be the later draft, without these.
      flushDrafts();
      return true;
    },
    [summary.host, summary.thread_id, draftSlot, stashEdit, t],
  );

  /** Shows the thread's draft: as it is stored, since another window may have changed it. */
  const showDraft = useCallback(() => {
    const stored = readThreadDraftEntry(summary.host, summary.thread_id);
    // This closes a recall opened over the message: a send must clear what it sent.
    showText(stored.text);
    revision.current = stored.revision;
  }, [summary.host, summary.thread_id, showText]);

  /** Leaves edit mode, for the draft. What was kept of the edit goes. */
  const endEdit = useCallback(() => {
    if (!editing) return;
    setEditing(null);
    setUi({ queuedEdit: null });
    ownEdit.current = null;
    queuedEdits.write([summary.host, summary.thread_id, editing.messageId], null);
    showDraft();
  }, [editing, summary.host, summary.thread_id, showDraft]);

  /**
   * Hands back a prompt recalled into the box of the open edit, which is about to close by
   * itself. No edit holds it: recalled and not typed in, it is on screen alone. `said` is
   * what the message says, where that is known.
   */
  const handBackRecall = useCallback(
    (said?: string) => {
      const words = ref.current?.value ?? "";
      const own = ownEdit.current;
      if (!editing || box.history.current.index < 0 || words === own?.text) return;
      const { messageId, originalText } = editing;
      const edit = { ...(own ?? { messageId, originalText }), text: words };
      if (!isSaidBy(edit, said)) handBack(words, t("stash.stashed"));
    },
    [editing, handBack, box.history, t],
  );

  const saveEdit = async () => {
    // Both Saves (the edit bar's and Send's slot) come here; an emptied
    // text-only message is never saved (see `hasSendable`).
    if (!editing || !sendable) return;
    const { messageId } = editing;
    const message = queued?.find((item) => item.message_id === messageId);
    // It is gone, and what is left of the edit is about to be handed back.
    if (!message) return;
    // Whose edit it is, named before the wait. From here on what is kept says what
    // became of it: the box can be gone, or another one, by the time of the answer.
    const place = [...fixedThreadPlace(summary.host, summary.thread_id), messageId];
    const base = editBase(editing, message);
    // A row with these very words is this save too: an earlier answer of it was lost.
    if (base.isChanged && !editing.isChanged && message.text !== text) {
      // Begun while the computer named no versions. It does now, and somebody changed
      // the message: only another press replaces what is there.
      const theirs: EditBase = { originalText: message.text, ...base };
      setEditing({ ...editing, ...theirs });
      ownEdit.current = keepEdit(place, messageId, theirs, text);
      return;
    }
    // One Save at a time, whichever button or key asks: words typed since the
    // press stay in the box, to be saved once this one is answered.
    const save = beginEditSave(trayKey, messageId, text);
    if (!save) return;
    // Without an answer the message may say these words by the time it starts.
    const started = message.client_message_id;
    const item = started === undefined ? {} : { item: clientItemId(started) };
    // Not from a thread still being read: what it has yet to show came before as well.
    const isRead = getState().logs[summary.thread_id]?.loaded !== false;
    const last = started === undefined && isRead ? saidIn(summary.thread_id).at(-1) : undefined;
    const after = last ? { after: last.itemId } : {};
    ownEdit.current = keepEdit(place, messageId, editing, text, { text, ...item, ...after });
    // `.finally`, not try/finally, which the React Compiler cannot compile.
    const answer = await editQueuedMessage(
      summary.thread_id,
      messageId,
      text,
      message.attachments,
      base.revision,
    ).finally(() => endEditSave(trayKey, save));
    if (answer !== true && save.displaced) {
      keepEditAside(text);
      return;
    }
    if (answer === false) return;
    // Another window can have typed on in it meanwhile, unheard here: those words are not
    // what was saved. What the answer changes is only what the words replace.
    const kept = queuedEdits.readNow(place);
    // Given up meanwhile.
    if (!kept) return;
    const row =
      answer === true
        ? sliceFor(ownMachine)?.queues[summary.thread_id]?.queued.find(
            (item) => item.message_id === messageId,
          )
        : answer;
    const isOwn = row?.text === text;
    if (answer !== true && !isOwn) {
      // Changed by somebody else meanwhile. Its new words are in the thread; the edit
      // stays as it is, and only another press replaces what is there now.
      const theirs: EditBase = {
        originalText: answer.text,
        revision: answer.revision,
        isChanged: true,
      };
      keepEdit(place, messageId, theirs, kept.text, undefined, true);
      tellEditAnswer(trayKey, messageId, theirs);
    } else if (kept.text === text) {
      queuedEdits.write(place, null);
      tellEditAnswer(trayKey, messageId, null);
    } else {
      // More was typed meanwhile: it goes on from what was just saved. Where that was
      // changed again already, the next Save still names the version before, and is
      // told so.
      const saved: EditBase = {
        originalText: text,
        revision: isOwn ? row?.revision : base.revision,
      };
      keepEdit(place, messageId, saved, kept.text, undefined, true);
      tellEditAnswer(trayKey, messageId, saved);
    }
  };

  // The answer to a Save, also of one that a box before this one asked for.
  const onAnswer = useLatest((messageId: string, base: EditBase | null) => {
    if (editing?.messageId !== messageId) return;
    if (base) {
      setEditing({ threadId: editing.threadId, messageId, ...base });
      ownEdit.current = queuedEdits.read([summary.host, summary.thread_id, messageId]);
      return;
    }
    handBackRecall();
    endEdit();
    requestAnimationFrame(autosize);
  });
  useEffect(() => onEditAnswer(trayKey, (...answer) => onAnswer.current(...answer)), [trayKey]);

  // Another window typed on in this very edit, or saved or gave it up: every window on it
  // shows the same words.
  const onEditElsewhere = useLatest(() => {
    if (!editing) return;
    const { messageId } = editing;
    const there = queuedEdits.read([summary.host, summary.thread_id, messageId]);
    if (there === ownEdit.current) return;
    if (!there) {
      handBackRecall();
      endEdit();
    } else {
      const { originalText, revision } = there;
      ownEdit.current = there;
      setEditing({ threadId: editing.threadId, messageId, originalText, revision });
      showText(there.text);
    }
    requestAnimationFrame(autosize);
  });
  useEffect(() => queuedEdits.onElsewhere(() => onEditElsewhere.current()), []);

  const cancelEdit = () => {
    if (!editing) return;
    // Only what was on screen is given up. Words typed in another window meanwhile show
    // here first, by the look for them.
    const seen = ownEdit.current?.text ?? editing.originalText;
    const now = queuedEdits.readNow([summary.host, summary.thread_id, editing.messageId]);
    if (now && now.text !== seen) return;
    endEdit();
    requestAnimationFrame(autosize);
  };

  // Another pane (or the queue at the end of the thread) asks for a message to
  // be edited here.
  useEffect(() => {
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<{ threadId: string; message: QueuedMessage }>).detail;
      if (!detail || detail.threadId !== summary.thread_id) return;
      beginEditRef.current(detail.message);
    };
    window.addEventListener("rein:edit-queued", handler);
    return () => window.removeEventListener("rein:edit-queued", handler);
  }, [summary.thread_id]);

  // A message can start (or be removed elsewhere) while an edit of it is not saved, open
  // here or left behind. What it does not say already is handed back, by one window: one
  // that has the edit open, or after a while any other.
  const editedId = editing?.messageId ?? null;
  // The messages that waited while this thread was open here.
  const waited = useRef({ threadId: summary.thread_id, ids: new Set<string>() });
  useEffect(() => {
    if (!queueRows) return;
    if (waited.current.threadId !== summary.thread_id) {
      waited.current = { threadId: summary.thread_id, ids: new Set() };
    }
    const { ids } = waited.current;
    for (const { message_id } of queueRows) ids.add(message_id);
    const isGone = (id: string) => !queueRows.some((item) => item.message_id === id);
    const place = [summary.host, summary.thread_id];
    const open = editedId !== null && isGone(editedId) ? editedId : null;
    // Another one may wait past the rows loaded so far.
    const isAll = queueRows.length >= summary.queued_count;
    const others = isAll ? queuedEdits.list(place).flatMap(({ rest: [id = ""] }) => id) : [];
    const gone = new Set([...(open === null ? [] : [open]), ...others.filter(isGone)]);
    const end = (id: string, said: string | undefined) => {
      const left = queuedEdits.take([...place, id]);
      // First, so that what is in the box stays there.
      if (id === open) handBackRecall(said);
      const isDraft = left !== null && !isSaidBy(left, said) && handBack(left.text);
      if (id === open) endEdit();
      else if (isDraft && editedId === null) showDraft();
      else if (isDraft) toastAddedToDraft();
    };
    const stops = [...gone].map((id) => {
      let timer: ReturnType<typeof setTimeout> | undefined;
      const sent = queuedEdits.read([...place, id])?.sent;
      const stop = whenSaid(summary.thread_id, sent, (said) => {
        // One that was gone already had its time: a window with the edit open took it.
        if (id === open || !ids.has(id)) end(id, said);
        else timer = setTimeout(() => end(id, said), OPEN_ELSEWHERE_MS);
      });
      return () => {
        stop();
        clearTimeout(timer);
      };
    });
    return () => {
      for (const stop of stops) stop();
    };
  }, [
    queueRows,
    editedId,
    endEdit,
    handBack,
    handBackRecall,
    showDraft,
    summary.host,
    summary.thread_id,
    summary.queued_count,
  ]);

  // An edit left open here (another thread was opened, the IDE, a reload)
  // opens again once the queue is known: the last one, where there are several.
  useEffect(() => {
    if (editing || editLookedFor.current === trayKey) return;
    if (!queueRows) return;
    const kept = queuedEdits.list([summary.host, summary.thread_id]).map(({ value }) => value);
    const rowOf = ({ messageId }: QueuedEdit) =>
      queueRows.find((item) => item.message_id === messageId);
    const last = kept.filter((edit) => rowOf(edit) && !isUndone(edit)).at(-1);
    const row = last && rowOf(last);
    // It may wait past the rows loaded so far.
    if (kept.length > 0 && !row && queueRows.length < summary.queued_count) return;
    editLookedFor.current = trayKey;
    const left = last && queuedEdits.readNow([summary.host, summary.thread_id, last.messageId]);
    if (!left || !row) return;
    // One that says what the message says is no change, unless a Save is replacing that.
    const isSaving = editSaveOf(trayKey)?.messageId === left.messageId;
    if (isSaidInQueue(left, row) && !isSaving) {
      queuedEdits.write([summary.host, summary.thread_id, left.messageId], null);
      return;
    }
    ownEdit.current = left;
    setEditing({
      threadId: summary.thread_id,
      messageId: left.messageId,
      originalText: left.originalText,
      ...editBase(left, row),
    });
    showText(left.text);
    setUi({ queuedEdit: { threadId: summary.thread_id, messageId: left.messageId } });
    requestAnimationFrame(() => autosizeRef.current());
  }, [
    editing,
    queueRows,
    summary.host,
    summary.thread_id,
    summary.queued_count,
    trayKey,
    showText,
  ]);

  const canSend = editing ? sendable && !editSaving : typable && !blocked && sendable;

  const replyTo = isPhone
    ? t("replyTo", { harness: harnessLabel(summary.harness) })
    : t("replyToOn", { harness: harnessLabel(summary.harness), host: hostName });

  /**
   * Cmd/Ctrl+S: puts the text, files and chips aside, or brings them back
   * into an empty composer (T3 Code's prompt stash).
   */
  const toggleStash = () => {
    if (editing || sending) return;
    const sayNotStashed = (uploading = false) => {
      const full = readStashes(draftStashKey).length >= MAX_STASHES;
      pushToast({
        variant: "error",
        title: uploading
          ? t("stash.files")
          : full
            ? t("stash.full", { count: MAX_STASHES })
            : t("stash.failed"),
      });
    };
    /** The box follows the thread's stored draft. */
    const showStored = () => {
      const stored = readThreadDraftEntry(summary.host, summary.thread_id);
      box.show(stored.text);
      revision.current = stored.revision;
      requestAnimationFrame(autosize);
    };
    if (box.history.current.index >= 0) {
      // A recalled prompt is on screen, not the draft: stash the recalled
      // text alone. The draft recall preserved in storage comes back whole.
      const recalled = { text, attachments: [], references: [], at: Date.now() };
      if (pushStash(draftStashKey, recalled)) showStored();
      else sayNotStashed();
      return;
    }
    const { draft, keys } = readSlot(draftSlot);
    const action = stashAction({ ...draft, attachments: keys }, readStashes(draftStashKey).length);
    if (action === "none") return;
    if (action === "stash") {
      if (setAside(draftSlot)) showStored();
      else sayNotStashed(keys.length > draft.attachments.length);
      return;
    }
    const saved = bringBack(draftSlot);
    if (saved === "stays") sayNotStashed();
    if (saved === null || saved === "stays") return;
    showStored();
    requestAnimationFrame(() => {
      const element = ref.current;
      if (!element) return;
      element.focus();
      element.setSelectionRange(saved.text.length, saved.text.length);
      autosize();
    });
  };

  const input = (
    <textarea
      ref={ref}
      value={text}
      rows={1}
      dir="auto"
      aria-label={replyTo}
      placeholder={boxReason ?? suggestion.text ?? replyTo}
      // The words the one line may have cut short.
      title={suggestion.text ?? undefined}
      data-suggestion={suggestion.text !== null ? "" : undefined}
      data-reason={isPhone && boxReason !== null ? "" : undefined}
      disabled={!typable}
      {...editor.textareaProps}
      onInput={autosize}
    />
  );

  const inputBlock = (
    <div className="q-comp-in">
      {editor.chips}
      {input}
      {editor.desktopMenu}
    </div>
  );

  // Read out once per suggestion, politely, after whatever is being said.
  const suggestionLive = (
    <span className="sr-only" aria-live="polite" aria-atomic="true">
      {suggestionAnnouncement}
    </span>
  );

  // The pointer's way to take a suggestion: a Tab keycap on a desktop, a
  // labelled pill where Tab is out of reach (the phone), above the input row
  // so it never reads as a second send button. It never takes
  // focus from the box, so a click lands the words where the caret is.
  const suggestionButton =
    suggestion.text !== null ? (
      <Tip lazy side="top" disabled={isPhone} label={t("suggestion.useTitle")}>
        <button
          type="button"
          className={isPhone ? "q-suggest-use" : "q-suggest-tab"}
          tabIndex={-1}
          onPointerDown={(event) => event.preventDefault()}
          onClick={() => acceptSuggestion()}
          aria-label={isPhone ? undefined : t("suggestion.use")}
        >
          {isPhone ? (
            <span className="truncate">{t("suggestion.use")}</span>
          ) : (
            <span aria-hidden>
              <KeyCaps value={TAB} />
            </span>
          )}
        </button>
      </Tip>
    ) : null;

  // The button does what the chord does in an empty box: bring back the
  // newest. With text in the box the chord stashes instead, so the button
  // waits until the box is empty.
  const boxOccupied = isOccupied({ text, attachments: attachments.tasks, references });
  const stashLabels = [
    t("stash.stashed"),
    t("stash.stashedCount", { count: Math.max(stashes.length, 2) }),
  ];
  const stashButton =
    stashes.length > 0 && !editing ? (
      <Tip lazy side="top" label={t("stash.restoreTitle")} command="composer.stash">
        <button
          type="button"
          className="q-stash"
          onClick={toggleStash}
          disabled={boxOccupied}
          aria-label={t("stash.restoreTitle")}
        >
          <ArchiveRestoreIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <SwapLabel labels={stashLabels} on={stashes.length > 1} />
        </button>
      </Tip>
    ) : null;
  // A phone has no chord and no hover: the button is a tap target beside the
  // suggestion's, above the box. With something in the box a tap says what it
  // waits for, rather than doing nothing (or stashing what is there).
  const phoneStashButton =
    stashes.length > 0 && !editing ? (
      <button
        type="button"
        className={cn("q-suggest-use gap-1.5", boxOccupied && "opacity-60")}
        aria-disabled={boxOccupied || undefined}
        disabled={sending}
        aria-label={`${stashLabels[stashes.length > 1 ? 1 : 0]}. ${t("stash.restoreTitle")}`}
        onClick={() => {
          if (boxOccupied) pushToast({ variant: "info", title: t("stash.occupied") });
          else toggleStash();
        }}
      >
        <ArchiveRestoreIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        <SwapLabel labels={stashLabels} on={stashes.length > 1} />
      </button>
    ) : null;

  // Destructured: `attachments.inputRef` read in JSX would make the React
  // Compiler treat the whole `attachments` object as a ref (ADR-215).
  const { inputRef: fileInputRef } = attachments;
  const hiddenInput = (
    <input
      ref={fileInputRef}
      type="file"
      multiple
      aria-label={t("attach.label")}
      className="sr-only"
      tabIndex={-1}
      onChange={(event) => attachments.onInputChange(event.target.files)}
    />
  );

  // A thread left on "default" can still report its actual model. Use the
  // same label resolution as the picker for this separate text request.
  const detected = useHarnessModels(summary.harness, summary.agent_id);
  /** Whose preferred spellings dictation uses (ADR-282); a chat has no project. */
  const dictationProject = {
    host: summary.host,
    path: summary.chat ? null : summary.workspace_path,
  };
  const enhanceButton = (
    <EnhancePromptButton
      key={JSON.stringify([trayKey, editing?.messageId])}
      threadId={summary.thread_id}
      harness={summary.harness}
      selection={summary.model}
      model={
        isModelPlaceholder(summary.model)
          ? shownModel(summary.model, detected, summary.reported_model)
          : summary.model
      }
      text={text}
      target={ref}
      disabled={!reachable || sending || newThreadOpen}
      onChange={(value) => {
        editor.reset();
        // On a phone the rewrite and its Undo sit in the toolbar row: a
        // rewrite that fits one line keeps the row until the next edit.
        if (isPhone && phoneExpandedRef.current) expandedFor.current = value;
        update(value);
        requestAnimationFrame(autosize);
      }}
    />
  );

  // A `/goal …` in the box is sent to the goal, not queued or steered
  // (ADR-144): the button says what it does, and whether it stops the running
  // turn. Where the computer said goals don't work, the words go as a message.
  const boxGoal =
    !editing && attachments.tasks.length === 0 && references.length === 0
      ? parseGoalCommand(text)
      : null;
  const goalSupport = useCachedGoalSupport(commandTarget);
  const goalAction =
    boxGoal !== null && (summary.goal != null || goalSupport !== false)
      ? {
          label: goalActionLabel(boxGoal),
          stops: running && goalStopsTurn(boxGoal, summary.goal),
        }
      : null;
  const goalTitle = goalAction
    ? goalAction.stops
      ? t("goal.send.stopsTurn", { action: goalAction.label })
      : t("goal.send.plain", { action: goalAction.label })
    : null;
  // On a phone a long press (or the context-menu key) on Send offers the
  // other of queue and steer, the way the opposite chord does on a keyboard.
  const offersChoice =
    isPhone && running && canSteer && reachable && canSend && !editing && goalAction === null;
  // What the button does, or why it cannot yet.
  const sendTitle = editing
    ? (heldReason ?? t("send.saveTitle"))
    : (attachments.sendBlockedReason ??
      (waitingForUploads ? t("send.waiting") : null) ??
      disabledReason ??
      goalTitle ??
      (defaultAction === "steer"
        ? t(restart ? "queue.restart" : "send.steerTitle")
        : running
          ? t("send.queueTitle")
          : t("send.sendTitle")));
  /**
   * What a press on Send, Save or Stop is a yes to: what the button does, with
   * this draft, its files and its chips, to this turn. A message being edited can
   * start, and a turn can end, while the button is down (ADR-322). Typing goes on the
   * same draft: a phone's keyboard may put a word right as Send is touched. Save sends
   * the message's own files along, which another device can change.
   */
  const about = (what: string) =>
    JSON.stringify([
      [what, trayKey, running, restart, summary.active_turn_id, goalTitle],
      [editing?.messageId, editing?.revision, box.draft],
      [editedMessage?.text, editedMessage?.attachments, editedMessage?.delivery_unknown],
      attachments.tasks.map((task) => task.key),
      references.map(referenceKey),
    ]);
  const sendAction = editing ? (
    // A button of its own: a press on it never ends on Send.
    <PressButton
      key="save"
      about={about("save")}
      className={cn("q-send", canSend && "ready")}
      disabled={!canSend}
      onClick={() => void saveEdit()}
      aria-description={sendTitle}
      aria-label={t("send.saveLabel")}
      data-action="save"
    >
      <CheckIcon className="q-icon" strokeWidth={2} aria-hidden />
    </PressButton>
  ) : (
    <PressButton
      about={about(goalAction ? "goal" : defaultAction)}
      className={cn("q-send", canSend && "ready")}
      disabled={!canSend}
      aria-describedby={offersChoice ? choiceHoldId : undefined}
      onClick={() => void submit()}
      aria-description={sendTitle}
      aria-label={goalAction ? (goalTitle ?? "") : t("send.sendLabel")}
      data-action={goalAction ? "goal" : defaultAction}
    >
      {goalAction ? (
        <GoalIcon className="q-icon" strokeWidth={2} aria-hidden />
      ) : defaultAction === "steer" ? (
        <CornerDownRightIcon className="q-icon" strokeWidth={2} aria-hidden />
      ) : running ? (
        <ListEndIcon className="q-icon" strokeWidth={2} aria-hidden />
      ) : (
        <ArrowUpIcon className="q-icon" strokeWidth={2} aria-hidden />
      )}
    </PressButton>
  );

  // Stop stands in the same spot: React keeps the one button, and with it the
  // focus, when a turn starts or ends. A press is still for one of the two.
  const sendButton = <SpotTip label={sendTitle}>{sendAction}</SpotTip>;

  const goalChip = summary.goal ? (
    <GoalChip
      key={trayKey}
      threadId={summary.thread_id}
      goal={summary.goal}
      disabled={!reachable}
      running={running}
    />
  ) : null;

  const uploadNotice = waitingForUploads ? (
    <div className="q-stop-notice" role="status">
      <span>{t("send.waiting")}</span>
      <button type="button" className="q-btn secondary" onClick={() => cancelUploadWait(trayKey)}>
        {t("common:cancel")}
      </button>
    </div>
  ) : null;

  const editBar = editing ? (
    <div className="q-edit-bar">
      <span className="t">
        {t(
          editing.isChanged
            ? "edit.titleChanged"
            : running && !canSteer
              ? "edit.titleNoSteer"
              : "edit.title",
        )}
      </span>
      <span className="grow" />
      <button type="button" className="q-btn ghost" onClick={cancelEdit}>
        <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        {t("common:cancel")}
      </button>
      <PressHeldButton
        about={about("save")}
        className="q-btn ghost"
        disabled={!sendable || editSaving}
        reason={heldReason}
        side="top"
        onClick={() => void saveEdit()}
      >
        <CheckIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        {t("common:save")}
      </PressHeldButton>
    </div>
  ) : null;

  // The draft's tray is out of the way during an edit, so this says which
  // files the message has, and that they stay as they are.
  const keptFiles = editedMessage?.attachments ?? [];
  const editFiles = editing ? (
    <p
      className={cn(
        "q-edit-files flex min-w-0 items-start gap-1.5 text-small text-fg-3",
        isPhone ? "px-4 pt-1" : "px-0.5 pb-1.5",
      )}
    >
      <PaperclipIcon className="q-icon s14 mt-0.5 shrink-0" strokeWidth={1.5} aria-hidden />
      <span className="min-w-0 [overflow-wrap:anywhere]">
        {keptFiles.length > 0
          ? t("edit.filesKept", {
              count: keptFiles.length,
              names: formatList(
                keptFiles.map((file) => file.name),
                "conjunction",
                "narrow",
              ),
            })
          : t("edit.filesFixed")}
      </span>
    </p>
  ) : null;

  // Send's slot stops the turn, as in T3 Code: while a turn runs and there is
  // nothing to send, the same button is Stop, and it is Send again once the
  // turn ends or there is something to send (a queue or steer). Every file in
  // the tray counts, done or not: a file still uploading (or one that failed)
  // shows a disabled Send with the tray's reason, never a Stop that would
  // drop it from view. Enter never presses it: an empty box sends nothing.
  const hasContent =
    text.trim().length > 0 || attachments.tasks.length > 0 || references.length > 0;
  // Without a turn to name, a Stop held for the reconnect could end another one.
  const stopNow = online || !!summary.active_turn_id;
  const showStop =
    !hasContent && !editing && stopNow && canStopTurn(summary, { stale, hostOnline });
  const stopLabel = stopping ? t("thread:header.stopping") : t("thread:header.stop");
  const stopButton = showStop ? (
    <SpotTip label={stopLabel} command={isPhone || stopping ? undefined : "turn.interrupt"}>
      <PressButton
        about={about("stop")}
        className="q-send q-stop"
        disabled={stopping}
        // Like T3: the click leaves the caret in the box, so typing goes on.
        onPointerDown={(event) => event.preventDefault()}
        onClick={() => void interruptThread(summary.thread_id)}
        aria-label={stopLabel}
        data-action="stop"
      >
        <SquareIcon className="q-icon q-stop-icon" strokeWidth={2} aria-hidden />
      </PressButton>
    </SpotTip>
  ) : null;

  // The draft's files, not a queued message's: they wait with its text.
  const draftTray = editing ? null : (
    <AttachmentTray
      tasks={attachments.tasks}
      onRemove={attachments.remove}
      onRetry={attachments.retry}
    />
  );

  if (isPhone) {
    // T3 Code mobile's thread composer (ADR-165): one pill, one row while the
    // text fits a line, and the text over a toolbar row once it wraps. Send
    // is always in its slot, or Stop while a turn runs (above).
    const sendSlot = stopButton ? (
      stopButton
    ) : offersChoice ? (
      <Menu>
        <MenuContextTrigger className="q-ph-send-hold">
          {sendButton}
          <span id={choiceHoldId} hidden>
            {t("send.choiceHold")}
          </span>
        </MenuContextTrigger>
        <MenuContent side="top" align="end" aria-label={t("send.choice")}>
          {/* The check is for the eye; the current default is named in each
              row's description for a screen reader. */}
          <span id={choiceDefaultId} hidden>
            {t("send.choiceDefault")}
          </span>
          {(["queue", "steer"] as const).map((action) => (
            <PressMenuItem
              key={action}
              about={about(action)}
              aria-describedby={action === defaultAction ? choiceDefaultId : undefined}
              icon={
                action === "steer" ? (
                  <CornerDownRightIcon strokeWidth={1.5} aria-hidden />
                ) : (
                  <ListEndIcon strokeWidth={1.5} aria-hidden />
                )
              }
              description={t(
                action === "steer"
                  ? restart
                    ? "queue.restart"
                    : "send.steerHint"
                  : "send.queueHint",
              )}
              trailing={
                action === defaultAction ? (
                  <CheckIcon className="size-3.5" strokeWidth={2} aria-hidden />
                ) : null
              }
              onSelect={() => void submit(action !== defaultAction)}
            >
              {t(action === "steer" ? "send.steer" : "send.queue")}
            </PressMenuItem>
          ))}
        </MenuContent>
      </Menu>
    ) : (
      sendButton
    );
    return (
      <fieldset
        ref={rootRef}
        {...editor.dropTargetProps}
        aria-label={t("label")}
        className="q-ph-composer"
        style={{ margin: 0, minWidth: 0, position: "relative" }}
        onBlur={(event) => {
          if (event.currentTarget.contains(event.relatedTarget as Node | null)) return;
          editor.closeMenu(false);
        }}
      >
        {stopNotice}
        {refusedNotice}
        {uploadNotice}
        {goalChip}
        {heldReason !== null ? (
          <p className="px-2 text-small text-fg-2" role="status">
            {heldReason}
          </p>
        ) : null}
        {phoneStashButton || suggestionButton ? (
          // The suggestion alone floats over the empty end of the thread, so
          // that its coming moves nothing; the person's stash has its own row,
          // and the suggestion joins it there.
          <div className="q-ph-suggest gap-2" data-float={phoneStashButton ? undefined : ""}>
            {phoneStashButton}
            {suggestionButton}
          </div>
        ) : null}
        <div className="q-ph-pill" data-expanded={phoneExpanded ? "" : undefined}>
          {draftTray}
          {editBar}
          {editFiles}
          <div className="q-ph-row">
            {offersCamera() ? (
              <AttachMenu
                label={t("attach.label")}
                className="q-ibtn q-ph-plus"
                disabled={!canAttach}
                onFiles={attachments.openPicker}
                onPhoto={attachments.onPhoto}
              >
                <PlusIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
              </AttachMenu>
            ) : (
              <HeldButton
                onClick={attachments.openPicker}
                aria-label={t("attach.label")}
                reason={attachReason}
                tip={t("attach.label")}
                side="top"
                className="q-ibtn q-ph-plus"
              >
                <PlusIcon className="q-icon s22" strokeWidth={1.5} aria-hidden />
              </HeldButton>
            )}
            {/* Rein's own: the prompt rewrite has no room in the one row. */}
            {phoneExpanded ? <span className="q-ph-enhance">{enhanceButton}</span> : null}
            <div className="q-ph-text">{inputBlock}</div>
            <div className="q-ph-tools">
              <ThreadControls
                key={trayKey}
                summary={summary}
                modelTrigger={phoneExpanded ? "name" : "icon"}
                permission={phoneExpanded ? "icon" : "hidden"}
              />
              <span ref={micRef} className="q-ph-mic">
                <DictationButton
                  scope={trayKey}
                  draft={editing?.messageId ?? null}
                  onElsewhere={dictatedElsewhere}
                  project={dictationProject}
                  target={ref}
                  onChange={(value) => {
                    // Like typing: a recall the words land in becomes the draft.
                    update(value);
                    requestAnimationFrame(autosize);
                  }}
                  disabled={!reachable}
                  active={!newThreadOpen}
                  size={20}
                />
              </span>
              {sendSlot}
            </div>
          </div>
        </div>
        {editor.phoneMenu}
        {hiddenInput}
        {suggestionLive}
      </fieldset>
    );
  }

  return (
    <>
      <fieldset
        ref={rootRef}
        {...editor.dropTargetProps}
        aria-label={t("label")}
        className="q-composer"
        style={{ margin: 0, minWidth: 0, position: "relative" }}
        onBlur={(event) => {
          if (event.currentTarget.contains(event.relatedTarget as Node | null)) return;
          editor.closeMenu(false);
        }}
        {...fileDrop.handlers}
      >
        {draftTray}

        {stopNotice}
        {refusedNotice}
        {uploadNotice}
        {goalChip}

        {editBar}
        {editFiles}

        {inputBlock}

        {fileDrop.dragging ? <FileDropOverlay label={t("attach.drop")} /> : null}

        {hiddenInput}
        {suggestionLive}

        <div className="q-comp-f">
          {offersCamera() ? (
            <AttachMenu
              label={t("attach.label")}
              className="q-ibtn"
              disabled={!canAttach}
              onFiles={attachments.openPicker}
              onPhoto={attachments.onPhoto}
            >
              <PaperclipIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </AttachMenu>
          ) : (
            <HeldButton
              onClick={attachments.openPicker}
              aria-label={t("attach.label")}
              reason={attachReason}
              tip={t("attach.label")}
              command="composer.attach"
              side="top"
              className="q-ibtn"
            >
              <PaperclipIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </HeldButton>
          )}
          <Tip lazy side="top" label={t("mention")}>
            <button
              type="button"
              disabled={!reachable}
              onClick={editor.insertMention}
              aria-label={t("mention")}
              className="q-ibtn"
            >
              <AtSignIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
          <DictationButton
            scope={trayKey}
            draft={editing?.messageId ?? null}
            onElsewhere={dictatedElsewhere}
            project={dictationProject}
            target={ref}
            onChange={(value) => {
              // Like typing: a recall the words land in becomes the draft.
              update(value);
              requestAnimationFrame(autosize);
            }}
            disabled={!reachable}
            active={!newThreadOpen}
          />
          {enhanceButton}
          <span className="grow" />
          {suggestionButton}
          {stashButton}

          <ThreadControls key={trayKey} summary={summary} />

          {stopButton ?? sendButton}
        </div>
      </fieldset>

      {!editing && attachments.attachments.length > 0 ? (
        <div className="q-usage-foot">
          <span className="grow" />
          <span className="q-num">
            {t("attach.count", { count: attachments.attachments.length })}
          </span>
        </div>
      ) : null}
    </>
  );
}
