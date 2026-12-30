// @vitest-environment jsdom
import { act, cleanup, createEvent, fireEvent, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { closeThreadFind, getThreadFind } from "@/features/threadFind/store";
import {
  reloadThreadSettings,
  setGroupByProject,
  toggleSection,
} from "@/features/threads/settings";
import { resetSettledTail, showMoreSettled } from "@/features/threads/settledTail";
import type { ThreadSummary } from "@/gen";
import { projectKey } from "@/lib/grouping";
import { getState, navigate, openNewThread, store } from "@/lib/store/appStore";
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

  it("leaves an IME's key alone, even one Safari reports only by keyCode 229", () => {
    setSidebar(false);
    const { getByLabelText } = render(<Shortcuts />);
    const field = getByLabelText("composer");
    // Checked after each, so two toggles cannot cancel out.
    fireEvent.keyDown(field, { ...modB, isComposing: true });
    expect(getState().ui.layout.sidebarOpen).toBe(false);
    fireEvent.keyDown(field, { ...modB, keyCode: 229 });
    expect(getState().ui.layout.sidebarOpen).toBe(false);
  });

  it("leaves what AltGr types alone, which Windows reports with Ctrl", () => {
    setSidebar(false);
    const { getByLabelText } = render(<Shortcuts />);
    const press = createEvent.keyDown(getByLabelText("composer"), modB);
    Object.defineProperty(press, "getModifierState", {
      value: (key: string) => key === "AltGraph",
    });
    fireEvent(getByLabelText("composer"), press);
    expect(getState().ui.layout.sidebarOpen).toBe(false);
    expect(press.defaultPrevented).toBe(false);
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
    vi.unstubAllEnvs();
  });

  const press = (target: Element, key: string, alt = false) =>
    fireEvent.keyDown(target, {
      key,
      code: `Key${key}`,
      ctrlKey: true,
      shiftKey: true,
      altKey: alt,
    });

  it("is mod+shift+n in the desktop shell, and opens the chooser even from the composer", () => {
    (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {
      invoke: () => Promise.resolve(null),
    };
    const { getByLabelText } = render(<Shortcuts />);
    press(getByLabelText("composer"), "N");
    expect(getState().ui.newThreadChooserOpen).toBe(true);
    expect(getState().ui.newThreadOpen).toBe(false);
  });

  it("is mod+shift+n in a build served at the root, which stands in for the desktop", () => {
    const { getByLabelText } = render(<Shortcuts />);
    press(getByLabelText("composer"), "N");
    expect(getState().ui.newThreadChooserOpen).toBe(true);
  });

  it("is mod+shift+alt+n in the hosted app, which leaves mod+shift+n to the browser", () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    const { getByLabelText } = render(<Shortcuts />);
    press(getByLabelText("composer"), "N");
    expect(getState().ui.newThreadChooserOpen).toBe(false);
    press(getByLabelText("composer"), "N", true);
    expect(getState().ui.newThreadChooserOpen).toBe(true);
  });
});

describe("in a window for one conversation", () => {
  const before = getState();
  const conversation = { kind: "thread", threadId: "a1" } as const;

  beforeEach(() => {
    (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {
      metadata: { currentWebview: { label: "conversation-0011223344556677" } },
    };
    store.setState({
      ...before,
      threads: { a1: row("a1", {}), a2: row("a2", {}) },
      ui: {
        ...before.ui,
        route: conversation,
        selectedThreadId: "a1",
        newThreadOpen: false,
        newThreadChooserOpen: false,
        layout: { ...before.ui.layout, view: "thread" },
      },
    });
  });
  afterEach(() => {
    delete (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
    store.setState(before);
  });

  it("New thread opens neither the chooser nor a draft", () => {
    runCommand("thread.new");
    expect(openNewThread({ host: "h", chat: true })).toBe(false);
    expect(getState().ui.newThreadChooserOpen).toBe(false);
    expect(getState().ui.newThreadOpen).toBe(false);
    expect(getState().ui.route).toEqual(conversation);
  });

  it("Next and Previous thread stay on the conversation", () => {
    expect(runCommand("thread.next")).toBe(false);
    expect(runCommand("thread.previous")).toBe(false);
    expect(runCommand("thread.recent")).toBe(false);
    expect(getState().ui.route).toEqual(conversation);
  });

  it("the IDE is the conversation's own view, never a page without it", () => {
    navigate({ kind: "ide" });
    expect(getState().ui.route).toEqual(conversation);
    expect(getState().ui.layout.view).toBe("ide");
    runCommand("view.toggle");
    expect(getState().ui.route).toEqual(conversation);
    expect(getState().ui.layout.view).toBe("thread");
  });
});

describe("browser actions on the app's chords", () => {
  afterEach(() => vi.unstubAllEnvs());
  const modP = { key: "p", code: "KeyP", ctrlKey: true };

  it("cancels print in the hosted app even when Files has nothing to open", () => {
    vi.stubEnv("VITE_REIN_WEB_HOSTED", "1");
    const { getByLabelText } = render(<Shortcuts />);
    expect(fireEvent.keyDown(getByLabelText("composer"), modP)).toBe(false);
    expect(fireEvent.keyDown(document.body, modP)).toBe(false);
  });

  it("leaves it alone elsewhere when the command does nothing", () => {
    render(<Shortcuts />);
    expect(fireEvent.keyDown(document.body, modP)).toBe(true);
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

  it("switches back and forth by visit even when the sidebar order differs", () => {
    navigate({ kind: "thread", threadId: "s05" });
    navigate({ kind: "thread", threadId: "a1" });
    expect(runCommand("thread.recent")).toBe(true);
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "s05" });
    expect(runCommand("thread.recent")).toBe(true);
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "a1" });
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

describe("flow commands (ADR-110)", () => {
  let saved: ReturnType<typeof getState>;
  const inThread = (patch: { view?: "thread" | "ide"; panelOpen?: boolean } = {}) => {
    const state = getState();
    store.setState({
      ...state,
      threads: { ...state.threads, t1: row("t1", {}) },
      ui: {
        ...state.ui,
        route: { kind: "thread", threadId: "t1" },
        paletteOpen: false,
        shortcutsOpen: false,
        panelMaximized: false,
        layout: {
          ...state.ui.layout,
          view: patch.view ?? "thread",
          panelOpen: patch.panelOpen ?? false,
        },
      },
    });
  };

  beforeEach(() => {
    saved = getState();
    closeThreadFind();
  });

  afterEach(() => {
    store.setState(saved);
    closeThreadFind();
    vi.restoreAllMocks();
    document.body.innerHTML = "";
  });

  it("opens find on the open thread", () => {
    inThread();
    expect(runCommand("thread.find")).toBe(true);
    expect(getThreadFind()).toMatchObject({ open: true, threadId: "t1" });
  });

  it("leaves Cmd+F to the IDE's editor, and to the palette and shortcuts list", () => {
    inThread({ view: "ide" });
    expect(runCommand("thread.find")).toBe(false);
    inThread();
    store.setState({ ...getState(), ui: { ...getState().ui, paletteOpen: true } });
    expect(runCommand("thread.find")).toBe(false);
    store.setState({
      ...getState(),
      ui: { ...getState().ui, paletteOpen: false, shortcutsOpen: true },
    });
    expect(runCommand("thread.find")).toBe(false);
    expect(getThreadFind().open).toBe(false);
  });

  it("has no find without an open thread", () => {
    store.setState({ ...getState(), ui: { ...getState().ui, route: { kind: "inbox" } } });
    expect(runCommand("thread.find")).toBe(false);
  });

  it("goes back and forward through visited pages", () => {
    const back = vi.spyOn(window.history, "back").mockImplementation(() => undefined);
    const forward = vi.spyOn(window.history, "forward").mockImplementation(() => undefined);
    expect(runCommand("nav.back")).toBe(true);
    expect(runCommand("nav.forward")).toBe(true);
    expect(back).toHaveBeenCalledTimes(1);
    expect(forward).toHaveBeenCalledTimes(1);
  });

  it("is Cmd/Ctrl+Alt+Left and Right from the keyboard", () => {
    const back = vi.spyOn(window.history, "back").mockImplementation(() => undefined);
    const { getByLabelText } = render(<Shortcuts />);
    fireEvent.keyDown(getByLabelText("composer").ownerDocument.body, {
      key: "ArrowLeft",
      code: "ArrowLeft",
      ctrlKey: true,
      altKey: true,
    });
    expect(back).toHaveBeenCalledTimes(1);
  });

  it("maximizes the right panel even when it is closed, and restores it", () => {
    inThread({ panelOpen: false });
    expect(runCommand("panel.maximize")).toBe(true);
    expect(getState().ui.panelMaximized).toBe(true);
    expect(getState().ui.layout.panelOpen).toBe(true);
    expect(runCommand("panel.maximize")).toBe(true);
    expect(getState().ui.panelMaximized).toBe(false);
  });

  it("has no panel to maximize outside a thread", () => {
    store.setState({ ...getState(), ui: { ...getState().ui, route: { kind: "inbox" } } });
    expect(runCommand("panel.maximize")).toBe(false);
    expect(getState().ui.panelMaximized).toBe(false);
  });

  it("moves focus between areas with Cmd/Ctrl+F6 and F7", () => {
    render(<Shortcuts />);
    const side = document.createElement("nav");
    side.className = "q-side";
    side.innerHTML = '<div role="option" tabindex="0" data-thread-id="t1">One</div>';
    const dock = document.createElement("div");
    dock.className = "q-dock";
    dock.innerHTML = '<textarea aria-label="dock"></textarea>';
    document.body.append(side, dock);
    const rowEl = side.querySelector<HTMLElement>('[role="option"]') as HTMLElement;
    rowEl.focus();
    fireEvent.keyDown(rowEl, { key: "F6", code: "F6", ctrlKey: true });
    expect(document.activeElement?.getAttribute("aria-label")).toBe("dock");
    fireEvent.keyDown(document.activeElement as HTMLElement, {
      key: "F7",
      code: "F7",
      ctrlKey: true,
    });
    expect(document.activeElement).toBe(rowEl);
  });
});

describe("a held shortcut", () => {
  const press = (init: KeyboardEventInit) => fireEvent.keyDown(window, init);
  const layoutNow = () => getState().ui.layout;

  beforeEach(() => {
    const threads = ["a1", "a2", "a3", "a4"].map((id, index) =>
      row(id, { created_at: new Date(Date.UTC(2026, 0, 1, 10, 10 - index)).toISOString() }),
    );
    store.setState({
      ...getState(),
      threads: Object.fromEntries(threads.map((item) => [item.thread_id, item])),
      ui: {
        ...getState().ui,
        route: { kind: "thread", threadId: "a1" },
        selectedThreadId: "a1",
        query: "",
        paletteOpen: false,
      },
    });
    render(<Shortcuts />);
  });

  it.each([
    [
      "the palette",
      { key: "k", code: "KeyK", ctrlKey: true },
      () => getState().ui.paletteOpen as unknown,
    ],
    ["the sidebar", { key: "b", code: "KeyB", ctrlKey: true }, () => layoutNow().sidebarOpen],
    [
      "a settle",
      { key: "S", code: "KeyS", ctrlKey: true, shiftKey: true },
      () => getState().pendingActions,
    ],
  ])("runs %s once and keeps its repeats from the page", (_label, chord, read) => {
    press(chord);
    const after = read();
    // Consumed, so the browser does nothing with them either.
    expect(press({ ...chord, repeat: true })).toBe(false);
    expect(press({ ...chord, repeat: true })).toBe(false);
    expect(read()).toBe(after);
  });

  it("still steps through the threads", () => {
    const next = { key: "ArrowDown", code: "ArrowDown", ctrlKey: true, altKey: true };
    press(next);
    press({ ...next, repeat: true });
    expect(getState().ui.route).toEqual({ kind: "thread", threadId: "a3" });
  });
});

describe("shortcuts and what lies over the thread", () => {
  const before = getState();
  const chord = (key: string, code: string, more: KeyboardEventInit = {}) => ({
    key,
    code,
    ctrlKey: true,
    ...more,
  });
  const settle = chord("S", "KeyS", { shiftKey: true });
  const BEHIND: [string, KeyboardEventInit][] = [
    ["settle", settle],
    ["next thread", chord("ArrowDown", "ArrowDown", { altKey: true })],
    ["the inbox", chord("H", "KeyH", { shiftKey: true })],
    ["the sidebar", chord("b", "KeyB")],
    ["the panel", chord("b", "KeyB", { altKey: true })],
    ["the terminal", chord("`", "Backquote")],
    ["find", chord("f", "KeyF")],
  ];
  /** What any of them would have changed. */
  const page = () => {
    const { route, layout, newThreadOpen } = getState().ui;
    return JSON.stringify([
      route,
      layout,
      newThreadOpen,
      getState().pendingActions,
      getThreadFind(),
    ]);
  };

  /** Opens `role` over the page as the app's dialogs and menus are drawn. */
  function openLayer(role: string, attribute: string): HTMLElement {
    const layer = document.createElement("div");
    layer.setAttribute("role", role);
    layer.setAttribute(attribute, "true");
    layer.innerHTML = '<input aria-label="name" />';
    document.body.append(layer);
    const field = layer.querySelector("input") as HTMLInputElement;
    field.focus();
    return field;
  }

  beforeEach(() => {
    store.setState({
      ...before,
      threads: { a1: row("a1", {}), a2: row("a2", {}) },
      ui: {
        ...before.ui,
        route: { kind: "thread", threadId: "a1" },
        selectedThreadId: "a1",
        newThreadOpen: false,
        paletteOpen: false,
        shortcutsOpen: false,
      },
    });
    render(<Shortcuts />);
  });
  afterEach(() => {
    document.body.innerHTML = "";
    closeThreadFind();
    store.setState(before);
  });

  it.each([
    ["a dialog", "dialog", "aria-modal"],
    ["a menu", "menu", "data-open"],
    ["a list", "listbox", "data-open"],
  ])("never act behind %s, and work again once it is closed", (_name, role, attribute) => {
    const field = openLayer(role, attribute);
    const held = page();
    for (const [name, press] of BEHIND) {
      fireEvent.keyDown(field, press);
      expect(page(), name).toBe(held);
      expect(document.activeElement, name).toBe(field);
    }
    field.parentElement?.remove();
    fireEvent.keyDown(document.body, chord("b", "KeyB"));
    expect(page()).not.toBe(held);
  });

  it("still open the palette over a dialog", () => {
    fireEvent.keyDown(openLayer("dialog", "aria-modal"), chord("k", "KeyK"));
    expect(getState().ui.paletteOpen).toBe(true);
  });

  it("go elsewhere from the palette, which acts on nothing behind it", () => {
    store.setState({ ...getState(), ui: { ...getState().ui, paletteOpen: true } });
    const field = openLayer("dialog", "aria-modal");
    const held = page();
    fireEvent.keyDown(field, settle);
    expect(page()).toBe(held);
    fireEvent.keyDown(field, chord("H", "KeyH", { shiftKey: true }));
    expect(getState().ui.route).toEqual({ kind: "inbox" });
    expect(getState().ui.paletteOpen).toBe(false);
  });

  it("do not settle the thread under a draft", () => {
    store.setState({ ...getState(), ui: { ...getState().ui, newThreadOpen: true } });
    const held = page();
    fireEvent.keyDown(document.body, settle);
    expect(page()).toBe(held);
  });

  it("leave the snooze chord to what AltGr types", () => {
    const field = document.querySelector("textarea") as HTMLTextAreaElement;
    const press = createEvent.keyDown(field, {
      key: "ś",
      code: "KeyS",
      ctrlKey: true,
      altKey: true,
    });
    Object.defineProperty(press, "getModifierState", {
      value: (key: string) => key === "AltGraph",
    });
    const held = page();
    fireEvent(field, press);
    expect(page()).toBe(held);
    expect(press.defaultPrevented).toBe(false);
  });
});

describe("the appearance reset chord (ADR-150)", () => {
  it("brings Quiet back and turns custom CSS off from inside a text field", async () => {
    const appearance = await import("@/lib/theme/appearance");
    appearance.setPalette("paper");
    expect(appearance.setCustomCss("* { display: none; }")).toBeNull();
    const { getByLabelText } = render(<Shortcuts />);
    // Ctrl+Alt+Shift+0 (Cmd on a Mac), by the physical key.
    fireEvent.keyDown(getByLabelText("composer"), {
      key: ")",
      code: "Digit0",
      ctrlKey: true,
      altKey: true,
      shiftKey: true,
    });
    expect(appearance.getAppearance()).toMatchObject({ palette: "quiet", customCssOn: false });
    expect(document.getElementById(appearance.CUSTOM_CSS_STYLE_ID)).toBeNull();
  });
});
