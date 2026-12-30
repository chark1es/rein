// @vitest-environment jsdom

import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { forgetTurnDiffs, rememberTurnDiff, turnDiffKey } from "@/features/changes/diffCache";
import type { ClientRequest, FsDiff, FsTurnChanges, ThreadSummary } from "@/gen";
import { deliverWorkspaceUpdate } from "@/lib/client/workspaceUpdates";
import { ensureNamespaces } from "@/lib/i18n";
import { getClient } from "@/lib/store/appStore";
import { pageOwner } from "@/lib/store/pageOwner";
import { type DiffsWanted, REFRESH_MS, usePanelChanges } from "./usePanelChanges";

await ensureNamespaces(["thread"]);

type Tool = { kind: "tool"; toolCall: { status: string } };

const mock = vi.hoisted(() => ({
  seen: [] as Array<{ type: string; path?: string }>,
  /** What Revert wrote, by the version it was asked to replace. */
  written: [] as Array<{ path: string; base: string | null }>,
  /** Each file's etag now; the daemon lists and answers with it. */
  etags: {} as Record<string, string>,
  /** Holds every diff's answer until it resolves. */
  hold: null as Promise<void> | null,
  /** Holds the next list's answer, which says what was so when it was asked for. */
  holdList: null as Promise<void> | null,
  /** Whether the daemon says which version a diff was made from (`hello.diff_etags`). */
  named: false,
  /** What the next lists say, while the files are another version already. */
  listed: null as Record<string, string> | null,
  /** The file that is over the read limit now, so its working side is missing. */
  large: null as string | null,
  /** Makes the next requests of this type fail. */
  fail: null as string | null,
  ready: new Set<() => void>(),
  state: {
    logs: {
      th_1: {
        turns: [
          {
            id: "turn_a",
            divider: false,
            items: [] as unknown[],
            status: "completed",
            changes: null as unknown,
          },
        ],
      },
    },
  },
}));

function changes(): FsTurnChanges {
  return {
    thread_id: "th_1",
    turn_id: "turn_a",
    files: Object.entries(mock.listed ?? mock.etags).map(([path, etag]) => ({
      path,
      added: 1,
      removed: 0,
      before_etag: "x",
      after_etag: etag,
      baseline: "present",
    })),
    complete: true,
    note: null,
  };
}

vi.mock("@/lib/store/appStore", () => {
  const client = {
    get diffEtagsSupported() {
      return mock.named;
    },
    request: async (request: ClientRequest) => {
      mock.seen.push({
        type: request.type,
        ...("path" in request ? { path: request.path as string } : {}),
      });
      if (mock.fail === request.type) throw new Error("offline");
      if (request.type === "fs_turn_changes") {
        const answer = { type: request.type, changes: changes() };
        const held = mock.holdList;
        mock.holdList = null;
        await held;
        return answer;
      }
      const path = (request as { path: string }).path;
      if (request.type === "fs_write") {
        mock.written.push({ path, base: request.base_etag ?? null });
        return { type: "fs_written", result: { path, conflict: null } };
      }
      const after = `${path} at ${mock.etags[path]}\n`;
      const isLarge = mock.large === path;
      const name = mock.named && !isLarge ? { after_etag: mock.etags[path] } : {};
      await mock.hold;
      return {
        type: "fs_diff",
        diff: {
          path,
          against: (request as { against: unknown }).against,
          label: "HEAD",
          before: "",
          after: isLarge ? null : after,
          binary: false,
          too_large: isLarge,
          note: null,
          ...name,
        },
      };
    },
  };
  return {
    useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
    frontMachine: () => "A",
    machineRef: () => ({ machine: "A", client }),
    sliceFor: () => mock.state,
    getClient: () => client,
    onClientChange: () => () => undefined,
    onMachineReady: () => () => undefined,
    onConnectionReady: (listener: () => void) => {
      mock.ready.add(listener);
      return () => mock.ready.delete(listener);
    },
    pushToast: vi.fn(),
  };
});

const thread = {
  thread_id: "th_1",
  host: "h",
  workspace_path: "/w",
  agent_state: "thinking",
} as ThreadSummary;

const turn = () => mock.state.logs.th_1.turns[0] as (typeof mock.state.logs.th_1.turns)[number];
const tool = (status: string): Tool => ({ kind: "tool", toolCall: { status } });

beforeEach(() => {
  forgetTurnDiffs();
  mock.seen = [];
  mock.written = [];
  mock.etags = { "a.ts": "1", "b.ts": "1", "c.ts": "1" };
  mock.hold = null;
  mock.holdList = null;
  mock.fail = null;
  mock.named = false;
  mock.large = null;
  mock.listed = null;
  Object.assign(turn(), { items: [], status: "completed", changes: null });
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

function diffRequests(): string[] {
  return mock.seen.filter((request) => request.type === "fs_diff").map((r) => r.path ?? "");
}

function listRequests(): number {
  return mock.seen.filter((request) => request.type === "fs_turn_changes").length;
}

type Props = { of?: ThreadSummary; wanted?: DiffsWanted; live?: boolean };

/** The hook with every diff on screen, and what was asked for so far forgotten. */
async function shown(initial: Props = {}) {
  const hook = renderHook(
    ({ of = thread, wanted = "all", live }: Props) => usePanelChanges(of, wanted, live),
    { initialProps: initial },
  );
  await waitFor(() => expect(hook.result.current.changes?.files).toHaveLength(3));
  if ((initial.wanted ?? "all") === "all") {
    await waitFor(() => expect(Object.keys(hook.result.current.diffs)).toHaveLength(3));
    await waitFor(() => expect(hook.result.current.diffsLoading).toBe(false));
  }
  mock.seen = [];
  return hook;
}

const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 20)));

describe("usePanelChanges diff loading", () => {
  it("asks for no diff while nothing draws one", async () => {
    const { result } = renderHook(() => usePanelChanges(thread, "none"));
    await waitFor(() => expect(result.current.changes?.files).toHaveLength(3));
    await settle();
    expect(diffRequests()).toEqual([]);
  });

  it("asks only for the file the phone sheet shows, once", async () => {
    const { result, rerender } = renderHook(
      ({ wanted }: { wanted: DiffsWanted }) => usePanelChanges(thread, wanted),
      { initialProps: { wanted: { path: null } as DiffsWanted } },
    );
    await waitFor(() => expect(result.current.diffs["a.ts"]).toBeTruthy());
    expect(diffRequests()).toEqual(["a.ts"]);
    rerender({ wanted: { path: "c.ts" } });
    await waitFor(() => expect(result.current.diffs["c.ts"]).toBeTruthy());
    rerender({ wanted: { path: "a.ts" } });
    expect(result.current.diffs["a.ts"]).toBeTruthy();
    await settle();
    expect(diffRequests()).toEqual(["a.ts", "c.ts"]);
  });

  it("loads every file's diff for the desktop stream", async () => {
    const { result } = renderHook(() => usePanelChanges(thread, "all"));
    await waitFor(() => expect(Object.keys(result.current.diffs)).toHaveLength(3));
    await waitFor(() => expect(result.current.diffsLoading).toBe(false));
    expect(diffRequests().sort()).toEqual(["a.ts", "b.ts", "c.ts"]);
  });
});

describe("a long list of diffs", () => {
  it("reads a file once it nears the view, and one already on its way only once", async () => {
    let answer: () => void = () => undefined;
    mock.hold = new Promise((resolve) => {
      answer = resolve;
    });
    const { result } = renderHook(() => usePanelChanges(thread, "near"));
    await waitFor(() => expect(result.current.changes?.files).toHaveLength(3));
    await settle();
    expect(diffRequests()).toEqual([]);
    act(() => result.current.showNear(["b.ts"]));
    await waitFor(() => expect(diffRequests()).toEqual(["b.ts"]));
    act(() => result.current.showNear(["b.ts", "a.ts"]));
    await waitFor(() => expect(diffRequests()).toEqual(["b.ts", "a.ts"]));
    await act(async () => answer());
    await waitFor(() => expect(Object.keys(result.current.diffs).sort()).toEqual(["a.ts", "b.ts"]));
    await settle();
    expect(diffRequests()).toEqual(["b.ts", "a.ts"]);
  });

  it("starts from the diffs shown last time, and still reads them again", async () => {
    const first = await shown();
    first.unmount();
    let answer: () => void = () => undefined;
    mock.hold = new Promise((resolve) => {
      answer = resolve;
    });
    const { result } = renderHook(() => usePanelChanges(thread, "all"));
    await waitFor(() => expect(Object.keys(result.current.diffs)).toHaveLength(3));
    expect(diffRequests()).toEqual(["a.ts", "b.ts", "c.ts"]);
    await act(async () => answer());
  });
});

describe("the Changes tab beside a working agent (ADR-294)", () => {
  it("asks for nothing and keeps its diffs when only the thread's summary changes", async () => {
    const { result, rerender } = await shown();
    const { changes: list, diffs } = result.current;
    rerender({ of: { ...thread, agent_state: "running_tool" } as ThreadSummary });
    expect(result.current.changes).toBe(list);
    expect(result.current.diffs).toBe(diffs);
    expect(result.current.loading).toBe(false);
    await settle();
    expect(mock.seen).toEqual([]);
    expect(result.current.diffs).toBe(diffs);
  });

  it("reads only the file that moved when a tool call ends, whose old diff stays", async () => {
    turn().status = "running";
    turn().items = [tool("running")];
    const { result, rerender } = await shown();
    const before = result.current.diffs;
    mock.etags["b.ts"] = "2";
    let answer: () => void = () => undefined;
    mock.hold = new Promise((resolve) => {
      answer = resolve;
    });
    turn().items = [tool("completed")];
    rerender({});
    await waitFor(() => expect(diffRequests()).toEqual(["b.ts"]), { timeout: REFRESH_MS * 2 });
    expect(result.current.diffs).toEqual(before);
    await act(async () => answer());
    await waitFor(() => expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 2\n"));
    expect(result.current.diffs["a.ts"]).toBe(before["a.ts"]);
    expect(listRequests()).toBe(1);
  });

  it("reads once more when the turn ends, for a file changed and changed back meanwhile", async () => {
    turn().status = "running";
    const { result, rerender } = await shown({ wanted: "none", live: true });
    // The diff is read after its list, and the next list says the old etag again.
    mock.etags["b.ts"] = "2";
    rerender({ wanted: "all" });
    mock.etags["b.ts"] = "1";
    await waitFor(() => expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 2\n"));
    const { "a.ts": untouched } = result.current.diffs;
    turn().status = "completed";
    rerender({ wanted: "all" });
    await waitFor(() => expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 1\n"));
    // The same diff read again is the same object, so nothing is drawn for it.
    expect(result.current.diffs["a.ts"]).toBe(untouched);
    await waitFor(() => expect(result.current.diffsLoading).toBe(false));
    mock.seen = [];
    act(() => {
      for (const listener of mock.ready) listener();
    });
    await waitFor(() => expect(listRequests()).toBe(1));
    await settle();
    expect(diffRequests()).toEqual([]);
  });

  it("drops only the diff of a file that left the list", async () => {
    turn().status = "running";
    const { result, rerender } = await shown();
    delete mock.etags["a.ts"];
    turn().status = "completed";
    rerender({});
    await waitFor(() => expect(Object.keys(result.current.diffs)).toEqual(["b.ts", "c.ts"]));
    expect(diffRequests()).not.toContain("a.ts");
  });

  it("reads once for a burst of tool calls, no sooner than the interval allows", async () => {
    turn().status = "running";
    turn().items = [tool("running")];
    const { rerender } = await shown();
    vi.useFakeTimers();
    const end = (count: number) => {
      turn().items = [...Array.from({ length: count }, () => tool("completed")), tool("running")];
      rerender({});
    };
    // After a quiet stretch the first one is read at once, which starts the interval.
    await act(() => vi.advanceTimersByTimeAsync(REFRESH_MS * 2));
    expect(listRequests()).toBe(0);
    end(1);
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(listRequests()).toBe(1);
    mock.seen = [];
    for (let ended = 2; ended <= 6; ended += 1) end(ended);
    await act(() => vi.advanceTimersByTimeAsync(REFRESH_MS - 1));
    expect(listRequests()).toBe(0);
    await act(() => vi.advanceTimersByTimeAsync(1));
    expect(listRequests()).toBe(1);
    await act(() => vi.advanceTimersByTimeAsync(REFRESH_MS * 3));
    expect(listRequests()).toBe(1);
  });

  it("sends nothing while hidden, takes the ended turn's own count, and reads when opened", async () => {
    turn().status = "running";
    const { result, rerender } = await shown({ wanted: "none" });
    mock.etags["d.ts"] = "1";
    turn().items = [tool("completed")];
    rerender({ wanted: "none" });
    turn().status = "completed";
    turn().changes = changes();
    rerender({ wanted: "none" });
    await settle();
    expect(mock.seen).toEqual([]);
    expect(result.current.changes?.files).toHaveLength(4);
    rerender({ wanted: "all" });
    await waitFor(() => expect(Object.keys(result.current.diffs)).toHaveLength(4));
    await waitFor(() => expect(listRequests()).toBe(1));
    await settle();
    expect(listRequests()).toBe(1);
  });

  it("keeps the ended turn's own list over an older one still on its way", async () => {
    turn().status = "running";
    const { "a.ts": only } = mock.etags;
    mock.etags = {};
    let answer: () => void = () => undefined;
    mock.holdList = new Promise((resolve) => {
      answer = resolve;
    });
    const { result, rerender } = renderHook(() => usePanelChanges(thread, "none"));
    expect(result.current.loading).toBe(true);
    mock.etags = { "a.ts": only as string };
    turn().status = "completed";
    turn().changes = changes();
    rerender();
    expect(result.current.changes?.files).toHaveLength(1);
    expect(result.current.loading).toBe(false);
    await act(async () => answer());
    await settle();
    expect(result.current.changes?.files).toHaveLength(1);
    expect(result.current.error).toBeNull();
  });

  it("keeps what is on screen when a refresh fails, and reads again on reconnect", async () => {
    turn().status = "running";
    const { result, rerender } = await shown();
    const { changes: list, diffs } = result.current;
    mock.fail = "fs_turn_changes";
    turn().status = "completed";
    rerender({});
    await waitFor(() => expect(listRequests()).toBe(1));
    await settle();
    expect(result.current.error).toBeNull();
    expect(result.current.changes).toBe(list);
    expect(result.current.diffs).toBe(diffs);
    mock.fail = null;
    act(() => {
      for (const listener of mock.ready) listener();
    });
    await waitFor(() => expect(listRequests()).toBe(2));
  });

  it("recovers from a first load that failed once the connection is back", async () => {
    mock.fail = "fs_turn_changes";
    const { result } = renderHook(() => usePanelChanges(thread, "all"));
    await waitFor(() => expect(result.current.error).not.toBeNull());
    mock.fail = null;
    act(() => {
      for (const listener of mock.ready) listener();
    });
    await waitFor(() => expect(result.current.changes?.files).toHaveLength(3));
    expect(result.current.error).toBeNull();
  });

  it("reads every diff against HEAD again, since a commit moves them and no etag", async () => {
    turn().status = "running";
    const { result, rerender } = await shown();
    act(() => result.current.setMode("head"));
    await waitFor(() => expect(Object.keys(result.current.diffs)).toHaveLength(3));
    await waitFor(() => expect(result.current.diffsLoading).toBe(false));
    mock.seen = [];
    turn().status = "completed";
    rerender({});
    await waitFor(() => expect(diffRequests()).toEqual(["a.ts", "b.ts", "c.ts"]));
    expect(Object.keys(result.current.diffs)).toHaveLength(3);
  });
});

describe("Revert and the version of the diff on screen", () => {
  /** An agent writes b.ts again; the list says so, and the new diff does not come. */
  async function behind(how: "delayed" | "failed") {
    turn().status = "running";
    const hook = await shown();
    let answer: () => void = () => undefined;
    if (how === "failed") mock.fail = "fs_diff";
    else {
      mock.hold = new Promise((resolve) => {
        answer = resolve;
      });
    }
    mock.etags["b.ts"] = "2";
    turn().status = "completed";
    hook.rerender({});
    await waitFor(() => expect(hook.result.current.changes?.files[1]?.after_etag).toBe("2"));
    await waitFor(() => expect(diffRequests()).toContain("b.ts"));
    if (how === "failed") {
      await waitFor(() => expect(hook.result.current.diffsLoading).toBe(false));
    }
    return { ...hook, answer };
  }

  it.each(["delayed", "failed"] as const)(
    "leaves out a file whose new diff is %s, alone and of all",
    async (how) => {
      const { result, answer } = await behind(how);
      expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 1\n");
      expect([...result.current.moved]).toEqual(["b.ts"]);
      expect(result.current.planRevert("b.ts")).toBeNull();
      const all = result.current.planRevert();
      expect(all?.files.map((file) => file.path)).toEqual(["a.ts", "c.ts"]);
      expect(all?.moved).toBe(1);

      // The new diff is on screen: what it shows may be reverted.
      if (how === "delayed") await act(async () => answer());
      else {
        mock.fail = null;
        act(() => {
          for (const listener of mock.ready) listener();
        });
      }
      await waitFor(() => expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 2\n"));
      await waitFor(() => expect(result.current.moved.size).toBe(0));
      expect(result.current.planRevert("b.ts")?.files[0]?.after_etag).toBe("2");
      expect(result.current.planRevert()?.moved).toBe(0);
    },
  );

  it("sends the version that was shown when the confirmation was already open", async () => {
    turn().status = "running";
    const { result, rerender } = await shown();
    const open = result.current.planRevert("b.ts");
    if (!open) throw new Error("Missing reviewed plan");
    mock.etags["b.ts"] = "2";
    turn().status = "completed";
    rerender({});
    await waitFor(() => expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 2\n"));
    await waitFor(() => expect(result.current.diffsLoading).toBe(false));
    await act(async () => result.current.runRevert(open));
    // The daemon refuses it: the file has another version by now.
    expect(mock.written).toEqual([{ path: "b.ts", base: "1" }]);
  });

  it("goes by the list where no diff is drawn", async () => {
    const { result, rerender } = await behind("failed");
    expect(result.current.planRevert("b.ts")).toBeNull();
    rerender({ wanted: "none", live: true });
    expect(result.current.planRevert("b.ts")?.files[0]?.after_etag).toBe("2");
  });
});

describe("a list that is behind", () => {
  const committed = () =>
    act(() => deliverWorkspaceUpdate(getClient(), { kind: "git_status_changed", workspace: "/w" }));

  it("reads the diffs against HEAD again after a commit, with no agent at work", async () => {
    const { result } = await shown();
    committed();
    await settle();
    // Against the turn's own start, a commit changes nothing.
    expect(mock.seen).toEqual([]);
    act(() => result.current.setMode("head"));
    await waitFor(() => expect(Object.keys(result.current.diffs)).toHaveLength(3));
    await waitFor(() => expect(result.current.diffsLoading).toBe(false));
    mock.seen = [];
    committed();
    await waitFor(() => expect(diffRequests()).toEqual(["a.ts", "b.ts", "c.ts"]));
  });

  it("keeps saying why the first read failed while it tries again beside a working agent", async () => {
    turn().status = "running";
    mock.fail = "fs_turn_changes";
    const { result, rerender } = renderHook(() => usePanelChanges(thread, "all"));
    await waitFor(() => expect(result.current.error).not.toBeNull());
    const { error } = result.current;
    vi.useFakeTimers();
    mock.fail = null;
    let answer: () => void = () => undefined;
    mock.holdList = new Promise((resolve) => {
      answer = resolve;
    });
    mock.seen = [];
    turn().items = [tool("completed")];
    rerender();
    await act(() => vi.advanceTimersByTimeAsync(REFRESH_MS));
    expect(listRequests()).toBe(1);
    // No skeleton in place of the error until there is an answer.
    expect(result.current.loading).toBe(false);
    expect(result.current.error).toBe(error);
    await act(async () => {
      answer();
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(result.current.error).toBeNull();
    expect(result.current.changes?.files).toHaveLength(3);
  });
});

it("counts the files of a revert whose changes were not shown yet", async () => {
  const { result } = await shown({ wanted: "near" });
  expect(result.current.planRevert()).toMatchObject({ unseen: 3, scope: "all" });
  act(() => result.current.showNear(["a.ts"]));
  await waitFor(() => expect(result.current.diffs["a.ts"]).toBeTruthy());
  expect(result.current.planRevert()?.unseen).toBe(2);
  expect(result.current.planRevert("a.ts")?.unseen).toBe(0);
  expect(result.current.planRevert("b.ts")?.unseen).toBe(1);
});

it("counts beside the IDE the files that were not opened there", async () => {
  const { result } = await shown({ wanted: "none" });
  expect(result.current.planRevert()?.unseen).toBe(3);
  act(() => result.current.showNear(["b.ts"]));
  expect(result.current.planRevert()?.unseen).toBe(2);
  expect(result.current.planRevert("b.ts")?.unseen).toBe(0);
  // Its own editor reads the file: no diff is asked for here.
  await settle();
  expect(diffRequests()).toEqual([]);
});

describe("a file that is too large to show", () => {
  it.each([true, false])("is never reverted from here (versions named: %s)", async (named) => {
    mock.named = named;
    mock.large = "b.ts";
    vi.useFakeTimers();
    const { result } = renderHook(() => usePanelChanges(thread, "all"));
    await act(() => vi.advanceTimersByTimeAsync(REFRESH_MS * 10));
    expect(result.current.diffs["b.ts"]?.too_large).toBe(true);
    expect([...result.current.moved]).toEqual(["b.ts"]);
    expect(result.current.planRevert("b.ts")).toBeNull();
    expect(result.current.planRevert()?.files.map(({ path }) => path)).toEqual(["a.ts", "c.ts"]);
    // Nothing better will come, so neither is asked for again.
    expect(listRequests()).toBe(1);
    expect(diffRequests()).toEqual(["a.ts", "b.ts", "c.ts"]);
  });
});

it("asks for four diffs at once over two comparisons as well", async () => {
  const paths = ["a.ts", "b.ts", "c.ts", "d.ts", "e.ts", "f.ts"];
  mock.etags = Object.fromEntries(paths.map((path) => [path, "1"]));
  let answer: () => void = () => undefined;
  mock.hold = new Promise((resolve) => {
    answer = resolve;
  });
  const { result } = renderHook(() => usePanelChanges(thread, "all"));
  await waitFor(() => expect(diffRequests()).toEqual(paths.slice(0, 4)));
  act(() => result.current.setMode("head"));
  await settle();
  expect(diffRequests()).toEqual(paths.slice(0, 4));
  await act(async () => answer());
  await waitFor(() => expect(Object.keys(result.current.diffs)).toHaveLength(6));
  await waitFor(() => expect(result.current.diffsLoading).toBe(false));
  // What the first one still waited for was not sent any more.
  expect(diffRequests()).toEqual([...paths.slice(0, 4), ...paths]);
});

it.each([true, false])(
  "asks once more for a file that was too large only for a moment (versions named: %s)",
  async (named) => {
    mock.named = named;
    mock.large = "b.ts";
    const { result } = await shown();
    const list = async (count: number) => {
      act(() => {
        for (const listener of mock.ready) listener();
      });
      await waitFor(() => expect(listRequests()).toBe(count));
      await settle();
    };
    await list(1);
    expect(diffRequests()).toEqual(["b.ts"]);
    // Asked twice for this version, it is not asked with every list from then on.
    await list(2);
    expect(diffRequests()).toEqual(["b.ts"]);
    mock.etags["b.ts"] = "2";
    await list(3);
    mock.large = null;
    await list(4);
    expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 2\n");
    expect(result.current.planRevert("b.ts")?.files[0]?.after_etag).toBe("2");
  },
);

it("reads the files that neared the view last before those that wait since longer", async () => {
  const paths = ["a.ts", "b.ts", "c.ts", "d.ts", "e.ts", "f.ts", "g.ts"];
  mock.etags = Object.fromEntries(paths.map((path) => [path, "1"]));
  let answer: () => void = () => undefined;
  mock.hold = new Promise((resolve) => {
    answer = resolve;
  });
  const { result } = renderHook(() => usePanelChanges(thread, "near"));
  await waitFor(() => expect(result.current.changes?.files).toHaveLength(7));
  act(() => result.current.showNear(paths.slice(0, 6)));
  await waitFor(() => expect(diffRequests()).toEqual(paths.slice(0, 4)));
  act(() => result.current.showNear(["g.ts"]));
  await settle();
  // Four are open however often the view moves, and g.ts is first in line.
  expect(diffRequests()).toEqual(paths.slice(0, 4));
  await act(async () => answer());
  await waitFor(() => expect(Object.keys(result.current.diffs)).toHaveLength(7));
  expect(diffRequests()).toEqual([...paths.slice(0, 4), "g.ts", "e.ts", "f.ts"]);
});

describe("Revert with a daemon that names the version of a diff", () => {
  const file = (etag: string) => ({ path: "b.ts", before_etag: "x", after_etag: etag });
  const cached = (name: { after_etag?: string }) => {
    const key = turnDiffKey(pageOwner("A"), thread, "turn_a", file("1"));
    const diff = { path: "b.ts", before: "", after: "b.ts at 2\n", binary: false, ...name };
    rememberTurnDiff(key, { ...diff, too_large: false } as FsDiff, false);
  };

  it.each([
    ["names another version", { after_etag: "2" }],
    ["names none", {}],
  ])("shows a kept diff that %s, and does not revert by it", async (_what, name) => {
    mock.named = true;
    // The change card read the file while it was another version, under the list's.
    cached(name);
    mock.fail = "fs_diff";
    const { result } = renderHook(() => usePanelChanges(thread, "all"));
    await waitFor(() => expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 2\n"));
    await waitFor(() => expect(result.current.diffsLoading).toBe(false));
    // The other two could not be read, so nothing of them was shown either.
    await waitFor(() => expect([...result.current.moved]).toEqual(["a.ts", "b.ts", "c.ts"]));
    expect(result.current.planRevert("b.ts")).toBeNull();
    expect(result.current.planRevert()).toBeNull();
    // The daemon answers with the version that is listed: that one may be reverted.
    mock.fail = null;
    act(() => {
      for (const listener of mock.ready) listener();
    });
    await waitFor(() => expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 1\n"));
    expect(result.current.planRevert("b.ts")?.files[0]?.after_etag).toBe("1");
    await waitFor(() => expect(result.current.planRevert()?.files).toHaveLength(3));
  });

  it("does not revert by a kept diff of an older daemon before the file is read again", async () => {
    // It says nothing of its version, and was read while the file was another one.
    cached({});
    let answer: () => void = () => undefined;
    mock.hold = new Promise((resolve) => {
      answer = resolve;
    });
    const { result } = renderHook(() => usePanelChanges(thread, "all"));
    await waitFor(() => expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 2\n"));
    expect([...result.current.moved]).toEqual(["b.ts"]);
    expect(result.current.planRevert("b.ts")).toBeNull();
    await act(async () => answer());
    await waitFor(() => expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 1\n"));
    expect(result.current.planRevert("b.ts")?.files[0]?.after_etag).toBe("1");
  });

  it("holds a file that moved between its list and its diff, and reads both again", async () => {
    mock.named = true;
    mock.listed = { ...mock.etags };
    mock.etags["b.ts"] = "2";
    const { result } = renderHook(() => usePanelChanges(thread, "all"));
    await waitFor(() => expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 2\n"));
    expect(result.current.planRevert("b.ts")).toBeNull();
    mock.listed = null;
    await waitFor(() => expect(result.current.moved.size).toBe(0), { timeout: REFRESH_MS * 3 });
    expect(result.current.planRevert("b.ts")?.files[0]?.after_etag).toBe("2");
  });

  it("reads a file again that came back to the version it was read at first", async () => {
    mock.named = true;
    const { result } = await shown();
    const reconnected = () =>
      act(() => {
        for (const listener of mock.ready) listener();
      });
    // The list says 2, and by the time of the diff the file is at 3.
    mock.listed = { ...mock.etags, "b.ts": "2" };
    mock.etags["b.ts"] = "3";
    reconnected();
    await waitFor(() => expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 3\n"));
    expect(result.current.moved.has("b.ts")).toBe(true);
    mock.listed = null;
    mock.etags["b.ts"] = "1";
    reconnected();
    await waitFor(() => expect(result.current.diffs["b.ts"]?.after).toBe("b.ts at 1\n"), {
      timeout: REFRESH_MS * 2,
    });
    await waitFor(() => expect(result.current.moved.size).toBe(0));
    expect(result.current.planRevert("b.ts")?.files[0]?.after_etag).toBe("1");
  });

  it("asks once for a list that goes on naming another version", async () => {
    mock.named = true;
    mock.listed = { ...mock.etags };
    mock.etags["b.ts"] = "2";
    vi.useFakeTimers();
    const { result } = renderHook(() => usePanelChanges(thread, "all"));
    // Step by step: an effect that starts the next wait runs between two of them.
    for (let step = 0; step < 10; step += 1) {
      await act(() => vi.advanceTimersByTimeAsync(REFRESH_MS));
    }
    expect(result.current.moved.has("b.ts")).toBe(true);
    expect(listRequests()).toBe(2);
  });

  it("needs no second read after the turn, for a diff that is of the listed version", async () => {
    mock.named = true;
    turn().status = "running";
    const { rerender } = await shown();
    turn().status = "completed";
    rerender({});
    await waitFor(() => expect(listRequests()).toBe(1));
    await settle();
    expect(diffRequests()).toEqual([]);
  });
});
