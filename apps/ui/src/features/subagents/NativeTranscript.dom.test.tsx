// @vitest-environment jsdom

import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

import type { NativeSubagent, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { createThreadLog, type ThreadLog } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";

import { hoverFacts } from "./SubagentHoverCard";
import { SubagentsPanel } from "./SubagentsPanel";
import { useNativeTranscript } from "./subagentActions";
import { rowFromNative } from "./subagentRows";
import { subagentStore } from "./subagentStore";

await ensureNamespaces(["thread"]);

const { request, client } = vi.hoisted(() => {
  const request = vi.fn();
  // One connection, and the number of the computer it reached.
  return { request, client: { request, computer: 1 } };
});
vi.mock("@/lib/store/appStore", async (original) => {
  const actual = await original<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    threadTarget: (id: string) => ({ key: null, threadId: id, client }),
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
});

const thread = {
  thread_id: "thr_tx",
  host: "host_atlas",
  harness: "claude_code",
  title: "Build the landing page",
  workspace_path: "/home/you/site",
  agent_state: "thinking",
  active_turn_id: "turn_1",
  waits: [],
} as unknown as ThreadSummary;

function native(overrides: Partial<NativeSubagent> & Pick<NativeSubagent, "task_id" | "title">) {
  return {
    tool_call_id: null,
    prompt: "Write index.html with a hero",
    agent_type: "general-purpose",
    model: "claude-opus-5-5",
    status: "running",
    background: false,
    depth: 1,
    parent_task_id: null,
    started_at: new Date(Date.now() - 60_000).toISOString(),
    finished_at: null,
    activity: "Writing index.html",
    tool_uses: 3,
    tokens: 12_000,
    summary: null,
    harness: "claude_code",
    session_id: "sess-1",
    ...overrides,
  } satisfies NativeSubagent;
}

function seed(subagents: NativeSubagent[]): void {
  const log: ThreadLog = createThreadLog();
  log.loaded = true;
  log.turns.push({
    id: "turn_1",
    startedAt: new Date().toISOString(),
    status: "running",
    items: subagents.map((subagent) => ({
      kind: "native_subagent" as const,
      itemId: `native:${subagent.task_id}`,
      subagent,
    })),
    usage: null,
    changes: null,
  });
  store.setState({
    ...getState(),
    threads: { [thread.thread_id]: thread },
    logs: { [thread.thread_id]: log },
  });
  subagentStore.setState({
    ...subagentStore.getState(),
    byThread: { [thread.thread_id]: { views: {}, loading: false, loaded: true, error: null } },
  });
}

describe("a harness subagent's transcript (ADR-156)", () => {
  it("opens from the row's details and reads the harness's record", async () => {
    seed([native({ task_id: "a1", title: "Write index.html" })]);
    request.mockImplementation(async () => ({
      type: "native_subagent_transcript",
      transcript: {
        task_id: "a1",
        found: true,
        truncated: false,
        entries: [
          {
            item: {
              kind: "message",
              item_id: "m1",
              role: "user",
              text: "Write index.html with a hero",
              attachments: [],
            },
            at: null,
          },
          {
            item: {
              kind: "tool_call",
              item_id: "t1",
              tool_call: {
                tool_call_id: "t1",
                name: "Write",
                status: "completed",
                summary: "index.html",
                input: null,
                output: null,
                started_at: new Date().toISOString(),
                completed_at: new Date().toISOString(),
              },
            },
            at: null,
          },
          {
            item: {
              kind: "message",
              item_id: "m2",
              role: "assistant",
              text: "Wrote **index.html**.",
              attachments: [],
            },
            at: null,
          },
        ],
      },
    }));
    render(<SubagentsPanel thread={thread} />);
    fireEvent.click(screen.getByRole("button", { name: /Open transcript/ }));
    const body = await screen.findByTestId("native-transcript");
    await waitFor(() => expect(body.textContent).toContain("Wrote index.html."));
    expect(body.textContent).toContain("Write index.html with a hero");
    expect(body.textContent).toContain("index.html");
    expect(request).toHaveBeenCalledWith({
      type: "subagent",
      request: {
        type: "get_native_subagent_transcript",
        thread_id: thread.thread_id,
        task_id: "a1",
      },
    });
    fireEvent.click(screen.getByRole("button", { name: /Subagents/ }));
    expect(screen.queryByTestId("native-transcript")).toBeNull();
  });

  it("says an entry is hidden when the daemon withheld it (GPT P0 r5)", async () => {
    seed([native({ task_id: "w1", title: "Deploy" })]);
    request.mockResolvedValue({
      type: "native_subagent_transcript",
      transcript: {
        task_id: "w1",
        found: true,
        truncated: false,
        entries: [
          {
            item: {
              kind: "message",
              item_id: "m1",
              role: "assistant",
              text: "the key is [redacted]",
              attachments: [],
            },
            at: null,
          },
          {
            item: { kind: "message", item_id: "t2", role: "assistant", text: "", attachments: [] },
            at: null,
            withheld: true,
          },
        ],
        cursor: 10,
        partial: false,
      },
    });
    render(<SubagentsPanel thread={thread} />);
    fireEvent.click(screen.getByRole("button", { name: /Open transcript/ }));
    const body = await screen.findByTestId("native-transcript");
    await waitFor(() => expect(body.textContent).toContain("the key is [redacted]"));
    expect(
      screen.getByText("Hidden: this step may hold a secret that is no longer masked."),
    ).toBeTruthy();
  });

  it("asks from the start again when another computer answers there", async () => {
    vi.useFakeTimers();
    try {
      const subagent = native({ task_id: "c1", title: "Cursor" });
      request.mockResolvedValue({
        type: "native_subagent_transcript",
        transcript: { task_id: "c1", found: true, truncated: false, entries: [], cursor: 7 },
      });
      const asked = () => request.mock.calls.at(-1)?.[0].request;
      const view = renderHook(() => useNativeTranscript("thr_tx", subagent, true));
      await act(async () => void (await vi.advanceTimersByTimeAsync(0)));
      await act(async () => void (await vi.advanceTimersByTimeAsync(2_000)));
      expect(asked()).toMatchObject({ after: 7 });
      client.computer = 2;
      await act(async () => void (await vi.advanceTimersByTimeAsync(2_000)));
      expect(asked()).not.toHaveProperty("after");
      view.unmount();
    } finally {
      client.computer = 1;
      vi.useRealTimers();
    }
  });

  it("says so when the harness no longer has the record", async () => {
    seed([
      native({
        task_id: "old",
        title: "Old work",
        status: "completed",
        finished_at: new Date().toISOString(),
        summary: "Done long ago.",
      }),
    ]);
    request.mockResolvedValue({
      type: "native_subagent_transcript",
      transcript: {
        task_id: "old",
        found: false,
        truncated: false,
        entries: [],
        cursor: 0,
        partial: false,
      },
    });
    render(<SubagentsPanel thread={thread} />);
    fireEvent.click(screen.getByRole("button", { name: /Open transcript/ }));
    expect(
      await screen.findByText("The harness no longer has this subagent’s transcript."),
    ).toBeTruthy();
    expect(screen.getByText("Done long ago.")).toBeTruthy();
  });
});

describe("a subagent row", () => {
  it("stops a live subagent from its own row, once at a time", async () => {
    seed([native({ task_id: "live", title: "Write index.html" })]);
    request.mockResolvedValue({ type: "ack" });
    render(<SubagentsPanel thread={thread} />);
    const stop = screen.getByRole("button", { name: "Stop Write index.html" });
    fireEvent.click(stop);
    expect(request).toHaveBeenCalledWith({
      type: "subagent",
      request: { type: "stop_native_subagent", thread_id: thread.thread_id, task_id: "live" },
    });
    await waitFor(() => expect(subagentStore.getState().cancelling).toBeNull());
  });

  it("has no stop once it finished", () => {
    seed([
      native({
        task_id: "done",
        title: "Collect the copy",
        status: "completed",
        finished_at: new Date().toISOString(),
      }),
    ]);
    render(<SubagentsPanel thread={thread} />);
    expect(screen.queryByRole("button", { name: /^Stop / })).toBeNull();
  });

  it("describes itself on hover: task, activity while live, report when done", () => {
    const live = rowFromNative(native({ task_id: "x", title: "Live" }), thread);
    expect(hoverFacts(live, "claude_code")).toMatchObject({
      task: "Write index.html with a hero",
      activity: "Writing index.html",
      report: null,
      tokens: 12_000,
      toolUses: 3,
    });
    const done = rowFromNative(
      native({
        task_id: "y",
        title: "Done",
        status: "completed",
        finished_at: new Date().toISOString(),
        summary: "All   done\nhere.",
      }),
      thread,
    );
    expect(hoverFacts(done, "claude_code")).toMatchObject({
      activity: null,
      report: "All done here.",
    });
  });
});
