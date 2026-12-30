// @vitest-environment jsdom

import { act, cleanup, createEvent, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { HostSummary, ThreadSummary } from "@/gen";
import { getState, store } from "@/lib/store/appStore";

const actions = vi.hoisted(() => ({
  settleThread: vi.fn(async () => true),
  unsettleThread: vi.fn(async () => true),
  wakeThread: vi.fn(async () => true),
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  ...actions,
}));

import { closeArrange, useArrangeOpen } from "@/features/threads/arrange";
import { closeCustomSnooze, useCustomSnooze } from "@/features/threads/customSnooze";
import { ThreadRow } from "./ThreadRow";
import { ThreadRows } from "./ThreadSections";

const seenCustomSnooze: Array<readonly string[] | null> = [];
const seenArrange: boolean[] = [];
function ArrangeProbe() {
  seenArrange.push(useArrangeOpen());
  return null;
}
function CustomSnoozeProbe() {
  seenCustomSnooze.push(useCustomSnooze());
  return null;
}

function summary(branch: string | null): ThreadSummary {
  return {
    thread_id: "thread_branch",
    parent_thread_id: null,
    host: "host_a",
    harness: "claude_code",
    title: "Fix the login loop",
    workspace_path: "/data/worktrees/rein/fix-the-login-loop",
    ...(branch ? { branch } : {}),
    model: "claude-sonnet-4-5",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "working",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T00:00:00.000Z",
    agent_state: "idle",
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
  } as ThreadSummary;
}

function renderRow(branch: string | null) {
  return render(
    <ThreadRow thread={summary(branch)} host={undefined} selected={false} onOpen={vi.fn()} />,
  );
}

describe("ThreadRow branch", () => {
  afterEach(cleanup);

  it("shows the worktree branch in muted text", () => {
    renderRow("rein/fix-the-login-loop");
    const branch = screen.getByText("rein/fix-the-login-loop");
    expect(branch.closest(".q-row-branch")).not.toBeNull();
  });

  it("shows no branch for a thread in a plain folder", () => {
    renderRow(null);
    expect(document.querySelector(".q-row-branch")).toBeNull();
  });

  it("pairs the status with the harness logo at the end of the row", () => {
    renderRow("rein/fix-the-login-loop");
    const logo = screen.getByRole("img", { name: "Claude Code" });
    expect(logo.matches(".q-row-l2 > .q-row-harness-stack:last-child")).toBe(true);
    expect(logo.previousElementSibling?.classList.contains("q-row-status")).toBe(true);
    expect(logo.getAttribute("title")).toBe("Claude Code");
  });
});

const host: HostSummary = {
  host_id: "host_atlas",
  name: "atlas",
  platform: "linux",
  online: true,
  last_seen: "2026-11-23T10:00:00Z",
  harnesses: [],
  latency_ms: null,
  path: null,
  enabled: true,
};

const thread: ThreadSummary = {
  thread_id: "th_1",
  parent_thread_id: null,
  host: "host_atlas",
  harness: "claude_code",
  title: "Fix the flaky auth test",
  workspace_path: "/work/rein",
  model: "claude-sonnet",
  runtime_mode: "approval_required",
  reasoning_efforts: [],
  reasoning_efforts_reported: false,
  models: [],
  fast: false,
  tab: "working",
  placed_by_user: false,
  pinned: false,
  snoozed_until: null,
  last_activity: "2026-11-23T10:00:00Z",
  agent_state: "idle",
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
  needs_attention: true,
  pending_guest_requests: 1,
  unread: false,
  resume_at: null,
  rewind: "handoff",
  file_rewind: false,
  limit: null,
  queued_count: 0,
  queue_revision: 0,
  steer: true,
};

describe("ThreadRow", () => {
  afterEach(cleanup);

  it("shows Request in the sidebar while a guest message waits", () => {
    render(<ThreadRow thread={thread} host={host} selected={false} onOpen={vi.fn()} />);
    expect(screen.getByText("Request")).toBeTruthy();
    expect(screen.getByRole("option", { name: /Fix the flaky auth test/ })).toBeTruthy();
  });

  it("words a finished, unvisited row Unread, but Done on an older daemon that cannot clear it", () => {
    const finished = {
      ...thread,
      agent_state: "done" as const,
      needs_attention: false,
      pending_guest_requests: 0,
      unread: true,
    };
    const { unmount } = render(
      <ThreadRow
        thread={{ ...finished, section: "active", working: false }}
        host={host}
        selected={false}
        onOpen={vi.fn()}
      />,
    );
    expect(screen.getByText("Unread")).toBeTruthy();
    unmount();
    render(
      <ThreadRow
        thread={{ ...finished, tab: "done" }}
        host={host}
        selected={false}
        onOpen={vi.fn()}
      />,
    );
    expect(screen.queryByText("Unread")).toBeNull();
    expect(screen.getByText("Done")).toBeTruthy();
  });

  it("keeps a more urgent approval visible over the Request word", () => {
    render(
      <ThreadRow
        thread={{ ...thread, agent_state: "awaiting_approval" }}
        host={host}
        selected={false}
        onOpen={vi.fn()}
      />,
    );
    expect(screen.getByText("Needs approval")).toBeTruthy();
  });

  it("names the project in the state slot of every row, whatever its state", () => {
    for (const agent_state of ["done", "thinking", "awaiting_approval", "idle"] as const) {
      const { unmount } = render(
        <ThreadRow
          thread={{ ...thread, agent_state, needs_attention: false, pending_guest_requests: 0 }}
          host={host}
          selected={false}
          onOpen={vi.fn()}
        />,
      );
      const label = document.querySelector(".q-row-st .q-row-proj");
      expect(label?.textContent).toBe("RE");
      expect(label?.getAttribute("title")).toBe("rein");
      unmount();
    }
  });

  it("names a renamed project by its new name, not its folder's", () => {
    render(
      <ThreadRows
        threads={[thread]}
        hosts={{ [host.host_id]: host }}
        selectedId={null}
        now={Date.now()}
        withProject
        showHost={false}
        projectNames={new Map([[`${host.host_id}\u0000/work/rein`, "Customer Portal"]])}
      />,
    );
    const label = document.querySelector(".q-row-st .q-row-proj");
    expect(label?.textContent).toBe("CP");
    expect(label?.getAttribute("title")).toBe("Customer Portal");
    expect(screen.getByText("Customer Portal")).toBeTruthy();
  });

  it("never names a renamed computer's own host on its rows (ADR-141)", () => {
    const machine = { key: "machine:m1", name: "Big box", seed: "m1", hostName: "atlas" };
    const { unmount } = render(
      <ThreadRow
        thread={thread}
        host={host}
        selected={false}
        showHost
        machine={machine}
        onOpen={vi.fn()}
      />,
    );
    expect(document.querySelector(".q-row-meta")?.textContent ?? "").not.toContain("atlas");
    unmount();
    // A WSL distribution on that computer is still named.
    render(
      <ThreadRow
        thread={{ ...thread, host: "host_ubuntu" }}
        host={{ ...host, host_id: "host_ubuntu", name: "Ubuntu" }}
        selected={false}
        showHost
        machine={machine}
        onOpen={vi.fn()}
      />,
    );
    expect(document.querySelector(".q-row-meta")?.textContent).toContain("Ubuntu");
  });

  it("names its own host after the computer while it is the only one (ADR-141)", () => {
    const before = getState();
    store.setState({
      ...before,
      focus: "local",
      machines: {
        local: {
          key: "local",
          name: "Big box",
          kind: "local",
          machineId: null,
          alwaysOn: null,
          named: true,
          hostName: "atlas",
          renameable: true,
        },
      },
    });
    try {
      render(<ThreadRow thread={thread} host={host} selected={false} showHost onOpen={vi.fn()} />);
      const meta = document.querySelector(".q-row-meta")?.textContent ?? "";
      expect(meta).toContain("Big box");
      expect(meta).not.toContain("atlas");
    } finally {
      store.setState(before);
    }
  });

  it("names every row under a folder by the folder's name", () => {
    render(
      <ThreadRows
        threads={[thread]}
        hosts={{ [host.host_id]: host }}
        selectedId={null}
        now={Date.now()}
        withProject={false}
        showHost={false}
        folderName="Desktop app"
      />,
    );
    expect(document.querySelector(".q-row-st .q-row-proj")?.textContent).toBe("DA");
  });

  it("says the host is unreachable over a snoozed thread's wake time", () => {
    const now = Date.now();
    render(
      <ThreadRow
        thread={{
          ...thread,
          agent_state: "thinking",
          working: true,
          section: "snoozed",
          snoozed_until: new Date(now + 3_600_000).toISOString(),
        }}
        host={{ ...host, online: false }}
        selected={false}
        snoozed
        onOpen={vi.fn()}
      />,
    );
    const status = screen.getByText("Host unreachable");
    expect(status.classList.contains("danger")).toBe(true);
  });

  it("says the host is unreachable over work it can no longer confirm", () => {
    render(
      <ThreadRow
        thread={{ ...thread, agent_state: "thinking", working: true, section: "working" }}
        host={{ ...host, online: false }}
        selected={false}
        onOpen={vi.fn()}
      />,
    );
    expect(screen.getByText("Host unreachable")).toBeTruthy();
    expect(screen.queryByText("Thinking")).toBeNull();
  });

  it("shows the chats mark in place of a project, which a chat does not have", () => {
    render(
      <ThreadRow
        thread={{ ...thread, chat: true, agent_state: "done" }}
        host={host}
        selected={false}
        onOpen={vi.fn()}
      />,
    );
    expect(document.querySelector(".q-row-proj")).toBeNull();
    expect(document.querySelector(".q-row-st .q-row-chat")?.getAttribute("title")).toBe("Chats");
  });
});

describe("ThreadRow actions", () => {
  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  function renderRow(patch: Partial<ThreadSummary> = {}) {
    render(
      <ThreadRow
        thread={{ ...thread, tab: "done", agent_state: "done", section: "active", ...patch }}
        snoozed={patch.section === "snoozed"}
        host={host}
        selected
        tabStop
        onOpen={vi.fn()}
      />,
    );
  }

  it("keeps buttons out of the option", () => {
    renderRow();
    const option = screen.getByRole("option");
    expect(option.querySelector("button")).toBeNull();
    expect(screen.getByRole("button", { name: /Actions for/ }).tabIndex).toBe(0);
  });

  it("offers Settle on hover for an active thread", async () => {
    renderRow();
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Settle Fix the flaky auth test" }));
    });
    expect(actions.settleThread).toHaveBeenCalledWith("th_1");
  });

  describe("clicked quickly in one place, as the next row moves up", () => {
    /** Clicks what is there at each of these times, in ms; every row acted on gives way. */
    async function clicks(times: number[]): Promise<string[]> {
      const onOpen = vi.fn();
      const row = (index: number) => (
        <ThreadRow
          key={index}
          thread={{
            ...thread,
            thread_id: `row_${index}`,
            tab: "done",
            agent_state: "done",
            section: "active",
          }}
          host={host}
          selected={false}
          onOpen={onOpen}
        />
      );
      const settled = () => (actions.settleThread.mock.calls as unknown[][]).map(([id]) => id);
      const view = render(row(0));
      for (const at of times) {
        await act(async () => {
          const button = screen.getByRole("button", { name: /^Settle / });
          const event = createEvent.click(button, { detail: 1, clientX: 190, clientY: 45 });
          Object.defineProperty(event, "timeStamp", { value: at });
          fireEvent(button, event);
        });
        view.rerender(row(settled().length));
      }
      expect(onOpen).not.toHaveBeenCalled();
      return settled() as string[];
    }

    it("settles one thread for a double click", async () => {
      expect(await clicks([10_000, 10_150])).toEqual(["row_0"]);
    });

    it("settles one for every click that somebody can have aimed", async () => {
      expect(await clicks([20_000, 20_320, 20_640, 20_960])).toHaveLength(4);
    });

    it("holds back one click of a faster run, and none after it", async () => {
      expect(await clicks([30_000, 30_150, 30_300, 30_450, 30_600])).toHaveLength(4);
    });

    it("lets a double click on what stands there instead through to nothing", async () => {
      expect(await clicks([40_000])).toEqual(["row_0"]);
      const under = vi.fn();
      const other = document.createElement("button");
      other.addEventListener("click", under);
      document.body.append(other);
      const click = (at: number) => {
        const event = createEvent.click(other, { detail: 2, clientX: 192, clientY: 45 });
        Object.defineProperty(event, "timeStamp", { value: at });
        fireEvent(other, event);
      };
      click(40_120);
      expect(under).not.toHaveBeenCalled();
      click(41_000);
      expect(under).toHaveBeenCalledTimes(1);
      other.remove();
    });
  });

  it("offers Un-settle on a settled thread and Wake on a snoozed one", async () => {
    renderRow({ settled_override: "settled", section: "settled" });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Un-settle Fix the flaky auth test" }));
    });
    expect(actions.unsettleThread).toHaveBeenCalledWith("th_1");
    cleanup();
    renderRow({ snoozed_until: "2999-01-01T00:00:00Z", section: "snoozed" });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Wake Fix the flaky auth test" }));
    });
    expect(actions.wakeThread).toHaveBeenCalledWith("th_1");
  });

  it("marks a pinned row with a pin", () => {
    renderRow({ pinned: true, section: "pinned" });
    expect(screen.getByRole("img", { name: "Pinned" })).toBeTruthy();
  });

  it("opens the row menu from the keyboard's context menu key and runs an item", async () => {
    renderRow();
    const option = screen.getByRole("option");
    option.focus();
    await act(async () => {
      // Browsers turn Shift+F10 and the menu key into a contextmenu event on the focused element.
      fireEvent.contextMenu(option);
    });
    expect(screen.queryByRole("menuitem", { name: /Acknowledge/ })).toBeNull();
    const item = screen.getByRole("menuitem", { name: /Settle thread/ });
    expect(item.getAttribute("aria-keyshortcuts")).toMatch(/Shift\+S$/);
    await act(async () => {
      fireEvent.click(item);
    });
    expect(actions.settleThread).toHaveBeenCalledWith("th_1");
  });
});

describe("ThreadRow on a daemon with thread lifecycle", () => {
  let restorePhone: (() => void) | null = null;
  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
    restorePhone?.();
    restorePhone = null;
    store.setState({ ...getState(), threadLifecycle: 1 });
  });

  function phone(matches: boolean) {
    const original = window.matchMedia;
    Object.defineProperty(window, "matchMedia", {
      writable: true,
      value: (query: string) => ({
        matches: matches && query === "(max-width: 639px)",
        media: query,
        onchange: null,
        addListener: () => undefined,
        removeListener: () => undefined,
        addEventListener: () => undefined,
        removeEventListener: () => undefined,
        dispatchEvent: () => false,
      }),
    });
    restorePhone = () =>
      Object.defineProperty(window, "matchMedia", { writable: true, value: original });
  }

  function renderRow(patch: Partial<ThreadSummary>, lifecycle = 3) {
    store.setState({ ...getState(), threadLifecycle: lifecycle });
    render(
      <ThreadRow
        thread={{
          ...thread,
          tab: "done",
          agent_state: "done",
          section: "active",
          needs_attention: false,
          pending_guest_requests: 0,
          ...patch,
        }}
        host={host}
        selected
        tabStop
        onOpen={vi.fn()}
      />,
    );
  }

  it.each(["departing", "departed"] as const)(
    "disables source pin and group actions when %s",
    async (state) => {
      const initial = getState();
      store.setState({ ...initial, focus: "local", threadGroups: true });
      try {
        renderRow({
          pinned: state === "departed",
          computer_move: {
            id: "move",
            name: "Studio",
            computer: "studio",
            project_id: "repo",
            phase: state === "departed" ? { state, thread_id: "next" } : { state },
          },
        });
        await act(async () => {
          fireEvent.contextMenu(screen.getByRole("option"));
        });
        for (const name of [/pin thread/i, /Add to group/]) {
          expect(screen.getByRole("menuitem", { name }).getAttribute("aria-disabled")).toBe("true");
        }
      } finally {
        cleanup();
        store.setState(initial);
      }
    },
  );

  it("has no hover Settle on a working row, but its menu still offers Settle", async () => {
    renderRow({ working: true, section: "working", agent_state: "thinking" });
    expect(screen.queryByRole("button", { name: "Settle Fix the flaky auth test" })).toBeNull();
    await act(async () => {
      fireEvent.contextMenu(screen.getByRole("option"));
    });
    expect(screen.getByRole("menuitem", { name: /Settle thread/ })).toBeTruthy();
  });

  it("on a phone, shows one disabled Snooze row and no empty Snooze heading when snoozing is refused", async () => {
    phone(true);
    renderRow({ pending_guest_requests: 1 });
    await act(async () => {
      fireEvent.contextMenu(screen.getByRole("option"));
    });
    // The only "Snooze" is the disabled row: no heading with nothing under it.
    const words = screen.getAllByText("Snooze");
    expect(words).toHaveLength(1);
    const row = words[0]?.closest('[role="menuitem"]');
    expect(row?.hasAttribute("data-disabled")).toBe(true);
    expect(screen.queryByRole("menuitem", { name: /In 1 hour/ })).toBeNull();
  });

  it("on a phone, lists the snooze choices under their heading when snoozing is allowed", async () => {
    phone(true);
    renderRow({});
    await act(async () => {
      fireEvent.contextMenu(screen.getByRole("option"));
    });
    const heading = screen.getByText("Snooze");
    expect(heading.closest('[role="menuitem"]')).toBeNull();
    expect(screen.getByRole("menuitem", { name: /In 1 hour/ })).toBeTruthy();
  });

  it("ends the snooze choices with Custom…, which opens the Custom snooze dialog", async () => {
    phone(true);
    seenCustomSnooze.length = 0;
    renderRow({});
    render(<CustomSnoozeProbe />);
    await act(async () => {
      fireEvent.contextMenu(screen.getByRole("option"));
    });
    const custom = screen.getByRole("menuitem", { name: "Custom…" });
    await act(async () => {
      fireEvent.click(custom);
    });
    expect(seenCustomSnooze.at(-1)).toEqual([thread.thread_id]);
    act(() => closeCustomSnooze());
  });

  it("offers Arrange threads… on a phone, which opens the sheet", async () => {
    phone(true);
    seenArrange.length = 0;
    renderRow({});
    render(<ArrangeProbe />);
    await act(async () => {
      fireEvent.contextMenu(screen.getByRole("option"));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("menuitem", { name: "Arrange threads…" }));
    });
    expect(seenArrange.at(-1)).toBe(true);
    act(() => closeArrange());
  });

  it("asks for an update instead of offering Arrange on a daemon without the one-request drop", async () => {
    phone(true);
    renderRow({}, 2);
    await act(async () => {
      fireEvent.contextMenu(screen.getByRole("option"));
    });
    expect(screen.queryByRole("menuitem", { name: "Arrange threads…" })).toBeNull();
    expect(
      screen.getByText("Update rein on this machine to drag and reorder threads."),
    ).toBeTruthy();
    // The rest of the lifecycle menu still works there.
    expect(screen.getByRole("menuitem", { name: /^Settle/ })).toBeTruthy();
  });
});
