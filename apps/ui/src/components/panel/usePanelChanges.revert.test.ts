// @vitest-environment jsdom

import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { requestChangesTurn } from "@/features/changes/store";
import type { ClientRequest, FsTurnChanges, ResponseBody, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { usePanelChanges } from "./usePanelChanges";

await ensureNamespaces(["thread"]);

/**
 * The selected turn and the list Revert acts on must never disagree, and a
 * confirmation reverts exactly what it showed (ADR-222).
 */
const mock = vi.hoisted(() => ({
  other: vi.fn(),
  toast: vi.fn(),
  connected: true,
  firstDelete: null as null | (() => Promise<void>),
  sent: [] as ClientRequest[],
  /** Turn lists the fake daemon answers with, by turn id. */
  lists: {} as Record<string, () => Promise<FsTurnChanges>>,
  state: {
    focus: "A",
    logs: {
      th_1: {
        turns: [
          { id: "turn_a", divider: false, items: [], status: "completed" },
          { id: "turn_b", divider: false, items: [], status: "completed" },
        ],
      },
    },
  },
}));

vi.mock("@/lib/store/appStore", () => {
  const client = {
    request: async (request: ClientRequest): Promise<ResponseBody> => {
      mock.sent.push(request);
      if (request.type === "fs_turn_changes") {
        const list = mock.lists[request.turn_id];
        if (!list) throw new Error(`no list for ${request.turn_id}`);
        return { type: "fs_turn_changes", changes: await list() };
      }
      if (request.type === "fs_diff") {
        return {
          type: "fs_diff",
          diff: {
            path: request.path,
            against: request.against,
            label: "Turn",
            before: "before\n",
            after: "after\n",
            binary: false,
            too_large: false,
            note: null,
          },
        };
      }
      if (request.type === "fs_write") {
        return {
          type: "fs_written",
          result: {
            path: request.path,
            etag: "w",
            size_bytes: 1,
            modified_at: null,
            conflict: null,
          },
        };
      }
      if (request.type === "fs_delete") {
        await mock.firstDelete?.();
        return {
          type: "fs_deleted",
          result: { path: request.path, trash_id: "t", trashed_to: "/trash" },
        };
      }
      return { type: "ack" };
    },
  };
  const other = { request: mock.other };
  return {
    useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
    frontMachine: () => mock.state.focus,
    sliceFor: () => mock.state,
    machineRef: (machine = mock.state.focus) =>
      machine === "A" && !mock.connected
        ? null
        : { machine, client: machine === "A" ? client : other },
    onConnectionReady: () => () => undefined,
    getClient: () => (mock.state.focus === "A" ? client : other),
    pushToast: mock.toast,
  };
});

const thread = { thread_id: "th_1", host: "h", workspace_path: "/w" } as ThreadSummary;

function list(turn: string, files: FsTurnChanges["files"]): FsTurnChanges {
  return { thread_id: "th_1", turn_id: turn, files, complete: true, note: null };
}

/** Turn A created `foo.ts`; turn B then edited it. */
const turnA = list("turn_a", [
  {
    path: "foo.ts",
    added: 1,
    removed: 0,
    before_etag: null,
    after_etag: "e-now",
    baseline: "absent",
  },
]);
const turnB = list("turn_b", [
  {
    path: "foo.ts",
    added: 1,
    removed: 0,
    before_etag: "e-after-a",
    after_etag: "e-now",
    baseline: "present",
  },
]);

function deferred<T>(): { promise: Promise<T>; resolve: (value: T) => void } {
  let resolve: (value: T) => void = () => {};
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

function select(turnId: string) {
  act(() => {
    requestChangesTurn("A", "th_1", turnId);
  });
}

afterEach(() => {
  // A panel left mounted would take the next test's requested turn: it is
  // handed out once, and the app never has two panels.
  cleanup();
  mock.sent = [];
  mock.state.focus = "A";
  mock.firstDelete = null;
  mock.other.mockReset();
  mock.toast.mockReset();
  mock.connected = true;
  mock.lists = {};
});

describe("usePanelChanges revert safety", () => {
  it("disables Revert while the list on screen is another turn's", async () => {
    mock.lists.turn_b = async () => turnB;
    mock.lists.turn_a = async () => turnA;
    const { result } = renderHook(() => usePanelChanges(thread, "none"));
    select("turn_a");
    await waitFor(() => expect(result.current.actionable).toBe(true));
    expect(result.current.changes?.turn_id).toBe("turn_a");

    // Pick turn B; its list is slow to arrive.
    const slow = deferred<FsTurnChanges>();
    mock.lists.turn_b = () => slow.promise;
    select("turn_b");
    expect(result.current.turnId).toBe("turn_b");
    // Turn A's list (which would delete foo.ts) is neither shown nor usable.
    expect(result.current.changes).toBeNull();
    expect(result.current.actionable).toBe(false);
    expect(result.current.planRevert()).toBeNull();
    expect(result.current.planRevert("foo.ts")).toBeNull();

    await act(async () => slow.resolve(turnB));
    await waitFor(() => expect(result.current.actionable).toBe(true));
    const plan = result.current.planRevert();
    expect(plan?.turnId).toBe("turn_b");
    expect(plan?.files[0]?.baseline).toBe("present");
  });

  it("runs the reviewed plan even if the list reloads or the turn changes meanwhile", async () => {
    mock.lists.turn_b = async () => turnB;
    mock.lists.turn_a = async () => turnA;
    const { result } = renderHook(() => usePanelChanges(thread, "none"));
    await waitFor(() => expect(result.current.actionable).toBe(true));
    // The confirmation opens on turn B's foo.ts.
    const plan = result.current.planRevert("foo.ts");
    expect(plan).not.toBeNull();

    // While it is open, a reload brings new etags and turn A gets picked.
    mock.lists.turn_b = async () =>
      list("turn_b", [
        { ...(turnB.files[0] as FsTurnChanges["files"][number]), after_etag: "e-x" },
      ]);
    act(() => result.current.reload());
    select("turn_a");
    await waitFor(() => expect(result.current.changes?.turn_id).toBe("turn_a"));
    mock.sent = [];

    await act(async () => {
      if (plan) await result.current.runRevert(plan);
    });
    // Turn B's revert, with the etag the person reviewed: a write, never
    // turn A's delete.
    const kinds = mock.sent.map((request) => request.type);
    expect(kinds).not.toContain("fs_delete");
    const write = mock.sent.find((request) => request.type === "fs_write");
    expect(write).toMatchObject({
      type: "fs_write",
      host: "h",
      workspace: "/w",
      path: "foo.ts",
      base_etag: "e-now",
      content: "before\n",
    });
    const diff = mock.sent.find((request) => request.type === "fs_diff");
    expect(diff).toMatchObject({
      against: { kind: "agent_turn", thread_id: "th_1", turn_id: "turn_b" },
    });
  });

  it("disables Revert during a reload of the same turn", async () => {
    mock.lists.turn_b = async () => turnB;
    const { result } = renderHook(() => usePanelChanges(thread, "none"));
    await waitFor(() => expect(result.current.actionable).toBe(true));
    const slow = deferred<FsTurnChanges>();
    mock.lists.turn_b = () => slow.promise;
    act(() => result.current.reload());
    expect(result.current.actionable).toBe(false);
    await act(async () => slow.resolve(turnB));
    await waitFor(() => expect(result.current.actionable).toBe(true));
  });
});

it("opens on the turn a card asked for while the panel was closed, once", async () => {
  mock.lists.turn_a = async () => turnA;
  mock.lists.turn_b = async () => turnB;
  select("turn_a");
  const first = renderHook(() => usePanelChanges(thread, "none"));
  await waitFor(() => expect(first.result.current.actionable).toBe(true));
  expect(first.result.current.planRevert()?.turnId).toBe("turn_a");
  // The latest turn, which would revert other files, was never even read.
  expect(mock.sent).toMatchObject([{ type: "fs_turn_changes", turn_id: "turn_a" }]);
  first.unmount();
  const again = renderHook(() => usePanelChanges(thread, "none"));
  expect(again.result.current.turnId).toBe("turn_b");
  again.unmount();
});

it.each([
  ["another thread", "A", "th_2"],
  ["another computer", "B", "th_1"],
])("does not open on a turn asked for on %s", (_, machine, threadId) => {
  act(() => requestChangesTurn(machine, threadId, "turn_a"));
  const panel = renderHook(() => usePanelChanges(thread, "none"));
  expect(panel.result.current.turnId).toBe("turn_b");
  panel.unmount();
});

it("keeps Revert usable while the list refreshes by itself, on the etags it shows", async () => {
  const turn = mock.state.logs.th_1.turns[1] as { status: string };
  turn.status = "running";
  try {
    mock.lists.turn_b = async () => turnB;
    const { result, rerender } = renderHook(() => usePanelChanges(thread, "none", true));
    await waitFor(() => expect(result.current.actionable).toBe(true));
    const slow = deferred<FsTurnChanges>();
    mock.lists.turn_b = () => slow.promise;
    mock.sent = [];
    turn.status = "completed";
    rerender();
    await waitFor(() => expect(mock.sent.map((r) => r.type)).toEqual(["fs_turn_changes"]));
    expect(result.current.actionable).toBe(true);
    // The daemon checks this etag, so a file that moved since is refused there.
    expect(result.current.planRevert()?.files[0]?.after_etag).toBe("e-now");
    await act(async () => slow.resolve(turnB));
  } finally {
    turn.status = "completed";
  }
});

it.each([true, false])(
  "pins both deletes to the list client and aborts if removed (connected %s)",
  async (connected) => {
    mock.lists.turn_b = async () =>
      list("turn_b", [
        ...turnA.files,
        { ...(turnA.files[0] as FsTurnChanges["files"][number]), path: "bar.ts" },
      ]);
    const { result } = renderHook(() => usePanelChanges(thread, "none"));
    await waitFor(() => expect(result.current.actionable).toBe(true));
    const plan = result.current.planRevert();
    if (!plan) throw new Error("Missing reviewed plan");
    const paused = deferred<void>();
    mock.firstDelete = () => paused.promise;
    const running = result.current.runRevert(plan);
    await waitFor(() => expect(mock.sent.at(-1)?.type).toBe("fs_delete"));
    mock.state.focus = "B";
    mock.connected = connected;
    await act(async () => {
      paused.resolve();
      await running;
    });
    expect(mock.sent.filter((r) => r.type === "fs_delete")).toHaveLength(connected ? 2 : 1);
    expect(mock.other).not.toHaveBeenCalled();
  },
);

it("clears a picked turn removed by a conversation rewind and rejects its open plan", async () => {
  mock.lists.turn_a = async () => turnA;
  mock.lists.turn_b = async () => turnB;
  const { result, rerender } = renderHook(() => usePanelChanges(thread, "none"));
  select("turn_a");
  await waitFor(() => expect(result.current.actionable).toBe(true));
  const plan = result.current.planRevert();
  if (!plan) throw new Error("Missing reviewed plan");
  const saved = mock.state.logs.th_1.turns;
  try {
    mock.state.logs.th_1.turns = saved.slice(1);
    rerender();
    expect(result.current.turnId).toBeNull();
    expect(result.current.planRevert()).toBeNull();
    expect(result.current.actionable).toBe(false);
    await act(async () => result.current.runRevert(plan));
    expect(mock.sent.some((r) => r.type === "fs_delete")).toBe(false);
  } finally {
    mock.state.logs.th_1.turns = saved;
  }
});

it("plans only the files Revert can act on, and nothing when none qualifies", async () => {
  const { baseline: _, ...legacy } = turnA.files[0] as FsTurnChanges["files"][number];
  const unavailable = { ...legacy, path: "b", baseline: "unavailable" as const };
  const modified = { ...legacy, path: "c", before_etag: "e-before", baseline: "present" as const };
  const created = { ...legacy, path: "d", baseline: "absent" as const };
  const gone = { ...created, path: "e", after_etag: null };
  mock.lists.turn_b = async () => list("turn_b", [legacy, unavailable, modified, created, gone]);
  const { result } = renderHook(() => usePanelChanges(thread, "none"));
  await waitFor(() => expect(result.current.actionable).toBe(true));
  // The count the person confirms is the count that will change.
  expect(result.current.planRevert()?.files.map((file) => file.path)).toEqual(["c", "d"]);
  expect(result.current.planRevert("b")).toBeNull();
  expect(result.current.planRevert("foo.ts")).toBeNull();
  expect(result.current.planRevert("e")).toBeNull();
  expect(result.current.planRevert("c")?.files.map((file) => file.path)).toEqual(["c"]);
  const plan = result.current.planRevert();
  if (!plan) throw new Error("Missing reviewed plan");
  await act(async () => result.current.runRevert(plan));
  expect(mock.toast.mock.calls[0]?.[0].title).toBe("Reverted 2 files.");
  expect(mock.sent.filter((r) => r.type === "fs_write" || r.type === "fs_delete")).toHaveLength(2);
});

it("offers no Revert when no listed file qualifies", async () => {
  const { baseline: _, ...legacy } = turnA.files[0] as FsTurnChanges["files"][number];
  mock.lists.turn_b = async () =>
    list("turn_b", [legacy, { ...legacy, path: "b", baseline: "unavailable" }]);
  const { result } = renderHook(() => usePanelChanges(thread, "none"));
  await waitFor(() => expect(result.current.actionable).toBe(true));
  expect(result.current.planRevert()).toBeNull();
  expect(result.current.planRevert("b")).toBeNull();
});
