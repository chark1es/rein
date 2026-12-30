// @vitest-environment jsdom
/**
 * Thread actions that show at the press (ADR-296), on the real store with a
 * daemon that answers when the test says so.
 */
import { toast } from "sonner";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ThreadSummary } from "@/gen";

type Body = { type: string; thread_id?: string; [key: string]: unknown };
type Held = { body: Body; answer: () => void; refuse: () => void; lose: () => void };

const fake = vi.hoisted(() => {
  const held: Array<{
    body: { type: string };
    answer: () => void;
    refuse: () => void;
    lose: () => void;
  }> = [];
  const lost: { make: () => Error } = { make: () => new Error("closed") };
  const request = (body: { type: string }) =>
    new Promise((resolve, reject) => {
      held.push({
        body,
        answer: () => resolve({ type: "ack" }),
        refuse: () => reject(new Error("a turn is running")),
        // The connection went after the request was written.
        lose: () => reject(lost.make()),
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
    goesOnFrom: () => true,
    threadTail: false,
  };
  return { held, client, lost };
});

vi.mock("@/lib/client/config", () => ({
  createClientFromEnv: () => fake.client,
  readBootConfig: () => ({ remote: false }),
}));

import { regenerateTitle } from "@/features/threads/extras";
import { archiveAndAdvance, settleAndAdvance, settleManyAndAdvance } from "@/features/threads/flow";
import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { inboxForState } from "@/lib/inbox";
import { currentUndoNotice, resetThreadUndo, undoLatestThreadAction } from "@/lib/threadUndo";
import { lastToast } from "@/test/toasts";
import {
  archiveThread,
  dropThread,
  getState,
  interruptThread,
  openNewThread,
  pinThread,
  renameThread,
  runBulkThreadAction,
  sendMessage,
  setThreadRuntimeMode,
  settleThread,
  snoozeThread,
  store,
  summaryOf,
  unpinThread,
  unpinThreads,
  unsettleThread,
  visitThread,
} from "./appStore";
import { mergedRows } from "./machines";
import { resetThreadTurnsForTests } from "./threadTurns";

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
  await flush();
  while (waiting().length > 0) {
    waiting().shift()?.answer();
    await flush();
  }
}
const routeId = () => {
  const { route } = getState().ui;
  return route.kind === "thread" ? route.threadId : route.kind;
};

const kinds = () => waiting().map(({ body }) => body.type);

beforeEach(() => {
  fake.held.length = 0;
  fake.lost.make = () => new ReinRequestError(clientProto("internal", "closed"));
  resetThreadTurnsForTests();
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

  it("when it is dropped on Settled while it waits for an approval", async () => {
    seed([row("a", { agent_state: "awaiting_approval" })]);
    const done = dropThread("a", { kind: "settle" }, "settled");
    expect(kinds()).toEqual(["settle_thread"]);
    expect(section("active")).toEqual(["a"]);
    waiting()[0]?.refuse();
    expect(await done).toBe(false);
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

describe("presses on one thread keep their order", () => {
  const T1 = "2999-01-01T00:00:00.000Z";
  const T2 = "2999-02-01T00:00:00.000Z";
  /** Answers one request at a time; what each asked for, in the order they went out. */
  async function sentInTurn(): Promise<Body[]> {
    const sent: Body[] = [];
    await flush();
    while (waiting().length > 0) {
      const next = waiting().shift() as Held;
      sent.push(next.body);
      next.answer();
      await flush();
    }
    return sent;
  }

  it("wakes for an Undo before the snooze pressed after it, never after", async () => {
    seed([row("a")]);
    void snoozeThread("a", T1);
    undoLatestThreadAction();
    void snoozeThread("a", T2);
    expect(summaryOf("a")?.snoozed_until).toBe(T2);
    expect((await sentInTurn()).map((body) => body.until)).toEqual([T1, null, T2]);
    expect(summaryOf("a")?.snoozed_until).toBe(T2);
    // The second snooze still has its own Undo: the first one's took none down late.
    expect(currentUndoNotice()).toEqual({ action: "snoozed", count: 1 });
  });

  it("sends an unpin after the bulk pin it takes back, though that one still waits", async () => {
    const ids = ["a", "b", "c", "d", "e"];
    seed(ids.map((id) => row(id)));
    void runBulkThreadAction("pin", ids);
    void unpinThread("e");
    expect(section("pinned")).toEqual(["a", "b", "c", "d"]);
    await flush();
    // Four at a time: e's pin waits, and its unpin waits for that.
    expect(waiting().map(({ body }) => body.thread_id)).toEqual(["a", "b", "c", "d"]);
    const forE = (await sentInTurn()).filter((body) => body.thread_id === "e");
    expect(forE.map((body) => body.type)).toEqual(["pin_thread", "unpin_thread"]);
    expect(section("pinned")).toEqual(["a", "b", "c", "d"]);
  });

  it("holds up no other thread", () => {
    seed([row("a"), row("b")]);
    void pinThread("a");
    void renameThread("a", "Later");
    void settleThread("b");
    expect(waiting().map(({ body }) => [body.thread_id, body.type])).toEqual([
      ["a", "pin_thread"],
      ["b", "settle_thread"],
    ]);
  });

  it("sends the later press even when the earlier one was refused", async () => {
    seed([row("a")]);
    void pinThread("a");
    void settleThread("a");
    waiting().shift()?.refuse();
    await flush();
    expect(kinds()).toEqual(["settle_thread"]);
    expect(section("settled")).toEqual(["a"]);
  });

  it("asks for a new title after the rename it was pressed after", async () => {
    seed([row("a")]);
    void pinThread("a");
    void renameThread("a", "Mine");
    void regenerateTitle("a");
    expect((await sentInTurn()).map((body) => body.type)).toEqual([
      "pin_thread",
      "rename_thread",
      "regenerate_thread_title",
    ]);
  });

  it("sends a permission mode ahead of the message pressed after it, and holds up neither", async () => {
    seed([row("a", { runtime_mode: "full_access" })]);
    const taken = setThreadRuntimeMode("a", "plan");
    void sendMessage("a", "Go on");
    await flush();
    // Both are out before either is answered, in the order they were pressed.
    expect(kinds()).toEqual(["set_thread_runtime_mode", "send_message"]);
    expect(summaryOf("a")?.runtime_mode).toBe("full_access");
    waiting().shift()?.refuse();
    expect(await taken).toBe(false);
    expect(lastToast()).toMatchObject({
      variant: "error",
      title: expect.stringMatching(/mode/i),
    });
    expect(kinds()).toEqual(["send_message"]);
    await answerAll();
  });

  it("lets a Stop past, and keeps its mark when the action before it is answered", async () => {
    seed([row("a", { agent_state: "thinking", working: true, active_turn_id: "turn_1" })]);
    void pinThread("a");
    void interruptThread("a");
    expect(kinds()).toEqual(["pin_thread", "interrupt"]);
    waiting().shift()?.answer();
    await flush();
    expect(getState().pendingActions.a).toBe("interrupt");
  });

  it("takes down an older Undo at the press of a bulk action, not when its turn comes", () => {
    const ids = ["b", "c", "d", "e", "a"];
    seed(ids.map((id) => row(id)));
    void snoozeThread("a", T1);
    expect(currentUndoNotice()).toEqual({ action: "snoozed", count: 1 });
    void runBulkThreadAction("settle", ids);
    expect(currentUndoNotice()).toBeNull();
  });
});

describe("a bulk action", () => {
  const ids = ["a", "b", "c", "d", "e", "f"];

  it("shows every row at once, four requests at a time, and restores only a refused one", async () => {
    seed(ids.map((id) => row(id)));
    const done = runBulkThreadAction("settle", ids);
    expect(section("settled").sort()).toEqual(ids);
    await flush();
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

it("asks once for a thread named twice, and leaves its line open", async () => {
  seed([row("a", { pinned: true, pinned_at: "2026-01-01T00:00:00.000Z" })]);
  const done = unpinThreads(["a", "a"]);
  await flush();
  expect(kinds()).toEqual(["unpin_thread"]);
  waiting().shift()?.answer();
  expect(await done).toEqual(new Set(["a"]));
  void settleThread("a");
  await flush();
  expect(kinds()).toEqual(["settle_thread"]);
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

  const settleOf = (id: string) =>
    waiting().find(({ body }) => body.type === "settle_thread" && body.thread_id === id);

  it("stays on the next thread when the answer is lost, and lets the summary decide", async () => {
    seed(three());
    open("a");
    const done = settleAndAdvance("a");
    settleOf("a")?.lose();
    expect(await done).toBe(false);
    expect(routeId()).toBe("b");
    // It may have landed: the row holds until the thread's own summary comes.
    expect(section("settled")).toEqual(["a"]);
    summary("a", { settled_override: "settled", settled_at: "2026-01-01T12:00:00.000Z" });
    expect(section("settled")).toEqual(["a"]);
    expect(getState().pendingPatches.a).toBeUndefined();
  });

  const offline = () => {
    const state = getState();
    store.setState({ ...state, connection: { ...state.connection, status: "offline" } });
  };
  const hands = {
    "a key": () => new KeyboardEvent("keydown", { key: "h", bubbles: true }),
    "a press": () => new Event("pointerdown", { bubbles: true }),
    "dictated words": () => new Event("input", { bubbles: true }),
    "the wheel": () => new Event("wheel", { bubbles: true }),
  };
  type Offer = { type?: string; action?: { label: string; onClick: () => void } };
  /** The newest notice that offers a thread; one with the same id keeps its place in the history. */
  const offered = () =>
    (toast.getHistory() as Offer[]).filter((entry) => entry.action?.label === "Open thread").at(-1);

  it.each(Object.entries(hands))(
    "stays after %s on the next thread, and the refusal offers the way back",
    async (_what, made) => {
      seed(three());
      open("a");
      const done = settleAndAdvance("a");
      document.body.dispatchEvent(made());
      settleOf("a")?.refuse();
      expect(await done).toBe(false);
      expect(routeId()).toBe("b");
      expect(offered()?.type).toBe("error");
      offered()?.action?.onClick();
      expect(routeId()).toBe("a");
    },
  );

  it("comes back although the shortcut that settled it is still held down", async () => {
    seed(three());
    open("a");
    const done = settleAndAdvance("a");
    document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "s", repeat: true }));
    settleOf("a")?.refuse();
    await done;
    expect(routeId()).toBe("a");
  });

  it("never goes back to a thread that is gone", async () => {
    seed(three());
    open("a");
    const done = settleAndAdvance("a");
    const { a: _gone, ...threads } = getState().threads;
    store.setState({ ...getState(), threads });
    settleOf("a")?.refuse();
    await done;
    expect(routeId()).toBe("b");
  });

  it("offers the way back in the one notice of a sweep", async () => {
    seed(three());
    open("a");
    const done = settleManyAndAdvance(["a", "b"]);
    expect(routeId()).toBe("c");
    document.body.dispatchEvent(hands["a key"]());
    await flush();
    settleOf("a")?.refuse();
    settleOf("b")?.answer();
    await done;
    expect(routeId()).toBe("c");
    offered()?.action?.onClick();
    expect(routeId()).toBe("a");
  });

  it("stays when the answer is lost and the list shows the thread unsettled again", async () => {
    seed(three());
    open("a");
    const done = settleAndAdvance("a");
    offline();
    expect(section("settled")).toEqual([]);
    settleOf("a")?.lose();
    expect(await done).toBe(false);
    expect(routeId()).toBe("b");
  });

  it("stays when a sweep outlives the lost answer of the thread that was open", async () => {
    seed(three());
    open("a");
    const done = settleManyAndAdvance(["a", "b"]);
    await flush();
    settleOf("a")?.lose();
    await flush();
    offline();
    settleOf("b")?.answer();
    await done;
    expect(routeId()).toBe("c");
  });

  it("does not move on under words written while the daemon takes its time", async () => {
    const [a, ...rest] = three();
    seed([{ ...(a as ThreadSummary), active_turn_id: "turn_1" }, ...rest]);
    open("a");
    const done = settleAndAdvance("a");
    document.body.dispatchEvent(hands["dictated words"]());
    settleOf("a")?.answer();
    expect(await done).toBe(true);
    expect(routeId()).toBe("a");
  });

  it("leaves a draft that is open over the thread, at the press and when it is refused", async () => {
    seed(three());
    open("a");
    openNewThread({ host: "atlas", workspace: "/work/api" });
    const done = settleAndAdvance("a");
    expect(getState().ui.newThreadOpen).toBe(true);
    settleOf("a")?.refuse();
    await done;
    expect(getState().ui.newThreadOpen).toBe(true);
    expect(routeId()).toBe("a");
  });

  it("leaves the person in a draft they opened meanwhile", async () => {
    seed(three());
    open("a");
    const done = settleAndAdvance("a");
    openNewThread({ host: "atlas", workspace: "/work/api" });
    settleOf("a")?.refuse();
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
