// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";
import { getState, store } from "@/lib/store/appStore";
import { threadSummary } from "@/test/threadSummary";

const phone = vi.hoisted(() => ({ on: false }));
vi.mock("@/hooks/use-media-query", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/hooks/use-media-query")>()),
  useIsPhone: () => phone.on,
}));

const actions = vi.hoisted(() => ({
  settleThreads: vi.fn(async (ids: readonly string[]) => new Set(ids)),
  runBulkThreadAction: vi.fn(async (_action: string, ids: readonly string[]) => new Set(ids)),
  requestUnpinMany: vi.fn(),
  openThread: vi.fn(),
  prefetchThread: vi.fn(),
}));
vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  ...actions,
}));

import { PhoneNav } from "@/components/shell/PhoneNav";
import { clearThreadSelection, getThreadSelection } from "@/features/threads/selection";
import { setWorkingSection } from "@/features/threads/settings";
import { partitionThreads } from "@/lib/inbox";
import { rowClickIntent } from "./ThreadRow";
import { ThreadSections } from "./ThreadSections";

function thread(id: string, patch: Partial<ThreadSummary> = {}): ThreadSummary {
  return threadSummary({
    thread_id: id,
    title: `Thread ${id}`,
    tab: "done",
    agent_state: "done",
    section: "active",
    working: false,
    ...patch,
  });
}

const threads = [
  thread("p1", { pinned: true, pinned_at: "2026-01-01T00:00:00Z", pin_order_key: "m" }),
  thread("a1", { active_order_key: "f" }),
  thread("a2", { active_order_key: "m" }),
  thread("a3", { active_order_key: "t" }),
];

function renderList(variant: "side" | "phone" = "side") {
  const parts = partitionThreads(threads, { now: Date.now(), workingSection: false });
  return render(
    <>
      <ThreadSections
        variant={variant}
        parts={parts}
        hosts={{}}
        selectedId={null}
        revealId={null}
        now={Date.now()}
        showHost={false}
      />
      {variant === "phone" ? <PhoneNav /> : null}
    </>,
  );
}

const option = (id: string) =>
  document.querySelector<HTMLElement>(`[role="option"][data-thread-id="${id}"]`) as HTMLElement;
const picked = () =>
  [...document.querySelectorAll<HTMLElement>(".q-row.picked [role='option']")].map(
    (row) => row.dataset.threadId,
  );

beforeEach(() => {
  phone.on = false;
  setWorkingSection(false);
  for (const action of Object.values(actions)) action.mockClear();
  const state = getState();
  store.setState({
    ...state,
    threadLifecycle: 3,
    threads: Object.fromEntries(threads.map((row) => [row.thread_id, row])),
    ui: { ...state.ui, route: { kind: "thread", threadId: "a1" }, selectedThreadId: "a1" },
  });
});

afterEach(() => {
  act(() => clearThreadSelection());
  cleanup();
  setWorkingSection(true);
  const state = getState();
  store.setState({ ...state, ui: { ...state.ui, route: { kind: "inbox" } } });
});

describe("rowClickIntent", () => {
  const click = { metaKey: false, ctrlKey: false, shiftKey: false };
  it("toggles with Cmd on Apple and Ctrl elsewhere, ranges with Shift, else opens", () => {
    expect(rowClickIntent({ ...click, metaKey: true }, false, true)).toBe("toggle");
    expect(rowClickIntent({ ...click, ctrlKey: true }, false, true)).toBe("open");
    expect(rowClickIntent({ ...click, ctrlKey: true }, false, false)).toBe("toggle");
    expect(rowClickIntent({ ...click, shiftKey: true }, false, false)).toBe("range");
    expect(rowClickIntent(click, false, false)).toBe("open");
    // Select mode: a plain tap picks.
    expect(rowClickIntent(click, true, false)).toBe("toggle");
  });
});

describe("picking threads in the sidebar (ADR-146)", () => {
  it("Ctrl-click takes in the open thread, Shift-click adds the range, without opening", () => {
    renderList();
    fireEvent.click(option("a2"), { ctrlKey: true });
    expect(picked()).toEqual(["a1", "a2"]);
    fireEvent.click(option("p1"), { shiftKey: true });
    expect(picked()).toEqual(["p1", "a1", "a2"]);
    fireEvent.click(option("p1"), { ctrlKey: true });
    expect(picked()).toEqual(["a1", "a2"]);
    expect(actions.openThread).not.toHaveBeenCalled();
    expect(option("a2").getAttribute("aria-selected")).toBe("true");
  });

  it("a Shift- or Ctrl-press does not select the list's text, a plain one does", () => {
    renderList();
    const press = (init: MouseEventInit) => {
      const event = new MouseEvent("mousedown", { bubbles: true, cancelable: true, ...init });
      option("a2").dispatchEvent(event);
      return event.defaultPrevented;
    };
    expect(press({ shiftKey: true })).toBe(true);
    expect(press({ ctrlKey: true })).toBe(true);
    expect(press({})).toBe(false);
  });

  it("a plain click lets go of the selection and opens the row", () => {
    renderList();
    fireEvent.click(option("a2"), { ctrlKey: true });
    fireEvent.click(option("a3"));
    expect(picked()).toEqual([]);
    expect(actions.openThread).toHaveBeenCalledWith("a3");
  });

  it("Escape and going somewhere else clear it", () => {
    renderList();
    fireEvent.click(option("a2"), { ctrlKey: true });
    act(() => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    expect(picked()).toEqual([]);
    fireEvent.click(option("a3"), { ctrlKey: true });
    expect(picked()).toEqual(["a1", "a3"]);
    act(() => {
      const state = getState();
      store.setState({ ...state, ui: { ...state.ui, route: { kind: "inbox" } } });
    });
    expect(picked()).toEqual([]);
    expect(getThreadSelection().keys.size).toBe(0);
  });

  it("a picked row's menu acts on every picked thread, then clears the selection", async () => {
    renderList();
    fireEvent.click(option("a3"), { ctrlKey: true });
    fireEvent.click(option("p1"), { ctrlKey: true });
    await act(async () => {
      fireEvent.contextMenu(option("a3"));
    });
    expect(screen.getByText("3 threads selected")).toBeTruthy();
    // Pin applies to two of the three; Unpin to the pinned one.
    expect(screen.getByRole("menuitem", { name: "Pin (2)" })).toBeTruthy();
    expect(screen.getByRole("menuitem", { name: "Unpin (1)" })).toBeTruthy();
    expect(screen.queryByRole("menuitem", { name: "Move up" })).toBeNull();
    await act(async () => {
      fireEvent.click(screen.getByRole("menuitem", { name: "Settle" }));
    });
    // In the list's order, whatever order they were picked in.
    expect(actions.settleThreads).toHaveBeenCalledWith(["p1", "a1", "a3"]);
    expect(picked()).toEqual([]);
  });

  it("Escape that closes the menu keeps the selection", async () => {
    renderList();
    fireEvent.click(option("a2"), { ctrlKey: true });
    await act(async () => {
      fireEvent.contextMenu(option("a2"));
    });
    const menu = screen.getByRole("menu");
    await act(async () => {
      fireEvent.keyDown(menu, { key: "Escape" });
    });
    expect(screen.queryByRole("menu")).toBeNull();
    expect(picked()).toEqual(["a1", "a2"]);
  });

  it("a row outside the selection keeps its own menu", async () => {
    renderList();
    fireEvent.click(option("a2"), { ctrlKey: true });
    await act(async () => {
      fireEvent.contextMenu(option("a3"));
    });
    expect(screen.queryByText(/threads selected/)).toBeNull();
    expect(screen.getByRole("menuitem", { name: "Settle thread" })).toBeTruthy();
  });

  it("snoozes the picked threads with a configured option", async () => {
    renderList();
    fireEvent.click(option("a2"), { ctrlKey: true });
    await act(async () => {
      fireEvent.contextMenu(option("a2"));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("menuitem", { name: "Snooze" }));
    });
    const first = screen
      .getAllByRole("menuitem")
      .find((item) => /In 1 hour/.test(item.textContent ?? ""));
    await act(async () => {
      fireEvent.click(first as HTMLElement);
    });
    expect(actions.runBulkThreadAction).toHaveBeenCalledWith("snooze", ["a1", "a2"], {
      until: expect.any(String),
    });
  });
});

describe("the phone's Select mode (ADR-146)", () => {
  beforeEach(() => {
    phone.on = true;
    const state = getState();
    store.setState({ ...state, ui: { ...state.ui, route: { kind: "inbox" } } });
  });

  it("starts from a row's menu, picks rows by tapping and acts from the bar", async () => {
    renderList("phone");
    expect(screen.queryByRole("toolbar")).toBeNull();
    await act(async () => {
      fireEvent.contextMenu(option("a1"));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("menuitem", { name: "Select" }));
    });
    const bar = screen.getByRole("toolbar", { name: "Selected threads" });
    expect(bar.textContent).toContain("1 selected");
    // The tab bar gives way to the Select bar.
    expect(screen.queryByRole("navigation")).toBeNull();
    fireEvent.click(option("a3"));
    expect(bar.textContent).toContain("2 selected");
    expect(actions.openThread).not.toHaveBeenCalled();
    fireEvent.click(option("a3"));
    fireEvent.click(option("p1"));
    expect(picked()).toEqual(["p1", "a1"]);
    // The rows' own actions step aside while a tap picks.
    expect(option("a1").parentElement?.querySelector(".q-row-tools")?.hasAttribute("hidden")).toBe(
      true,
    );
    // Pin applies to one of the two, so it says so.
    expect(screen.getByRole("button", { name: "Pin (1)" })).toBeTruthy();
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Settle" }));
    });
    expect(actions.settleThreads).toHaveBeenCalledWith(["p1", "a1"]);
    expect(screen.queryByRole("toolbar")).toBeNull();
    expect(screen.getByRole("navigation")).toBeTruthy();
  });

  it("Done leaves Select mode without acting", async () => {
    renderList("phone");
    await act(async () => {
      fireEvent.contextMenu(option("a2"));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("menuitem", { name: "Select" }));
    });
    fireEvent.click(screen.getByRole("button", { name: "Clear selection" }));
    expect(screen.queryByRole("toolbar")).toBeNull();
    expect(actions.settleThreads).not.toHaveBeenCalled();
    fireEvent.click(option("a2"));
    expect(actions.openThread).toHaveBeenCalledWith("a2");
  });
});
