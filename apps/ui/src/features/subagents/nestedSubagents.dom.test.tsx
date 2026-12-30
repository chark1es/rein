// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import { PhonePanelSheet } from "@/components/panel/PhonePanelSheet";
import { ApprovalCard } from "@/components/thread/ApprovalCard";
import type { NativeSubagent, SubagentView, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { scopedThreadId } from "@/lib/store/machines";
import { createThreadLog, type ThreadLog } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";

import { SubagentsPanel } from "./SubagentsPanel";
import { focusSubagent, subagentStore } from "./subagentStore";

await ensureNamespaces(["thread"]);

const request = vi.hoisted(() => vi.fn());
const openThread = vi.hoisted(() => vi.fn());
// One client for every call: the devices store reads it as a snapshot.
const client = vi.hoisted(() => ({ request, onDevicesChanged: () => () => undefined }));
vi.mock("@/lib/store/appStore", async (original) => {
  const actual = await original<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    openThread,
    getClient: () => client,
    threadTarget: (id: string) => ({ key: null, threadId: id, client: { request } }),
  };
});

const initial = getState();
const initialSubagents = subagentStore.getState();

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
  subagentStore.setState(initialSubagents);
  request.mockReset();
  openThread.mockReset();
});

const thread = {
  thread_id: "thr_parent",
  host: "host_laptop",
  harness: "claude_code",
  title: "Ship the release",
  workspace_path: "/home/you/api",
  agent_state: "thinking",
  active_turn_id: "turn_1",
  waits: [],
} as unknown as ThreadSummary;

function view(overrides: Partial<SubagentView> = {}): SubagentView {
  return {
    subagent_id: "sa_remote",
    parent_thread_id: thread.thread_id,
    child_thread_id: "thr_child",
    task: "Run the GPU benchmarks",
    harness: "claude_code",
    host: "host_studio",
    model: "claude-opus-5-5",
    isolation: "shared",
    workspace_path: "/Users/you/api",
    branch: null,
    depth: 1,
    state: "running",
    agent_state: "thinking",
    progress: {
      turns_started: 1,
      turns_completed: 0,
      tokens: 1_000,
      elapsed_ms: 5_000,
      current: "working",
    },
    budget: { max_turns: 20, max_wall_time_secs: 900, max_tokens: 50_000 },
    context: { kind: "none" },
    credential: { label: "Studio's sign-in", shared_with_parent: false },
    created_at: new Date(Date.now() - 60_000).toISOString(),
    started_at: new Date(Date.now() - 60_000).toISOString(),
    finished_at: null,
    result: null,
    ...overrides,
  };
}

function native(overrides: Partial<NativeSubagent> = {}): NativeSubagent {
  return {
    task_id: "agent_1",
    tool_call_id: null,
    title: "Profile the kernels",
    prompt: null,
    agent_type: "Explore",
    model: null,
    status: "running",
    background: false,
    depth: 1,
    parent_task_id: null,
    started_at: new Date(Date.now() - 30_000).toISOString(),
    finished_at: null,
    activity: null,
    tool_uses: 1,
    tokens: 500,
    summary: null,
    harness: "claude_code",
    ...overrides,
  };
}

/** A child on Studio running a harness subagent and a rein subagent of its own. */
function remoteWithNested(overrides: Partial<SubagentView> = {}): SubagentView {
  return view({
    remote: {
      machine_id: "m_studio",
      machine_name: "Studio",
      reachable: true,
      last_seen: new Date().toISOString(),
      native_subagents: [native()],
      subagents: [
        view({
          subagent_id: "sa_grandchild",
          parent_thread_id: "thr_child",
          child_thread_id: "thr_grandchild",
          task: "Collect the traces",
          harness: "codex",
          depth: 1,
        }),
      ],
    },
    ...overrides,
  });
}

function loaded(items: ThreadLog["turns"][number]["items"]): ThreadLog {
  const log = createThreadLog();
  log.loaded = true;
  log.turns.push({
    id: "turn_1",
    startedAt: new Date().toISOString(),
    status: "running",
    items,
    usage: null,
    changes: null,
  });
  return log;
}

function seed(subagent: SubagentView, log: ThreadLog = loaded([])): void {
  store.setState({
    ...getState(),
    threads: { [thread.thread_id]: thread },
    logs: { [thread.thread_id]: log },
  });
  subagentStore.setState({
    ...subagentStore.getState(),
    byThread: {
      [thread.thread_id]: {
        views: { [subagent.subagent_id]: subagent },
        loading: false,
        loaded: true,
        error: null,
      },
    },
  });
}

describe("the subagents of a child on another computer", () => {
  it("nest under the child, on its computer", () => {
    seed(remoteWithNested());
    render(<SubagentsPanel thread={thread} />);
    const live = screen.getByTestId("subagents-active");
    const rows = [...live.querySelectorAll("[data-subagent-row]")].map((row) =>
      row.getAttribute("data-subagent-row"),
    );
    expect(rows[0]).toBe("sa:sa_remote");
    expect(rows).toContain("nested:sa_remote:native:agent_1");
    expect(rows).toContain("sa:sa_grandchild");
    const nested = live.querySelector('[data-subagent-row="nested:sa_remote:native:agent_1"]');
    expect(nested?.textContent).toContain("Profile the kernels");
    expect(nested?.textContent).toContain("Studio");
  });

  it("stop through the child, by their own ids", async () => {
    seed(remoteWithNested());
    request.mockResolvedValue({ type: "ack" });
    render(<SubagentsPanel thread={thread} />);
    fireEvent.click(screen.getByRole("button", { name: "Stop Profile the kernels" }));
    expect(request).toHaveBeenCalledWith({
      type: "subagent",
      request: { type: "stop_nested_subagent", subagent_id: "sa_remote", nested_id: "agent_1" },
    });
    await waitFor(() => expect(subagentStore.getState().cancelling).toBeNull());
    fireEvent.click(screen.getByRole("button", { name: "Stop Collect the traces" }));
    expect(request).toHaveBeenLastCalledWith({
      type: "subagent",
      request: {
        type: "stop_nested_subagent",
        subagent_id: "sa_remote",
        nested_id: "sa_grandchild",
      },
    });
    await waitFor(() => expect(subagentStore.getState().cancelling).toBeNull());
  });

  it("keep a background task working after the child answered, until it is reported stopped", () => {
    const ended = remoteWithNested({
      state: "completed",
      agent_state: "done",
      finished_at: new Date().toISOString(),
    });
    const remote = ended.remote;
    if (!remote) throw new Error("a remote child");
    // Its rein subagent finished; its harness's own still runs in the
    // background, after the child returned its answer.
    remote.subagents = (remote.subagents ?? []).map((child) => ({
      ...child,
      state: "completed",
      agent_state: "done",
      finished_at: new Date().toISOString(),
    }));
    seed(ended);
    const { unmount } = render(<SubagentsPanel thread={thread} />);
    const row = () =>
      document.querySelector('[data-subagent-row="nested:sa_remote:native:agent_1"]');
    expect(row()?.textContent).toContain("Running");
    expect(row()?.textContent).not.toContain("Stopped");
    unmount();

    // Its computer reports it stopped once it ends.
    remote.native_subagents = (remote.native_subagents ?? []).map((native) => ({
      ...native,
      status: "stopped",
      finished_at: new Date().toISOString(),
    }));
    seed(ended);
    render(<SubagentsPanel thread={thread} />);
    fireEvent.click(screen.getByRole("button", { name: /Finished · 3/ }));
    expect(row()?.textContent).toContain("Stopped");
  });

  it("are named on the parent's card when they ask", () => {
    seed(
      remoteWithNested({ state: "awaiting_approval", agent_state: "awaiting_approval" }),
      loaded([
        {
          kind: "approval",
          itemId: "approval:remote:cue_9",
          approvalId: "remote:cue_9",
          approvalKind: "command",
          prompt: "[Subagent] nsys profile ./bench",
          options: [],
          subagentId: "sa_remote",
          nativeSubagent: "sa_grandchild",
        },
      ]),
    );
    render(<ApprovalCard threadId={thread.thread_id} shortcuts={false} />);
    expect(screen.getByText("Asked by subagent “Collect the traces” on Studio")).toBeTruthy();
  });
});

describe("a follow-up to a finished subagent", () => {
  it("sends the message to the child and follows it again", async () => {
    const finished = view({
      subagent_id: "sa_local",
      host: "host_laptop",
      state: "completed",
      agent_state: "done",
      finished_at: new Date().toISOString(),
      result: {
        text: "Benchmarks are in.",
        usage: {} as never,
        files_changed: [],
        error: null,
      },
    });
    seed(finished);
    request.mockResolvedValue({
      type: "subagent",
      subagent: { ...finished, state: "running", finished_at: null, result: null },
    });
    render(<SubagentsPanel thread={thread} />);
    fireEvent.click(screen.getByRole("button", { name: /Finished · 1/ }));
    fireEvent.click(document.querySelector("[data-subagent-row] button") as HTMLElement);
    const box = await screen.findByLabelText("Follow up");
    fireEvent.change(box, { target: { value: "Now compare with last week" } });
    fireEvent.click(screen.getByRole("button", { name: "Send follow-up" }));
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith({
        type: "subagent",
        request: {
          type: "follow_up_subagent",
          subagent_id: "sa_local",
          message: "Now compare with last week",
        },
      }),
    );
    await waitFor(() =>
      expect(subagentStore.getState().byThread[thread.thread_id]?.views.sa_local?.state).toBe(
        "running",
      ),
    );
  });

  it("is not offered for a harness's own subagent, which says why", () => {
    const log = loaded([
      {
        kind: "native_subagent",
        itemId: "native:agent_9",
        subagent: native({
          task_id: "agent_9",
          title: "Summarise the logs",
          status: "completed",
          finished_at: new Date().toISOString(),
        }),
      },
    ]);
    store.setState({
      ...getState(),
      threads: { [thread.thread_id]: thread },
      logs: { [thread.thread_id]: log },
    });
    subagentStore.setState({
      ...subagentStore.getState(),
      byThread: {
        [thread.thread_id]: { views: {}, loading: false, loaded: true, error: null },
      },
    });
    render(<SubagentsPanel thread={thread} />);
    expect(document.querySelector("[data-subagent-follow-up]")).toBeNull();
    expect(document.querySelector("[data-subagent-no-follow-up]")?.textContent).toContain(
      "message the thread",
    );
  });
});

describe("the phone's subagent rows", () => {
  const renderSheet = () =>
    render(<PhonePanelSheet thread={thread} initialTab="subagents" onClose={() => undefined} />);

  it("open, stop or follow up as the desktop rows do", async () => {
    request.mockResolvedValue({ type: "ack" });
    seed(view({ subagent_id: "sa_live", task: "Run the GPU benchmarks" }));
    renderSheet();
    // A running child: open its thread, or stop it.
    expect(await screen.findByRole("button", { name: "Open thread" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Cancel subagent" }));
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith(
        expect.objectContaining({
          request: expect.objectContaining({ type: "cancel_subagent", subagent_id: "sa_live" }),
        }),
      ),
    );
    cleanup();
    // A finished one: open its thread, or send it a follow-up.
    seed(
      view({
        subagent_id: "sa_done",
        state: "completed",
        agent_state: "done",
        finished_at: new Date().toISOString(),
      }),
    );
    renderSheet();
    // Finished rows are folded under their count, as on the desktop.
    fireEvent.click(await screen.findByRole("button", { expanded: false, name: /Finished/ }));
    expect(await screen.findByRole("button", { name: "Open thread" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Cancel subagent" })).toBeNull();
    expect(document.querySelector("[data-subagent-follow-up]")).not.toBeNull();
  });

  it("stop a running harness subagent of the thread", async () => {
    request.mockResolvedValue({ type: "ack" });
    seed(
      view({ subagent_id: "sa_other", state: "completed", finished_at: new Date().toISOString() }),
      loaded([{ kind: "native_subagent", itemId: "native:agent_1", subagent: native() }]),
    );
    renderSheet();
    const stops = await screen.findAllByRole("button", { name: "Cancel subagent" });
    fireEvent.click(stops[0] as HTMLElement);
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith(
        expect.objectContaining({
          request: expect.objectContaining({ type: "stop_native_subagent", task_id: "agent_1" }),
        }),
      ),
    );
  });

  it("opens the transcript the timeline asked for", async () => {
    request.mockResolvedValue({
      type: "native_subagent_transcript",
      transcript: {
        task_id: "agent_1",
        entries: [],
        found: false,
        truncated: false,
        cursor: 0,
        partial: false,
      },
    });
    seed(
      view({ subagent_id: "sa_other", state: "completed", finished_at: new Date().toISOString() }),
      loaded([{ kind: "native_subagent", itemId: "native:agent_1", subagent: native() }]),
    );
    focusSubagent("native:agent_1", true);
    renderSheet();
    // The transcript view, in place of the list.
    expect(await screen.findByText(/has not written anything yet/)).toBeTruthy();
    expect(subagentStore.getState().focus).toBeNull();
  });
});

describe("a nested subagent's computer", () => {
  const studio = {
    machine_id: "m_studio",
    machine_name: "Studio",
    reachable: true,
    last_seen: new Date().toISOString(),
  };
  /** Connected to Studio in the background, with Laptop in front. */
  function connectStudio(): void {
    store.setState({
      ...getState(),
      hosts: { host_laptop: { host_id: "host_laptop", name: "Laptop" } as never },
      elsewhere: {
        "machine:m_studio": {
          localHostId: "host_studio",
          hosts: {},
          daemonHosts: [],
          daemonMachineId: "m_studio",
          connection: { status: "online" },
        } as never,
      },
    });
  }
  const sheet = () =>
    render(<PhonePanelSheet thread={thread} initialTab="subagents" onClose={() => undefined} />);
  /** The phone row titled `task`. */
  async function phoneRow(task: string): Promise<HTMLElement> {
    const title = await screen.findByText(task);
    const row = title.closest<HTMLElement>(".q-ph-node");
    if (!row) throw new Error(`no row for ${task}`);
    return row;
  }

  it("is its own remote machine for a local child's remote grandchild", async () => {
    // Laptop's child delegated to Studio: the grandchild runs on Studio.
    seed(
      view({
        subagent_id: "sa_local",
        host: "host_laptop",
        task: "Split the benchmark work",
        child_thread_id: "thr_local_child",
        nested: {
          native_subagents: [],
          subagents: [
            view({
              subagent_id: "sa_grandchild",
              parent_thread_id: "thr_local_child",
              child_thread_id: "thr_grandchild",
              task: "Collect the traces",
              host: "host_studio",
              remote: studio,
            }),
          ],
        },
      }),
    );
    connectStudio();
    sheet();
    const row = await phoneRow("Collect the traces");
    expect(row.textContent).toContain("Studio");
    expect(row.textContent).not.toContain("Laptop");
    fireEvent.click(within(row).getByRole("button", { name: "Open thread" }));
    expect(openThread).toHaveBeenCalledWith(scopedThreadId("machine:m_studio", "thr_grandchild"));
  });

  it("is the enclosing child's machine for a grandchild local to a remote child", async () => {
    seed(remoteWithNested());
    connectStudio();
    sheet();
    const row = await phoneRow("Collect the traces");
    expect(row.textContent).toContain("Studio");
    fireEvent.click(within(row).getByRole("button", { name: "Open thread" }));
    expect(openThread).toHaveBeenCalledWith(scopedThreadId("machine:m_studio", "thr_grandchild"));
  });

  it("opens a local child's local grandchild here", async () => {
    seed(
      view({
        subagent_id: "sa_local",
        host: "host_laptop",
        task: "Split the benchmark work",
        child_thread_id: "thr_local_child",
        nested: {
          native_subagents: [],
          subagents: [
            view({
              subagent_id: "sa_grandchild",
              parent_thread_id: "thr_local_child",
              child_thread_id: "thr_grandchild",
              task: "Collect the traces",
              host: "host_laptop",
            }),
          ],
        },
      }),
    );
    connectStudio();
    sheet();
    const row = await phoneRow("Collect the traces");
    expect(row.textContent).toContain("Laptop");
    fireEvent.click(within(row).getByRole("button", { name: "Open thread" }));
    expect(openThread).toHaveBeenCalledWith("thr_grandchild");
  });
});
