// @vitest-environment jsdom
/**
 * Thread actions that show at the press (ADR-296), on the real store with a
 * daemon that answers when the test says so.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";

type Body = { type: string; thread_id?: string; [key: string]: unknown };
type Held = { body: Body; answer: () => void; refuse: () => void };

const fake = vi.hoisted(() => {
  const held: Array<{
    body: { type: string };
    answer: () => void;
    refuse: () => void;
  }> = [];
  const request = (body: { type: string }) =>
    new Promise((resolve, reject) => {
      held.push({
        body,
        answer: () => resolve({ type: "ack" }),
        refuse: () => reject(new Error("a turn is running")),
      });
    });
  const none = () => () => undefined;
  const client = {
    request,
    onStatus: none,
    onEvent: none,
    onReady: none,
    onHostUpdateAvailable: none,
    onHostLoad: none,
    onThreadGroupsChanged: none,
    onMachineAppearance: none,
    start: () => undefined,
    stop: () => undefined,
    seedCursor: () => undefined,
    followThreads: () => undefined,
    cursor: () => ({ journalId: null, seq: 0 }),
    clientMessageIds: true,
    threadTail: false,
  };
  return { held, client };
});

vi.mock("@/lib/client/config", () => ({
  createClientFromEnv: () => fake.client,
  readBootConfig: () => ({ remote: false }),
}));

import { archiveAndAdvance, settleAndAdvance } from "@/features/threads/flow";
import { inboxForState } from "@/lib/inbox";
import { currentUndoNotice, resetThreadUndo, undoLatestThreadAction } from "@/lib/threadUndo";
import { lastToast } from "@/test/toasts";
import {
  archiveThread,
  getState,
  openNewThread,
  pinThread,
  renameThread,
  runBulkThreadAction,
  settleThread,
  snoozeThread,
  store,
  summaryOf,
  unpinThread,
  unsettleThread,
  visitThread,
} from "./appStore";
import { mergedRows } from "./machines";

function row(id: string, patch: Partial<ThreadSummary> = {}): ThreadSummary {
  return {
    thread_id: id,
    parent_thread_id: null,
    host: "atlas",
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
    queued_count: 0,
    pending_guest_requests: 0,
    tab: "done",
    section: "active",
    working: false,
    ...patch,
  } as ThreadSummary;
}

function seed(rows: ThreadSummary[], status: "online" | "degraded" = "online"): void {
  const state = getState();
  store.setState({
    ...state,
    threadLifecycle: 6,
    pendingPatches: {},
    connection: { ...state.connection, status },
    threads: Object.fromEntries(rows.map((thread) => [thread.thread_id, thread])),
    ui: { ...state.ui, query: "", route: { kind: "inbox" }, newThreadOpen: false },
  });
}

/** What the daemon says about a thread now. */
function summary(
  id: string,
  patch: { [Field in keyof ThreadSummary]?: ThreadSummary[Field] | undefined },
): void {
  const state = getState();
  const live = state.threads[id] as ThreadSummary;
  store.setState({
    ...state,
    threads: { ...state.threads, [id]: { ...live, ...patch } as ThreadSummary },
  });
}

const section = (name: "pinned" | "active" | "snoozed" | "settled") =>
  inboxForState({ ...getState(), ...mergedRows(getState()) }, Date.now(), {
    workingSection: false,
    groupByProject: false,
  })[name].map((thread) => thread.thread_id);
const waiting = () => fake.held as Held[];
const flush = () => new Promise((resolve) => setTimeout(resolve, 0));
/** Answers everything asked so far, and what that makes the app ask next. */
async function answerAll(): Promise<void> {
  while (waiting().length > 0) {
    waiting().shift()?.answer();
    await flush();
  }
}
const routeId = () => {
  const { route } = getState().ui;
  return route.kind === "thread" ? route.threadId : route.kind;
};

beforeEach(() => {
  fake.held.length = 0;
  resetThreadUndo();
});
afterEach(() => {
  resetThreadUndo();
  seed([]);
});

describe("a thread action shows at the press", () => {
  it("settles before the daemon answers, and holds until its summary says so", async () => {
    seed([row("a", { pinned: true, pin_order_key: "m" })]);
    const done = settleThread("a");
    expect(section("settled")).toEqual(["a"]);
    expect(section("pinned")).toEqual([]);
    waiting()[0]?.answer();
    expect(await done).toBe(true);
    expect(section("settled")).toEqual(["a"]);
    summary("a", {
      pinned: false,
      pin_order_key: undefined,
      settled_override: "settled",
      settled_at: "2026-01-01T12:00:00.000Z",
    });
    expect(getState().pendingPatches).toEqual({});
    expect(section("settled")).toEqual(["a"]);
  });

  it("puts the thread back and says why when the daemon refuses", async () => {
    seed([row("a")]);
    const done = settleThread("a");
    expect(currentUndoNotice()).toEqual({ action: "settled", count: 1 });
    waiting()[0]?.refuse();
    expect(await done).toBe(false);
    expect(section("active")).toEqual(["a"]);
    expect(lastToast()).toMatchObject({ variant: "error" });
    expect(currentUndoNotice()).toBeNull();
  });

  it("lets a newer summary win", () => {
    seed([row("a")]);
    void renameThread("a", "Mine");
    expect(summaryOf("a")?.title).toBe("Mine");
    summary("a", { title: "Theirs" });
    expect(summaryOf("a")?.title).toBe("Theirs");
  });

  it.each([
    ["pin", () => pinThread("a"), {}, "pinned"],
    ["unpin", () => unpinThread("a"), { pinned: true }, "active"],
    ["snooze", () => snoozeThread("a", "2999-01-01T00:00:00.000Z"), {}, "snoozed"],
    ["un-settle", () => unsettleThread("a"), { settled_override: "settled" }, "active"],
  ] as const)("shows a %s", (_label, act, before, after) => {
    seed([row("a", before as Partial<ThreadSummary>)]);
    void act();
    expect(section(after)).toEqual(["a"]);
  });

  it("takes an archived thread out of every section", () => {
    seed([row("a")]);
    void archiveThread("a");
    expect([...section("active"), ...section("settled")]).toEqual([]);
  });

  it("clears the unread mark, and asks once however often a refusal puts it back", async () => {
    seed([row("a", { unread: true })]);
    visitThread("a");
    expect(summaryOf("a")?.unread).toBe(false);
    // The daemon's own word, which `VisitWhileViewed` goes by, does not move.
    expect(getState().threads.a?.unread).toBe(true);
    waiting()[0]?.refuse();
    await flush();
    expect(summaryOf("a")?.unread).toBe(true);
  });
});

describe("a thread action shows nothing early", () => {
  it.each([
    ["runs", { active_turn_id: "turn_1", working: true, agent_state: "thinking" }],
    ["waits for an approval", { agent_state: "awaiting_approval" }],
    ["has a message queued", { queued_count: 1 }],
  ] as const)("when it settles a thread whose agent %s", async (_label, patch) => {
    seed([row("a", patch as Partial<ThreadSummary>)]);
    const done = settleThread("a");
    expect(section("settled")).toEqual([]);
    expect(currentUndoNotice()).toBeNull();
    waiting()[0]?.answer();
    await done;
    expect(currentUndoNotice()).toEqual({ action: "settled", count: 1 });
  });

  it("while its computer is not online", () => {
    seed([row("a")], "degraded");
    void settleThread("a");
    expect(section("active")).toEqual(["a"]);
  });
});

describe("Undo of an action still on its way", () => {
  it("shows the thread back at once, and is sent after the action's answer", async () => {
    seed([row("a", { pinned: true, pin_order_key: "c" })]);
    void settleThread("a");
    expect(undoLatestThreadAction()).toBe(true);
    expect(section("pinned")).toEqual(["a"]);
    expect(waiting().map(({ body }) => body.type)).toEqual(["settle_thread"]);
    waiting().shift()?.answer();
    await flush();
    // The settle's own summary arrives late: the Undo still shows.
    summary("a", { pinned: false, pin_order_key: undefined, settled_override: "settled" });
    expect(section("pinned")).toEqual(["a"]);
    expect(waiting().map(({ body }) => body.type)).toEqual(["unsettle_thread"]);
    waiting().shift()?.answer();
    await flush();
    expect(waiting()[0]?.body).toMatchObject({ type: "pin_thread", order_key: "c" });
  });

  it("shows a thread again at once when it asks for the person before the snooze lands", () => {
    seed([row("a", { agent_state: "thinking", working: true })]);
    void snoozeThread("a", "2999-01-01T00:00:00.000Z");
    expect(section("snoozed")).toEqual(["a"]);
    summary("a", { agent_state: "awaiting_approval", needs_attention: true, working: false });
    expect(section("active")).toEqual(["a"]);
  });

  it("sends nothing when the action itself was refused", async () => {
    seed([row("a")]);
    void settleThread("a");
    undoLatestThreadAction();
    waiting().shift()?.refuse();
    await flush();
    expect(waiting()).toEqual([]);
    expect(section("active")).toEqual(["a"]);
    expect(getState().pendingPatches).toEqual({});
  });
});

describe("a bulk action", () => {
  const ids = ["a", "b", "c", "d", "e", "f"];

  it("shows every row at once, four requests at a time, and restores only a refused one", async () => {
    seed(ids.map((id) => row(id)));
    const done = runBulkThreadAction("settle", ids);
    expect(section("settled").sort()).toEqual(ids);
    expect(waiting()).toHaveLength(4);
    waiting().splice(1, 1)[0]?.refuse();
    await flush();
    expect(waiting()).toHaveLength(4);
    expect(section("active")).toEqual(["b"]);
    await answerAll();
    expect((await done).size).toBe(5);
    expect(section("active")).toEqual(["b"]);
  });

  it("undoes each thread to where it was before any row moved", async () => {
    seed([row("a", { pinned: true, pin_order_key: "c" }), row("b", { active_order_key: "m" })]);
    const done = runBulkThreadAction("settle", ["a", "b"]);
    await answerAll();
    await done;
    undoLatestThreadAction();
    expect(section("pinned")).toEqual(["a"]);
    expect(section("active")).toEqual(["b"]);
  });

  it("pins in the given order, above what is pinned", () => {
    seed([row("top", { pinned: true, pin_order_key: "m" }), row("a"), row("b")]);
    void runBulkThreadAction("pin", ["a", "b"]);
    expect(section("pinned")).toEqual(["a", "b", "top"]);
  });
});

describe("settle and next", () => {
  const open = (threadId: string) =>
    store.setState({
      ...getState(),
      ui: { ...getState().ui, route: { kind: "thread", threadId }, selectedThreadId: threadId },
    });
  const three = () =>
    ["a", "b", "c"].map((id, index) =>
      row(id, { created_at: new Date(Date.UTC(2026, 0, 1, 10, 10 - index)).toISOString() }),
    );

  it("moves on at the press", () => {
    seed(three());
    open("a");
    void settleAndAdvance("a");
    expect(routeId()).toBe("b");
  });

  it("comes back when the daemon refuses", async () => {
    seed(three());
    open("a");
    const done = settleAndAdvance("a");
    waiting()
      .find(({ body }) => body.type === "settle_thread")
      ?.refuse();
    expect(await done).toBe(false);
    expect(routeId()).toBe("a");
  });

  it("leaves the person in a draft they opened meanwhile", async () => {
    seed(three());
    open("a");
    const done = settleAndAdvance("a");
    openNewThread({ host: "atlas", workspace: "/work/api" });
    waiting()
      .find(({ body }) => body.type === "settle_thread")
      ?.refuse();
    await done;
    expect(getState().ui.newThreadOpen).toBe(true);
    expect(routeId()).toBe("b");
  });

  it("leaves the person where they went meanwhile", async () => {
    seed(three());
    open("a");
    const done = settleAndAdvance("a");
    open("c");
    waiting()
      .find(({ body }) => body.type === "settle_thread")
      ?.refuse();
    await done;
    expect(routeId()).toBe("c");
  });

  it("waits for the answer to archive a settled thread while its computer is away", () => {
    const [a, ...rest] = three();
    seed([{ ...(a as ThreadSummary), settled_override: "settled" }, ...rest], "degraded");
    open("a");
    void archiveAndAdvance("a");
    expect(routeId()).toBe("a");
  });

  it("waits for the answer when the agent still runs", async () => {
    const [a, ...rest] = three();
    seed([{ ...(a as ThreadSummary), active_turn_id: "turn_1" }, ...rest]);
    open("a");
    void settleAndAdvance("a");
    expect(routeId()).toBe("a");
  });
});
