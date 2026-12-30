// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { Profiler } from "react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { Sidebar } from "@/components/shell/Sidebar";
import { closeThreadFind, openThreadFind, revealToolForFind } from "@/features/threadFind/store";
import type { Event, ThreadSummary } from "@/gen";
import { ReinClient } from "@/lib/client/client";
import type { TransportHandlers } from "@/lib/client/types";
import { ensureNamespaces } from "@/lib/i18n";
import { applyEvent, getState, store, useApp } from "@/lib/store/appStore";
import { createThreadLog, foldEvents } from "@/lib/store/projection";
import { setThreadToolCallMode } from "@/lib/toolCallMode";
import { longThreadEvents } from "@/test/longThread";
import { installPopupStubs } from "@/test/popups";
import { ThreadStream } from "./ThreadStream";
import { resetOpenRows } from "./ToolCard";

await ensureNamespaces(["composer", "ide", "thread"]);

/** Calls that each mark one render of a tool row and of a turn. */
const counts = vi.hoisted(() => ({ toolLabels: 0, turnRenders: 0 }));
vi.mock("./toolPresentation", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./toolPresentation")>();
  return {
    ...actual,
    toolLabel: (name: string) => {
      counts.toolLabels += 1;
      return actual.toolLabel(name);
    },
  };
});
vi.mock("@/features/threadFind/store", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/features/threadFind/store")>();
  return {
    ...actual,
    // Read once by each turn as it renders.
    useRevealedTool: (threadId: string) => {
      counts.turnRenders += 1;
      return actual.useRevealedTool(threadId);
    },
  };
});

/** Every message body the stream draws, by its text at the time. */
const drawn: string[] = [];
vi.mock("./Markdown", () => ({
  Markdown: ({ text }: { text: string }) => {
    drawn.push(text);
    return <div>{text}</div>;
  },
}));

function summary(threadId: string, title: string): ThreadSummary {
  return {
    thread_id: threadId,
    parent_thread_id: null,
    host: "host_local",
    harness: "claude_code",
    title,
    model: "default",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "working",
    working: true,
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-11-20T10:00:00Z",
    agent_state: "thinking",
    needs_attention: false,
    unread: false,
    workspace_path: "/home/me/project",
    queued_count: 0,
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
      generation_ms: 0,
      tps: 0,
    },
  } as unknown as ThreadSummary;
}

/** Stable, as ThreadPane's `requestComposerFocus` is. */
const noop = () => {};

function Stream({ threadId }: { threadId: string }) {
  const log = useApp((state) => state.logs[threadId]);
  const thread = useApp((state) => state.threads[threadId]);
  if (!log || !thread) return null;
  return (
    <ThreadStream
      threadId={threadId}
      summary={thread}
      turns={log.turns}
      pending={log.pending}
      onReply={noop}
    />
  );
}

let seq = 1_000;
function deliver(event: Event): void {
  seq += 1;
  store.setState(applyEvent(getState(), { seq, event, replayed: false }));
}

function delta(threadId: string, turnId: string, text: string): Event {
  return { type: "message_delta", thread_id: threadId, turn_id: turnId, item_id: "live", text };
}

const initial = getState();
beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
  resetOpenRows();
  closeThreadFind();
  setThreadToolCallMode("a", null);
});

/**
 * Render budget (ADR-114): a streamed token redraws the turn it lands in and
 * nothing else. Not the sidebar, not the other turns, not for another thread.
 */
describe("streaming render budget", () => {
  it("ignores an error-only connection update while online", () => {
    const connection = { ...initial.connection, status: "online" as const };
    store.setState({ ...initial, connection });
    let commits = 0;
    render(
      <Profiler id="sidebar" onRender={() => (commits += 1)}>
        <Sidebar />
      </Profiler>,
    );
    commits = 0;
    act(() =>
      store.setState({
        ...getState(),
        connection: { ...connection, error: { code: "internal", message: "detail", hint: null } },
      }),
    );
    expect(commits).toBe(0);
  });

  it("redraws only the streaming turn, and never the sidebar", () => {
    const history = foldEvents(
      createThreadLog(),
      longThreadEvents("a", { turns: 3, deltasPerTurn: 4, toolsPerTurn: 0 }),
    );
    store.setState({
      ...getState(),
      threads: { a: summary("a", "Streaming thread"), b: summary("b", "Other thread") },
      logs: {
        a: { ...history, loaded: true },
        b: { ...createThreadLog(), loaded: true },
      },
      ui: { ...getState().ui, route: { kind: "thread", threadId: "a" } },
    });

    // Use the transport callbacks too. A status publication bypasses the
    // store's batched fold and used to redraw the sidebar on every frame.
    let socket: TransportHandlers;
    const client = new ReinClient({
      transportFactory: () => ({
        kind: "mock",
        connect(handlers) {
          socket = handlers;
        },
        send() {},
        close() {},
      }),
    });
    client.start();
    client.onStatus((connection) => store.setState({ ...getState(), connection }));
    client.onEvent(({ event }) => deliver(event));
    let sidebarCommits = 0;
    render(
      <>
        <Profiler id="sidebar" onRender={() => (sidebarCommits += 1)}>
          <Sidebar />
        </Profiler>
        <Stream threadId="a" />
      </>,
    );
    act(() => {
      deliver({
        type: "turn_started",
        thread_id: "a",
        turn_id: "turn_live",
        started_at: "2026-11-20T10:00:00Z",
      });
      deliver(delta("a", "turn_live", "Hello"));
    });

    sidebarCommits = 0;
    drawn.length = 0;
    for (let index = 0; index < 20; index += 1) {
      act(() => {
        socket.onMessage(
          JSON.stringify({
            kind: "event",
            seq: index + 1,
            event: delta("a", "turn_live", ` ${index}`),
          }),
        );
        deliver(delta("b", "turn_b", ` ${index}`));
      });
    }

    for (let index = 0; index < 100; index++) {
      act(() => socket.onBinary?.(new ArrayBuffer(8)));
    }
    cleanup();
    client.stop();
    expect(sidebarCommits).toBe(0);
    // One redraw per token, of the live reply only (its paced reveal may show
    // a prefix): no earlier reply's body ("word0 word1 …") was drawn again.
    expect(drawn).toHaveLength(20);
    const live = getState().logs.a?.turns.at(-1)?.items.at(-1);
    const liveText = live?.kind === "message" ? live.text : "";
    expect(liveText.startsWith("Hello 0 1")).toBe(true);
    expect(drawn.filter((text) => !liveText.startsWith(text))).toEqual([]);
  });

  it("leaves the thread map alone for a token, and changes it when the row would", () => {
    store.setState({
      ...getState(),
      threads: { a: summary("a", "Streaming thread") },
      logs: { a: { ...createThreadLog(), loaded: true } },
    });
    const before = getState().threads;
    deliver(delta("a", "turn_live", "token"));
    expect(getState().threads).toBe(before);
    deliver({ type: "agent_state_changed", thread_id: "a", state: "awaiting_approval" } as Event);
    expect(getState().threads).not.toBe(before);
    expect(getState().threads.a?.agent_state).toBe("awaiting_approval");
  });

  it("redraws only the changed item of a long running turn, not its earlier replies and tools", () => {
    store.setState({
      ...getState(),
      threads: { a: summary("a", "Long turn") },
      logs: { a: { ...createThreadLog(), loaded: true } },
      ui: { ...getState().ui, route: { kind: "thread", threadId: "a" } },
    });
    deliver({
      type: "turn_started",
      thread_id: "a",
      turn_id: "turn_live",
      started_at: "2026-11-20T10:00:00Z",
    });
    // A long agentic turn: 100 interim replies, each followed by a tool call.
    for (let index = 0; index < 100; index += 1) {
      deliver({
        type: "item_completed",
        thread_id: "a",
        turn_id: "turn_live",
        item: {
          kind: "message",
          item_id: `step_${index}`,
          role: "assistant",
          text: `Step ${index} done.`,
          attachments: [],
        },
      });
      deliver({
        type: "tool_call",
        thread_id: "a",
        turn_id: "turn_live",
        tool_call: {
          tool_call_id: `call_${index}`,
          name: "Bash",
          status: "completed",
          summary: `cargo test ${index}`,
          input: { command: `cargo test ${index}` },
          output: "ok",
          started_at: "2026-11-20T10:00:00Z",
          completed_at: "2026-11-20T10:00:01Z",
        },
      } as Event);
    }
    deliver(delta("a", "turn_live", "Hello"));
    render(<Stream threadId="a" />);

    drawn.length = 0;
    counts.toolLabels = 0;
    for (let index = 0; index < 20; index += 1) {
      act(() => deliver(delta("a", "turn_live", ` ${index}`)));
    }
    // One body per token, the live reply's; no tool row drew again.
    expect(drawn).toHaveLength(20);
    expect(drawn.filter((text) => text.startsWith("Step "))).toEqual([]);
    expect(counts.toolLabels).toBe(0);
  });

  it("redraws only the running turn when the agent's state changes", () => {
    const history = foldEvents(
      createThreadLog(),
      longThreadEvents("a", { turns: 3, deltasPerTurn: 4, toolsPerTurn: 2 }),
    );
    store.setState({
      ...getState(),
      threads: { a: summary("a", "State flips") },
      logs: { a: { ...history, loaded: true } },
      ui: { ...getState().ui, route: { kind: "thread", threadId: "a" } },
    });
    deliver({
      type: "turn_started",
      thread_id: "a",
      turn_id: "turn_live",
      started_at: "2026-11-20T10:00:00Z",
    });
    deliver(delta("a", "turn_live", "Working on it"));
    render(<Stream threadId="a" />);
    const shown = getState().logs.a?.turns.length ?? 0;
    expect(shown).toBeGreaterThan(3);

    counts.turnRenders = 0;
    const states = ["reading", "editing", "running_tool", "thinking", "searching"] as const;
    for (let index = 0; index < 10; index += 1) {
      act(() =>
        deliver({
          type: "agent_state_changed",
          thread_id: "a",
          state: states[index % states.length],
        } as Event),
      );
    }
    // Ten state changes, each redrawing the one turn with a live line.
    expect(counts.turnRenders).toBe(10);
  });
});

/** A tool call event for thread "a"'s live turn. */
function toolCall(id: string, extra: Record<string, unknown> = {}): Event {
  return {
    type: "tool_call",
    thread_id: "a",
    turn_id: "turn_live",
    tool_call: {
      tool_call_id: id,
      name: "Read",
      status: "completed",
      summary: `Read ${id}.ts`,
      input: { path: `/work/${id}.ts` },
      output: `output of ${id}`,
      started_at: "2026-11-20T10:00:00Z",
      completed_at: "2026-11-20T10:00:01Z",
      ...extra,
    },
  } as Event;
}

/** Thread "a" with one running turn: a reply, a run of tool calls, a reply. */
function toolTurn(calls: Event[]): void {
  store.setState({
    ...getState(),
    threads: { a: summary("a", "Tools") },
    logs: { a: { ...createThreadLog(), loaded: true } },
    ui: { ...getState().ui, route: { kind: "thread", threadId: "a" } },
  });
  deliver({
    type: "turn_started",
    thread_id: "a",
    turn_id: "turn_live",
    started_at: "2026-11-20T10:00:00Z",
  });
  deliver({
    type: "item_completed",
    thread_id: "a",
    turn_id: "turn_live",
    item: { kind: "message", item_id: "m1", role: "assistant", text: "Looking.", attachments: [] },
  } as Event);
  for (const call of calls) deliver(call);
  deliver(delta("a", "turn_live", "Still going"));
}

/** The memo on rows and turns keeps nothing stale that an event changed. */
describe("memoised rows still update", () => {
  it("shows a late tool result in a folded group", () => {
    toolTurn([
      toolCall("call_1"),
      toolCall("call_2", { status: "running", output: null, completed_at: null }),
    ]);
    render(<Stream threadId="a" />);
    fireEvent.click(screen.getByRole("button", { name: /^2 tool calls/ }));
    fireEvent.click(screen.getByRole("button", { name: /Read call_2\.ts/ }));
    const detail = screen.getByRole("region", { name: /Read call_2\.ts/ });
    expect(detail.textContent).not.toContain("late output");

    act(() => deliver(toolCall("call_2", { output: "late output" })));
    expect(screen.getByRole("region", { name: /Read call_2\.ts/ }).textContent).toContain(
      "late output",
    );
  });

  it("hides and shows tool calls when the thread's tool-call mode changes", () => {
    toolTurn([toolCall("call_1"), toolCall("call_2")]);
    const { container } = render(<Stream threadId="a" />);
    expect(container.textContent).toContain("2 tool calls");
    act(() => setThreadToolCallMode("a", "hide-all"));
    expect(container.textContent).not.toContain("tool calls");
    act(() => setThreadToolCallMode("a", "all"));
    expect(container.textContent).toContain("2 tool calls");
  });

  it("shows the call find reveals in a group whose calls changed after it drew", () => {
    toolTurn([toolCall("call_1")]);
    setThreadToolCallMode("a", "hide-all");
    const { container } = render(<Stream threadId="a" />);
    expect(container.textContent).not.toContain("needle");
    // The group gets a new array of calls, then find reveals the new one.
    act(() => deliver(toolCall("call_2", { summary: "Read needle.ts", output: "the needle" })));
    expect(container.textContent).not.toContain("needle");
    act(() => {
      openThreadFind("a", "needle");
      revealToolForFind("call_2");
    });
    expect(container.textContent).toContain("needle");
  });
});
