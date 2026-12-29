// @vitest-environment jsdom
// The real CodeMirror surface: what Undo can and cannot bring back, and what
// the editor reports to the tab. A wrong answer here is a wrong file on disk.

import { EditorView } from "@codemirror/view";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

import { CodeEditor, type EditorSnapshots } from "./CodeEditor";

await ensureNamespaces(["ide"]);

beforeAll(() => {
  // jsdom has no layout; CodeMirror measures through these.
  const rect = { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0 };
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect }) as DOMRect;
  Element.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

afterEach(() => cleanup());

type Props = {
  path: string;
  content: string;
  documentKey?: string;
  snapshots?: EditorSnapshots;
  revision?: number;
  onChange?: (content: string) => void;
  onCursor?: (position: { line: number; column: number }) => void;
  openNonce?: number;
  reveal?: { line: number; nonce: number };
  takesFocus?: (path: string) => boolean;
};

function editor(props: Props) {
  return (
    <CodeEditor
      path={props.path}
      {...(props.documentKey === undefined ? {} : { documentKey: props.documentKey })}
      {...(props.snapshots === undefined ? {} : { snapshots: props.snapshots })}
      {...(props.revision === undefined ? {} : { revision: props.revision })}
      content={props.content}
      readOnly={false}
      revealLine={props.reveal?.line ?? null}
      revealNonce={props.reveal?.nonce ?? 0}
      {...(props.openNonce === undefined ? {} : { openNonce: props.openNonce })}
      {...(props.takesFocus === undefined ? {} : { takesFocus: props.takesFocus })}
      onChange={props.onChange ?? (() => undefined)}
      onSave={() => undefined}
      onCursor={props.onCursor ?? (() => undefined)}
    />
  );
}

function view(container: HTMLElement): EditorView {
  const element = container.querySelector(".cm-editor");
  const found = element ? EditorView.findFromDOM(element as HTMLElement) : null;
  if (!found) throw new Error("no editor");
  return found;
}

function text(container: HTMLElement): string {
  return view(container).state.doc.toString();
}

/** Ctrl+Z, as the person presses it. */
function undoKey(container: HTMLElement): void {
  act(() => {
    fireEvent.keyDown(view(container).contentDOM, { key: "z", code: "KeyZ", ctrlKey: true });
  });
}

/** Typing at the end of the buffer, recorded in history like a keystroke. */
function type(container: HTMLElement, insert: string): void {
  const instance = view(container);
  act(() => {
    instance.dispatch({
      changes: { from: instance.state.doc.length, insert },
      userEvent: "input.type",
    });
  });
}

describe("Undo never reaches past a load", () => {
  it("keeps a just-opened file as it is", () => {
    const onChange = vi.fn();
    const { container } = render(editor({ path: "a.ts", content: "alpha\n", onChange }));
    expect(text(container)).toBe("alpha\n");
    undoKey(container);
    expect(text(container)).toBe("alpha\n");
    expect(onChange).not.toHaveBeenCalled();
  });

  it("never brings another tab's text into the tab switched to", () => {
    const onChange = vi.fn();
    const { container, rerender } = render(editor({ path: "a.ts", content: "alpha\n", onChange }));
    rerender(editor({ path: "b.ts", content: "beta\n", onChange }));
    expect(text(container)).toBe("beta\n");
    undoKey(container);
    expect(text(container)).toBe("beta\n");
    expect(onChange).not.toHaveBeenCalled();
  });

  it("keeps each tab's own edits undoable after switching away and back", () => {
    const onChange = vi.fn();
    const { container, rerender } = render(editor({ path: "a.ts", content: "alpha\n", onChange }));
    type(container, "A");
    rerender(editor({ path: "a.ts", content: "alpha\nA", onChange }));
    rerender(editor({ path: "b.ts", content: "beta\n", onChange }));
    undoKey(container);
    expect(text(container)).toBe("beta\n");
    rerender(editor({ path: "a.ts", content: "alpha\nA", onChange }));
    undoKey(container);
    expect(text(container)).toBe("alpha\n");
    expect(onChange).toHaveBeenLastCalledWith("alpha\n");
  });

  it("keeps a tab's history over a remount when the pane holds the snapshots", () => {
    const snapshots: EditorSnapshots = new Map();
    const onChange = vi.fn();
    const first = render(editor({ path: "a.ts", content: "alpha\n", snapshots, onChange }));
    type(first.container, "A");
    first.rerender(editor({ path: "a.ts", content: "alpha\nA", snapshots, onChange }));
    // The pane shows a skeleton while another file loads, which unmounts the editor.
    first.unmount();
    const second = render(editor({ path: "a.ts", content: "alpha\nA", snapshots, onChange }));
    undoKey(second.container);
    expect(text(second.container)).toBe("alpha\n");
  });

  it("does not restore one workspace's history into a same-named file in another", () => {
    const snapshots: EditorSnapshots = new Map();
    const onChange = vi.fn();
    const { container, rerender } = render(
      editor({ path: "a.ts", documentKey: "w1\u0000a.ts", content: "same\n", snapshots, onChange }),
    );
    type(container, "X");
    rerender(
      editor({
        path: "a.ts",
        documentKey: "w1\u0000a.ts",
        content: "same\nX",
        snapshots,
        onChange,
      }),
    );
    rerender(
      editor({
        path: "a.ts",
        documentKey: "w2\u0000a.ts",
        content: "same\nX",
        snapshots,
        onChange,
      }),
    );
    onChange.mockClear();
    undoKey(container);
    expect(text(container)).toBe("same\nX");
    expect(onChange).not.toHaveBeenCalled();
  });

  it("starts a new history when the file is reloaded or the person takes theirs", () => {
    const onChange = vi.fn();
    const { container, rerender } = render(editor({ path: "a.ts", content: "mine\n", onChange }));
    type(container, "edit");
    rerender(editor({ path: "a.ts", content: "mine\nedit", onChange }));
    onChange.mockClear();
    // "Take theirs", or a reload after an agent's edit: the text comes from disk.
    rerender(editor({ path: "a.ts", content: "theirs\n", onChange }));
    expect(text(container)).toBe("theirs\n");
    expect(onChange).not.toHaveBeenCalled();
    undoKey(container);
    undoKey(container);
    expect(text(container)).toBe("theirs\n");
    expect(onChange).not.toHaveBeenCalled();
  });

  it("starts a new history when the file is read again with the same text", () => {
    // The agent made the same edit the person did: the text matches, but the
    // file on disk is a newer one, so nothing before the read may come back.
    const onChange = vi.fn();
    const { container, rerender } = render(
      editor({ path: "a.ts", content: "base\n", revision: 1, onChange }),
    );
    type(container, "X");
    rerender(editor({ path: "a.ts", content: "base\nX", revision: 1, onChange }));
    onChange.mockClear();
    rerender(editor({ path: "a.ts", content: "base\nX", revision: 2, onChange }));
    undoKey(container);
    expect(text(container)).toBe("base\nX");
    expect(onChange).not.toHaveBeenCalled();
  });

  it("drops a background tab's history when its file is read again", () => {
    const snapshots: EditorSnapshots = new Map();
    const onChange = vi.fn();
    const { container, rerender } = render(
      editor({ path: "a.ts", content: "base\n", revision: 1, snapshots, onChange }),
    );
    type(container, "X");
    rerender(editor({ path: "a.ts", content: "base\nX", revision: 1, snapshots, onChange }));
    rerender(editor({ path: "b.ts", content: "beta\n", revision: 1, snapshots, onChange }));
    // a.ts is read again while b.ts is shown, and holds the same text.
    rerender(editor({ path: "a.ts", content: "base\nX", revision: 2, snapshots, onChange }));
    onChange.mockClear();
    undoKey(container);
    expect(text(container)).toBe("base\nX");
    expect(onChange).not.toHaveBeenCalled();
  });

  it("shows a reload whose text matches an echo still waiting", () => {
    const onChange = vi.fn();
    const { container, rerender } = render(
      editor({ path: "a.ts", content: "a", revision: 1, onChange }),
    );
    type(container, "b");
    type(container, "c");
    // The file is read again and holds exactly the first keystroke's text.
    rerender(editor({ path: "a.ts", content: "ab", revision: 2, onChange }));
    expect(text(container)).toBe("ab");
  });

  it("does not treat its own late echo as a reload", () => {
    const onChange = vi.fn();
    const { container, rerender } = render(editor({ path: "a.ts", content: "a", onChange }));
    type(container, "b");
    type(container, "c");
    // The tab re-renders with the first keystroke's text after the second landed.
    rerender(editor({ path: "a.ts", content: "ab", onChange }));
    expect(text(container)).toBe("abc");
    rerender(editor({ path: "a.ts", content: "abc", onChange }));
    undoKey(container);
    expect(text(container)).toBe("a");
  });
});

describe("cursor", () => {
  it("reports the cursor of the buffer it mounts with", () => {
    const snapshots: EditorSnapshots = new Map();
    const onCursor = vi.fn();
    const first = render(editor({ path: "a.ts", content: "one\ntwo\n", snapshots, onCursor }));
    expect(onCursor).toHaveBeenLastCalledWith({ line: 1, column: 1 });
    const instance = view(first.container);
    act(() => instance.dispatch({ selection: { anchor: 5 } }));
    expect(onCursor).toHaveBeenLastCalledWith({ line: 2, column: 2 });
    first.unmount();
    // The other tab was at line 2; the editor mounts again for this one.
    onCursor.mockClear();
    const second = render(editor({ path: "b.ts", content: "beta\n", snapshots, onCursor }));
    expect(onCursor).toHaveBeenLastCalledWith({ line: 1, column: 1 });
    second.unmount();
    // Back to a.ts: its kept selection comes back with it.
    render(editor({ path: "a.ts", content: "one\ntwo\n", snapshots, onCursor }));
    expect(onCursor).toHaveBeenLastCalledWith({ line: 2, column: 2 });
  });
});

describe("line endings", () => {
  it("opens a CRLF file without reporting an edit", () => {
    const onChange = vi.fn();
    const { container, rerender } = render(
      editor({ path: "a.bat", content: "a\r\nb\r\n", onChange }),
    );
    rerender(editor({ path: "a.bat", content: "a\r\nb\r\n", onChange }));
    rerender(editor({ path: "b.bat", content: "c\r\n", onChange }));
    rerender(editor({ path: "b.bat", content: "d\r\n", onChange }));
    expect(text(container)).toBe("d\n");
    expect(onChange).not.toHaveBeenCalled();
  });

  it("does not reload a CRLF tab whose text the tab already holds", () => {
    const onChange = vi.fn();
    const { container, rerender } = render(editor({ path: "a.bat", content: "a\r\n", onChange }));
    type(container, "b");
    // The tab maps the edit back onto CRLF before it renders again.
    rerender(editor({ path: "a.bat", content: "a\r\nb", onChange }));
    undoKey(container);
    expect(text(container)).toBe("a\n");
  });
});

describe("find in the file", () => {
  const press = (target: Element, key: string, init: object = {}) =>
    act(() => {
      fireEvent.keyDown(target, { key, ...init });
    });
  const field = (container: HTMLElement) =>
    container.querySelector<HTMLInputElement>(".cm-search [name=search]");

  function find(container: HTMLElement, query: string): HTMLInputElement {
    press(view(container).contentDOM, "f", { code: "KeyF", ctrlKey: true });
    const input = field(container);
    if (!input) throw new Error("no find panel");
    act(() => {
      fireEvent.change(input, { target: { value: query } });
    });
    return input;
  }

  it("selects a match far below what is drawn, and Escape closes only the panel", () => {
    const lines = Array.from({ length: 5_000 }, (_, index) => `line ${index}`);
    lines[4_321] = "the needle";
    const { container } = render(editor({ path: "a.ts", content: lines.join("\n") }));
    const input = find(container, "needle");
    expect(document.activeElement).toBe(input);
    expect(input.getAttribute("aria-label")).toBe("Find");
    press(input, "Enter", { keyCode: 13 });
    const { state } = view(container);
    expect(state.sliceDoc(state.selection.main.from, state.selection.main.to)).toBe("needle");
    expect(state.doc.lineAt(state.selection.main.from).number).toBe(4_322);

    const seen = vi.fn();
    const onKey = (event: KeyboardEvent) => seen(event.key, event.defaultPrevented);
    window.addEventListener("keydown", onKey);
    press(input, "Escape", { keyCode: 27 });
    window.removeEventListener("keydown", onKey);
    // Prevented, so the pane's own Escape leaves its panel open.
    expect(seen).toHaveBeenCalledWith("Escape", true);
    expect(field(container)).toBeNull();
    expect(document.activeElement).toBe(view(container).contentDOM);
  });

  it("stays open with its query over a tab switch and an agent's edit", () => {
    const { container, rerender } = render(editor({ path: "a.ts", content: "one\n" }));
    const input = find(container, "two");
    expect(document.activeElement).toBe(input);
    rerender(editor({ path: "b.ts", content: "two\n" }));
    expect(field(container)?.value).toBe("two");
    expect(document.activeElement).toBe(field(container));
    act(() => view(container).focus());
    rerender(editor({ path: "b.ts", content: "two, too\n", revision: 1 }));
    expect(field(container)?.value).toBe("two");
    expect(document.activeElement).toBe(view(container).contentDOM);
  });

  it("leaves rein's own chords alone", () => {
    const { container } = render(editor({ path: "a.ts", content: "one one\n" }));
    for (const init of [
      { key: "d", code: "KeyD", ctrlKey: true },
      { key: "l", code: "KeyL", ctrlKey: true, shiftKey: true },
      { key: "g", code: "KeyG", ctrlKey: true, altKey: true },
    ]) {
      const event = new KeyboardEvent("keydown", { ...init, bubbles: true, cancelable: true });
      act(() => {
        view(container).contentDOM.dispatchEvent(event);
      });
      expect(event.defaultPrevented).toBe(false);
    }
  });
});

describe("the focus after a file is opened", () => {
  it("goes to the editor for the file that was asked for, and not for another", () => {
    const wanted = { path: null as string | null };
    const takesFocus = (path: string) => path === wanted.path;
    const { container, rerender } = render(editor({ path: "a.ts", content: "a", takesFocus }));
    expect(document.activeElement).toBe(document.body);
    wanted.path = "b.ts";
    rerender(editor({ path: "b.ts", content: "b", takesFocus }));
    expect(document.activeElement).toBe(view(container).contentDOM);

    // A line revealed later shows itself and leaves the focus where it is.
    act(() => (document.activeElement as HTMLElement).blur());
    const late = { path: "b.ts", content: "b\nc", revision: 1, reveal: { line: 2, nonce: 1 } };
    wanted.path = null;
    rerender(editor({ ...late, takesFocus }));
    expect(view(container).state.selection.main.head).toBe(2);
    expect(document.activeElement).toBe(document.body);
    wanted.path = "b.ts";

    // Opening the file that is already shown asks again.
    rerender(editor({ ...late, takesFocus, openNonce: 1 }));
    expect(document.activeElement).toBe(view(container).contentDOM);
  });
});
