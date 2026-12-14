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
  agents_by: "memory",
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

  it("stops one agent run, and the agent that replaces it on that thread can be stopped too", async () => {
    const run = (agentId: string): HostLoad => ({
      ...shortMemory,
      agents: [
        { thread_id: "t_big", harness: "claude_code", agent_id: agentId, memory_bytes: 4 * GIB },
      ],
    });
    act(() => setHostLoad("local", run("r.1")));
    render(<SidebarLoadNotice />);
    fireEvent.click(screen.getByRole("button", { name: "Show the agents using the most" }));
    const stopA = () =>
      screen.getByRole("button", { name: "Stop the agent of Fix the flaky login test" });
    fireEvent.click(stopA());
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith({
        type: "force_stop_agent",
        thread_id: "t_big",
        agent_id: "r.1",
      }),
    );
    await waitFor(() => expect(stopA().textContent).toBe("Stopped"));
    expect((stopA() as HTMLButtonElement).disabled).toBe(true);

    // A queued message started agent B on the same thread, and the next
    // sample names it with no empty list in between: B is not "Stopped".
    act(() => setHostLoad("local", run("r.2")));
    const stopB = stopA();
    expect(stopB.textContent).toBe("Stop");
    expect((stopB as HTMLButtonElement).disabled).toBe(false);
    request.mockClear();
    fireEvent.click(stopB);
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith({
        type: "force_stop_agent",
        thread_id: "t_big",
        agent_id: "r.2",
      }),
    );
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
    // Each fact is one piece, so a line never breaks inside "700 MB", and
    // its separator ends the fact before it: a wrapped line never starts
    // with a dot.
    const name = screen.getByText("atlas ·");
    expect(name.className).toBe("q-load-fact");
    const fact = screen.getByText(/^700\s?MB of memory left$/);
    expect(fact.className).toBe("q-load-fact");
    // A real space between the two is where the line may break.
    expect(fact.parentElement?.textContent).toMatch(/^ 700/);
    expect(fact.closest(".q-load-sub")?.textContent).toMatch(/^atlas · 700\s?MB of memory left$/);
  });

  it("shows the figure the computer ranked its agents by, in the list and on the rows", () => {
    // CPU is the worse shortage and a rate exists: ranked, and shown, by CPU.
    const overloaded: HostLoad = {
      ...shortMemory,
      memory: "elevated",
      cpu: "severe",
      since: { memory: "2026-12-14T15:00:00Z", cpu: "2026-12-14T15:00:00Z" },
      agents: [
        { thread_id: "t_small", harness: "codex", memory_bytes: GIB, cpu_cores: 3.5 },
        { thread_id: "t_big", harness: "claude_code", memory_bytes: 4 * GIB, cpu_cores: 0.5 },
      ],
      agents_by: "cpu",
    };
    act(() => setHostLoad("local", overloaded));
    const { container } = render(
      <>
        <SidebarLoadNotice />
        <RowLoadMark rowId="t_small" />
      </>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Show the agents using the most" }));
    const amounts = [...container.querySelectorAll(".q-load-agent-amount")].map(
      (node) => node.textContent,
    );
    expect(amounts).toEqual(["3.5 cores", "0.5 cores"]);
    expect(container.querySelector("[data-load-mark]")?.getAttribute("aria-label")).toBe(
      "Using 3.5 cores while the computer is overloaded",
    );
    // The first sample has no rate: the computer ranked by memory, and both
    // views say memory even though CPU is the worse shortage.
    act(() =>
      setHostLoad("local", {
        ...overloaded,
        agents: [
          { thread_id: "t_big", harness: "claude_code", memory_bytes: 4 * GIB },
          { thread_id: "t_small", harness: "codex", memory_bytes: GIB },
        ],
        agents_by: "memory",
      }),
    );
    const memory = [...container.querySelectorAll(".q-load-agent-amount")].map(
      (node) => node.textContent,
    );
    expect(memory[0]).toMatch(/^4\s?GB$/);
    expect(memory[1]).toMatch(/^1\s?GB$/);
    expect(container.querySelector("[data-load-mark]")?.getAttribute("aria-label")).toMatch(
      /Using 1\s?GB while memory is short/,
    );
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

  it("opens its sheet on a tap, but not after a swipe that stopped short", () => {
    act(() => setHostLoad("local", shortMemory));
    render(<PhoneLoadPill />);
    const pill = screen.getByRole("button", { name: /Almost out of memory/ });
    // 40 px: not far enough to hide it, too far to be a tap.
    fireEvent.pointerDown(pill, { clientX: 10, pointerId: 1 });
    fireEvent.pointerMove(pill, { clientX: 50, pointerId: 1 });
    fireEvent.pointerUp(pill, { clientX: 50, pointerId: 1 });
    fireEvent.click(pill);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByRole("button", { name: /Almost out of memory/ })).toBeTruthy();
    // A tap opens it.
    fireEvent.pointerDown(pill, { clientX: 10, pointerId: 2 });
    fireEvent.pointerUp(pill, { clientX: 11, pointerId: 2 });
    fireEvent.click(pill);
    expect(screen.getByRole("dialog")).toBeTruthy();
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

  it("does not say memory is short on a CPU-only overload's first sample", () => {
    // Only the CPU is overloaded, and the first sample has no rate yet: the
    // computer ranks by memory, which is fine.
    act(() =>
      setHostLoad("local", {
        memory: "none",
        disk: "none",
        cpu: "severe",
        since: { cpu: "2026-12-14T15:00:00Z" },
        agents: [{ thread_id: "t_big", harness: "claude_code", memory_bytes: 4 * GIB }],
        agents_by: "memory",
      }),
    );
    const { container } = render(<RowLoadMark rowId="t_big" />);
    const label = container.querySelector("[data-load-mark]")?.getAttribute("aria-label") ?? "";
    expect(label).toMatch(/^Using 4\s?GB of memory while the computer is overloaded$/);
    expect(label).not.toMatch(/memory is short/);
  });
});
