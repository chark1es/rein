import { describe, expect, it } from "vitest";

import type { NativeSubagent, SubagentView, ThreadSummary } from "@/gen";
import { createThreadLog, type ThreadLog, type TurnItem } from "@/lib/store/projection";

import {
  elapsedLabel,
  groupSubagents,
  nativeSubagentsOf,
  nestedId,
  nestedRows,
  placeSubagentLines,
  rowFromNative,
  rowFromView,
} from "./subagentRows";

function native(overrides: Partial<NativeSubagent> & Pick<NativeSubagent, "task_id">) {
  return {
    tool_call_id: null,
    title: overrides.task_id,
    prompt: null,
    agent_type: "general-purpose",
    model: "claude-opus-5-5",
    status: "running",
    background: false,
    depth: 1,
    parent_task_id: null,
    started_at: "2026-12-13T10:00:00.000Z",
    finished_at: null,
    activity: null,
    tool_uses: 0,
    tokens: 0,
    summary: null,
    ...overrides,
  } satisfies NativeSubagent;
}

function view(overrides: Partial<SubagentView>): SubagentView {
  return {
    subagent_id: "sa_1",
    parent_thread_id: "thr_parent",
    child_thread_id: "thr_child",
    task: "Delegated work",
    harness: "codex",
    host: "atlas",
    model: "gpt-5.1-codex",
    isolation: "shared",
    workspace_path: "/w",
    branch: null,
    depth: 1,
    state: "running",
    agent_state: "thinking",
    progress: { turns_started: 1, turns_completed: 0, tokens: 0, elapsed_ms: 0, current: null },
    budget: { max_turns: null, max_wall_time_secs: null, max_tokens: null },
    context: { kind: "none" },
    credential: { label: "default", shared_with_parent: true },
    created_at: "2026-12-13T09:00:00.000Z",
    started_at: "2026-12-13T09:00:00.000Z",
    finished_at: null,
    result: null,
    ...overrides,
  };
}

/** A thread with a turn running, so live harness subagents stay live. */
const running = { active_turn_id: "turn_1", agent_state: "thinking" } as ThreadSummary;

describe("a delegated child's name", () => {
  it("is its title, else its task", () => {
    expect(rowFromView(view({})).title).toBe("Delegated work");
    expect(rowFromView(view({ launch: { title: "Retry audit" } })).title).toBe("Retry audit");
  });
});

describe("grouping every subagent of a thread", () => {
  it("puts live and waiting work on top, newest first, and finished work apart", () => {
    const rows = [
      rowFromNative(
        native({
          task_id: "old_done",
          status: "completed",
          started_at: "2026-12-13T08:00:00.000Z",
          finished_at: "2026-12-13T08:05:00.000Z",
        }),
        running,
      ),
      rowFromNative(
        native({ task_id: "older_live", started_at: "2026-12-13T09:30:00.000Z" }),
        running,
      ),
      rowFromNative(
        native({
          task_id: "newer_waiting",
          status: "awaiting_approval",
          started_at: "2026-12-13T10:30:00.000Z",
        }),
        running,
      ),
      rowFromView(
        view({
          subagent_id: "sa_done",
          state: "completed",
          finished_at: "2026-12-13T09:10:00.000Z",
        }),
      ),
    ];
    const groups = groupSubagents(rows);
    expect(groups.active.map((row) => row.key)).toEqual([
      "native:newer_waiting",
      "native:older_live",
    ]);
    expect(groups.finished.map((row) => row.key)).toEqual(["sa:sa_done", "native:old_done"]);
    expect(groups.waiting).toBe(1);
    expect(groups.total).toBe(4);
    expect(groups.active[0]?.status).toBe("waiting");
  });

  it("nests a subagent under the one that launched it, and keeps a finished parent of live work live", () => {
    const rows = [
      rowFromNative(
        native({ task_id: "parent", status: "completed", finished_at: "2026-12-13T10:01:00.000Z" }),
        running,
      ),
      rowFromNative(
        native({
          task_id: "child",
          depth: 2,
          parent_task_id: "parent",
          started_at: "2026-12-13T10:02:00.000Z",
        }),
        running,
      ),
    ];
    const groups = groupSubagents(rows);
    expect(groups.active.map((row) => [row.key, row.depth])).toEqual([
      ["native:parent", 1],
      ["native:child", 2],
    ]);
    expect(groups.finished).toEqual([]);
  });

  it("reads a harness subagent its session can no longer run as stopped", () => {
    const idle = { agent_state: "idle", waits: [] } as unknown as ThreadSummary;
    expect(rowFromNative(native({ task_id: "orphan" }), idle).status).toBe("stopped");
    const waitingOnIt = {
      agent_state: "idle",
      waits: [{ kind: "task", task_id: "bg", task: "agent", label: null, until: null }],
    } as unknown as ThreadSummary;
    expect(rowFromNative(native({ task_id: "bg", background: true }), waitingOnIt).status).toBe(
      "running",
    );
  });

  it("maps rein's own states onto the same vocabulary", () => {
    expect(rowFromView(view({ state: "awaiting_approval" })).status).toBe("waiting");
    expect(rowFromView(view({ state: "budget_exceeded" })).status).toBe("failed");
    expect(rowFromView(view({ state: "cancelled" })).active).toBe(false);
  });
});

describe("reading harness subagents from a thread's log", () => {
  it("keeps the newest view of each", () => {
    const log: ThreadLog = createThreadLog();
    log.turns.push({
      id: "turn_1",
      startedAt: "2026-12-13T10:00:00.000Z",
      status: "completed",
      items: [
        { kind: "native_subagent", itemId: "native:a", subagent: native({ task_id: "a" }) },
        {
          kind: "native_subagent",
          itemId: "native:b",
          subagent: native({ task_id: "b", status: "completed" }),
        },
      ],
      usage: null,
      changes: null,
    });
    expect(nativeSubagentsOf(log).map((subagent) => subagent.task_id)).toEqual(["a", "b"]);
    expect(nativeSubagentsOf(undefined)).toEqual([]);
  });
});

describe("elapsed time", () => {
  it("counts to the finish, or to now while running", () => {
    expect(
      elapsedLabel(
        { startedAt: "2026-12-13T10:00:00.000Z", finishedAt: "2026-12-13T10:01:05.000Z" },
        0,
      ),
    ).toBe("1:05");
    expect(
      elapsedLabel(
        { startedAt: "2026-12-13T10:00:00.000Z", finishedAt: null },
        Date.parse("2026-12-13T11:02:03.000Z"),
      ),
    ).toBe("1:02:03");
  });
});

describe("placing subagent lines in a turn", () => {
  it("puts each harness subagent where its Agent call was and drops that call", () => {
    const tool = (id: string, name: string): TurnItem => ({
      kind: "tool",
      itemId: `tool:${id}`,
      toolCall: {
        tool_call_id: id,
        name,
        status: "completed",
        summary: "",
        input: null,
        output: null,
        started_at: "2026-12-13T10:00:00.000Z",
        completed_at: null,
        stats: null,
      } as never,
    });
    const line = (taskId: string, toolCallId: string | null): TurnItem => ({
      kind: "native_subagent",
      itemId: `native:${taskId}`,
      subagent: native({ task_id: taskId, tool_call_id: toolCallId }),
    });
    const items = [
      tool("read_1", "Read"),
      tool("agent_1", "Agent"),
      tool("read_2", "Read"),
      line("a1", "agent_1"),
      line("nested", null),
    ];
    expect(placeSubagentLines(items).map((item) => item.itemId)).toEqual([
      "tool:read_1",
      "native:a1",
      "tool:read_2",
      "native:nested",
    ]);
  });
});

describe("nestedRows (ADR-157)", () => {
  it("nests a remote child's own subagents under it, reached through it", () => {
    const child = view({
      subagent_id: "sa_remote",
      state: "running",
      remote: {
        machine_id: "m_studio",
        machine_name: "Studio",
        reachable: true,
        last_seen: null,
        native_subagents: [
          native({ task_id: "a1" }),
          native({ task_id: "a2", parent_task_id: "a1", depth: 2 }),
        ],
        subagents: [view({ subagent_id: "sa_gc", parent_thread_id: "thr_child", depth: 1 })],
      },
    });
    const rows = nestedRows(child);
    expect(rows.map((row) => [row.key, row.parentKey])).toEqual([
      ["nested:sa_remote:native:a1", "sa:sa_remote"],
      ["nested:sa_remote:native:a2", "nested:sa_remote:native:a1"],
      ["sa:sa_gc", "sa:sa_remote"],
    ]);
    expect(rows.every((row) => row.via?.subagent_id === "sa_remote")).toBe(true);
    expect(rows.map(nestedId)).toEqual(["a1", "a2", "sa_gc"]);
    const groups = groupSubagents([rowFromView(child), ...rows]);
    expect(groups.active.map((row) => [row.key, row.depth])).toEqual([
      ["sa:sa_remote", 1],
      ["nested:sa_remote:native:a1", 2],
      ["nested:sa_remote:native:a2", 3],
      ["sa:sa_gc", 2],
    ]);
  });

  it("has nothing for a child that runs none", () => {
    expect(nestedRows(view({}))).toEqual([]);
  });

  it("nests a local child's own subagents under it too", () => {
    const child = view({
      subagent_id: "sa_local",
      state: "running",
      nested: {
        native_subagents: [native({ task_id: "n1" })],
        subagents: [view({ subagent_id: "sa_grand", parent_thread_id: "thr_local" })],
      },
    });
    expect(nestedRows(child).map((row) => [row.key, row.parentKey])).toEqual([
      ["nested:sa_local:native:n1", "sa:sa_local"],
      ["sa:sa_grand", "sa:sa_local"],
    ]);
  });
});
