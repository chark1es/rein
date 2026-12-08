// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { HostSummary, ThreadSummary } from "@/gen";
import type { EventEnvelope, ReadyInfo } from "@/lib/client/types";

type Handlers = {
  status: Array<(snapshot: unknown) => void>;
  event: Array<(envelope: EventEnvelope) => void>;
  ready: Array<(info: ReadyInfo) => void>;
};

type Body = { type: string; [key: string]: unknown };
type FakeClient = {
  name: string;
  handlers: Handlers;
  requests: Body[];
  background: boolean;
  started: number;
  stopped: number;
  [key: string]: unknown;
};

const fake = vi.hoisted(() => {
  type Answer = (body: Body) => unknown;
  const made: FakeClient[] = [];
  function makeClient(name: string, answer: Answer): FakeClient {
    const handlers: Handlers = { status: [], event: [], ready: [] };
    const requests: Body[] = [];
    const client = {
      name,
      handlers,
      requests,
      background: false,
      started: 0,
      stopped: 0,
      request: vi.fn(async (body: Body) => {
        requests.push(body);
        return answer(body);
      }),
      onStatus: (listener: (snapshot: unknown) => void) => {
        handlers.status.push(listener);
        return () => undefined;
      },
      onEvent: (listener: (envelope: EventEnvelope) => void) => {
        handlers.event.push(listener);
        return () => undefined;
      },
      onReady: (listener: (info: ReadyInfo) => void) => {
        handlers.ready.push(listener);
        return () => undefined;
      },
      start() {
        client.started += 1;
      },
      stop() {
        client.stopped += 1;
      },
      seedCursor: () => undefined,
      cursor: () => ({ journalId: null, seq: 0 }),
      replayReady(info: ReadyInfo) {
        for (const listener of handlers.ready) listener(info);
      },
      setBackground(on: boolean) {
        client.background = on;
      },
      isBackground: () => client.background,
      clientMessageIds: true,
    };
    made.push(client);
    return client;
  }
  const lists: Record<string, unknown[]> = {};
  const answerFor =
    (name: string): Answer =>
    (body) => {
      if (body.type === "list_threads") return { type: "threads", threads: lists[name] ?? [] };
      return { type: "ok" };
    };
  return { made, makeClient, lists, answerFor };
});

vi.mock("@/lib/client/config", () => ({
  createClientFromEnv: () => fake.makeClient("local", fake.answerFor("local")),
  readBootConfig: () => ({
    remote: false,
    secure: false,
    localSecure: false,
    mock: false,
    pairing: null,
    token: "t",
  }),
}));

vi.mock("@/lib/platform/phoneStart", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform/phoneStart")>()),
  needsComputer: () => false,
}));

import type { ReinClient } from "@/lib/client/client";
import { inboxForState } from "@/lib/inbox";
import { mergeMachineRows, scopedThreadId, splitThreadId } from "./machines";

type Store = typeof import("./appStore");
let store: Store;

function host(hostId: string, name = hostId): HostSummary {
  return {
    host_id: hostId,
    name,
    platform: "linux",
    online: true,
    last_seen: "2026-01-01T00:00:00.000Z",
    harnesses: ["claude_code"],
    latency_ms: null,
    path: null,
    enabled: true,
  };
}

function thread(threadId: string, hostId: string, title = threadId): ThreadSummary {
  return {
    thread_id: threadId,
    parent_thread_id: null,
    host: hostId,
    harness: "claude_code",
    title,
    workspace_path: "~/code",
    model: "claude-sonnet-4-5",
    runtime_mode: "approval_required",
    reasoning_efforts: [],
    reasoning_efforts_reported: false,
    models: [],
    fast: false,
    tab: "working",
    placed_by_user: false,
    pinned: false,
    snoozed_until: null,
    last_activity: "2026-01-01T00:00:00.000Z",
    agent_state: "idle",
    usage: {
      input_tokens: 0,
      output_tokens: 0,
      cached_input_tokens: 0,
      cost_micros: 0,
      duration_ms: 0,
    },
    unread: false,
    needs_attention: false,
    pending_guest_requests: 0,
    queued_count: 0,
    section: "active",
    order_key: "m",
    pin_order_key: null,
    settled_at: null,
    unsettled_at: null,
    auto_settle: true,
  } as unknown as ThreadSummary;
}

function ready(
  hostId: string,
  machineId: string | null,
  alwaysOn: boolean | null = null,
): ReadyInfo {
  return {
    reconnected: false,
    hosts: [host(hostId)],
    localHostId: hostId,
    daemonTimezone: "",
    threadLifecycle: 3,
    serverVersion: "test",
    selfUpdate: null,
    deviceId: "device_test",
    daemonMachineId: machineId,
    journalId: null,
    snapshotRequired: false,
    resumedFrom: null,
    alwaysOn,
  };
}

function online() {
  return {
    status: "online",
    attempt: 0,
    transport: "direct",
    lastConnectedAt: 1,
    lastEventAt: null,
    latencyMs: null,
    error: null,
  };
}

function clientNamed(name: string) {
  const found = fake.made.find((client) => client.name === name);
  if (!found) throw new Error(`no client ${name}`);
  return found;
}

async function settle(): Promise<void> {
  for (let index = 0; index < 5; index += 1) await Promise.resolve();
  store.flushEvents();
}

const LAPTOP = "machine:m_laptop";

describe("every computer at once (ADR-115)", () => {
  beforeEach(async () => {
    window.localStorage.clear();
    window.history.replaceState(null, "", "/");
    fake.made.length = 0;
    vi.resetModules();
    store = await import("./appStore");
    const { keepMachine, startConnection } = store;
    fake.lists.local = [thread("t_1", "host_desk", "On the desktop")];
    // The laptop's journal happens to use the same id: ids are per daemon.
    fake.lists.laptop = [thread("t_1", "host_laptop", "On the laptop")];
    startConnection();
    const local = clientNamed("local");
    for (const listener of local.handlers.status) listener(online());
    for (const listener of local.handlers.ready) listener(ready("host_desk", "m_desk"));
    await settle();
    keepMachine(
      LAPTOP,
      { name: "Laptop" },
      () => fake.makeClient("laptop", fake.answerFor("laptop")) as unknown as ReinClient,
    );
    const laptop = clientNamed("laptop");
    for (const listener of laptop.handlers.status) listener(online());
    for (const listener of laptop.handlers.ready) listener(ready("host_laptop", "m_laptop", false));
    await settle();
  });

  it("keeps another computer connected in the background with its own list", () => {
    const laptop = clientNamed("laptop");
    expect(laptop.started).toBe(1);
    expect(laptop.background).toBe(true);
    const state = store.getState();
    expect(state.focus).toBe("local");
    expect(state.threads.t_1?.title).toBe("On the desktop");
    expect(state.elsewhere[LAPTOP]?.threads.t_1?.title).toBe("On the laptop");
    // Its hello said it is often offline; the device remembers that.
    expect(state.machines[LAPTOP]).toMatchObject({ name: "Laptop", alwaysOn: false });
  });

  it("lists both computers' threads once each, even with the same id", () => {
    const state = store.getState();
    const others = Object.entries(state.elsewhere).map(([key, slice]) => ({
      key,
      threads: slice.threads,
      hosts: slice.hosts,
    }));
    const merged = mergeMachineRows({ threads: state.threads, hosts: state.hosts }, others);
    const parts = inboxForState({ ...merged, dropOverlay: null, ui: state.ui }, Date.now(), {
      workingSection: false,
      groupByProject: false,
    });
    const titles = Object.values(parts)
      .flat()
      .map((row) => row.title)
      .sort();
    expect(titles).toEqual(["On the desktop", "On the laptop"]);
    const scoped = scopedThreadId(LAPTOP, "t_1");
    expect(merged.threads[scoped]?.host).toBe(`host_laptop@@${LAPTOP}`);
    expect(merged.hosts[`host_laptop@@${LAPTOP}`]?.name).toBe("host_laptop");
    expect(store.summaryOf(scoped)?.title).toBe("On the laptop");
    expect(store.everyThread(state)).toHaveLength(2);
  });

  it("applies a background computer's events to its own copy only", async () => {
    const laptop = clientNamed("laptop");
    const renamed = { ...thread("t_1", "host_laptop", "Laptop, renamed") };
    for (const listener of laptop.handlers.event)
      listener({ seq: 9, event: { type: "thread_upserted", ...renamed } } as EventEnvelope);
    await settle();
    expect(store.getState().threads.t_1?.title).toBe("On the desktop");
    expect(store.getState().elsewhere[LAPTOP]?.threads.t_1?.title).toBe("Laptop, renamed");
  });

  it("draws nothing for a background computer's streamed tokens", async () => {
    const laptop = clientNamed("laptop");
    let updates = 0;
    const stop = store.store.subscribe(() => {
      updates += 1;
    });
    // 200 tokens of a thread nobody here has open: no list row changes.
    for (let index = 0; index < 200; index += 1) {
      for (const listener of laptop.handlers.event)
        listener({
          seq: 100 + index,
          event: {
            type: "message_delta",
            thread_id: "t_1",
            turn_id: "turn_1",
            item_id: "item_1",
            text: "x",
          },
        } as unknown as EventEnvelope);
    }
    await settle();
    stop();
    expect(updates).toBe(0);
  });

  it("opens another computer's thread with no new handshake or list", async () => {
    const laptop = clientNamed("laptop");
    const local = clientNamed("local");
    const made = fake.made.length;
    const listsBefore = laptop.requests.filter((body) => body.type === "list_threads").length;

    store.openThread(scopedThreadId(LAPTOP, "t_1"));
    await settle();

    const state = store.getState();
    expect(state.focus).toBe(LAPTOP);
    expect(state.ui.route).toEqual({ kind: "thread", threadId: "t_1" });
    expect(state.threads.t_1?.title).toBe("On the laptop");
    expect(state.elsewhere.local?.threads.t_1?.title).toBe("On the desktop");
    // The same clients: nothing was rebuilt or re-dialed, and the list was not read again.
    expect(fake.made.length).toBe(made);
    expect(laptop.started).toBe(1);
    expect(laptop.requests.filter((body) => body.type === "list_threads").length).toBe(listsBefore);
    expect(laptop.background).toBe(false);
    expect(local.background).toBe(true);
    // Its hello was replayed for the features bound to the front, and the
    // store did not read its list again for it.
    expect(laptop.requests.filter((body) => body.type === "list_threads").length).toBe(listsBefore);
    // The thread's own log is read on its own computer, by its own id.
    expect(
      laptop.requests.some((body) => body.type === "get_thread" && body.thread_id === "t_1"),
    ).toBe(true);
    expect(local.requests.some((body) => body.type === "get_thread")).toBe(false);
  });

  it("sends another computer's events to its copy after it left the front", async () => {
    const local = clientNamed("local");
    store.focusMachine(LAPTOP);
    const renamed = thread("t_1", "host_desk", "Desktop, renamed");
    for (const listener of local.handlers.event)
      listener({ seq: 3, event: { type: "thread_upserted", ...renamed } } as EventEnvelope);
    await settle();
    expect(store.getState().threads.t_1?.title).toBe("On the laptop");
    expect(store.getState().elsewhere.local?.threads.t_1?.title).toBe("Desktop, renamed");
    // And back: the desktop's list, as its events left it.
    store.focusMachine("local");
    expect(store.getState().threads.t_1?.title).toBe("Desktop, renamed");
  });

  it("acts on another computer's row through that computer, by its own id", async () => {
    const laptop = clientNamed("laptop");
    const local = clientNamed("local");
    await store.settleThread(scopedThreadId(LAPTOP, "t_1"));
    expect(laptop.requests).toContainEqual({ type: "settle_thread", thread_id: "t_1" });
    expect(local.requests.some((body) => body.type === "settle_thread")).toBe(false);
    expect(store.getState().focus).toBe("local");

    store.visitThread(scopedThreadId(LAPTOP, "t_1"));
    expect(laptop.requests).toContainEqual({ type: "visit_thread", thread_id: "t_1" });
  });

  it("hands the front to this device's own daemon when the computer in front goes", () => {
    store.focusMachine(LAPTOP);
    const laptop = clientNamed("laptop");
    store.releaseMachine(LAPTOP);
    expect(store.getState().focus).toBe("local");
    expect(laptop.stopped).toBe(1);
    expect(store.getState().elsewhere[LAPTOP]).toBeUndefined();
    expect(store.getState().machines[LAPTOP]).toBeUndefined();
  });

  it("splits merged ids back into computer and thread", () => {
    expect(splitThreadId("t_9")).toEqual({ machine: null, threadId: "t_9" });
    expect(splitThreadId(scopedThreadId(LAPTOP, "t_9"))).toEqual({
      machine: LAPTOP,
      threadId: "t_9",
    });
  });
});

describe("a computer that is often offline, at start (T3's rule)", () => {
  beforeEach(async () => {
    window.localStorage.clear();
    window.history.replaceState(null, "", "/");
    // The desktop's daemon said before that it is often offline.
    window.localStorage.setItem("rein.machines.always-on", JSON.stringify({ local: false }));
    fake.made.length = 0;
    fake.lists.laptop = [thread("t_9", "host_laptop", "On the laptop")];
    vi.resetModules();
    store = await import("./appStore");
    store.startConnection();
    store.keepMachine(
      LAPTOP,
      { name: "Laptop" },
      () => fake.makeClient("laptop", fake.answerFor("laptop")) as unknown as ReinClient,
    );
  });

  it("does not hold the app: the first computer that answers comes to the front", async () => {
    const laptop = clientNamed("laptop");
    for (const listener of laptop.handlers.status) listener(online());
    for (const listener of laptop.handlers.ready) listener(ready("host_laptop", "m_laptop"));
    await settle();
    expect(store.getState().focus).toBe(LAPTOP);
    expect(store.getState().threads.t_9?.title).toBe("On the laptop");
  });

  it("stays while the person reads one of its threads", async () => {
    store.navigate({ kind: "thread", threadId: "t_1" });
    const laptop = clientNamed("laptop");
    for (const listener of laptop.handlers.status) listener(online());
    await settle();
    expect(store.getState().focus).toBe("local");
  });
});
