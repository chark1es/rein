// @vitest-environment jsdom

import { act, cleanup, render } from "@testing-library/react";
import { Profiler } from "react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import type { RowDragActions } from "@/components/inbox/ThreadRow";
import { type SectionDrag, ThreadRows } from "@/components/inbox/ThreadSections";
import { Sidebar } from "@/components/shell/Sidebar";
import type { Event, HostSummary, ThreadSummary } from "@/gen";
import { ReinClient } from "@/lib/client/client";
import type { TransportHandlers } from "@/lib/client/types";
import { applyEvent, emptySlice, getState, store } from "@/lib/store/appStore";
import { createThreadLog } from "@/lib/store/projection";
import { installPopupStubs } from "@/test/popups";

/**
 * Each row draws its load mark once per render, so counting the mark's
 * renders by row id counts the rows' renders.
 */
const rowRenders = new Map<string, number>();
vi.mock("@/features/hostLoad/RowLoadMark", () => ({
  RowLoadMark: ({ rowId }: { rowId: string }) => {
    rowRenders.set(rowId, (rowRenders.get(rowId) ?? 0) + 1);
    return null;
  },
}));

function summary(threadId: string, title: string, minute: number): ThreadSummary {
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
    section: "active",
    working: false,
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: `2026-11-20T10:${String(minute).padStart(2, "0")}:00Z`,
    agent_state: "idle",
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

let seq = 1_000;
function deliver(event: Event): void {
  seq += 1;
  store.setState(applyEvent(getState(), { seq, event, replayed: false }));
}

function delta(threadId: string, turnId: string, text: string): Event {
  return { type: "message_delta", thread_id: threadId, turn_id: turnId, item_id: "live", text };
}

const THREADS = ["a", "b", "c", "d", "e", "f"];

function seed(): void {
  const threads: Record<string, ThreadSummary> = {};
  const logs: Record<string, ReturnType<typeof createThreadLog>> = {};
  THREADS.forEach((id, index) => {
    threads[id] = summary(id, `Thread ${id}`, index);
    logs[id] = { ...createThreadLog(), loaded: true };
  });
  // Another computer with a thread of its own, streaming in the background.
  const other = emptySlice();
  store.setState({
    ...getState(),
    threads,
    logs,
    focus: "local",
    elsewhere: {
      "machine:b": {
        ...other,
        threads: { z: { ...summary("z", "Elsewhere", 30), host: "host_b" } },
        logs: { z: { ...createThreadLog(), loaded: true } },
        connection: { ...other.connection, status: "online" },
      },
    },
    ui: { ...getState().ui, route: { kind: "thread", threadId: "a" } },
  });
}

function statusOf(id: string): string | null {
  const row = document.querySelector(`[data-thread-id="${id}"]`)?.closest(".q-row");
  return row?.querySelector(".q-row-status")?.textContent ?? null;
}

function rendersOf(id: string): number {
  return rowRenders.get(id) ?? 0;
}

function totalRenders(): number {
  let total = 0;
  for (const count of rowRenders.values()) total += count;
  return total;
}

const initial = getState();
beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  store.setState(initial);
  rowRenders.clear();
});

/**
 * Render budget (ADR-114): a sidebar row redraws when its own thread's row
 * changes, and for nothing else.
 */
describe("thread row render budget", () => {
  it("draws no row for 20 tokens, 100 terminal chunks and a background computer's stream", () => {
    seed();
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
      <Profiler id="sidebar" onRender={() => (sidebarCommits += 1)}>
        <Sidebar />
      </Profiler>,
    );
    // Every listed row drew once.
    expect(rendersOf("a")).toBeGreaterThan(0);
    act(() => {
      deliver({
        type: "turn_started",
        thread_id: "a",
        turn_id: "turn_live",
        started_at: "2026-11-20T10:00:00Z",
      });
    });

    rowRenders.clear();
    sidebarCommits = 0;
    for (let index = 0; index < 20; index += 1) {
      act(() => {
        socket.onMessage(
          JSON.stringify({
            kind: "event",
            seq: index + 1,
            event: delta("a", "turn_live", ` ${index}`),
          }),
        );
        // The computer in the back streams into its own log: its slice
        // changes, its thread list does not.
        const state = getState();
        const slice = state.elsewhere["machine:b"];
        if (!slice) throw new Error("missing slice");
        store.setState({
          ...state,
          elsewhere: {
            ...state.elsewhere,
            "machine:b": {
              ...slice,
              logs: { ...slice.logs, z: { ...createThreadLog(), loaded: true, nextSeq: index } },
            },
          },
        });
      });
    }
    for (let index = 0; index < 100; index += 1) {
      act(() => socket.onBinary?.(new ArrayBuffer(8)));
    }
    client.stop();
    expect(totalRenders()).toBe(0);
    // Nor the sidebar around them: the other computer's thread list is the same.
    expect(sidebarCommits).toBe(0);
  });

  it("redraws only the row whose thread changed", () => {
    seed();
    render(<Sidebar />);
    const before = statusOf("c");
    expect(before).not.toBeNull();
    rowRenders.clear();
    act(() =>
      deliver({ type: "agent_state_changed", thread_id: "c", state: "awaiting_approval" } as Event),
    );
    expect(rendersOf("c")).toBe(1);
    expect(totalRenders()).toBe(1);
    // And what it draws is the new state, not a stale copy.
    expect(statusOf("c")).toBe("Needs approval");
    expect(statusOf("c")).not.toBe(before);
    expect(statusOf("b")).toBe(before);
  });

  it("redraws only the row a drag lifts, and only it again when dropped", () => {
    seed();
    const threads = THREADS.map((id) => getState().threads[id] as ThreadSummary);
    const actions = {} as RowDragActions;
    const drag = (key: string | null): SectionDrag => ({
      section: "active",
      actions,
      view: key === null ? null : { key, verb: null, also: null },
      swept: null,
    });
    const rows = (key: string | null) => (
      <ThreadRows
        threads={threads}
        hosts={{}}
        selectedId={null}
        now={0}
        withProject={false}
        showHost={false}
        drag={drag(key)}
      />
    );
    const { rerender } = render(rows(null));
    expect(document.querySelector(".q-row.lifted")).toBeNull();

    rowRenders.clear();
    rerender(rows("c"));
    expect(rendersOf("c")).toBe(1);
    expect(totalRenders()).toBe(1);
    expect(document.querySelector('.q-row.lifted [data-thread-id="c"]')).not.toBeNull();

    // A new drag object saying the same draws nothing.
    rowRenders.clear();
    rerender(rows("c"));
    expect(totalRenders()).toBe(0);

    rowRenders.clear();
    rerender(rows(null));
    expect(rendersOf("c")).toBe(1);
    expect(totalRenders()).toBe(1);
    expect(document.querySelector(".q-row.lifted")).toBeNull();
  });

  it("draws no row when half a minute passes, and still says its new age", () => {
    vi.useFakeTimers();
    try {
      vi.setSystemTime(Date.parse("2026-11-20T10:05:20Z"));
      seed();
      render(<Sidebar />);
      const age = (id: string) =>
        document.querySelector(`[data-thread-id="${id}"]`)?.querySelector(".q-row-time")
          ?.textContent;
      expect(age("b")).toBe("4m");
      rowRenders.clear();
      act(() => vi.advanceTimersByTime(30_000));
      expect(totalRenders()).toBe(0);
      act(() => vi.advanceTimersByTime(30_000));
      expect(age("b")).toBe("5m");
      expect(totalRenders()).toBe(0);
    } finally {
      cleanup();
      vi.useRealTimers();
    }
  });

  it("stops saying Running for a computer it lost, on that computer's running rows only", () => {
    seed();
    const hosts = { host_b: { host_id: "host_b", name: "b", online: true } as HostSummary };
    const link = (status: "online" | "offline") =>
      act(() => {
        const state = getState();
        const slice = state.elsewhere["machine:b"];
        const z = slice?.threads.z;
        if (!slice || !z) throw new Error("missing slice");
        store.setState({
          ...state,
          elsewhere: {
            ...state.elsewhere,
            "machine:b": {
              ...slice,
              hosts,
              threads:
                status === "online"
                  ? { z: { ...z, agent_state: "thinking" }, y: { ...z, thread_id: "y" } }
                  : slice.threads,
              connection: { ...slice.connection, status },
            },
          },
        });
      });
    link("online");
    render(<Sidebar />);
    expect(statusOf("z@@machine:b")).toBe("Thinking");
    rowRenders.clear();
    link("offline");
    expect(statusOf("z@@machine:b")).toBe("Last seen running");
    expect(rendersOf("y@@machine:b")).toBe(0);
    for (const id of THREADS) expect(rendersOf(id)).toBe(0);
  });

  it("redraws only the rows whose selection changed", () => {
    seed();
    render(<Sidebar />);
    rowRenders.clear();
    act(() =>
      store.setState({
        ...getState(),
        ui: { ...getState().ui, selectedThreadId: "d", route: { kind: "thread", threadId: "d" } },
      }),
    );
    // The row let go of and the row now selected; no other.
    for (const id of ["b", "c", "e", "f"]) expect(rendersOf(id)).toBe(0);
    expect(rendersOf("d")).toBeGreaterThan(0);
  });
});
