// @vitest-environment jsdom
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  reloadThreadSettings,
  setGroupByProject,
  toggleSection,
} from "@/features/threads/settings";
import { resetSettledTail, showMoreSettled } from "@/features/threads/settledTail";
import type { ThreadSummary } from "@/gen";
import { projectKey } from "@/lib/grouping";
import { getState, store } from "@/lib/store/appStore";
import { beginUndoClaim, resetThreadUndo, showUndoNotice } from "@/lib/threadUndo";
import { renderedThreadOrder, runCommand, useKeyboardShortcuts } from "./use-keyboard-shortcuts";

function Shortcuts() {
  useKeyboardShortcuts();
  return <textarea aria-label="composer" />;
}

const modZ = { key: "z", code: "KeyZ", ctrlKey: true };

function settleWithUndo() {
  const undo = vi.fn(async () => true);
  showUndoNotice({ action: "settled", claim: beginUndoClaim("settle", "t1"), undo });
  return undo;
}

afterEach(() => {
  cleanup();
  resetThreadUndo();
});

describe("mod+z after a thread action", () => {
  it("undoes the action from inside a text field right after it", () => {
    const { getByLabelText } = render(<Shortcuts />);
    const undo = settleWithUndo();
    fireEvent.keyDown(getByLabelText("composer"), modZ);
    expect(undo).toHaveBeenCalledTimes(1);
  });

  it("is the field's own undo again after a paste or dictation, which press no key", () => {
    const { getByLabelText } = render(<Shortcuts />);
    const field = getByLabelText("composer");
    const undo = settleWithUndo();
    fireEvent.input(field, { target: { value: "pasted text" } });
    const press = fireEvent.keyDown(field, modZ);
    expect(undo).not.toHaveBeenCalled();
    // Left alone, so the browser undoes the paste.
    expect(press).toBe(true);
  });

  it("is released by a key the field handles itself and stops there", () => {
    const { getByLabelText } = render(<Shortcuts />);
    const field = getByLabelText("composer");
    // The composer handles Enter and stops it reaching window.
    field.addEventListener("keydown", (event) => {
      if (event.key === "Enter") event.stopPropagation();
    });
    const undo = settleWithUndo();
    fireEvent.keyDown(field, { key: "Enter", code: "Enter" });
    fireEvent.keyDown(field, modZ);
    expect(undo).not.toHaveBeenCalled();
  });

  it("swallows a held mod+z's repeats so they cannot reach the field's own undo", () => {
    const { getByLabelText } = render(<Shortcuts />);
    const field = getByLabelText("composer");
    const undo = settleWithUndo();
    fireEvent.keyDown(field, modZ);
    expect(undo).toHaveBeenCalledTimes(1);
    expect(fireEvent.keyDown(field, { ...modZ, repeat: true })).toBe(false);
  });
});

function row(id: string, patch: Partial<ThreadSummary>): ThreadSummary {
  return {
    thread_id: id,
    host: "host_a",
    harness: "claude_code",
    title: id,
    workspace_path: "/work/api",
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T10:00:00.000Z",
    agent_state: "idle",
    needs_attention: false,
    unread: false,
    tab: "done",
    section: "active",
    working: false,
    ...patch,
  } as ThreadSummary;
}

describe("mod+b", () => {
  const modB = { key: "b", code: "KeyB", ctrlKey: true };
  const setSidebar = (sidebarOpen: boolean) => {
    const state = getState();
    store.setState({
      ...state,
      ui: { ...state.ui, layout: { ...state.ui.layout, sidebarOpen } },
    });
  };
  afterEach(() => setSidebar(true));

  it("brings a collapsed sidebar back while the composer has focus", () => {
    setSidebar(false);
    const { getByLabelText } = render(<Shortcuts />);
    fireEvent.keyDown(getByLabelText("composer"), modB);
    expect(getState().ui.layout.sidebarOpen).toBe(true);
    fireEvent.keyDown(getByLabelText("composer"), modB);
    expect(getState().ui.layout.sidebarOpen).toBe(false);
  });

  it("leaves a key the terminal already handled alone", () => {
    setSidebar(false);
    const { getByLabelText } = render(<Shortcuts />);
    const field = getByLabelText("composer");
    // xterm sends Ctrl+B to the shell and cancels the event.
    field.addEventListener("keydown", (event) => event.preventDefault());
    fireEvent.keyDown(field, modB);
    expect(getState().ui.layout.sidebarOpen).toBe(false);
  });
});

describe("New thread shortcut", () => {
  afterEach(() => {
    const state = getState();
    store.setState({ ...state, ui: { ...state.ui, newThreadChooserOpen: false } });
    delete (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  });

  const press = (target: Element, key: string) =>
    fireEvent.keyDown(target, { key, code: `Key${key}`, ctrlKey: true, shiftKey: true });

  it("is mod+shift+n in the desktop shell, and opens the chooser even from the composer", () => {
    (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {
      invoke: () => Promise.resolve(null),
    };
    const { getByLabelText } = render(<Shortcuts />);
    press(getByLabelText("composer"), "N");
    expect(getState().ui.newThreadChooserOpen).toBe(true);
    expect(getState().ui.newThreadOpen).toBe(false);
  });

  it("is mod+shift+o in a browser tab, which keeps mod+shift+n for a private window", () => {
    const { getByLabelText } = render(<Shortcuts />);
    press(getByLabelText("composer"), "N");
    expect(getState().ui.newThreadChooserOpen).toBe(false);
    press(getByLabelText("composer"), "O");
    expect(getState().ui.newThreadChooserOpen).toBe(true);
  });
});

describe("palette toggle", () => {
  const before = getState();
  afterEach(() => store.setState(before));

  it("keeps the start screen's draft open under the palette", () => {
    store.setState({
      ...before,
      ui: { ...before.ui, route: { kind: "inbox" }, newThreadOpen: true, paletteOpen: false },
    });
    runCommand("palette.toggle");
    expect(getState().ui.paletteOpen).toBe(true);
    expect(getState().ui.newThreadOpen).toBe(true);
  });

  it("closes a draft opened over a thread", () => {
    store.setState({
      ...before,
      ui: {
        ...before.ui,
        route: { kind: "thread", threadId: "t1" },
        newThreadOpen: true,
        paletteOpen: false,
      },
    });
    runCommand("palette.toggle");
    expect(getState().ui.paletteOpen).toBe(true);
    expect(getState().ui.newThreadOpen).toBe(false);
  });
});

describe("Next and Previous thread", () => {
  const settled = Array.from({ length: 12 }, (_, index) =>
    row(`s${String(index).padStart(2, "0")}`, {
      section: "settled",
      tab: "settled",
      settled_override: "settled",
      // Newest first: s00 is the newest.
      settled_at: new Date(Date.UTC(2026, 0, 1, 10, 59 - index)).toISOString(),
    }),
  );

  beforeEach(() => {
    window.localStorage.clear();
    reloadThreadSettings();
    resetSettledTail();
    const threads = [row("a1", {}), ...settled];
    store.setState({
      ...getState(),
      threads: Object.fromEntries(threads.map((item) => [item.thread_id, item])),
      ui: { ...getState().ui, route: { kind: "inbox" }, selectedThreadId: null, query: "" },
    });
  });

  afterEach(() => {
    window.localStorage.clear();
    reloadThreadSettings();
    resetSettledTail();
  });

  it("skip a closed Settled shelf", () => {
    expect(renderedThreadOrder(getState()).map((item) => item.thread_id)).toEqual(["a1"]);
  });

  it("keep their place on the open thread inside a closed project folder", () => {
    setGroupByProject(true);
    const a2 = row("a2", { last_activity: "2026-01-01T09:00:00.000Z" });
    const state = getState();
    store.setState({
      ...state,
      threads: { ...state.threads, a2 },
      ui: {
        ...state.ui,
        route: { kind: "thread", threadId: "a2" },
        selectedThreadId: "a2",
        layout: {
          ...state.ui.layout,
          closedProjects: { ...state.ui.layout.closedProjects, [projectKey(a2)]: true },
        },
      },
    });
    // The closed folder hides a1 but still shows the open thread, as T3 does.
    expect(renderedThreadOrder(getState()).map((item) => item.thread_id)).toEqual(["a2"]);
  });

  it("walk only the rows the list shows once Back leaves a thread in a closed shelf", () => {
    const pinned = row("p1", { pinned: true, section: "pinned" });
    const state = getState();
    store.setState({
      ...state,
      threads: { ...state.threads, p1: pinned },
      // Back on the Inbox: the selection remembers s05, but nothing is open.
      ui: { ...state.ui, route: { kind: "inbox" }, selectedThreadId: "s05" },
    });
    const order = () => renderedThreadOrder(getState()).map((item) => item.thread_id);
    expect(order()).toEqual(["p1", "a1"]);
    // Next starts from the top rather than from the hidden settled row.
    runCommand("thread.next");
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "p1" });
  });

  it("stop at the Settled rows Show more has revealed", () => {
    act(() => toggleSection("settled"));
    const order = () => renderedThreadOrder(getState()).map((item) => item.thread_id);
    expect(order()).toHaveLength(11);
    expect(order().at(-1)).toBe("s09");

    // From the last rendered row, Next stays put rather than opening a hidden one.
    store.setState({ ...getState(), ui: { ...getState().ui, selectedThreadId: "s09" } });
    runCommand("thread.next");
    expect(getState().ui.route).toEqual({ kind: "inbox" });

    act(() => showMoreSettled());
    expect(order()).toHaveLength(13);
  });
});
