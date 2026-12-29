/**
 * The composer's editing behaviour, shared by a thread's composer and the
 * new-thread draft (ADR-119): the `@`, `/` and `#` menus, the send keys and
 * the "Enter sends" setting, ArrowUp recall, paste-to-file, thread link
 * chips, the prompt stash chord and a thread dropped from the sidebar.
 *
 * The caller owns the textarea and the draft; this hook hands back the
 * textarea's handlers and the menu and chip elements to place, so each
 * surface keeps its own layout.
 */
import {
  type KeyboardEvent,
  type MutableRefObject,
  type RefObject,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";

import { pasteAttachesFiles } from "@/features/attachments/paste";
import {
  type CommandTarget,
  useHarnessCommands,
  useWorkspacePulls,
} from "@/features/composer/menuSources";
import { useWorkspaceFiles, type WorkspaceTarget } from "@/features/composer/workspaceFiles";
import { useModels } from "@/features/models/modelStore";
import { useProjects } from "@/features/projects/store";
import { useMultilineEnter } from "@/lib/chatSettings";
import type { ComposerCommand } from "@/lib/composerCommands";
import { caretOnFirstLine, stepPromptHistory } from "@/lib/composerHistory";
import {
  applyCompletion,
  type ComposerTrigger,
  detectComposerTrigger,
  insertMentionToken,
  stepSelection,
  triggerKey,
} from "@/lib/composerMenu";
import {
  addReference,
  type ComposerReference,
  REFERENCE_THREAD_EVENT,
  type ReferenceThreadDetail,
  removeReference,
  threadIdFromLink,
} from "@/lib/composerReferences";
import {
  type ComposerRow,
  type ComposerRowLabels,
  type ComposerRowSources,
  composerRows,
  type MentionModel,
} from "@/lib/composerRows";
import { HARNESS_LABELS, harnessLabel } from "@/lib/entities";
import { projectName } from "@/lib/grouping";
import { useActiveLocale } from "@/lib/i18n";
import { chordFromEvent, matchCommand } from "@/lib/keybindings";
import { useBackLayer } from "@/lib/platform/backStack";
import { KEYBOARD_CHANGE_EVENT } from "@/lib/platform/keyboardInset";
import { isSoftwareKeyboardEnter } from "@/lib/softwareKeyboard";
import { getState, useApp } from "@/lib/store/appStore";
import { ComposerMenu } from "./ComposerMenu";
import { ReferenceChips } from "./ReferenceChips";

type OpenMenu = { trigger: ComposerTrigger; activeIndex: number };

/** Stands in while a draft has no folder yet; the file index stays off. */
const NO_WORKSPACE: WorkspaceTarget = { host: "", workspace: "" };

/** Where the desktop popover sits, relative to the input wrapper. */
export function caretAnchor(
  element: HTMLTextAreaElement,
  position: number,
): { left: number; bottom: number; lineHeight: number } {
  const wrapper = element.parentElement;
  if (!wrapper) return { left: 0, bottom: 0, lineHeight: 21 };
  const width = wrapper.clientWidth || element.clientWidth;
  if (typeof window === "undefined" || !window.getComputedStyle) {
    return { left: 0, bottom: 0, lineHeight: 21 };
  }
  const computed = window.getComputedStyle(element);
  const mirror = document.createElement("div");
  // `getPropertyValue` only accepts CSS property names (kebab-case); camelCase
  // names silently return "" in Chromium.
  for (const property of [
    "font-family",
    "font-size",
    "font-style",
    "font-variant",
    "font-weight",
    "letter-spacing",
    "line-height",
    "text-transform",
    "word-spacing",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "border-style",
    "box-sizing",
  ]) {
    mirror.style.setProperty(property, computed.getPropertyValue(property));
  }
  // `auto` reads the same words, so the caret is measured from their own side.
  mirror.dir = element.dir;
  mirror.style.position = "absolute";
  mirror.style.visibility = "hidden";
  mirror.style.top = "0";
  mirror.style.left = "0";
  mirror.style.width = `${element.clientWidth || width}px`;
  mirror.style.whiteSpace = "pre-wrap";
  mirror.style.overflowWrap = "break-word";
  mirror.textContent = element.value.slice(0, position);
  const marker = document.createElement("span");
  marker.textContent = element.value.slice(position) || ".";
  mirror.append(marker);
  document.body.append(mirror);
  const markerLeft = marker.offsetLeft;
  const markerTop = marker.offsetTop;
  mirror.remove();

  const lineHeight = Number.parseFloat(computed.lineHeight) || 21;
  // The textarea scrolls internally once it reaches its max height. The
  // mirror measures the caret in the full text, so subtract the scroll to
  // point at the line the caret is actually on.
  const caretTop = markerTop - element.scrollTop;
  const above = wrapper.clientHeight - (element.offsetTop + caretTop);
  return {
    left: Math.max(0, markerLeft + element.offsetLeft),
    bottom: Math.max(lineHeight, above + 6),
    // The flip-below fallback needs this line's height; a fixed default puts
    // the menu inside the caret line when the CSS line height differs.
    lineHeight,
  };
}

/** Prompt recall's place: -1 while the in-progress text is showing. */
export type HistoryState = { index: number; draft: string };

const RECALL_CLOSED: HistoryState = { index: -1, draft: "" };

/**
 * The box's text and the ArrowUp recall that may be showing in it, kept
 * together so they cannot disagree (ADR-119).
 *
 * Recall shows an earlier prompt without touching the stored draft, so a send
 * in recall mode keeps that draft. Every other change to the box (typing, a
 * rewound prompt, a quote, dictation, a stash, a queued message opened or
 * closed, a draft loaded) makes the box the draft again. `show` is the only
 * way to put such text in the box, and it always closes recall; recall's own
 * steps go through `showRecalled`. The raw state setter never leaves here.
 */
export function useComposerBox(initial: string | (() => string)) {
  const [text, setText] = useState(initial);
  const history = useRef<HistoryState>(RECALL_CLOSED);
  const closeRecall = useCallback(() => {
    history.current = RECALL_CLOSED;
  }, []);
  const show = useCallback((value: string) => {
    history.current = RECALL_CLOSED;
    setText(value);
  }, []);
  const showRecalled = useCallback((value: string, place: HistoryState) => {
    history.current = place;
    setText(value);
  }, []);
  const keepDraft = useCallback((draft: string) => {
    history.current = { ...history.current, draft };
  }, []);
  return useMemo(
    () => ({
      text,
      /** Where recall stands; read it, change it only through this box. */
      history: history as Readonly<MutableRefObject<HistoryState>>,
      show,
      showRecalled,
      closeRecall,
      /** The draft that comes back after an open recall is this one now. */
      keepDraft,
    }),
    [text, show, showRecalled, closeRecall, keepDraft],
  );
}

export type ComposerBox = ReturnType<typeof useComposerBox>;

export type ComposerEditorOptions = {
  /** The box's text and recall state (`useComposerBox`). */
  box: ComposerBox;
  /**
   * A change the person made: the caller shows it with `box.show` (which
   * closes recall) and stores it as the draft.
   */
  onTextChange: (value: string) => void;
  inputRef: MutableRefObject<HTMLTextAreaElement | null>;
  /** Prompts sent before, oldest first, for ArrowUp. */
  prompts: () => readonly string[];
  /** Menus and chips need a live daemon; files go by `attachments.accepts`. */
  menusEnabled: boolean;
  isPhone: boolean;
  listId: string;
  /** The folder `@` files and `#` pull requests come from. */
  workspace: WorkspaceTarget | null;
  /** The harness whose commands and skills `/` lists. */
  commandTarget: CommandTarget | null;
  /** rein's own `/` actions (a thread's; the new-thread draft has none). */
  actions: readonly ComposerCommand[];
  /** The thread this composer belongs to, left out of `@` threads. */
  currentThreadId: string | null;
  /** The chips shown with the box. */
  references: readonly ComposerReference[];
  /**
   * The draft's stored chips, which a new chip joins. Defaults to
   * `references`; a composer showing something other than its draft (a
   * queued message being edited) passes the stored list so a chip added then
   * never replaces the draft's own.
   */
  storedReferences?: () => readonly ComposerReference[];
  onReferencesChange: (next: ComposerReference[]) => void;
  attachments: {
    addFiles: (files: File[]) => void;
    addPastedText: (text: string) => boolean;
    /** Whether files can be added now; `menusEnabled` unless given. */
    accepts?: boolean;
    /** Says why a pasted file was not added. */
    refuseFiles?: () => void;
  };
  /** Editing a queued message: Enter saves whatever the setting says. */
  enterAlwaysSends?: boolean;
  onSubmit: (opposite: boolean) => void;
  /**
   * Whether there is nothing here to send or save. Only then, and only in a
   * box nothing was written in, do the approve and deny shortcuts work from
   * it: focus may be here without the person having put it (`autofocus.ts`).
   */
  nothingToSend?: () => boolean;
  /**
   * Runs first on every key the menu does not own; return true when it took
   * the key (editing the newest queued message, a send-and-go-next).
   */
  onKeyDown?: (event: KeyboardEvent<HTMLTextAreaElement>) => boolean;
  /** Cmd/Ctrl+S: stash or bring back the draft. */
  onStash?: () => void;
  /** Cmd/Ctrl+Alt+Enter on the new-thread draft: start it and keep drafting. */
  onBackground?: () => void;
  /** Grows the box after a programmatic change. */
  autosize?: () => void;
  /** The element a sidebar thread may be dropped on. */
  dropRoot?: RefObject<HTMLElement | null>;
};

export function useComposerEditor(options: ComposerEditorOptions) {
  const { t } = useTranslation(["composer", "sidebar"]);
  const {
    box,
    inputRef,
    isPhone,
    listId,
    workspace,
    commandTarget,
    actions,
    currentThreadId,
    references,
  } = options;
  const text = box.text;
  const latest = useRef(options);
  latest.current = options;
  const multiline = useMultilineEnter();
  const [menu, setMenu] = useState<OpenMenu | null>(null);
  const [anchor, setAnchor] = useState({ left: 0, bottom: 0, lineHeight: 21 });
  /** True from compositionstart to compositionend; IME never drives the menu. */
  const composing = useRef(false);
  /** The trigger Escape dismissed; typing the same token does not reopen it. */
  const dismissed = useRef<string | null>(null);
  const language = useActiveLocale();

  const kind = menu?.trigger.kind ?? null;
  const fileIndex = useWorkspaceFiles(
    workspace ?? NO_WORKSPACE,
    kind === "file" && !!workspace,
    menu?.trigger.query,
  );
  const harnessCommands = useHarnessCommands(commandTarget, kind === "command");
  const pulls = useWorkspacePulls(workspace?.workspace ?? null, kind === "pr");
  const threadMap = useApp((state) => state.threads);
  const projectList = useProjects((value) => value.projects);
  const catalogs = useModels((value) => value.catalogs);

  const threads = useMemo(
    () =>
      kind === "file"
        ? Object.values(threadMap)
            .filter(
              (thread) =>
                thread.thread_id !== currentThreadId && !thread.thread_id.startsWith("local-"),
            )
            .sort((left, right) => right.last_activity.localeCompare(left.last_activity))
        : [],
    [kind, threadMap, currentThreadId],
  );
  const host = workspace?.host ?? commandTarget?.host ?? null;
  const projects = useMemo(
    () => (kind === "file" ? projectList.filter((project) => project.host === host) : []),
    [kind, projectList, host],
  );
  const models = useMemo((): MentionModel[] => {
    if (kind !== "file") return [];
    const seen = new Set<string>();
    const out: MentionModel[] = [];
    for (const catalog of Object.values(catalogs)) {
      if (!catalog) continue;
      const owner = HARNESS_LABELS[catalog.harness];
      for (const model of catalog.models) {
        const key = `${owner}:${model.id}`;
        if (seen.has(key)) continue;
        seen.add(key);
        out.push({ id: model.id, label: model.display_name || model.id, owner });
      }
    }
    return out;
  }, [kind, catalogs]);

  const sources: ComposerRowSources = useMemo(
    () => ({
      files: fileIndex.files,
      threads,
      projects,
      models,
      actions,
      harnessCommands: harnessCommands.items,
      reinCommands: harnessCommands.rein,
      pulls: pulls.items,
    }),
    [
      fileIndex.files,
      threads,
      projects,
      models,
      actions,
      harnessCommands.items,
      harnessCommands.rein,
      pulls.items,
    ],
  );
  // biome-ignore lint/correctness/useExhaustiveDependencies: language changes the headings.
  const labels: ComposerRowLabels = useMemo(
    () => ({
      files: t("menu.groups.files"),
      threads: t("menu.groups.threads"),
      projects: t("menu.groups.projects"),
      models: t("menu.groups.models"),
      actions: t("menu.groups.actions"),
      commands: commandTarget
        ? t("menu.groups.harnessCommands", { harness: harnessLabel(commandTarget.harness) })
        : t("menu.groups.commands"),
      skills: t("menu.groups.skills"),
      untitled: t("sidebar:untitledThread"),
      threadHint: (thread) =>
        `${thread.chat ? t("references.chat") : projectName(thread.workspace_path)} · ${harnessLabel(thread.harness)}`,
    }),
    [t, language, commandTarget],
  );
  const sourcesRef = useRef(sources);
  sourcesRef.current = sources;

  // Rank the latest token synchronously. Debouncing the query left the menu
  // showing (and accepting) rows from the previous query for ~120 ms.
  // By the trigger, not the menu: moving the highlight keeps every row.
  const trigger = menu?.trigger ?? null;
  const entries: ComposerRow[] = useMemo(
    () => (trigger ? composerRows(trigger, sources, labels) : []),
    [trigger, sources, labels],
  );
  const rows = useMemo(() => entries.map((entry) => entry.row), [entries]);
  const activeIndex = menu && rows.length > 0 ? Math.min(menu.activeIndex, rows.length - 1) : 0;

  // The popover points at the caret line. Its position follows edits, not the
  // highlighted row, so moving with arrows never makes it jump. Measure the
  // real selection: the token may extend past the caret when it sits mid-word.
  useLayoutEffect(() => {
    const element = inputRef.current;
    if (!menu || !element || isPhone) return;
    const measure = () => {
      const caret = Math.min(element.selectionStart ?? element.value.length, element.value.length);
      setAnchor(caretAnchor(element, caret));
    };
    measure();
    // The keyboard resizes and scrolls the box; the frame after, it has settled.
    let frame = 0;
    const later = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(measure);
    };
    window.addEventListener(KEYBOARD_CHANGE_EVENT, later);
    // The Android app's window follows the keyboard's height by itself.
    window.addEventListener("resize", later);
    return () => {
      cancelAnimationFrame(frame);
      window.removeEventListener("resize", later);
      window.removeEventListener(KEYBOARD_CHANGE_EVENT, later);
    };
  }, [menu, isPhone, inputRef]);

  /**
   * Whether the box has held words, or a queued message, since its thread was
   * opened. Emptied again it still counts: whoever deletes the last word with
   * Cmd/Ctrl+Backspace, or empties an edit, is not answering an approval.
   */
  const written = useRef(false);
  // A box that kept the focus from the thread before is one somebody writes
  // in: "Send and go to next" pressed twice must not approve the next thread's
  // command.
  // biome-ignore lint/correctness/useExhaustiveDependencies: another thread is the trigger
  useLayoutEffect(() => {
    written.current = inputRef.current !== null && inputRef.current === document.activeElement;
  }, [currentThreadId]);
  const editingQueued = options.enterAlwaysSends ?? false;
  useLayoutEffect(() => {
    if (text !== "" || editingQueued) written.current = true;
  }, [text, editingQueued]);
  const untouched = (): boolean =>
    !written.current &&
    !latest.current.enterAlwaysSends &&
    latest.current.box.text === "" &&
    (inputRef.current?.value ?? "") === "" &&
    (latest.current.nothingToSend?.() ?? false);

  const closeRecall = box.closeRecall;

  // The caller's change shows the text through `box.show`, which closes recall.
  const change = useCallback((value: string) => {
    latest.current.onTextChange(value);
  }, []);

  const syncMenu = (value: string, caret: number | null) => {
    if (!latest.current.menusEnabled) {
      setMenu(null);
      return;
    }
    const trigger = detectComposerTrigger(value, caret ?? value.length);
    if (!trigger) {
      setMenu(null);
      dismissed.current = null;
      return;
    }
    const key = triggerKey(trigger);
    if (dismissed.current === key) {
      setMenu(null);
      return;
    }
    if (dismissed.current && dismissed.current !== key) dismissed.current = null;
    setMenu((current) => {
      if (
        current &&
        current.trigger.kind === trigger.kind &&
        current.trigger.start === trigger.start &&
        current.trigger.query === trigger.query &&
        current.trigger.end === trigger.end
      ) {
        return current;
      }
      return { trigger, activeIndex: 0 };
    });
  };

  const focusCaret = useCallback(
    (caret: number) => {
      const element = inputRef.current;
      if (!element) return;
      requestAnimationFrame(() => {
        if (!inputRef.current) return;
        element.focus();
        element.setSelectionRange(caret, caret);
        latest.current.autosize?.();
      });
    },
    [inputRef],
  );

  const closeMenu = useCallback((dismiss: boolean) => {
    setMenu((current) => {
      if (dismiss && current) dismissed.current = triggerKey(current.trigger);
      return null;
    });
  }, []);
  // Its Escape is the textarea's own, which Back does not reach (ADR-260).
  useBackLayer(menu !== null, () => closeMenu(true));

  const reset = useCallback(() => {
    closeRecall();
    setMenu(null);
    dismissed.current = null;
  }, [closeRecall]);

  const addReferences = useCallback((added: ComposerReference[]) => {
    const current = latest.current;
    let next = [...(current.storedReferences?.() ?? current.references)];
    for (const reference of added) next = addReference(next, reference);
    current.onReferencesChange(next);
  }, []);

  const choose = (index: number) => {
    const row = rows[index];
    if (!menu || !row) return;
    // Read the textarea instead of render state: an accept key can arrive in
    // the same batch as the change that typed the query, before React has
    // re-rendered the rows. Ranking the old query then inserts the wrong row.
    const element = inputRef.current;
    const visibleText = element?.value ?? text;
    // The live trigger is the only one an accept may use. A key can land in the
    // same batch as text that replaced the trigger (`/` → `@`), before the rows
    // follow; accepting a row from the old menu then runs the wrong thing.
    const trigger = element
      ? detectComposerTrigger(element.value, element.selectionStart ?? element.value.length)
      : menu.trigger;
    if (!trigger || trigger.kind !== menu.trigger.kind) return;
    // Rank again for the query on screen right now: a key that lands before
    // the render that would have refreshed `rows` must never accept a row from
    // the previous query. Nothing ranked keeps the typed text.
    const entry = composerRows(trigger, sourcesRef.current, labels)[index];
    if (!entry) return;
    const { pick } = entry;
    const applied = applyCompletion(visibleText, trigger, pick.type === "insert" ? pick.text : "");
    change(applied.value);
    dismissed.current = null;
    setMenu(null);
    if (pick.type === "reference") addReferences([pick.reference]);
    if (pick.type === "run") {
      pick.command.run();
      // A command that opened a dialog or sheet now owns focus; pulling the
      // caret back into the textarea would fight it.
      if (pick.command.opensDialogOrSheet) return;
    }
    focusCaret(applied.caret);
  };

  const insertMention = () => {
    const element = inputRef.current;
    if (!element || !latest.current.menusEnabled) return;
    const start = element.selectionStart ?? text.length;
    const end = element.selectionEnd ?? start;
    const next = insertMentionToken(text, start, end);
    change(next.value);
    dismissed.current = null;
    // Run the same trigger detection the keyboard uses, so the menu opens for
    // exactly the token the next keystroke will keep filtering.
    syncMenu(next.value, next.caret);
    focusCaret(next.caret);
  };

  /**
   * Puts `insert` at the caret (replacing a selection) on a line of its own
   * when the box already has text: W1's quote-into-composer uses this.
   */
  const insertText = useCallback(
    (insert: string) => {
      const element = inputRef.current;
      const current = element?.value ?? latest.current.box.text;
      const start = element?.selectionStart ?? current.length;
      const end = element?.selectionEnd ?? start;
      const before = current.slice(0, start);
      const lead = before.length > 0 && !before.endsWith("\n") ? "\n\n" : "";
      const value = `${before}${lead}${insert}${current.slice(end)}`;
      change(value);
      focusCaret(start + lead.length + insert.length);
    },
    [change, inputRef, focusCaret],
  );

  const recall = (direction: "backward" | "forward"): boolean => {
    const element = inputRef.current;
    if (!element) return false;
    const step = stepPromptHistory({
      direction,
      prompts: latest.current.prompts(),
      state: latest.current.box.history.current,
      current: element.value,
    });
    if (!step) return false;
    // Recall never touches the stored draft: the user's in-progress text
    // stays there until they edit the recalled prompt or send something.
    // The caret starts at the top so another ArrowUp keeps walking back
    // through a multi-line prompt instead of moving inside it.
    latest.current.box.showRecalled(step.text, { index: step.index, draft: step.draft });
    requestAnimationFrame(() => {
      element.focus();
      element.setSelectionRange(0, 0);
      latest.current.autosize?.();
    });
    return true;
  };

  // A thread dropped from the sidebar onto this composer becomes a chip.
  useEffect(() => {
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<ReferenceThreadDetail>).detail;
      const root = latest.current.dropRoot?.current;
      if (!detail || !root || !detail.target || !root.contains(detail.target)) return;
      if (!latest.current.menusEnabled) return;
      if (detail.threadId === latest.current.currentThreadId) return;
      const thread = getState().threads[detail.threadId];
      if (!thread) return;
      addReferences([
        {
          kind: "thread",
          threadId: thread.thread_id,
          host: thread.host,
          title: thread.title || t("sidebar:untitledThread"),
        },
      ]);
      event.preventDefault();
    };
    window.addEventListener(REFERENCE_THREAD_EVENT, handler);
    return () => window.removeEventListener(REFERENCE_THREAD_EVENT, handler);
  }, [addReferences, t]);

  const onKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    // An IME's Enter confirms the composition, never sends. Safari reports the
    // confirming key after compositionend, with keyCode 229 and no flag.
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    const element = event.currentTarget;
    const current = latest.current;
    // A held key goes on typing, deleting and moving, but a send, a stash or a
    // pick answers one press: its repeats are taken and do nothing.
    const submit = (opposite: boolean) => {
      event.preventDefault();
      if (!event.repeat) current.onSubmit(opposite);
    };
    // While the picker is open its arrows and accept keys belong to it,
    // not to history recall or send.
    if (menu) {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        if (rows.length === 0) return;
        const delta = event.key === "ArrowDown" ? 1 : -1;
        setMenu((open) =>
          open
            ? { ...open, activeIndex: stepSelection(open.activeIndex, rows.length, delta) }
            : open,
        );
        return;
      }
      // An empty `#` menu never swallows Enter: `#` is often just text.
      const accepts = rows.length > 0 || menu.trigger.kind !== "pr";
      if (accepts && (event.key === "Tab" || (event.key === "Enter" && !event.shiftKey))) {
        event.preventDefault();
        if (rows.length > 0 && !event.repeat) choose(activeIndex);
        return;
      }
      // Shift+↵ is a newline even with the menu open; it falls through to
      // the textarea's own default because the send key needs no shift.
      if (event.key === "Escape") {
        event.preventDefault();
        closeMenu(true);
        return;
      }
    }
    // An on-screen keyboard has no Shift for a newline, so its Enter is the
    // newline and Send is the button, as in T3 Code. Only after the menu: its
    // Enter still picks a row.
    if (!event.metaKey && !event.ctrlKey && isSoftwareKeyboardEnter(event)) return;
    const chord = chordFromEvent(event);
    const command = chord ? matchCommand(chord) : null;
    if (command === "composer.stash" && current.onStash) {
      event.preventDefault();
      if (!event.repeat) current.onStash();
      return;
    }
    // Only the new-thread draft starts in the background. A thread's composer
    // swallows the chord too: falling through would send it as Cmd+Enter.
    if (command === "composer.startInBackground") {
      event.preventDefault();
      if (!event.repeat) current.onBackground?.();
      return;
    }
    if (current.onKeyDown?.(event)) return;
    if (event.key === "Enter") {
      const mod = event.metaKey || event.ctrlKey;
      if (command === "approval.approve" && untouched()) return;
      if (current.enterAlwaysSends) {
        if (!event.shiftKey) submit(false);
        return;
      }
      if (multiline) {
        if (mod) {
          // Cmd/Ctrl+Enter sends with the default action; adding Shift is
          // the opposite action. With nothing typed, let the global "steer
          // the oldest queued message" shortcut have it.
          if (event.shiftKey && !element.value.trim()) return;
          submit(event.shiftKey);
        }
        return;
      }
      // Shift+↵ is a newline, and Cmd/Ctrl+Shift+↵ a shortcut of the page.
      if (!event.shiftKey) submit(mod);
      return;
    }
    if (
      (event.key !== "ArrowUp" && event.key !== "ArrowDown") ||
      event.metaKey ||
      event.ctrlKey ||
      event.altKey ||
      event.shiftKey
    ) {
      return;
    }
    if (event.key === "ArrowUp") {
      // The first-line rule decides whether recall starts; once history
      // mode is open the caret sits at the top of the recalled text and
      // further ArrowUps keep walking back even through several lines.
      if (
        box.history.current.index < 0 &&
        !caretOnFirstLine(element.value, element.selectionStart ?? 0, element.selectionEnd ?? 0)
      ) {
        return;
      }
      if (recall("backward")) event.preventDefault();
      return;
    }
    if (box.history.current.index >= 0 && recall("forward")) event.preventDefault();
  };

  const textareaProps = {
    "aria-autocomplete": "list" as const,
    "aria-controls": menu ? listId : undefined,
    "aria-activedescendant":
      menu && rows.length > 0 ? `${listId}-option-${activeIndex}` : undefined,
    onChange: (event: React.ChangeEvent<HTMLTextAreaElement>) => {
      const next = event.target.value;
      written.current = true;
      change(next);
      if (!composing.current) syncMenu(next, event.target.selectionStart);
    },
    onSelect: (event: React.SyntheticEvent<HTMLTextAreaElement>) => {
      if (!composing.current) {
        syncMenu(event.currentTarget.value, event.currentTarget.selectionStart);
      }
    },
    onCompositionStart: () => {
      composing.current = true;
      setMenu(null);
    },
    onCompositionEnd: (event: React.CompositionEvent<HTMLTextAreaElement>) => {
      composing.current = false;
      syncMenu(event.currentTarget.value, event.currentTarget.selectionStart);
    },
    onPaste: (event: React.ClipboardEvent<HTMLTextAreaElement>) => {
      const { attachments, menusEnabled } = latest.current;
      const files = Array.from(event.clipboardData.files);
      const pasted = event.clipboardData.getData("text/plain");
      const html = files.length > 0 ? event.clipboardData.getData("text/html") : "";
      if (pasteAttachesFiles({ files, text: pasted, html })) {
        if (attachments.accepts ?? menusEnabled) {
          event.preventDefault();
          attachments.addFiles(files);
        } else {
          // Text copied beside the files still lands in the box.
          attachments.refuseFiles?.();
        }
        return;
      }
      if (!menusEnabled) return;
      // A rein thread link becomes a chip instead of a URL in the prompt.
      const state = getState();
      const linked = threadIdFromLink(pasted, (id) => id in state.threads);
      if (linked && linked !== latest.current.currentThreadId) {
        const thread = state.threads[linked];
        if (thread) {
          event.preventDefault();
          addReferences([
            {
              kind: "thread",
              threadId: thread.thread_id,
              host: thread.host,
              title: thread.title || t("sidebar:untitledThread"),
            },
          ]);
          return;
        }
      }
      if (attachments.addPastedText(pasted)) event.preventDefault();
    },
    onKeyDown,
  };

  const menuProps = menu
    ? {
        kind: menu.trigger.kind,
        rows,
        activeIndex,
        anchor,
        lineHeight: anchor.lineHeight,
        loading:
          menu.trigger.kind === "file"
            ? fileIndex.loading
            : menu.trigger.kind === "pr"
              ? pulls.loading
              : harnessCommands.loading && rows.length === 0,
        error:
          menu.trigger.kind === "file"
            ? fileIndex.error
            : menu.trigger.kind === "pr"
              ? pulls.error
              : null,
        // A chat thread's workspace is "": no folder to name, so the menu
        // uses its folder-less sentences rather than naming the host.
        workspaceName: workspace?.workspace
          ? (workspace.workspace.split("/").filter(Boolean).pop() ?? workspace.host)
          : "",
        query: menu.trigger.query,
        indexedCount: fileIndex.files.length,
        truncated: menu.trigger.kind === "file" && fileIndex.truncated,
        listId,
        onSelect: choose,
        onHighlight: (index: number) =>
          setMenu((open) => (open ? { ...open, activeIndex: index } : open)),
      }
    : null;

  const desktopMenu =
    menuProps && !isPhone ? (
      <ComposerMenu {...menuProps} isPhone={false} onClose={() => closeMenu(false)} />
    ) : null;
  const phoneMenu =
    menuProps && isPhone ? (
      <ComposerMenu {...menuProps} isPhone onClose={() => closeMenu(true)} />
    ) : null;

  const chips =
    references.length > 0 ? (
      <ReferenceChips
        references={references}
        onRemove={(key) => latest.current.onReferencesChange(removeReference(references, key))}
      />
    ) : null;

  /**
   * Spread on the composer's root: it marks the composer as a place a dragged
   * sidebar thread can land. Offline (no chips) it is not one, and its own
   * thread is never offered to itself, so the drop outline only shows where
   * the drop is taken.
   */
  const dropTargetProps = {
    "data-composer-drop": options.menusEnabled ? "" : undefined,
    "data-composer-thread": currentThreadId ?? undefined,
    /**
     * The approve and deny shortcuts stop here unless the box is untouched,
     * whichever of its keys or buttons they were pressed on. The key itself is
     * left alone, so Cmd/Ctrl+Backspace still deletes a word.
     */
    onKeyDown: (event: KeyboardEvent<HTMLElement>) => {
      const chord = chordFromEvent(event);
      const command = chord ? matchCommand(chord) : null;
      if (command !== "approval.approve" && command !== "approval.deny") return;
      if (!untouched()) event.stopPropagation();
    },
  };

  return {
    menu,
    rows,
    textareaProps,
    dropTargetProps,
    desktopMenu,
    phoneMenu,
    chips,
    reset,
    closeMenu,
    insertMention,
    insertText,
    addReferences,
  };
}

export type ComposerEditor = ReturnType<typeof useComposerEditor>;
