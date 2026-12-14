// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { HostLoad } from "@/gen";
import { setLocalePreference } from "@/lib/i18n";
import { emptySlice, store } from "@/lib/store/appStore";
import { threadSummary } from "@/test/threadSummary";

vi.mock("@/lib/toast", () => ({ pushToast: vi.fn() }));

const request = vi.hoisted(() => vi.fn(async () => ({ type: "ack" })));
vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    threadTarget: (id: string) => ({ key: "local", threadId: id, client: { request } }),
    openThread: vi.fn(),
  };
});

import { resetHostLoadsForTests, setHostLoad } from "./hostLoadStore";
import { PhoneLoadPill, SidebarLoadNotice } from "./LoadNotice";
import { RowLoadMark } from "./RowLoadMark";

const GIB = 1024 ** 3;

const shortMemory: HostLoad = {
  memory: "severe",
  disk: "none",
  cpu: "none",
  since: { memory: "2026-12-14T15:00:00Z" },
  memory_available_bytes: 700 * 1024 ** 2,
  agents: [
    { thread_id: "t_big", harness: "claude_code", memory_bytes: 4 * GIB },
    { thread_id: "t_small", harness: "codex", memory_bytes: GIB },
  ],
};

beforeAll(async () => {
  await setLocalePreference("en");
});

beforeEach(() => {
  localStorage.clear();
  request.mockClear();
  const current = store.getState();
  store.setState({
    ...current,
    focus: "local",
    elsewhere: {},
    threads: {
      t_big: threadSummary({ thread_id: "t_big", title: "Fix the flaky login test" }),
      t_small: threadSummary({ thread_id: "t_small", title: "Parser refactor" }),
    },
  });
});

afterEach(() => {
  cleanup();
  act(() => resetHostLoadsForTests());
});

describe("SidebarLoadNotice", () => {
  it("shows nothing while every computer is fine", () => {
    render(<SidebarLoadNotice />);
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("says what is short, lists the heaviest agents and stops one after asking", async () => {
    act(() => setHostLoad("local", shortMemory));
    render(<SidebarLoadNotice />);
    expect(screen.getByText("Almost out of memory")).toBeTruthy();
    expect(screen.getByText(/700\s?MB of memory left/)).toBeTruthy();
    // One computer connected: it is not named.
    expect(screen.queryByText(/This computer/)).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Show the agents using the most" }));
    expect(screen.getByText("Fix the flaky login test")).toBeTruthy();
    expect(screen.getByText("Parser refactor")).toBeTruthy();
    expect(screen.getByText(/4\s?GB/)).toBeTruthy();

    fireEvent.click(
      screen.getByRole("button", { name: "Stop the agent of Fix the flaky login test" }),
    );
    expect(screen.getByText("Stop this agent?")).toBeTruthy();
    expect(request).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith({ type: "force_stop_agent", thread_id: "t_big" }),
    );
    await waitFor(() => expect(screen.getByText("Stopped")).toBeTruthy());
  });

  it("names the computer while more than one is connected", () => {
    const current = store.getState();
    store.setState({
      ...current,
      elsewhere: { "machine:b": emptySlice() },
      machines: {
        ...current.machines,
        local: { key: "local", name: "atlas", kind: "local", machineId: null, alwaysOn: null },
      },
    });
    act(() => setHostLoad("local", shortMemory));
    render(<SidebarLoadNotice />);
    expect(screen.getByText("atlas")).toBeTruthy();
    // Each fact is one piece, so a line never breaks inside "700 MB".
    const fact = screen.getByText(/· 700\s?MB of memory left/);
    expect(fact.className).toBe("q-load-fact");
  });

  it("hides for an hour on this device, and a worse level shows again", async () => {
    act(() => setHostLoad("local", { ...shortMemory, memory: "elevated" }));
    render(<SidebarLoadNotice />);
    fireEvent.click(screen.getByRole("button", { name: "Hide this notice" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "For 1 hour" }));
    await waitFor(() => expect(screen.queryByText("Low on memory")).toBeNull());
    expect(localStorage.getItem("rein.loadNotice.hidden")).toContain('"until"');
    act(() => setHostLoad("local", shortMemory));
    expect(await screen.findByText("Almost out of memory")).toBeTruthy();
  });
});

describe("PhoneLoadPill", () => {
  it("is a pill that a swipe hides until the problem clears", () => {
    act(() => setHostLoad("local", shortMemory));
    render(<PhoneLoadPill />);
    const pill = screen.getByRole("button", { name: /Almost out of memory/ });
    fireEvent.pointerDown(pill, { clientX: 10, pointerId: 1 });
    fireEvent.pointerMove(pill, { clientX: 120, pointerId: 1 });
    fireEvent.pointerUp(pill, { clientX: 120, pointerId: 1 });
    expect(screen.queryByRole("button", { name: /Almost out of memory/ })).toBeNull();
    expect(localStorage.getItem("rein.loadNotice.hidden")).toContain('"until":null');
  });
});

describe("RowLoadMark", () => {
  it("marks a named agent's row, and only that one", () => {
    act(() => setHostLoad("local", shortMemory));
    const { container } = render(
      <>
        <RowLoadMark rowId="t_big" />
        <RowLoadMark rowId="t_other" />
      </>,
    );
    const marks = container.querySelectorAll("[data-load-mark]");
    expect(marks).toHaveLength(1);
    expect(marks[0]?.getAttribute("aria-label")).toMatch(/Using 4\s?GB while memory is short/);
  });
});
