// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useRef, useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useComposerBox, useComposerEditor } from "@/components/thread/useComposerEditor";
import type { ThreadSummary } from "@/gen";
import type { ComposerReference } from "@/lib/composerReferences";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { scopedThreadId } from "@/lib/store/machines";

const actions = vi.hoisted(() => ({
  dropThread: vi.fn(async () => true),
  settleThreads: vi.fn(async () => undefined),
  unsettleThread: vi.fn(async () => true),
  wakeThread: vi.fn(async () => true),
  moveThread: vi.fn(async () => true),
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  ...actions,
}));

import { setWorkingSection } from "@/features/threads/settings";
import { partitionThreads } from "@/lib/inbox";
import { ThreadSections } from "./ThreadSections";

await ensureNamespaces(["composer"]);

const ROW = 30;

function thread(id: string, patch: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: id,
    parent_thread_id: null,
    host: "host_a",
    harness: "claude_code",
    title: `Thread ${id}`,
    workspace_path: "/code/app",
    model: "m",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "done",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T00:00:00.000Z",
    agent_state: "done",
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
      generation_ms: 0,
      tps: 0,
    },
    ttft_ms: null,
    context_window: null,
    context_fill_percent: null,
    needs_attention: false,
    pending_guest_requests: 0,
    unread: false,
    resume_at: null,
    rewind: "handoff",
    file_rewind: false,
    limit: null,
    queued_count: 0,
    queue_revision: 0,
    steer: false,
    section: "active",
    created_at: "2026-01-01T00:00:00.000Z",
    working: false,
    ...patch,
  } as ThreadSummary;
}

const threads = [
  thread("p1", { pinned: true, pinned_at: "2026-01-01T00:00:00Z", pin_order_key: "m" }),
  thread("a1", { active_order_key: "f" }),
  thread("a2", { active_order_key: "m" }),
  thread("a3", { active_order_key: "t" }),
  thread("s1", { settled_override: "settled", settled_at: "2026-01-01T00:00:00Z" }),
];

/** Lays the measured elements out top to bottom, `ROW` pixels each, in document order. */
function stubLayout() {
  const measured = () => [
    ...document.querySelectorAll<HTMLElement>("[data-drag-item], [data-drag-marker]"),
  ];
  const topOf = (element: Element) => {
    const index = measured().indexOf(element as HTMLElement);
    return index === -1 ? 0 : index * ROW;
  };
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
    this: HTMLElement,
  ) {
    // The sidebar's scroll area: 200 wide, 600 tall, at the origin.
    if (this.classList.contains("q-scroll")) {
      return {
        top: 0,
        bottom: 600,
        left: 0,
        right: 200,
        width: 200,
        height: 600,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      };
    }
    const top = topOf(this);
    const height = measured().includes(this) ? ROW : 0;
    return {
      top,
      bottom: top + height,
      left: 0,
      right: 200,
      width: 200,
      height,
      x: 0,
      y: top,
      toJSON: () => ({}),
    };
  });
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (
    this: HTMLElement,
  ) {
    return measured().includes(this) ? ROW : 0;
  });
}

function renderList(options: { lifecycle?: number; query?: string; grouped?: boolean } = {}) {
  const state = getState();
  store.setState({
    ...state,
    threadLifecycle: options.lifecycle ?? 3,
    pendingPatches: {},
    threads: Object.fromEntries(threads.map((row) => [row.thread_id, row])),
    ui: { ...state.ui, query: options.query ?? "" },
  });
  const parts = partitionThreads(threads, { now: Date.now(), workingSection: false });
  return render(
    <div className="q-scroll">
      <ThreadSections
        variant="side"
        parts={parts}
        hosts={{}}
        selectedId={null}
        revealId={null}
        now={Date.now()}
        showHost={false}
        {...(options.grouped ? { folders: <div /> } : {})}
      />
    </div>,
  );
}

const row = (id: string) => document.querySelector<HTMLElement>(`[data-drag-item="${id}"]`);

function press(element: Element, clientY: number) {
  fireEvent.pointerDown(element, {
    button: 0,
    pointerId: 1,
    pointerType: "mouse",
    clientX: 10,
    clientY,
  });
}

function moveTo(clientY: number, clientX = 10) {
  act(() => {
    window.dispatchEvent(
      new PointerEvent("pointermove", { pointerId: 1, clientX, clientY, cancelable: true }),
    );
  });
}

function release(clientY: number, clientX = 10) {
  act(() => {
    window.dispatchEvent(new PointerEvent("pointerup", { pointerId: 1, clientX, clientY }));
  });
}

beforeEach(() => {
  setWorkingSection(false);
  for (const action of Object.values(actions)) action.mockClear();
  vi.stubGlobal("requestAnimationFrame", () => 1);
  vi.stubGlobal("cancelAnimationFrame", () => undefined);
  stubLayout();
});

afterEach(() => {
  cleanup();
  setWorkingSection(true);
  store.setState({ ...getState(), threadLifecycle: 1, ui: { ...getState().ui, query: "" } });
  vi.unstubAllGlobals();
});

// Layout: p1 0–30, a1 30–60, a2 60–90, a3 90–120, Settled header 120–150.

describe("dragging a thread in the sidebar", () => {
  it("pins at the drop position and shows Pin on the dragged row", () => {
    renderList();
    press(row("a3") as HTMLElement, 105);
    moveTo(5);
    expect(row("a3")?.classList.contains("lifted")).toBe(true);
    expect(row("a3")?.textContent).toContain("Pin");
    // The boundary labels show only while dragging; Pinned takes the accent.
    expect(document.querySelector(".q-drag-label[data-target]")?.textContent).toBe("Pinned");
    // The rows from the drop point down to the dragged row's old place slide down.
    expect(row("p1")?.style.transform).toBe(`translateY(${ROW}px)`);
    expect(row("a1")?.style.transform).toBe(`translateY(${ROW}px)`);
    release(5);
    expect(actions.dropThread).toHaveBeenCalledTimes(1);
    const [id, plan, section] = actions.dropThread.mock.calls[0] as unknown as [
      string,
      { kind: string; orderKey?: string },
      string,
    ];
    expect([id, plan.kind, section]).toEqual(["a3", "pin", "pinned"]);
    expect((plan.orderKey ?? "") < "m").toBe(true);
    expect(document.querySelector(".q-drag-bound")).toBeNull();
  });

  it("reorders within Active without a badge and slides the rows to open the gap", () => {
    renderList();
    press(row("a3") as HTMLElement, 105);
    moveTo(60);
    expect(row("a3")?.querySelector(".q-row-verb")).toBeNull();
    expect(row("a3")?.querySelector(".q-row-status")).toBeNull();
    expect(row("a2")?.style.transform).toBe(`translateY(${ROW}px)`);
    expect(row("a1")?.style.transform).toBe("");
    release(60);
    const [, plan] = actions.dropThread.mock.calls[0] as unknown as [
      string,
      { kind: string; order: string[] },
    ];
    expect(plan.kind).toBe("move-active");
    expect(plan.order).toEqual(["a1", "a3", "a2"]);
  });

  it("settles a thread dropped on the Settled header", () => {
    renderList();
    press(row("a1") as HTMLElement, 45);
    moveTo(125);
    expect(row("a1")?.textContent).toContain("Settle");
    expect(
      document
        .querySelector('[data-drag-marker="settled-header"]')
        ?.hasAttribute("data-drop-target"),
    ).toBe(true);
    release(125);
    expect(actions.dropThread.mock.calls[0]?.slice(1)).toEqual([{ kind: "settle" }, "settled"]);
  });

  it("cancels on Escape and puts every row back", () => {
    renderList();
    press(row("a3") as HTMLElement, 105);
    moveTo(60);
    act(() => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    expect(row("a3")?.classList.contains("lifted")).toBe(false);
    expect(row("a3")?.style.transform).toBe("");
    expect(row("a2")?.style.transform).toBe("");
    release(60);
    expect(actions.dropThread).not.toHaveBeenCalled();
  });

  it("has no target beside the list, and a release there drops nothing", () => {
    renderList();
    press(row("a3") as HTMLElement, 105);
    moveTo(5);
    expect(row("a3")?.textContent).toContain("Pin");
    // Out to the right of the sidebar: the target, badge and gap clear.
    moveTo(5, 400);
    expect(row("a3")?.classList.contains("lifted")).toBe(true);
    expect(row("a3")?.querySelector(".q-row-verb")).toBeNull();
    expect(document.querySelector("[data-drop-target], .q-drag-label[data-target]")).toBeNull();
    expect(row("p1")?.style.transform).toBe("");
    release(5, 400);
    expect(actions.dropThread).not.toHaveBeenCalled();
    expect(document.querySelector(".lifted")).toBeNull();
  });

  it.each([
    ["beside the list", 60, 400],
    ["below the list", 700, 10],
  ])("checks the release point too: a release %s drops nothing", (_label, y, x) => {
    renderList();
    press(row("a3") as HTMLElement, 105);
    moveTo(60);
    // The last move had a target; the release itself is outside.
    release(y, x);
    expect(actions.dropThread).not.toHaveBeenCalled();
    expect(row("a2")?.style.transform).toBe("");
  });

  it.each([
    ["the window losing focus", () => window.dispatchEvent(new Event("blur"))],
    [
      "the page being hidden",
      () => {
        Object.defineProperty(document, "visibilityState", {
          configurable: true,
          get: () => "hidden",
        });
        document.dispatchEvent(new Event("visibilitychange"));
      },
    ],
    [
      "pointercancel",
      () => window.dispatchEvent(new PointerEvent("pointercancel", { pointerId: 1 })),
    ],
  ])("cancels a drag on %s and puts every row back", (_label, exit) => {
    renderList();
    press(row("a3") as HTMLElement, 105);
    moveTo(60);
    expect(row("a2")?.style.transform).toBe(`translateY(${ROW}px)`);
    act(() => exit());
    expect(document.querySelector(".lifted")).toBeNull();
    expect(row("a2")?.style.transform).toBe("");
    expect(row("a3")?.style.transform).toBe("");
    release(60);
    expect(actions.dropThread).not.toHaveBeenCalled();
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => "visible",
    });
  });

  it("ends a drag when the list unmounts: no listener or frame is left", () => {
    let next = 0;
    const pending = new Map<number, FrameRequestCallback>();
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
      next += 1;
      pending.set(next, callback);
      return next;
    });
    vi.stubGlobal("cancelAnimationFrame", (id: number) => pending.delete(id));
    const removed = vi.spyOn(window, "removeEventListener");
    const view = renderList();
    press(row("a3") as HTMLElement, 105);
    moveTo(60);
    expect(pending.size).toBe(1);
    view.unmount();
    // The auto-scroll frame was cancelled, not left to ask for the next one.
    expect(pending.size).toBe(0);
    for (const type of ["pointermove", "pointerup", "pointercancel", "keydown", "blur"]) {
      expect(removed.mock.calls.some(([name]) => name === type)).toBe(true);
    }
    release(60);
    expect(actions.dropThread).not.toHaveBeenCalled();
  });

  it("holds the pointer on the row once the press becomes a drag, and lets go after", () => {
    renderList();
    const target = row("a3") as HTMLElement;
    let held = false;
    const set = vi.fn(() => {
      held = true;
    });
    const releaseCapture = vi.fn(() => {
      held = false;
    });
    Object.assign(target, {
      setPointerCapture: set,
      releasePointerCapture: releaseCapture,
      hasPointerCapture: () => held,
    });
    press(target, 105);
    moveTo(104);
    // A press that has not moved keeps its click where it was made.
    expect(set).not.toHaveBeenCalled();
    moveTo(60);
    expect(set).toHaveBeenCalledWith(1);
    release(60);
    expect(releaseCapture).toHaveBeenCalledWith(1);
    expect(actions.dropThread).toHaveBeenCalledTimes(1);
  });

  it("cancels a drag whose row is taken out of the page", () => {
    renderList();
    press(row("a3") as HTMLElement, 105);
    moveTo(60);
    expect(row("a2")?.style.transform).toBe(`translateY(${ROW}px)`);
    act(() => row("a3")?.remove());
    moveTo(55);
    release(55);
    expect(actions.dropThread).not.toHaveBeenCalled();
    expect(row("a2")?.style.transform).toBe("");
  });

  it("measures again when a thread arrives mid-drag, so the drop is where the row is shown", () => {
    const view = renderList();
    press(row("a3") as HTMLElement, 105);
    moveTo(50);
    // Another device brings a new thread to the top of Active.
    const arrived = thread("a0", { active_order_key: "b" });
    const next = [...threads, arrived];
    store.setState({
      ...getState(),
      threads: Object.fromEntries(next.map((entry) => [entry.thread_id, entry])),
    });
    view.rerender(
      <div className="q-scroll">
        <ThreadSections
          variant="side"
          parts={partitionThreads(next, { now: Date.now(), workingSection: false })}
          hosts={{}}
          selectedId={null}
          revealId={null}
          now={Date.now()}
          showHost={false}
        />
      </div>,
    );
    // Layout now: p1 0–30, a0 30–60, a1 60–90, a2 90–120, a3 120–150.
    moveTo(50);
    // The dragged row stays under the pointer (centre 50, from 120 to 35)...
    expect(row("a3")?.style.transform).toBe("translateY(-85px)");
    // ...the gap opens below a0, where the row will land...
    expect(row("a0")?.style.transform).toBe("");
    expect(row("a1")?.style.transform).toBe(`translateY(${ROW}px)`);
    expect(row("a2")?.style.transform).toBe(`translateY(${ROW}px)`);
    release(50);
    // ...and the drop goes there.
    const [, plan] = actions.dropThread.mock.calls[0] as unknown as [
      string,
      { kind: string; order: string[] },
    ];
    expect(plan.kind).toBe("move-active");
    expect(plan.order).toEqual(["a0", "a3", "a1", "a2"]);
  });

  it("cancels when the dragged thread leaves its section mid-drag", () => {
    const view = renderList();
    press(row("a3") as HTMLElement, 105);
    moveTo(60);
    const settled = threads.map((entry) =>
      entry.thread_id === "a3"
        ? { ...entry, settled_override: "settled" as const, settled_at: "2026-01-01T00:00:00Z" }
        : entry,
    );
    store.setState({
      ...getState(),
      threads: Object.fromEntries(settled.map((entry) => [entry.thread_id, entry])),
    });
    view.rerender(
      <div className="q-scroll">
        <ThreadSections
          variant="side"
          parts={partitionThreads(settled, { now: Date.now(), workingSection: false })}
          hosts={{}}
          selectedId={null}
          revealId={null}
          now={Date.now()}
          showHost={false}
        />
      </div>,
    );
    // Cancelled at once: the rows it slid are back, before any other event.
    expect(document.querySelector(".lifted")).toBeNull();
    expect(row("a2")?.style.transform).toBe("");
    release(60);
    expect(actions.dropThread).not.toHaveBeenCalled();
  });

  it("a press that does not move is a click, not a drag", () => {
    renderList();
    press(row("a2") as HTMLElement, 75);
    moveTo(76);
    release(76);
    expect(row("a2")?.classList.contains("lifted")).toBe(false);
    expect(actions.dropThread).not.toHaveBeenCalled();
  });

  it.each([
    ["an older daemon", { lifecycle: 1 }],
    ["a daemon without the one-request drop", { lifecycle: 2 }],
    ["a search", { query: "a" }],
  ])("does not drag with %s", (_label, options) => {
    renderList(options);
    const target = row("a3");
    if (target) {
      press(target, 105);
      moveTo(5);
      release(5);
    }
    expect(document.querySelector(".lifted")).toBeNull();
    expect(actions.dropThread).not.toHaveBeenCalled();
  });

  it("does not drag rows while grouped by project", () => {
    renderList({ grouped: true });
    // Grouped rows carry no drag wiring at all.
    expect(row("p1")).toBeNull();
    press(screen.getByText("Thread p1").closest(".q-row") as HTMLElement, 15);
    moveTo(125);
    release(125);
    expect(actions.dropThread).not.toHaveBeenCalled();
  });
});

describe("dragging with no pins", () => {
  function renderUnpinned() {
    const state = getState();
    const unpinned = threads.map((entry) =>
      entry.thread_id === "p1" ? thread("p1", { active_order_key: "b" }) : entry,
    );
    store.setState({
      ...state,
      threadLifecycle: 3,
      pendingPatches: {},
      threads: Object.fromEntries(unpinned.map((entry) => [entry.thread_id, entry])),
    });
    const parts = partitionThreads(unpinned, { now: Date.now(), workingSection: false });
    render(
      <div className="q-scroll">
        <ThreadSections
          variant="side"
          parts={parts}
          hosts={{}}
          selectedId={null}
          revealId={null}
          now={Date.now()}
          showHost={false}
        />
      </div>,
    );
  }

  it("pins at the top edge, opening the gap above the first row", () => {
    renderUnpinned();
    // Layout: p1 0–30, a1 30–60, a2 60–90, a3 90–120 (all Active).
    press(row("a2") as HTMLElement, 75);
    moveTo(5);
    expect(document.querySelector(".q-drag-edge[data-target]")).not.toBeNull();
    expect(row("p1")?.style.transform).toBe(`translateY(${ROW}px)`);
    // The row stops at the list's top rather than leaving it.
    expect(row("a2")?.style.transform).toBe("translateY(-60px)");
    release(5);
    expect((actions.dropThread.mock.calls[0] as unknown[] | undefined)?.[2]).toBe("pinned");
    // Just below the edge (12 px), above the first row's centre, goes to the
    // top of Active instead.
    press(row("a2") as HTMLElement, 75);
    moveTo(14);
    expect(document.querySelector(".q-drag-edge[data-target]")).toBeNull();
    release(14);
    const [, plan] = actions.dropThread.mock.calls[1] as unknown as [
      string,
      { kind: string; order: string[] },
    ];
    expect(plan).toMatchObject({ kind: "move-active" });
    expect(plan.order[0]).toBe("a2");
  });

  it.each([
    ["near its top", 62],
    ["in the middle", 75],
    ["near its bottom", 88],
  ])("the top edge pins the same for a row grabbed %s", (_label, grab) => {
    renderUnpinned();
    press(row("a2") as HTMLElement, grab);
    moveTo(5);
    expect(document.querySelector(".q-drag-edge[data-target]")).not.toBeNull();
    release(5);
    expect((actions.dropThread.mock.calls[0] as unknown[] | undefined)?.[2]).toBe("pinned");
    // Just below the band never pins, wherever the row was held.
    press(row("a2") as HTMLElement, grab);
    moveTo(14);
    expect(document.querySelector(".q-drag-edge[data-target]")).toBeNull();
    release(14);
    expect((actions.dropThread.mock.calls[1] as unknown[] | undefined)?.[2]).toBe("active");
  });
});

describe("range action", () => {
  it("press Settle and drag down settles every row in between", async () => {
    renderList();
    const settle = row("a1")?.querySelector<HTMLElement>(".q-row-tools button");
    expect(settle?.getAttribute("aria-label")).toMatch(/Settle/);
    fireEvent.pointerDown(settle as HTMLElement, {
      button: 0,
      pointerId: 1,
      pointerType: "mouse",
      clientX: 190,
      clientY: 45,
    });
    moveTo(100);
    expect(["a1", "a2", "a3"].map((id) => row(id)?.classList.contains("swept"))).toEqual([
      true,
      true,
      true,
    ]);
    await act(async () => {
      window.dispatchEvent(
        new PointerEvent("pointerup", { pointerId: 1, clientX: 190, clientY: 100 }),
      );
    });
    await act(async () => undefined);
    // One batched settle, so the sweep raises one Undo for every row.
    expect(actions.settleThreads.mock.calls).toEqual([[["a1", "a2", "a3"]]]);
    expect(document.querySelector(".swept")).toBeNull();
  });

  const startSweep = () => {
    const settle = row("a1")?.querySelector<HTMLElement>(".q-row-tools button");
    fireEvent.pointerDown(settle as HTMLElement, {
      button: 0,
      pointerId: 1,
      pointerType: "mouse",
      clientX: 190,
      clientY: 45,
    });
    moveTo(100);
    expect(document.querySelectorAll(".swept")).toHaveLength(3);
  };

  it("the window losing focus cancels a sweep", () => {
    renderList();
    startSweep();
    act(() => {
      window.dispatchEvent(new Event("blur"));
    });
    expect(document.querySelector(".swept")).toBeNull();
    release(100);
    expect(actions.settleThreads).not.toHaveBeenCalled();
  });

  it("unmounting ends a sweep and lets go of its listeners", () => {
    const removed = vi.spyOn(window, "removeEventListener");
    const view = renderList();
    startSweep();
    view.unmount();
    for (const type of ["pointermove", "pointerup", "keydown", "blur"]) {
      expect(removed.mock.calls.some(([name]) => name === type)).toBe(true);
    }
    release(100);
    expect(actions.settleThreads).not.toHaveBeenCalled();
  });

  it("Escape cancels a sweep", () => {
    renderList();
    const settle = row("a1")?.querySelector<HTMLElement>(".q-row-tools button");
    fireEvent.pointerDown(settle as HTMLElement, {
      button: 0,
      pointerId: 1,
      pointerType: "mouse",
      clientX: 190,
      clientY: 45,
    });
    moveTo(100);
    act(() => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    expect(document.querySelector(".swept")).toBeNull();
    release(100);
    expect(actions.settleThreads).not.toHaveBeenCalled();
    expect(screen.queryByText("Pinned")).toBeNull();
  });

  it("sweeps rows of several computers, though they cannot be reordered (ADR-146)", async () => {
    const LAPTOP = "machine:m_laptop";
    const laptopRow = thread("a2", { active_order_key: "m", host: "host_l" });
    const mixed = [
      thread("a1", { active_order_key: "f" }),
      { ...laptopRow, thread_id: scopedThreadId(LAPTOP, "a2") },
      thread("a3", { active_order_key: "t" }),
    ];
    const state = getState();
    store.setState({
      ...state,
      threadLifecycle: 3,
      threads: { a1: mixed[0] as ThreadSummary, a3: mixed[2] as ThreadSummary },
      elsewhere: {
        ...state.elsewhere,
        [LAPTOP]: { ...(state.elsewhere[LAPTOP] ?? {}), threads: { a2: laptopRow } } as never,
      },
    });
    const parts = partitionThreads(mixed, { now: Date.now(), workingSection: false });
    render(
      <div className="q-scroll">
        <ThreadSections
          variant="side"
          parts={parts}
          hosts={{}}
          selectedId={null}
          revealId={null}
          now={Date.now()}
          showHost={false}
        />
      </div>,
    );
    const laptopId = scopedThreadId(LAPTOP, "a2");
    // No reordering with another computer's row listed: the row has no drag.
    press(row("a3") as HTMLElement, 75);
    moveTo(15);
    expect(document.querySelector(".lifted")).toBeNull();
    release(15);
    const settle = row("a1")?.querySelector<HTMLElement>(".q-row-tools button");
    fireEvent.pointerDown(settle as HTMLElement, {
      button: 0,
      pointerId: 1,
      pointerType: "mouse",
      clientX: 190,
      clientY: 15,
    });
    moveTo(75);
    expect(["a1", laptopId, "a3"].map((id) => row(id)?.classList.contains("swept"))).toEqual([
      true,
      true,
      true,
    ]);
    await act(async () => {
      window.dispatchEvent(
        new PointerEvent("pointerup", { pointerId: 1, clientX: 190, clientY: 75 }),
      );
    });
    await act(async () => undefined);
    expect(actions.settleThreads.mock.calls).toEqual([[["a1", laptopId, "a3"]]]);
    store.setState({ ...getState(), elsewhere: state.elsewhere });
  });
});

describe("Move up and Move down", () => {
  const openMenu = async (id: string) => {
    await act(async () => {
      fireEvent.contextMenu(row(id)?.querySelector('[role="option"]') as HTMLElement);
    });
  };

  it("are in the menu of a thread in a keyed section, disabled at the ends", async () => {
    renderList();
    await openMenu("a1");
    const up = screen.getByRole("menuitem", { name: "Move up" });
    const down = screen.getByRole("menuitem", { name: "Move down" });
    expect(up.hasAttribute("data-disabled")).toBe(true);
    expect(down.hasAttribute("data-disabled")).toBe(false);
    await act(async () => {
      fireEvent.click(down);
    });
    expect(actions.moveThread).toHaveBeenCalledWith("a1", "down", {
      workingSection: false,
      groupByProject: false,
    });
  });

  it("are not offered while Active is ordered by return time", async () => {
    setWorkingSection(true);
    renderList();
    await openMenu("a2");
    expect(screen.queryByRole("menuitem", { name: "Move up" })).toBeNull();
  });
});

/** A composer as the app builds one, holding its chips in state. */
function DropComposer({ threadId, online }: { threadId: string | null; online: boolean }) {
  const inputRef = useRef<HTMLTextAreaElement | null>(null);
  const rootRef = useRef<HTMLFieldSetElement | null>(null);
  const [references, setReferences] = useState<ComposerReference[]>([]);
  const box = useComposerBox("");
  const editor = useComposerEditor({
    box,
    onTextChange: () => undefined,
    inputRef,
    prompts: () => [],
    menusEnabled: online,
    isPhone: false,
    listId: "drop-menu",
    workspace: null,
    commandTarget: null,
    actions: [],
    currentThreadId: threadId,
    references,
    onReferencesChange: setReferences,
    attachments: { addFiles: () => undefined, addPastedText: () => false },
    onSubmit: () => undefined,
    dropRoot: rootRef,
  });
  return (
    <fieldset ref={rootRef} data-testid="composer" {...editor.dropTargetProps}>
      <textarea ref={inputRef} />
      <output data-testid="chips">
        {references.map((reference) => (reference.kind === "thread" ? reference.threadId : ""))}
      </output>
    </fieldset>
  );
}

describe("dropping a sidebar thread on a composer (ADR-119)", () => {
  /** The composer sits right of the sidebar: x ≥ 400 is over it. */
  function renderWithComposer(threadId: string | null, online = true) {
    renderList();
    const extra = render(<DropComposer threadId={threadId} online={online} />);
    const composer = extra.getByTestId("composer");
    vi.spyOn(document, "elementFromPoint").mockImplementation((x: number) =>
      x >= 400 ? composer : null,
    );
    return { composer, chips: () => extra.getByTestId("chips").textContent };
  }

  beforeEach(() => {
    // jsdom has no hit testing; each test stubs it after rendering.
    if (!document.elementFromPoint) {
      Object.defineProperty(document, "elementFromPoint", {
        configurable: true,
        value: () => null,
      });
    }
  });

  it("outlines the composer while held over it, and the drop makes a chip there", () => {
    const { composer, chips } = renderWithComposer("thr_here");
    press(row("a2") as HTMLElement, 75);
    moveTo(75, 450);
    expect(composer.classList.contains("q-drop-ref")).toBe(true);
    release(75, 450);
    expect(composer.classList.contains("q-drop-ref")).toBe(false);
    expect(chips()).toBe("a2");
    // The list itself stays as it was.
    expect(actions.dropThread).not.toHaveBeenCalled();
  });

  it("does not offer a thread to its own composer", () => {
    const { composer, chips } = renderWithComposer("a2");
    press(row("a2") as HTMLElement, 75);
    moveTo(75, 450);
    expect(composer.classList.contains("q-drop-ref")).toBe(false);
    release(75, 450);
    expect(chips()).toBe("");
    expect(actions.dropThread).not.toHaveBeenCalled();
  });

  it("does not take a drop while offline, and shows no outline", () => {
    const { composer, chips } = renderWithComposer("thr_here", false);
    press(row("a2") as HTMLElement, 75);
    moveTo(75, 450);
    expect(composer.classList.contains("q-drop-ref")).toBe(false);
    release(75, 450);
    expect(chips()).toBe("");
    expect(actions.dropThread).not.toHaveBeenCalled();
  });
});
