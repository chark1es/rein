import { useEffect } from "react";
import { openGuestShare } from "@/features/guest/guestStore";
import { focusTerminalControls } from "@/features/terminal/focus-controls";
import { openThreadFind } from "@/features/threadFind/store";
import { openCustomSnooze } from "@/features/threads/customSnooze";
import { renderedThreadOrder, toggleSettleAndAdvance } from "@/features/threads/flow";
import {
  currentSnoozePresets,
  useLifecycleSettingsLoader,
} from "@/features/threads/lifecycleSettings";
import { COMPOSER_PICKERS, requestComposerPicker } from "@/lib/composerPickers";
import { cycleFocus } from "@/lib/focusAreas";
import { i18n } from "@/lib/i18n";
import { isArchived, isSettled, isSnoozed } from "@/lib/inbox";
import {
  type CommandId,
  chordFromEvent,
  claimsBrowserChord,
  commandSpec,
  formatChord,
  matchCommand,
} from "@/lib/keybindings";
import { isConversationWindow } from "@/lib/platform/conversationWindow";
import { goUp } from "@/lib/platform/goBack";
import { recentThreads } from "@/lib/recentThreads";
import { isSettingsRoute } from "@/lib/router";
import { askRowReveal } from "@/lib/rowReveal";
import { canSnooze, firstSnoozePreset } from "@/lib/snooze";
import {
  getState,
  interruptThread,
  navigate,
  openNewThread,
  openShortcuts,
  openThread,
  pendingApprovalKind,
  pushToast,
  requestComposerFocus,
  requestFilesFocus,
  setPanelTab,
  setUi,
  snoozeThread,
  steerOldestQueued,
  summaryOf,
  threadDaemonNow,
  togglePanel,
  togglePanelMaximized,
  togglePin,
  toggleSidebar,
  toggleTerminal,
  toggleTheme,
  toggleView,
  wakeThread,
} from "@/lib/store/appStore";
import { mergedRows } from "@/lib/store/machines";
import { resetAppearance } from "@/lib/theme/appearance";
import { moveClosed } from "@/lib/threadMenu";
import { releaseUndoShortcut, undoClaimsShortcut, undoLatestThreadAction } from "@/lib/threadUndo";
import { approvalForShortcut, layerOpen, leaveFieldForApproval } from "./approvalShortcut";

function isTypingTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target.isContentEditable;
}

type State = ReturnType<typeof getState>;

/**
 * The thread a thread command acts on: the open one, else the selected row.
 * A selected row may be another computer's (ADR-115): its summary comes back
 * under the row's own merged id, which every action routes to that computer.
 */
function targetThread(state: State) {
  const route = state.ui.route;
  const id = route.kind === "thread" ? route.threadId : state.ui.selectedThreadId;
  const summary = id ? summaryOf(id, state) : undefined;
  return summary && id ? { ...summary, thread_id: id } : undefined;
}

function openThreadRoute(state: State): string | null {
  const route = state.ui.route;
  return route.kind === "thread" ? route.threadId : null;
}

export { renderedThreadOrder };

function stepThread(state: State, direction: 1 | -1): boolean {
  const visible = renderedThreadOrder(state);
  if (visible.length === 0) return false;
  const currentId = openThreadRoute(state) ?? state.ui.selectedThreadId;
  const index = visible.findIndex((thread) => thread.thread_id === currentId);
  const nextIndex =
    index < 0
      ? direction === 1
        ? 0
        : visible.length - 1
      : Math.min(visible.length - 1, Math.max(0, index + direction));
  const next = visible[nextIndex];
  if (!next || next.thread_id === currentId) return true;
  askRowReveal(next.thread_id);
  openThread(next.thread_id);
  return true;
}

/** What works over an open dialog, sheet or menu: it acts on nothing behind it. */
const OVER_LAYERS: ReadonlySet<CommandId> = new Set<CommandId>([
  "palette.toggle",
  "shortcuts.open",
  "theme.toggle",
  "appearance.reset",
  // The Undo notice's, which stands above every layer.
  "thread.undo",
]);

/** What the palette gives way to: it closes as the page changes. */
const LEAVES_PALETTE: ReadonlySet<CommandId> = new Set<CommandId>([
  "thread.new",
  "settings.open",
  "nav.inbox",
  "nav.pulls",
  "nav.issues",
  "nav.usage",
  "nav.tools",
  "thread.next",
  "thread.previous",
  "thread.recent",
]);

/** Whether `id` acts on something the person can reach now, not on what lies behind a layer. */
function inReach(id: CommandId, state: State): boolean {
  if (OVER_LAYERS.has(id)) return true;
  if (state.ui.paletteOpen) return LEAVES_PALETTE.has(id);
  return !layerOpen();
}

/**
 * Runs one command. Returns false when it does not apply right now, so the
 * key press is left alone (for example Cmd+Enter with nothing to approve).
 */
export function runCommand(id: CommandId, state: State = getState()): boolean {
  if (!inReach(id, state)) return false;
  // A draft takes the thread's place on screen: nothing reaches the thread under it.
  const threadRoute = state.ui.route.kind === "thread" || state.ui.route.kind === "ide";
  const inThreadView = threadRoute && !state.ui.newThreadOpen;
  const hidden = threadRoute && !inThreadView;
  const thread = hidden ? undefined : targetThread(state);
  const openId = hidden ? null : openThreadRoute(state);
  switch (id) {
    case "palette.toggle":
      // The start screen's draft is the home view and stays under the
      // palette; a draft over anything else gives way to it.
      setUi({
        paletteOpen: !state.ui.paletteOpen,
        newThreadOpen: state.ui.route.kind === "inbox" ? state.ui.newThreadOpen : false,
      });
      return true;
    case "shortcuts.open":
      if (state.ui.shortcutsOpen) setUi({ shortcutsOpen: false });
      else openShortcuts();
      return true;
    case "thread.new":
      openNewThread();
      return true;
    case "settings.open":
      navigate({ kind: "placeholder", surface: "settings", path: "/settings/general" });
      return true;
    case "theme.toggle":
      toggleTheme();
      return true;
    case "appearance.reset":
      resetAppearance();
      pushToast({
        title: i18n.t("shell:appearanceReset.title"),
        description: i18n.t("shell:appearanceReset.body"),
        variant: "info",
      });
      return true;
    case "nav.inbox":
      navigate({ kind: "inbox" });
      return true;
    case "nav.pulls":
      navigate({ kind: "placeholder", surface: "pulls", path: "/pulls" });
      return true;
    case "nav.issues":
      navigate({ kind: "placeholder", surface: "issues", path: "/issues" });
      return true;
    case "nav.usage":
      navigate({ kind: "placeholder", surface: "usage", path: "/usage" });
      return true;
    case "nav.tools":
      navigate({ kind: "placeholder", surface: "library", path: "/library" });
      return true;
    case "thread.recent": {
      if (isConversationWindow()) return false;
      const current = threadRoute ? (openThreadRoute(state) ?? state.ui.selectedThreadId) : null;
      const last = recentThreads(mergedRows(state).threads, current, state.focus).last;
      if (!last) return false;
      askRowReveal(last.thread_id);
      openThread(last.thread_id);
      return true;
    }
    case "thread.next":
    case "thread.previous":
      // A window for one conversation has no list to step through.
      if (isConversationWindow()) return false;
      return stepThread(state, id === "thread.next" ? 1 : -1);
    case "thread.reply":
      if (!openId) return false;
      requestComposerFocus();
      return true;
    case "thread.permissions":
      if (!openId) return false;
      window.dispatchEvent(new CustomEvent("rein:permissions"));
      return true;
    case "approval.approve":
    case "approval.deny": {
      if (!openId) return false;
      const decision = id === "approval.approve" ? "approve" : "deny";
      const waiting = approvalForShortcut(openId, decision);
      if (!waiting) return false;
      // A question is answered in its own fields (ADR-156); the approve
      // chord has nothing to send for it.
      if (
        decision === "approve" &&
        pendingApprovalKind(state.logs[openId], waiting.approvalId) === "question"
      )
        return false;
      waiting.answer(decision);
      return true;
    }
    case "turn.interrupt":
      if (!openId) return false;
      void interruptThread(openId);
      return true;
    case "turn.next":
    case "turn.previous":
      if (!openId) return false;
      window.dispatchEvent(
        new CustomEvent("rein:turn", { detail: { direction: id === "turn.next" ? 1 : -1 } }),
      );
      return true;
    case "thread.settle":
      // T3's Settle shortcut: settles an unsettled thread, un-settles a settled
      // one, and restores an archived one.
      if (!thread) return false;
      // Settling the open thread moves on to the next one (ADR-110).
      toggleSettleAndAdvance(thread.thread_id);
      return true;
    case "thread.snooze":
      if (!thread || isArchived(thread)) return false;
      if (isSnoozed(thread, Date.now())) {
        void wakeThread(thread.thread_id);
        return true;
      }
      if (!canSnooze(thread, threadDaemonNow(thread.thread_id, Date.now(), state))) return false;
      {
        // The soonest configured option, as the menus list it first (T3).
        const preset = firstSnoozePreset(new Date(), currentSnoozePresets());
        if (!preset) {
          // No options configured: the menus offer only Custom, so does this.
          openCustomSnooze([thread.thread_id]);
          return true;
        }
        void snoozeThread(thread.thread_id, preset.wake.toISOString());
      }
      return true;
    case "thread.pin":
      if (!thread || moveClosed(thread)) return false;
      togglePin(thread.thread_id);
      return true;
    case "thread.undo":
      return undoLatestThreadAction();
    case "guest.share":
      if (!thread || isSettled(thread)) return false;
      openGuestShare(thread.thread_id);
      return true;
    case "composer.attach":
      // The focused composer owns its file picker and listens for this event.
      window.dispatchEvent(new CustomEvent("rein:attach"));
      return true;
    case "composer.stash":
    case "composer.startInBackground":
      // The focused composer handles these itself: only it knows its draft.
      return false;
    case "composer.modelPicker":
    case "composer.effortPicker":
    case "composer.branch":
    case "composer.workspaceMode":
    case "composer.hostPicker":
      return requestComposerPicker(COMPOSER_PICKERS[id]);
    case "composer.dictate":
      // The composer that owns the screen starts or stops its microphone.
      window.dispatchEvent(new CustomEvent("rein:dictate"));
      return true;
    case "thread.steerQueuedMessage":
      if (!openId) return false;
      return steerOldestQueued(openId);
    case "thread.editQueuedMessage":
      // The composer handles this itself, because only it knows whether the
      // caret is at the start; Option+Up must stay a caret key elsewhere.
      return false;
    case "sidebar.toggle":
      toggleSidebar();
      return true;
    case "panel.toggle":
      togglePanel();
      return true;
    case "view.toggle":
      toggleView();
      return true;
    case "terminal.toggle":
      if (!inThreadView) return false;
      toggleTerminal();
      return true;
    case "terminal.focusControls":
      return focusTerminalControls();
    case "panel.changes":
      if (!inThreadView) return false;
      setPanelTab("changes");
      return true;
    case "panel.subagents":
      if (!inThreadView) return false;
      setPanelTab("subagents");
      return true;
    case "panel.files":
      if (!thread) return false;
      requestFilesFocus();
      return true;
    case "panel.maximize":
      if (!inThreadView || !thread) return false;
      togglePanelMaximized();
      return true;
    case "thread.find":
      // The IDE's editor keeps its own find; this is the conversation's.
      if (!openId || state.ui.layout.view === "ide") return false;
      openThreadFind(openId);
      return true;
    case "nav.back":
      window.history.back();
      return true;
    case "nav.forward":
      window.history.forward();
      return true;
    case "focus.next":
    case "focus.previous":
      return cycleFocus(id === "focus.next" ? 1 : -1);
  }
}

/** The commands a held key keeps running: steps through a list, harmless to overshoot. */
const REPEATS: ReadonlySet<CommandId> = new Set<CommandId>([
  "thread.next",
  "thread.previous",
  "turn.next",
  "turn.previous",
  "focus.next",
  "focus.previous",
]);

const MODIFIER_KEYS = new Set(["Meta", "Control", "Shift", "Alt"]);

/** Global keyboard map. Every command is a Cmd/Ctrl chord (see `lib/keybindings`). */
export function useKeyboardShortcuts(): void {
  // Reads the daemon's snooze options whenever the connection comes online,
  // so the shortcut takes the same first option the menus list.
  useLifecycleSettingsLoader();
  useEffect(() => {
    // The key whose press ran an Undo; its auto-repeats are swallowed so a
    // held mod+z cannot fall through to a text field's own undo (T3 Code).
    let heldUndoKey: string | null = null;

    // Capture phase, before a field can handle the key itself: any key other
    // than mod+z hands mod+z back to text fields (the Undo notice owns it only
    // until the person types or presses something else).
    const onKeyDownCapture = (event: KeyboardEvent) => {
      if (event.repeat) {
        if (heldUndoKey !== null && event.code === heldUndoKey) {
          event.preventDefault();
          event.stopPropagation();
        }
        return;
      }
      if (MODIFIER_KEYS.has(event.key)) return;
      heldUndoKey = null;
      const chord = chordFromEvent(event);
      if ((chord ? matchCommand(chord) : null) !== "thread.undo") releaseUndoShortcut();
    };

    const onKeyDown = (event: KeyboardEvent) => {
      // An IME's key, by `isComposing` or Safari's keyCode 229 (which can come
      // with `isComposing` false): the composer leaves it alone, and so must
      // every shortcut, or its confirming Ctrl+Enter could approve a request.
      if (event.defaultPrevented || event.isComposing || event.keyCode === 229) return;
      const state = getState();

      if (event.key === "Escape" && !event.metaKey && !event.ctrlKey) {
        if (state.ui.paletteOpen) {
          event.preventDefault();
          setUi({ paletteOpen: false });
          return;
        }
        if (state.ui.shortcutsOpen) {
          event.preventDefault();
          setUi({ shortcutsOpen: false });
          return;
        }
        const route = state.ui.route;
        if (route.kind === "thread" && leaveFieldForApproval(route.threadId)) {
          event.preventDefault();
          return;
        }
        if (!isTypingTarget(event.target) && isSettingsRoute(route)) {
          event.preventDefault();
          goUp({ kind: "inbox" });
        }
        return;
      }

      // The Shortcuts settings page records the next chord itself.
      if (state.ui.recordingShortcut) return;

      const chord = chordFromEvent(event);
      const id = chord ? matchCommand(chord) : null;
      if (!id) return;
      // In the hosted app, a chord that is also a browser action (print,
      // search, Back on macOS…) is the app's, whether or not its command has
      // anything to do right now: the browser's action never runs instead.
      if (chord && claimsBrowserChord(formatChord(chord))) event.preventDefault();
      if (isTypingTarget(event.target) && !commandSpec(id).inInputs) return;
      if (id === "thread.undo" && isTypingTarget(event.target) && !undoClaimsShortcut()) return;
      // A held key runs its command once: the next repeat would settle the
      // thread that just opened, or answer the request that came after.
      if (event.repeat && !REPEATS.has(id)) {
        event.preventDefault();
        return;
      }
      if (runCommand(id, state)) {
        event.preventDefault();
        if (id === "thread.undo") heldUndoKey = event.code;
      }
    };

    // A paste from a menu, dictation or a drop edits text without a key
    // press, and must hand mod+z back to the field all the same (T3 Code).
    const onInput = () => releaseUndoShortcut();

    window.addEventListener("keydown", onKeyDownCapture, true);
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("input", onInput, true);
    return () => {
      window.removeEventListener("keydown", onKeyDownCapture, true);
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("input", onInput, true);
    };
  }, []);
}
