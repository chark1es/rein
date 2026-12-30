// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";

const actions = vi.hoisted(() => ({
  settle: vi.fn(async (_id: string) => true),
  unarchive: vi.fn(async (_id: string) => true),
  unsettle: vi.fn(async (_id: string) => true),
  /** When set, the settled projection arrives only after the request resolves. */
  delayProjection: false,
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const original = await importOriginal<typeof import("@/lib/store/appStore")>();
  // The daemon's answer: the thread is settled once the request lands.
  const settle = async (id: string) => {
    const ok = await actions.settle(id);
    const state = original.getState();
    const thread = state.threads[id];
    if (ok && thread && !actions.delayProjection) {
      original.store.setState({
        ...state,
        threads: {
          ...state.threads,
          [id]: { ...thread, settled_override: "settled", section: "settled" },
        },
      });
    }
    return ok;
  };
  return {
    ...original,
    settleThread: vi.fn(settle),
    unarchiveThread: actions.unarchive,
    toggleSettle: actions.unsettle,
    settleThreads: vi.fn(async (ids: readonly string[]) => {
      const settled = new Set<string>();
      for (const id of ids) if (await settle(id)) settled.add(id);
      return settled;
    }),
  };
});

import {
  reloadThreadSettings,
  setGroupByProject,
  setWorkingSection,
} from "@/features/threads/settings";
import { resetSettledTail } from "@/features/threads/settledTail";
import { runCommand } from "@/hooks/use-keyboard-shortcuts";
import { projectKey } from "@/lib/grouping";
import { getState, store, toggleProject } from "@/lib/store/appStore";
import {
  forwardCandidates,
  newDraftTarget,
  planForward,
  planSendAndNext,
  renderedThreadOrder,
  settleAndAdvance,
  settleManyAndAdvance,
} from "./flow";

function row(id: string, patch: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: id,
    parent_thread_id: null,
    host: "host_a",
    harness: "claude_code",
    title: id,
    workspace_path: "/work/api",
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T10:00:00.000Z",
    created_at: "2026-01-01T10:00:00.000Z",
    agent_state: "idle",
    needs_attention: false,
    unread: false,
    tab: "done",
    section: "active",
    working: false,
    ...patch,
  } as ThreadSummary;
}

/** Active threads a1 (newest) … a3, plus whatever `extra` adds. */
function seed(extra: ThreadSummary[] = [], openId: string | null = "a1") {
  const active = [1, 2, 3].map((n) =>
    row(`a${n}`, { created_at: new Date(Date.UTC(2026, 0, 1, 10, 10 - n)).toISOString() }),
  );
  const threads = [...active, ...extra];
  const state = getState();
  store.setState({
    ...state,
    threads: Object.fromEntries(threads.map((item) => [item.thread_id, item])),
    ui: {
      ...state.ui,
      route: openId ? { kind: "thread", threadId: openId } : { kind: "inbox" },
      selectedThreadId: openId,
      query: "",
      newThreadOpen: false,
      newThreadPreset: null,
    },
  });
}

const order = () => renderedThreadOrder(getState()).map((item) => item.thread_id);
const routeId = () => {
  const route = getState().ui.route;
  return route.kind === "thread" ? route.threadId : route.kind;
};

beforeEach(() => {
  window.localStorage.clear();
  reloadThreadSettings();
  resetSettledTail();
  actions.settle.mockClear();
  actions.settle.mockImplementation(async () => true);
  actions.delayProjection = false;
});

afterEach(() => {
  window.localStorage.clear();
  reloadThreadSettings();
});

describe("forwardCandidates", () => {
  const list = [row("p1", { pinned: true }), row("a1"), row("a2"), row("a3")];
  const now = Date.parse("2026-01-01T12:00:00Z");

  it("lists the rows after the thread, then wraps only when asked", () => {
    expect(forwardCandidates(list, "a2", { wrap: false, now })).toEqual(["a3"]);
    expect(forwardCandidates(list, "a2", { wrap: true, now })).toEqual(["a3", "p1", "a1"]);
  });

  it("skips settled, snoozed and co-settling threads", () => {
    const withParked = [
      row("a1"),
      row("a2", { settled_override: "settled", section: "settled" }),
      row("a3", { snoozed_until: "2026-01-02T00:00:00Z" }),
      row("a4"),
      row("a5"),
    ];
    expect(
      forwardCandidates(withParked, "a1", { wrap: false, now, skip: new Set(["a4"]) }),
    ).toEqual(["a5"]);
  });

  it("has nothing for a thread that is not in the list", () => {
    expect(forwardCandidates(list, "gone", { wrap: true, now })).toEqual([]);
  });
});

describe("planForward", () => {
  it("opens the next thread in list order, pinned threads first", () => {
    seed([row("p1", { pinned: true, section: "pinned" })], "p1");
    expect(order()).toEqual(["p1", "a1", "a2", "a3"]);
    planForward("p1", { wrap: false })();
    expect(routeId()).toBe("a1");
  });

  it("opens a new draft in the same project after the last thread", () => {
    seed([], "a3");
    planForward("a3", { wrap: false })();
    expect(routeId()).toBe("inbox");
    expect(getState().ui.newThreadOpen).toBe(true);
    expect(getState().ui.newThreadPreset).toEqual({
      host: "host_a",
      workspace: "/work/api",
    });
  });

  it("skips a candidate another device settled after the plan was made", () => {
    seed([], "a1");
    const go = planForward("a1", { wrap: false });
    const state = getState();
    store.setState({
      ...state,
      threads: {
        ...state.threads,
        a2: { ...(state.threads.a2 as ThreadSummary), settled_override: "settled" },
      },
    });
    go();
    expect(routeId()).toBe("a3");
  });

  it("walks the Working section where the list shows it", () => {
    seed([row("w1", { working: true, section: "working", tab: "working" })], "a3");
    setWorkingSection(true);
    // Working is a folded shelf: only rows the list shows are candidates.
    expect(order()).not.toContain("w1");
    planForward("a3", { wrap: true })();
    expect(routeId()).toBe("a1");
  });

  describe("grouped by project", () => {
    // b1 is newer than a2, so the flat list reads a1, b1, a2, a3; folders
    // keep each project's threads together.
    const web = () =>
      row("b1", { workspace_path: "/work/web", created_at: "2026-01-01T10:08:30.000Z" });

    it("walks the folders in the order the list shows them", () => {
      seed([web()], "a1");
      expect(order()).toEqual(["a1", "b1", "a2", "a3"]);
      setGroupByProject(true);
      // The api folder holds the newest thread, so it comes first.
      expect(order()).toEqual(["a1", "a2", "a3", "b1"]);
      planForward("a1", { wrap: false })();
      expect(routeId()).toBe("a2");
    });

    it("crosses into the next folder after a folder's last thread", () => {
      seed([web()], "a3");
      setGroupByProject(true);
      planForward("a3", { wrap: false })();
      expect(routeId()).toBe("b1");
    });

    it("skips a closed folder's threads", () => {
      seed([web()], "a1");
      setGroupByProject(true);
      const key = projectKey(web());
      if (!getState().ui.layout.closedProjects[key]) toggleProject(key);
      try {
        expect(order()).not.toContain("b1");
        planForward("a3", { wrap: true })();
        expect(routeId()).toBe("a1");
        seed([web()], "a3");
        planForward("a3", { wrap: false })();
        // Nothing open after it: a new draft in the same project.
        expect(routeId()).toBe("inbox");
        expect(getState().ui.newThreadPreset).toEqual({
          host: "host_a",
          workspace: "/work/api",
        });
      } finally {
        if (getState().ui.layout.closedProjects[key]) toggleProject(key);
      }
    });
  });

  it("starts a chat after the last chat", () => {
    expect(newDraftTarget(row("c1", { chat: true }))).toEqual({ host: "host_a", chat: true });
  });
});

describe("send and go to next", () => {
  it("stays with whoever writes on while the send is on its way", () => {
    seed([], "a1");
    const go = planSendAndNext("a1");
    document.body.dispatchEvent(new Event("input", { bubbles: true }));
    go?.();
    expect(routeId()).toBe("a1");
    planSendAndNext("a1")?.();
    expect(routeId()).toBe("a2");
  });
});

describe("settle then next", () => {
  it("moves to the next thread once the settle lands (the Settle shortcut)", async () => {
    seed([], "a1");
    runCommand("thread.settle");
    await vi.waitFor(() => expect(routeId()).toBe("a2"));
    expect(actions.settle).toHaveBeenCalledWith("a1");
  });

  it("wraps to the top when the settled thread was last", async () => {
    seed([], "a3");
    await settleAndAdvance("a3");
    expect(routeId()).toBe("a1");
  });

  it("stays put when the settle fails", async () => {
    seed([], "a1");
    actions.settle.mockImplementation(async () => false);
    await settleAndAdvance("a1");
    expect(routeId()).toBe("a1");
  });

  it("does not move when the settled thread is not the one on screen", async () => {
    seed([], "a1");
    await settleAndAdvance("a2");
    expect(routeId()).toBe("a1");
  });

  it("moves past every thread of a sweep", async () => {
    seed([], "a1");
    await settleManyAndAdvance(["a1", "a2"]);
    expect(routeId()).toBe("a3");
  });

  it("moves on a sweep even when the settled projection arrives later", async () => {
    // The daemon answers the request, then sends ThreadUpserted in its own frame.
    seed([], "a1");
    actions.delayProjection = true;
    await settleManyAndAdvance(["a1", "a2"]);
    expect(routeId()).toBe("a3");
  });

  it("stays put on a sweep whose open thread failed to settle", async () => {
    seed([], "a1");
    actions.settle.mockImplementation(async (id: string) => id !== "a1");
    await settleManyAndAdvance(["a1", "a2"]);
    expect(routeId()).toBe("a1");
  });
});

describe("a new-thread draft over the open thread", () => {
  const openDraft = () => {
    const state = getState();
    store.setState({
      ...state,
      ui: {
        ...state.ui,
        newThreadOpen: true,
        newThreadPreset: { host: "host_a", workspace: "/work/api" },
      },
    });
  };

  it.each([
    ["one thread is settled", () => settleAndAdvance("a1")],
    ["several are", () => settleManyAndAdvance(["a1", "a2"])],
  ])("stays on screen when %s under it", async (_what, act) => {
    seed([], "a1");
    openDraft();
    await act();
    expect(actions.settle).toHaveBeenCalledWith("a1");
    expect(getState().ui.newThreadOpen).toBe(true);
    expect(routeId()).toBe("a1");
  });

  it("stays when it was opened while the settle was on its way", async () => {
    seed([], "a1");
    let answer: (ok: boolean) => void = () => undefined;
    actions.settle.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    const done = settleAndAdvance("a1");
    openDraft();
    answer(true);
    expect(await done).toBe(true);
    expect(getState().ui.newThreadOpen).toBe(true);
    expect(routeId()).toBe("a1");
  });
});

describe("the Settle shortcut on a thread that is put away", () => {
  const settled = { settled_override: "settled", section: "settled" } as const;

  beforeEach(() => {
    actions.unarchive.mockClear();
    actions.unsettle.mockClear();
  });

  it("restores an archived thread instead of un-settling it, and stays on it", () => {
    seed([row("gone", { ...settled, archived_at: "2026-01-01T11:00:00.000Z" })], "gone");
    runCommand("thread.settle");
    expect(actions.unarchive).toHaveBeenCalledWith("gone");
    expect(actions.unsettle).not.toHaveBeenCalled();
    expect(actions.settle).not.toHaveBeenCalled();
    expect(routeId()).toBe("gone");
  });

  it("un-settles a thread that is only settled", () => {
    seed([row("done", settled)], "done");
    runCommand("thread.settle");
    expect(actions.unsettle).toHaveBeenCalledWith("done");
    expect(actions.unarchive).not.toHaveBeenCalled();
  });
});

describe("in a window for one conversation", () => {
  afterEach(() => {
    delete (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  });

  it("settles and sends without moving on", async () => {
    seed([], "a1");
    (window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {
      metadata: { currentWebview: { label: "conversation-0011223344556677" } },
    };
    expect(planSendAndNext("a1")).toBeNull();
    await settleAndAdvance("a1");
    expect(actions.settle).toHaveBeenCalledWith("a1");
    expect(routeId()).toBe("a1");
  });
});

describe("on a phone", () => {
  const phone = (matches: boolean) =>
    vi.stubGlobal(
      "matchMedia",
      vi.fn((query: string) => ({ matches: matches && query.includes("max-width"), media: query })),
    );
  afterEach(() => vi.unstubAllGlobals());

  it("plans no move for send-and-next, so the thread stays open", () => {
    seed([], "a1");
    phone(true);
    expect(planSendAndNext("a1")).toBeNull();
    phone(false);
    const go = planSendAndNext("a1");
    expect(go).not.toBeNull();
    go?.();
    expect(routeId()).toBe("a2");
  });

  it("settles without moving on", async () => {
    seed([], "a1");
    phone(true);
    await settleAndAdvance("a1");
    expect(routeId()).toBe("a1");
  });
});
