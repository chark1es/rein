// @vitest-environment jsdom

import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CHANGES_SELECT_EVENT } from "@/features/changes/store";
import type { ClientRequest, FsTurnChanges, ResponseBody, ThreadSummary } from "@/gen";
import { usePanelChanges } from "./usePanelChanges";

/**
 * The selected turn and the list Revert acts on must never disagree, and a
 * confirmation reverts exactly what it showed (ADR-222).
 */
const mock = vi.hoisted(() => ({
  sent: [] as ClientRequest[],
  /** Turn lists the fake daemon answers with, by turn id. */
  lists: {} as Record<string, () => Promise<FsTurnChanges>>,
  state: {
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

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  getClient: () => ({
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
        return {
          type: "fs_deleted",
          result: { path: request.path, trash_id: "t", trashed_to: "/trash" },
        };
      }
      return { type: "ack" };
    },
  }),
  pushToast: vi.fn(),
}));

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
    window.dispatchEvent(new CustomEvent(CHANGES_SELECT_EVENT, { detail: { turnId } }));
  });
}

afterEach(() => {
  mock.sent = [];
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
