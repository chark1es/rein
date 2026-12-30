import {
  defaultKeymap,
  history,
  historyField,
  historyKeymap,
  indentWithTab,
} from "@codemirror/commands";
import {
  bracketMatching,
  indentOnInput,
  LanguageDescription,
  type LanguageSupport,
} from "@codemirror/language";
import { languages } from "@codemirror/language-data";
import {
  getSearchQuery,
  highlightSelectionMatches,
  openSearchPanel,
  search,
  searchKeymap,
  searchPanelOpen,
  setSearchQuery,
} from "@codemirror/search";
import {
  Compartment,
  EditorSelection,
  EditorState,
  type Extension,
  Prec,
  type StateEffect,
} from "@codemirror/state";
import {
  drawSelection,
  dropCursor,
  EditorView,
  highlightActiveLine,
  highlightActiveLineGutter,
  highlightSpecialChars,
  keymap,
  lineNumbers,
} from "@codemirror/view";
import { useCallback, useEffect, useMemo, useRef } from "react";
import { useTranslation } from "react-i18next";

import { normalizeLineEndings } from "./lineEndings";
import { reinEditorTheme, reinHighlighting } from "./theme";

export type CursorPosition = { line: number; column: number };

/**
 * One tab's document, selection, undo history and scroll position, and the
 * read from disk they were built on.
 */
export type EditorSnapshot = {
  json: { doc: string };
  scroll: StateEffect<unknown>;
  revision: number;
};

/** Each tab's kept editor state, by `documentKey`. */
export type EditorSnapshots = Map<string, EditorSnapshot>;

type CodeEditorProps = {
  path: string;
  /**
   * The buffer's identity when a path alone is not unique (the same path in
   * another workspace). Defaults to `path`.
   */
  documentKey?: string;
  /**
   * Where each tab's state waits while another tab is shown. The pane owns it,
   * so history survives the editor unmounting behind a loading skeleton.
   */
  snapshots?: EditorSnapshots;
  content: string;
  /**
   * Which read from disk `content` comes from (the tab's `diskRevision`). A new
   * one replaces the buffer with a fresh history even when the text is the
   * same: the file it was typed against is gone. Defaults to 0.
   */
  revision?: number;
  readOnly: boolean;
  revealLine: number | null;
  revealNonce: number;
  /** Changes each time the person opens a file, the one already shown included. */
  openNonce?: number;
  /**
   * Whether the person just opened this file and waits for its editor. Asked
   * once a buffer is on screen, which for a file that loads is a while later.
   */
  takesFocus?: (path: string) => boolean;
  /** The editor's text. Line breaks are always `\n`; the tab restores the file's own. */
  onChange: (content: string) => void;
  onSave: () => void;
  onCursor: (position: CursorPosition) => void;
};

/** Reported texts kept while the tab catches up; it renders each keystroke at once. */
const MAX_PENDING_ECHOES = 16;

// A language package loads once per app session; a tab opened later with the
// same language gets it at once rather than after a flash of plain text.
const loadedLanguages = new Map<string, LanguageSupport>();

function languageDescription(path: string): LanguageDescription | null {
  const name = path.split("/").at(-1) ?? path;
  return LanguageDescription.matchFilename(languages, name);
}

/**
 * Find in this file: Mod-F, F3 or Mod-G for the next match (Shift for the
 * previous), Escape to close. The package's other keys (Mod-D, Mod-Shift-L,
 * Mod-Alt-G) are rein's own shortcuts and stay out.
 */
const findKeymap = searchKeymap.flatMap((binding) => {
  if (binding.key === "Mod-f") {
    // Opening only selects the field's text, which not every webview takes as
    // focusing it; asking again focuses the open panel.
    return [
      { ...binding, run: (view: EditorView) => openSearchPanel(view) && openSearchPanel(view) },
    ];
  }
  return ["F3", "Mod-g", "Escape"].includes(binding.key ?? "") ? [binding] : [];
});

/**
 * Puts another state in the view and keeps the find panel as it was: a tab
 * switch or an agent's edit to the file does not end a search. The focus stays
 * where it is, which opening a panel would otherwise move.
 */
function showState(instance: EditorView, state: EditorState): void {
  const query = searchPanelOpen(instance.state) ? getSearchQuery(instance.state) : null;
  const focused = document.activeElement;
  const field = focused?.closest(".cm-search") ? focused.getAttribute("name") : null;
  instance.setState(state);
  if (!query) return;
  openSearchPanel(instance);
  instance.dispatch({ effects: setSearchQuery.of(query) });
  const target = field ? instance.dom.querySelector(`.cm-search [name="${field}"]`) : focused;
  if (target instanceof HTMLElement && target !== document.activeElement) target.focus();
}

function cursorOf(state: EditorState): CursorPosition {
  const head = state.selection.main.head;
  const line = state.doc.lineAt(head);
  return { line: line.number, column: head - line.from + 1 };
}

/**
 * The CodeMirror 6 surface.
 *
 * One editor view, and one `EditorState` per tab, so each tab has its own undo
 * history. Text that comes from outside the editor (opening a file, a reload
 * after an agent's edit, "take theirs") starts a fresh state and is never an
 * undo step. Undo can only take back what the person typed in that tab: never
 * another file's text, an empty buffer, or text the file no longer holds,
 * which Save would otherwise write over the file with no conflict.
 *
 * The editor holds and reports LF text; the tab maps it back onto the file's
 * own line endings (`lineEndings.ts`). The buffer itself lives in the tab
 * state, not here, which keeps saves optimistic and survives remounts. The
 * language loads lazily from `@codemirror/language-data` on the path's
 * extension, so the initial bundle only carries the editor core.
 */
export function CodeEditor({
  path,
  documentKey,
  snapshots,
  content,
  revision = 0,
  readOnly,
  revealLine,
  revealNonce,
  openNonce = 0,
  takesFocus,
  onChange,
  onSave,
  onCursor,
}: CodeEditorProps) {
  const host = useRef<HTMLDivElement | null>(null);
  const view = useRef<EditorView | null>(null);
  const language = useRef(new Compartment());
  const readOnlyCompartment = useRef(new Compartment());
  // The editor's accessible name follows the active language; the compartment
  // swaps it without rebuilding the editor.
  const { t } = useTranslation("ide");
  const label = t("editor");
  const labelCompartment = useRef(new Compartment());
  const labelRef = useRef(label);
  const phrases = useMemo(
    () => ({
      Find: t("find.find"),
      Replace: t("find.replace"),
      next: t("find.next"),
      previous: t("find.previous"),
      all: t("find.all"),
      "match case": t("search.matchCase"),
      regexp: t("search.regex"),
      "by word": t("find.wholeWord"),
      replace: t("find.replace"),
      "replace all": t("find.replaceAll"),
      close: t("find.close"),
      "current match": t("find.current"),
      "on line": t("find.onLine"),
      "replaced match on line $": t("find.replacedOne"),
      "replaced $ matches": t("find.replacedAll"),
    }),
    [t],
  );
  const phrasesCompartment = useRef(new Compartment());
  const phrasesRef = useRef(phrases);
  const callbacks = useRef({ onChange, onSave, onCursor, takesFocus });
  callbacks.current = { onChange, onSave, onCursor, takesFocus };
  const contentRef = useRef(content);
  contentRef.current = content;
  const revisionRef = useRef(revision);
  revisionRef.current = revision;
  const readOnlyRef = useRef(readOnly);
  readOnlyRef.current = readOnly;
  const pathRef = useRef(path);
  pathRef.current = path;
  const key = documentKey ?? path;
  const keyRef = useRef(key);
  keyRef.current = key;
  const ownSnapshots = useRef<EditorSnapshots>(new Map());
  const snapshotsRef = useRef(snapshots ?? ownSnapshots.current);
  snapshotsRef.current = snapshots ?? ownSnapshots.current;
  /**
   * The buffer on screen, the read from disk it is built on, and the texts the
   * editor reported for it that the tab has not yet rendered back. A `content`
   * among them is the editor's own echo, perhaps a keystroke behind, and never
   * a reload; a new revision clears them.
   */
  const shown = useRef<{ key: string; revision: number; reported: string[] } | null>(null);

  const extensions = useCallback((): Extension[] => {
    const description = languageDescription(pathRef.current);
    const support = description ? loadedLanguages.get(description.name) : undefined;
    return [
      lineNumbers(),
      highlightActiveLineGutter(),
      highlightSpecialChars(),
      history(),
      drawSelection(),
      dropCursor(),
      indentOnInput(),
      bracketMatching(),
      highlightActiveLine(),
      reinEditorTheme,
      reinHighlighting,
      EditorView.lineWrapping,
      language.current.of(support ?? []),
      readOnlyCompartment.current.of(EditorState.readOnly.of(readOnlyRef.current)),
      Prec.highest(
        keymap.of([
          {
            key: "Mod-s",
            preventDefault: true,
            run: () => {
              callbacks.current.onSave();
              return true;
            },
          },
        ]),
      ),
      search({ top: true }),
      highlightSelectionMatches(),
      phrasesCompartment.current.of(EditorState.phrases.of(phrasesRef.current)),
      keymap.of([...findKeymap, ...defaultKeymap, ...historyKeymap, indentWithTab]),
      EditorView.updateListener.of((update) => {
        if (update.docChanged) {
          const text = update.state.doc.toString();
          const reported = shown.current?.reported;
          if (reported) {
            reported.push(text);
            if (reported.length > MAX_PENDING_ECHOES) reported.shift();
          }
          callbacks.current.onChange(text);
        }
        if (update.selectionSet || update.docChanged) {
          callbacks.current.onCursor(cursorOf(update.state));
        }
      }),
      labelCompartment.current.of(
        EditorView.contentAttributes.of({ "aria-label": labelRef.current }),
      ),
      EditorView.contentAttributes.of({
        "aria-multiline": "true",
        spellcheck: "false",
        autocapitalize: "off",
      }),
    ];
  }, []);

  /**
   * The state to show for a buffer holding `doc` from read `diskRevision`: the
   * tab's kept state when it was built on that same read and still holds
   * exactly that text, else a fresh one with nothing to undo.
   */
  const stateFor = useCallback(
    (
      documentId: string,
      doc: string,
      diskRevision: number,
    ): { state: EditorState; scroll: StateEffect<unknown> | null } => {
      const snapshot = snapshotsRef.current.get(documentId);
      snapshotsRef.current.delete(documentId);
      if (snapshot && snapshot.revision === diskRevision && snapshot.json.doc === doc) {
        try {
          const state = EditorState.fromJSON(
            snapshot.json,
            { extensions: extensions() },
            { history: historyField },
          );
          return { state, scroll: snapshot.scroll };
        } catch {
          // A snapshot that no longer parses only costs its history.
        }
      }
      return { state: EditorState.create({ doc, extensions: extensions() }), scroll: null };
    },
    [extensions],
  );

  /** Keeps the shown tab's state for when it comes back. */
  const keep = useCallback((instance: EditorView) => {
    const current = shown.current;
    if (!current) return;
    snapshotsRef.current.set(current.key, {
      json: instance.state.toJSON({ history: historyField }),
      scroll: instance.scrollSnapshot(),
      revision: current.revision,
    });
  }, []);

  /** Applies the path's language once its package loads, if the tab is still shown. */
  const applyLanguage = useCallback((instance: EditorView, forKey: string, forPath: string) => {
    const description = languageDescription(forPath);
    if (!description) return;
    if (loadedLanguages.has(description.name)) return;
    description.load().then(
      (support) => {
        loadedLanguages.set(description.name, support);
        if (view.current !== instance || shown.current?.key !== forKey) return;
        instance.dispatch({ effects: language.current.reconfigure(support) });
      },
      () => {
        // A missing language package is not an editor failure: plain text works.
      },
    );
  }, []);

  useEffect(() => {
    const parent = host.current;
    if (!parent) return;
    const doc = normalizeLineEndings(contentRef.current);
    const { state, scroll } = stateFor(keyRef.current, doc, revisionRef.current);
    const instance = new EditorView({ state, parent });
    view.current = instance;
    shown.current = { key: keyRef.current, revision: revisionRef.current, reported: [] };
    if (scroll) instance.dispatch({ effects: scroll });
    // The status bar may still show the tab that was open before the skeleton.
    callbacks.current.onCursor(cursorOf(state));
    applyLanguage(instance, keyRef.current, pathRef.current);
    return () => {
      keep(instance);
      instance.destroy();
      view.current = null;
      shown.current = null;
    };
  }, [stateFor, keep, applyLanguage]);

  // Swap the buffer when the active tab changes: keep the old tab's state and
  // show the new tab's own.
  useEffect(() => {
    const instance = view.current;
    if (!instance || shown.current?.key === key) return;
    keep(instance);
    const doc = normalizeLineEndings(contentRef.current);
    const { state, scroll } = stateFor(key, doc, revisionRef.current);
    showState(instance, state);
    shown.current = { key, revision: revisionRef.current, reported: [] };
    if (scroll) instance.dispatch({ effects: scroll });
    callbacks.current.onCursor(cursorOf(state));
    applyLanguage(instance, key, pathRef.current);
  }, [key, stateFor, keep, applyLanguage]);

  // New text for the same tab from outside the editor: a reload from disk or
  // "take theirs". It replaces the buffer with a fresh history, so Undo cannot
  // walk back past it, and it is not reported as an edit. A new disk revision
  // always does, even with the same text: the history was typed against an
  // older file, and Undo then Save would write it under the newer file's etag.
  useEffect(() => {
    const instance = view.current;
    const current = shown.current;
    if (!instance || !current) return;
    const doc = normalizeLineEndings(content);
    const reloaded = current.revision !== revision;
    if (!reloaded) {
      const echo = current.reported.lastIndexOf(doc);
      if (echo >= 0) {
        current.reported.splice(0, echo + 1);
        return;
      }
      if (doc === instance.state.doc.toString()) {
        current.reported.length = 0;
        return;
      }
    }
    current.revision = revision;
    const scroll = instance.scrollSnapshot();
    const head = Math.min(instance.state.selection.main.head, doc.length);
    const state = EditorState.create({
      doc,
      selection: EditorSelection.cursor(head),
      extensions: extensions(),
    });
    showState(instance, state);
    current.reported.length = 0;
    instance.dispatch({ effects: scroll });
    callbacks.current.onCursor(cursorOf(state));
  }, [content, revision, extensions]);

  useEffect(() => {
    view.current?.dispatch({
      effects: readOnlyCompartment.current.reconfigure(EditorState.readOnly.of(readOnly)),
    });
  }, [readOnly]);

  useEffect(() => {
    if (labelRef.current === label) return;
    labelRef.current = label;
    view.current?.dispatch({
      effects: labelCompartment.current.reconfigure(
        EditorView.contentAttributes.of({ "aria-label": label }),
      ),
    });
  }, [label]);

  useEffect(() => {
    if (phrasesRef.current === phrases) return;
    phrasesRef.current = phrases;
    view.current?.dispatch({
      effects: phrasesCompartment.current.reconfigure(EditorState.phrases.of(phrases)),
    });
  }, [phrases]);

  useEffect(() => {
    const instance = view.current;
    if (!instance || revealLine === null || revealNonce === 0) return;
    const line = Math.max(1, Math.min(revealLine, instance.state.doc.lines));
    const position = instance.state.doc.line(line).from;
    instance.dispatch({
      selection: { anchor: position },
      effects: EditorView.scrollIntoView(position, { y: "center" }),
    });
  }, [revealLine, revealNonce]);

  // The one place that takes the focus. A line revealed late, after the person
  // moved on, only scrolls.
  // biome-ignore lint/correctness/useExhaustiveDependencies: another buffer or another opening is the trigger.
  useEffect(() => {
    if (callbacks.current.takesFocus?.(pathRef.current)) view.current?.focus();
  }, [key, openNonce]);

  return (
    <div
      ref={host}
      className="h-full min-h-0 overflow-hidden"
      data-ide-editor=""
      data-kept-words=""
    />
  );
}
