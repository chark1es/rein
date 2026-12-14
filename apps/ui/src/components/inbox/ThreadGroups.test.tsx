// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { ThreadGroupRef, ThreadSummary } from "@/gen";
import { getState, store } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";

const calls = vi.hoisted(() => ({ setThreadsGroup: vi.fn(async () => true) }));

vi.mock("@/features/threads/groups", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/features/threads/groups")>()),
  setThreadsGroup: calls.setThreadsGroup,
}));

import { reloadClosedGroups } from "@/features/threads/groups";
import { setWorkingSection } from "@/features/threads/settings";
import { partitionThreads } from "@/lib/inbox";
import { ThreadSections } from "./ThreadSections";

const T1 = "2026-12-13T09:00:00.000Z";
const T2 = "2026-12-13T10:00:00.000Z";

function relay(joined: string): { group: ThreadGroupRef } {
  return { group: { id: "g1", name: "Relay hardening", named_at: T1, joined_at: joined } };
}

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
    last_activity: "2026-12-13T08:00:00.000Z",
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
    working: false,
    created_at: "2026-12-13T07:00:00.000Z",
    ...patch,
  };
}

const ROWS = [
  thread("loose", { title: "Loose thread" }),
  thread("r2", {
    title: "Second member",
    ...relay(T2),
    working: true,
    tab: "working",
    section: "working",
    agent_state: "thinking",
  }),
  thread("r1", {
    title: "First member",
    ...relay(T1),
    agent_state: "awaiting_approval",
    needs_attention: true,
  }),
];

function renderList(
  rows: ThreadSummary[],
  options: { groups?: boolean; variant?: "side" | "phone"; lifecycle?: number } = {},
) {
  const on = options.groups ?? true;
  store.setState({
    ...getState(),
    focus: "local",
    elsewhere: {},
    threadGroups: on,
    threadLifecycle: options.lifecycle ?? 3,
    dropOverlay: null,
    threads: Object.fromEntries(rows.map((row) => [row.thread_id, row])),
    ui: { ...getState().ui, query: "" },
  });
  const parts = partitionThreads(rows, {
    now: Date.now(),
    workingSection: true,
    ...(on ? { inGroup: (row: ThreadSummary) => row.group != null } : {}),
  });
  return render(
    <div className="q-scroll">
      <ThreadSections
        variant={options.variant ?? "side"}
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

const optionTitles = () =>
  screen.queryAllByRole("option").map((row) => row.querySelector(".q-row-title")?.textContent);

beforeAll(installPopupStubs);
beforeEach(() => {
  window.localStorage.clear();
  reloadClosedGroups();
  setWorkingSection(true);
  calls.setThreadsGroup.mockClear();
});
afterEach(() => {
  cleanup();
  window.localStorage.clear();
  reloadClosedGroups();
  store.setState({ ...getState(), focus: null, threadGroups: null, threadLifecycle: 1 });
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("thread groups in the sidebar (ADR-145)", () => {
  it("lists a group's heading and its rows above loose threads, in join order", () => {
    renderList(ROWS);
    expect(screen.getByRole("region", { name: "Group Relay hardening" })).toBeTruthy();
    // The running member stays with its group instead of moving to Working.
    expect(optionTitles()).toEqual(["First member", "Second member", "Loose thread"]);
    expect(screen.queryByRole("button", { name: /^Working/ })).toBeNull();
  });

  it("closes a group, says its most urgent status and remembers it on this device", () => {
    renderList(ROWS);
    const toggle = screen.getByRole("button", { name: "Open or close Relay hardening" });
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(optionTitles()).toEqual(["Loose thread"]);
    // An approval outranks work in progress.
    expect(toggle.textContent).toContain("Needs you");
    expect(window.localStorage.getItem("rein.threadGroups.closed")).toContain("g1");
  });

  it("lists every row as an ordinary thread while the computer has Thread groups off", () => {
    renderList(ROWS, { groups: false });
    expect(screen.queryByRole("region", { name: "Group Relay hardening" })).toBeNull();
    // The running thread goes to Working, as without groups.
    expect(optionTitles()).not.toContain("Second member");
    expect(screen.getByRole("button", { name: /^Working/ })).toBeTruthy();
  });

  it("hides a group whose rows are all settled from Active", () => {
    const settled = {
      settled_override: "settled" as const,
      section: "settled" as const,
      tab: "settled" as const,
    };
    renderList([
      thread("loose", { title: "Loose thread" }),
      thread("s1", { ...relay(T1), ...settled }),
      thread("s2", { ...relay(T2), ...settled }),
    ]);
    expect(screen.queryByRole("region", { name: "Group Relay hardening" })).toBeNull();
  });

  it("gives the phone a heading it can reach, with its ⋯ always there", () => {
    renderList(ROWS, { variant: "phone" });
    const block = screen.getByRole("region", { name: "Group Relay hardening" });
    expect(block.classList.contains("q-tg-ph")).toBe(true);
    expect(screen.getByRole("button", { name: "Actions for group Relay hardening" })).toBeTruthy();
  });
});

describe("dragging threads into and out of a group (ADR-145)", () => {
  function stubLayout(group: () => Element | null, inGroupBand: (y: number) => boolean) {
    vi.stubGlobal("requestAnimationFrame", () => 1);
    vi.stubGlobal("cancelAnimationFrame", () => undefined);
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
      this: HTMLElement,
    ) {
      const scroller = this.classList.contains("q-scroll");
      return {
        top: 0,
        bottom: scroller ? 600 : 0,
        left: 0,
        right: scroller ? 200 : 0,
        width: scroller ? 200 : 0,
        height: scroller ? 600 : 0,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      };
    });
    Object.defineProperty(document, "elementsFromPoint", {
      configurable: true,
      value: (_x: number, y: number) => {
        const target = inGroupBand(y) ? group() : document.querySelector(".q-inbox");
        return target ? [target] : [];
      },
    });
  }

  const row = (id: string) => document.querySelector<HTMLElement>(`[data-drag-item="${id}"]`);
  const press = (element: Element, clientY: number) =>
    fireEvent.pointerDown(element, {
      button: 0,
      pointerId: 1,
      pointerType: "mouse",
      clientX: 10,
      clientY,
    });
  const moveTo = (clientY: number) =>
    act(() => {
      window.dispatchEvent(
        new PointerEvent("pointermove", { pointerId: 1, clientX: 10, clientY, cancelable: true }),
      );
    });
  const release = (clientY: number) =>
    act(() => {
      window.dispatchEvent(new PointerEvent("pointerup", { pointerId: 1, clientX: 10, clientY }));
    });

  it("joins the group whose heading a row is dropped on, and says so while dragged", () => {
    renderList(ROWS);
    stubLayout(
      () => document.querySelector(".q-tg-h"),
      (y) => y < 40,
    );
    press(row("loose") as HTMLElement, 100);
    moveTo(10);
    expect(row("loose")?.textContent).toContain("Add to group");
    expect(document.querySelector(".q-tg-h[data-drop-target]")).not.toBeNull();
    release(10);
    expect(calls.setThreadsGroup).toHaveBeenCalledWith(
      ["loose"],
      expect.objectContaining({ id: "g1", name: "Relay hardening" }),
    );
  });

  it("takes a member out of its group when it is dropped outside the group", () => {
    // Without reordering (rows of several computers, or an older daemon), a
    // drag still joins and leaves groups: each thread changes on its own
    // computer.
    renderList(ROWS, { lifecycle: 2 });
    stubLayout(
      () => document.querySelector("[data-group-drop='g1']"),
      (y) => y < 40,
    );
    press(row("r1") as HTMLElement, 20);
    moveTo(200);
    expect(row("r1")?.textContent).toContain("Remove from group");
    release(200);
    expect(calls.setThreadsGroup).toHaveBeenCalledWith(["r1"], null);
  });

  it("changes nothing when a member is dropped back in its own group", () => {
    renderList(ROWS);
    stubLayout(
      () => document.querySelector("[data-group-drop='g1']"),
      (y) => y < 40,
    );
    press(row("r1") as HTMLElement, 20);
    moveTo(30);
    release(30);
    expect(calls.setThreadsGroup).not.toHaveBeenCalled();
  });
});
