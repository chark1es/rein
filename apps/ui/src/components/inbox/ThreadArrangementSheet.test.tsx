// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ThreadSummary } from "@/gen";
import { getState, store } from "@/lib/store/appStore";

const actions = vi.hoisted(() => ({ dropThread: vi.fn(async () => true) }));

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  ...actions,
}));

import { closeArrange, openArrange } from "@/features/threads/arrange";
import { setWorkingSection } from "@/features/threads/settings";
import { ensureNamespaces } from "@/lib/i18n";
import { planArrangeMove, ThreadArrangementSheet } from "./ThreadArrangementSheet";

await ensureNamespaces(["dialogs"]);

const ROW = 50;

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

const p1 = thread("p1", { pinned: true, pinned_at: "2026-01-01T00:00:00Z", pin_order_key: "m" });
const a1 = thread("a1", { active_order_key: "f" });
const a2 = thread("a2", { active_order_key: "t" });
const s1 = thread("s1", { settled_override: "settled", settled_at: "2026-01-01T00:00:00Z" });
const z1 = thread("z1", {
  snoozed_until: "2999-01-01T00:00:00Z",
  snooze_until: "2999-01-01T00:00:00Z",
});

describe("planArrangeMove", () => {
  const sections = { pinned: [p1], active: [a1, a2] };

  it("reorders Active and pins into Pinned at the drop position", () => {
    const reorder = planArrangeMove({
      thread: a2,
      source: "active",
      destination: { section: "active", targetId: "a1", placement: "before" },
      sections,
      activeTimeOrdered: false,
    });
    expect(reorder).toMatchObject({ kind: "move-active", order: ["a2", "a1"] });
    const pin = planArrangeMove({
      thread: a1,
      source: "active",
      destination: { section: "pinned", targetId: "p1", placement: "after" },
      sections,
      activeTimeOrdered: false,
    });
    expect(pin).toMatchObject({ kind: "pin", order: ["p1", "a1"] });
  });

  it("unpins into Active, settles on Settled, and brings parked threads back", () => {
    expect(
      planArrangeMove({
        thread: p1,
        source: "pinned",
        destination: { section: "active", targetId: null, placement: "before" },
        sections,
        activeTimeOrdered: false,
      }),
    ).toMatchObject({ kind: "move-active", unpin: true, order: ["p1", "a1", "a2"] });
    expect(
      planArrangeMove({
        thread: a1,
        source: "active",
        destination: { section: "settled", targetId: null, placement: "before" },
        sections,
        activeTimeOrdered: false,
      }),
    ).toEqual({ kind: "settle" });
    expect(
      planArrangeMove({
        thread: s1,
        source: "settled",
        destination: { section: "active", targetId: "a2", placement: "after" },
        sections,
        activeTimeOrdered: false,
      }),
    ).toMatchObject({ kind: "move-active", unsettle: true });
    expect(
      planArrangeMove({
        thread: z1,
        source: "snoozed",
        destination: { section: "pinned", targetId: null, placement: "before" },
        sections,
        activeTimeOrdered: false,
      }),
    ).toMatchObject({ kind: "pin" });
  });

  it("makes no change for a drop in place, or within a time-ordered Active", () => {
    expect(
      planArrangeMove({
        thread: a1,
        source: "active",
        destination: { section: "active", targetId: "a2", placement: "before" },
        sections,
        activeTimeOrdered: false,
      }),
    ).toBeNull();
    expect(
      planArrangeMove({
        thread: a2,
        source: "active",
        destination: { section: "active", targetId: "a1", placement: "before" },
        sections,
        activeTimeOrdered: true,
      }),
    ).toBeNull();
    // Between sections still applies, and writes no Active order.
    expect(
      planArrangeMove({
        thread: p1,
        source: "pinned",
        destination: { section: "active", targetId: "a1", placement: "after" },
        sections,
        activeTimeOrdered: true,
      }),
    ).toMatchObject({ kind: "move-active", order: null, unpin: true });
  });
});

describe("Arrange threads sheet", () => {
  beforeEach(() => {
    setWorkingSection(false);
    actions.dropThread.mockClear();
    vi.stubGlobal("requestAnimationFrame", () => 1);
    vi.stubGlobal("cancelAnimationFrame", () => undefined);
    const state = getState();
    store.setState({
      ...state,
      threadLifecycle: 3,
      pendingPatches: {},
      threads: Object.fromEntries([p1, a1, a2, s1, z1].map((row) => [row.thread_id, row])),
    });
    // Rows top to bottom, `ROW` pixels each, in document order; the list at 0.
    const rows = () => [...document.querySelectorAll<HTMLElement>("[data-arrange-row]")];
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
      this: HTMLElement,
    ) {
      const index = rows().indexOf(this);
      const top = index === -1 ? 0 : index * ROW;
      const height = index === -1 ? 1000 : ROW;
      return {
        top,
        bottom: top + height,
        left: 0,
        right: 300,
        width: 300,
        height,
        x: 0,
        y: top,
        toJSON: () => ({}),
      };
    });
  });

  afterEach(() => {
    act(() => closeArrange());
    cleanup();
    setWorkingSection(true);
    store.setState({ ...getState(), threadLifecycle: 1 });
    vi.unstubAllGlobals();
  });

  it("lists Pinned, Active, then the folded Snoozed and Settled with drag handles", () => {
    render(<ThreadArrangementSheet />);
    act(() => openArrange());
    expect(screen.getByText("Arrange threads")).toBeTruthy();
    const order = [...document.querySelectorAll<HTMLElement>("[data-arrange-row]")].map(
      (row) => row.dataset.arrangeRow,
    );
    expect(order).toEqual([
      "header:pinned",
      "p1",
      "header:active",
      "a1",
      "a2",
      "header:snoozed",
      "header:settled",
    ]);
    expect(screen.getByRole("button", { name: "Move “Thread a1”" })).toBeTruthy();
    // Expanding Settled shows its threads, which can be dragged back.
    fireEvent.click(screen.getByRole("button", { name: /Settled/ }));
    expect(screen.getByRole("button", { name: "Move “Thread s1”" })).toBeTruthy();
  });

  it("drags a card into Pinned, shows the action before release, and saves on drop", () => {
    render(<ThreadArrangementSheet />);
    act(() => openArrange());
    // Layout: header:pinned 0, p1 50, header:active 100, a1 150, a2 200.
    const handle = screen.getByRole("button", { name: "Move “Thread a2”" });
    fireEvent.pointerDown(handle, { button: 0, pointerId: 7, pointerType: "touch", clientY: 225 });
    act(() => {
      window.dispatchEvent(new PointerEvent("pointermove", { pointerId: 7, clientY: 90 }));
    });
    expect(document.querySelector(".q-arrange-card")?.textContent).toContain("Pin");
    act(() => {
      window.dispatchEvent(new PointerEvent("pointerup", { pointerId: 7, clientY: 90 }));
    });
    expect(actions.dropThread).toHaveBeenCalledTimes(1);
    const [id, plan, section] = actions.dropThread.mock.calls[0] as unknown as [
      string,
      { kind: string; order: string[] },
      string,
    ];
    expect([id, plan.kind, section]).toEqual(["a2", "pin", "pinned"]);
    expect(plan.order).toEqual(["p1", "a2"]);
    expect(document.querySelector(".q-arrange-card")).toBeNull();
  });

  it.each([
    ["the window losing focus", () => window.dispatchEvent(new Event("blur"))],
    [
      "the app being hidden",
      () => {
        Object.defineProperty(document, "visibilityState", {
          configurable: true,
          get: () => "hidden",
        });
        document.dispatchEvent(new Event("visibilitychange"));
      },
    ],
    [
      "the handle losing the pointer",
      () =>
        screen
          .getByRole("button", { name: "Move “Thread a2”" })
          .dispatchEvent(new PointerEvent("lostpointercapture", { pointerId: 7 })),
    ],
    ["the sheet being dismissed", () => fireEvent.click(screen.getByText("Done"))],
    ["the sheet unmounting", () => closeArrange()],
  ])("cancels a drag on %s, with nothing left running", (_label, exit) => {
    // Frames run when the test says. The sheet's own reveal finishes within
    // a few hundred; a live auto-scroll asks for another after every one.
    let next = 0;
    const pending = new Map<number, FrameRequestCallback>();
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
      next += 1;
      pending.set(next, callback);
      return next;
    });
    vi.stubGlobal("cancelAnimationFrame", (id: number) => pending.delete(id));
    const runFrames = () => {
      for (let round = 0; round < 1000 && pending.size > 0; round += 1) {
        const batch = [...pending.values()];
        pending.clear();
        for (const callback of batch) callback(0);
      }
      return pending.size;
    };
    render(<ThreadArrangementSheet />);
    act(() => openArrange());
    const handle = screen.getByRole("button", { name: "Move “Thread a2”" });
    fireEvent.pointerDown(handle, { button: 0, pointerId: 7, pointerType: "touch", clientY: 225 });
    act(() => {
      window.dispatchEvent(new PointerEvent("pointermove", { pointerId: 7, clientY: 90 }));
    });
    expect(document.querySelector(".q-arrange-card")).not.toBeNull();
    act(() => exit());
    // The lifted card, the gap and the auto-scroll frame are gone.
    expect(document.querySelector(".q-arrange-card")).toBeNull();
    expect(document.querySelector(".q-arrange-row.lifted")).toBeNull();
    act(() => {
      expect(runFrames()).toBe(0);
    });
    for (const row of document.querySelectorAll<HTMLElement>("[data-arrange-row]")) {
      expect(row.style.transform).toBe("");
    }
    // Nothing still listens: a later move or release does nothing.
    act(() => {
      window.dispatchEvent(new PointerEvent("pointermove", { pointerId: 7, clientY: 60 }));
      window.dispatchEvent(new PointerEvent("pointerup", { pointerId: 7, clientY: 60 }));
    });
    expect(document.querySelector(".q-arrange-card")).toBeNull();
    expect(actions.dropThread).not.toHaveBeenCalled();
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => "visible",
    });
  });

  it("moves with the arrow keys on a handle", () => {
    render(<ThreadArrangementSheet />);
    act(() => openArrange());
    fireEvent.keyDown(screen.getByRole("button", { name: "Move “Thread a2”" }), {
      key: "ArrowUp",
    });
    const [id, plan] = actions.dropThread.mock.calls[0] as unknown as [
      string,
      { kind: string; order: string[] },
    ];
    expect(id).toBe("a2");
    expect(plan).toMatchObject({ kind: "move-active", order: ["a2", "a1"] });
  });
});
