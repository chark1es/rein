// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { HostLoad, HostSummary, ThreadSummary } from "@/gen";
import type { EventEnvelope, ReadyInfo } from "@/lib/client/types";

type Handlers = {
  status: Array<(snapshot: unknown) => void>;
  event: Array<(envelope: EventEnvelope) => void>;
  ready: Array<(info: ReadyInfo) => void>;
  available: Array<(version: string | null) => void>;
  groups: Array<(enabled: boolean) => void>;
  appearance: Array<(appearance: { color: string | null }) => void>;
  hostLoad: Array<(load: HostLoad) => void>;
  damaged: Array<(count: number) => void>;
};

type Body = { type: string; [key: string]: unknown };
type FakeClient = {
  name: string;
  handlers: Handlers;
  requests: Body[];
  follow: (() => readonly string[]) | null;
  background: boolean;
  started: number;
  stopped: number;
  [key: string]: unknown;
};

const fake = vi.hoisted(() => {
  type Answer = (body: Body) => unknown;
  const made: FakeClient[] = [];
  function makeClient(name: string, answer: Answer): FakeClient {
    const handlers: Handlers = {
      status: [],
      event: [],
      ready: [],
      available: [],
      groups: [],
      appearance: [],
      hostLoad: [],
      damaged: [],
    };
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
      onHostUpdateAvailable: (listener: (version: string | null) => void) => {
        handlers.available.push(listener);
        return () => undefined;
      },
      onHostLoad: (listener: (load: HostLoad) => void) => {
        handlers.hostLoad.push(listener);
        return () => undefined;
      },
      onThreadGroupsChanged: (listener: (enabled: boolean) => void) => {
        handlers.groups.push(listener);
        return () => undefined;
      },
      onDamagedThreadsChanged: (listener: (count: number) => void) => {
        handlers.damaged.push(listener);
        return () => undefined;
      },
      onMachineAppearance: (listener: (appearance: { color: string | null }) => void) => {
        handlers.appearance.push(listener);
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
      goesOnFrom: () => true,
      threadWatch: true,
      follow: null as (() => readonly string[]) | null,
      followThreads(provider: () => readonly string[]) {
        client.follow = provider;
      },
    };
    made.push(client);
    return client;
  }
  const lists: Record<string, unknown[]> = {};
  /** The journal head each computer's list names (ADR-204); none for an older daemon. */
  const heads: Record<string, number> = {};
  /** The number of unreadable threads each computer's list names (ADR-302). */
  const damaged: Record<string, number> = {};
  const projects: Record<string, unknown[]> = {};
  const homes: Record<string, string> = {};
  /** One-off answers to `list_projects`, in order, before the usual one. */
  const projectAnswers: Record<string, Array<() => unknown>> = {};
  const answerFor =
    (name: string): Answer =>
    (body) => {
      if (body.type === "list_threads") {
        return {
          type: "threads",
          threads: lists[name] ?? [],
          head_seq: heads[name],
          damaged_thread_count: damaged[name],
        };
      }
      if (body.type === "set_machine_appearance") {
        return { type: "machine_appearance", appearance: body.appearance };
      }
      if (body.type === "list_projects") {
        const next = projectAnswers[name]?.shift();
        if (next) return next();
        return { type: "projects", projects: projects[name] ?? [] };
      }
      if (body.type === "browse_directories") {
        return {
          type: "directories",
          listing: { path: homes[name] ?? "/", home: homes[name] ?? null, entries: [], git: false },
        };
      }
      if (body.type === "get_thread") {
        const summary = (lists[name] ?? []).find(
          (row) => (row as { thread_id: string }).thread_id === body.thread_id,
        );
        if (summary) return { type: "thread", summary, events: [], next_seq: 0, more: false };
      }
      return { type: "ok" };
    };
  return { made, makeClient, lists, heads, damaged, projects, homes, projectAnswers, answerFor };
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
import { ensureNamespaces } from "@/lib/i18n";
import { inboxForState } from "@/lib/inbox";
import {
  defaultNewThreadMachine,
  LOCAL_MACHINE,
  mergedRows,
  mergeMachineRows,
  scopedHostId,
  scopedThreadId,
  splitThreadId,
} from "./machines";

await ensureNamespaces(["library"]);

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
    followedThreads: null,
    daemonBootId: null,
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
const STUDIO = "machine:m_studio";

describe("every computer at once (ADR-115)", () => {
  beforeEach(async () => {
    window.localStorage.clear();
    window.history.replaceState(null, "", "/");
    fake.made.length = 0;
    for (const name of Object.keys(fake.heads)) delete fake.heads[name];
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

  it("sends a reply that waited for a computer added over SSH, though its rein names nothing", async () => {
    const BOX = "ssh:0123456789abcdef";
    fake.lists.box = [thread("t_1", "host_box", "On the box")];
    store.keepMachine(
      BOX,
      { name: "Box" },
      () => fake.makeClient("box", fake.answerFor("box")) as unknown as ReinClient,
    );
    const box = clientNamed("box");
    const connect = async () => {
      for (const listener of box.handlers.status) listener(online());
      for (const listener of box.handlers.ready) listener(ready("host_box", null));
      await settle();
    };
    await connect();
    for (const listener of box.handlers.status) listener({ ...online(), status: "offline" });
    expect(await store.sendMessage(scopedThreadId(BOX, "t_1"), "for the box")).toBe("queued");
    await connect();
    await vi.waitFor(() =>
      expect(box.requests.filter(({ type }) => type === "send_message")).toMatchObject([
        { text: "for the box" },
      ]),
    );
  });

  it("releases speculative watches when a background computer's link slows", async () => {
    const local = clientNamed("local");
    store.prefetchThread("t_1");
    await settle();
    expect(local.follow?.()).toEqual(["t_1"]);
    store.focusMachine(LAPTOP);
    expect(local.follow?.()).toEqual(["t_1"]);
    for (const listener of local.handlers.status) {
      listener({ ...online(), transport: "relay", latencyMs: 800 });
    }
    expect(local.follow?.()).toEqual([]);
    store.focusMachine("local");
    expect(store.warmThreadsForTests()).toEqual([]);
  });

  it("has an archive when any connected computer does, whichever is in front", () => {
    expect(store.anyThreadArchive()).toBe(false);
    store.patchMachine(LAPTOP, () => ({ threadLifecycle: 6 }));
    expect(store.threadArchiveFor("t_1")).toBe(false);
    expect(store.anyThreadArchive()).toBe(true);
    store.focusMachine(LAPTOP);
    expect(store.anyThreadArchive()).toBe(true);
  });

  it("keeps the immediate retry snapshot when focusing a parked computer", () => {
    const app = clientNamed("laptop");
    const parked = { ...online(), status: "degraded", nextRetryAt: Date.now() + 180_000 };
    for (const listener of app.handlers.status) listener(parked);
    // A real client publishes the woken retry from inside setBackground.
    app.setBackground = (background: boolean) => {
      app.background = background;
      if (!background)
        for (const listener of app.handlers.status) listener({ ...parked, nextRetryAt: null });
    };
    store.focusMachine(LAPTOP);
    expect(store.getState().connection.nextRetryAt).toBeNull();
  });

  it("refreshes the background list once for broken events on unopened threads", async () => {
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    const app = clientNamed("laptop");
    app.requests.length = 0;
    try {
      for (const send of app.handlers.event) {
        for (const id of ["t_1", "other"]) {
          const event = { type: "thread_upserted" as const, ...thread(id, "host_laptop") };
          Object.defineProperty(event, "title", {
            get() {
              throw new Error("broken summary");
            },
          });
          send({ seq: 2, event });
        }
      }
      store.flushEvents();
      await settle();
      expect(app.requests).toMatchObject([{ type: "list_threads" }]);
    } finally {
      log.mockRestore();
    }
  });

  it("folds past a bad event and repairs each computer's own log only once", async () => {
    await store.loadThread("t_1");
    store.focusMachine(LAPTOP);
    await store.loadThread("t_1");
    store.focusMachine(LOCAL_MACHINE);
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      for (const name of ["local", "laptop"]) {
        const app = clientNamed(name);
        app.requests.length = 0;
        for (const send of app.handlers.event) {
          send({ seq: 1, event: { type: "thread_upserted", ...thread("before", name) } });
          for (const seq of [2, 3]) {
            send({
              seq,
              event: { type: "item_completed", thread_id: "t_1", item: null },
            } as unknown as EventEnvelope);
          }
          send({ seq: 4, event: { type: "thread_upserted", ...thread("after", name) } });
        }
      }
      store.flushEvents();
      const state = store.getState();
      for (const slice of [state, state.elsewhere[LAPTOP]]) {
        expect(slice?.threads.before).toBeDefined();
        expect(slice?.threads.after).toBeDefined();
      }
      expect(log.mock.calls).toEqual(Array(2).fill(["Failed to fold event", "item_completed", 2]));
      expect(clientNamed("laptop").requests).toHaveLength(0);
      await settle();
      store.focusMachine(LAPTOP);
      for (const name of ["local", "laptop"]) {
        expect(
          clientNamed(name).requests.filter((body) => body.type === "get_thread"),
        ).toMatchObject([{ thread_id: "t_1", since_seq: 0 }]);
      }
    } finally {
      log.mockRestore();
    }
  });

  it("drops an older page still being read when its computer goes to the back (ADR-229)", async () => {
    const local = clientNamed("local");
    local.threadTail = true;
    const summary = fake.lists.local?.[0];
    let answerOlder: (value: unknown) => void = () => undefined;
    const answer = fake.answerFor("local");
    (local.request as ReturnType<typeof vi.fn>).mockImplementation(async (body: Body) => {
      local.requests.push(body);
      if (body.type !== "get_thread") return answer(body);
      if (body.before_seq === undefined) {
        return { type: "thread", summary, events: [], next_seq: 50, more: false, earlier: 40 };
      }
      return new Promise((resolve) => {
        answerOlder = resolve;
      });
    });
    await store.loadThread("t_1");
    expect(store.getState().logs.t_1?.earlier).toBe(40);
    const reading = store.loadEarlierTurns("t_1");
    expect(store.getState().logs.t_1?.loadingEarlier).toBe(true);

    store.focusMachine(LAPTOP);
    expect(store.getState().elsewhere[LOCAL_MACHINE]?.logs.t_1?.loadingEarlier).toBeUndefined();
    answerOlder({ type: "thread", summary, events: [], next_seq: 0, more: false });
    await reading;
    // The answer touched neither the laptop's log of the same id nor the parked one.
    expect(store.getState().logs.t_1?.loadingEarlier).toBeUndefined();
    expect(store.getState().elsewhere[LOCAL_MACHINE]?.logs.t_1?.earlier).toBe(40);

    store.focusMachine(LOCAL_MACHINE);
    const back = store.getState().logs.t_1;
    expect(back?.loadingEarlier).toBeUndefined();
    expect(back?.earlier).toBe(40);
    // The line offers the turns again, and asking reads them.
    local.requests.length = 0;
    void store.loadEarlierTurns("t_1");
    expect(local.requests.filter((body) => body.type === "get_thread")).toMatchObject([
      { thread_id: "t_1", before_seq: 40 },
    ]);
  });

  it("refreshes only the affected list after an unscoped fold failure", () => {
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    const app = clientNamed("laptop");
    app.requests.length = 0;
    try {
      for (const send of app.handlers.event) {
        send({ seq: 5, event: { type: "hosts_changed", hosts: null } } as unknown as EventEnvelope);
      }
      store.flushEvents();
      expect(app.requests).toMatchObject([{ type: "list_threads" }]);
    } finally {
      log.mockRestore();
    }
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

  it("retries the named computer's failed list without switching focus", async () => {
    const laptop = clientNamed("laptop");
    const front = clientNamed("local");
    const before = front.requests.length;
    vi.mocked(laptop.request as () => Promise<unknown>).mockRejectedValueOnce(
      new Error("list failed"),
    );
    void store.retryThreadList(LAPTOP);
    await settle();
    expect(store.getState().elsewhere[LAPTOP]?.threadsError).toBeTruthy();
    expect(store.getState().elsewhere[LAPTOP]?.threads.t_1?.title).toBe("On the laptop");
    fake.lists.laptop = [thread("t_1", "host_laptop", "Refreshed")];
    void store.retryThreadList(LAPTOP);
    expect(store.getState().elsewhere[LAPTOP]?.loadingThreads).toBe(true);
    await settle();
    expect(store.getState().elsewhere[LAPTOP]?.threadsError).toBeNull();
    expect(store.getState().elsewhere[LAPTOP]?.threads.t_1?.title).toBe("Refreshed");
    expect(front.requests).toHaveLength(before);
    expect(store.getState().focus).toBe("local");
  });

  it("keeps each computer's offered release current as its daemon finds one (ADR-138)", async () => {
    const updatable = {
      method: "daemon" as const,
      blocked: null,
      allowed: true,
      busy: false,
      not_applied_version: null,
    };
    const local = clientNamed("local");
    const laptop = clientNamed("laptop");
    for (const listener of local.handlers.ready) {
      listener({ ...ready("host_desk", "m_desk"), selfUpdate: updatable });
    }
    for (const listener of laptop.handlers.ready) {
      listener({ ...ready("host_laptop", "m_laptop", false), selfUpdate: updatable });
    }
    await settle();
    for (const listener of local.handlers.available) listener("9.0.0");
    for (const listener of laptop.handlers.available) listener("9.1.0");
    expect(store.getState().selfUpdate?.available_version).toBe("9.0.0");
    expect(store.getState().elsewhere[LAPTOP]?.selfUpdate?.available_version).toBe("9.1.0");
    // The release was pulled: the front stops offering it.
    for (const listener of local.handlers.available) listener(null);
    expect(store.getState().selfUpdate?.available_version).toBeUndefined();
  });

  describe("load warnings (ADR-140)", () => {
    const warning: HostLoad = {
      memory: "severe",
      disk: "none",
      cpu: "none",
      since: { memory: "2026-12-14T15:00:00Z" },
      agents: [{ thread_id: "t_1", harness: "claude_code", memory_bytes: 4 * 1024 ** 3 }],
      agents_by: "memory",
    };
    const calm: HostLoad = {
      memory: "none",
      disk: "none",
      cpu: "none",
      since: {},
      agents: [],
      agents_by: "memory",
    };

    async function laptopSays(hello: HostLoad) {
      const laptop = clientNamed("laptop");
      for (const listener of laptop.handlers.ready) {
        listener({ ...ready("host_laptop", "m_laptop", false), hostLoad: hello });
      }
      await settle();
      return laptop;
    }

    it("keeps a clear pushed after the hello when the computer comes to the front", async () => {
      const loads = await import("@/features/hostLoad/hostLoadStore");
      const laptop = await laptopSays(warning);
      expect(loads.getHostLoads()[LAPTOP]?.memory).toBe("severe");
      for (const listener of laptop.handlers.hostLoad) listener(calm);
      expect(loads.getHostLoads()[LAPTOP]?.memory).toBe("none");
      // The focus replays the laptop's hello; its old warning must not return.
      store.focusMachine(LAPTOP);
      await settle();
      expect(loads.getHostLoads()[LAPTOP]?.memory).toBe("none");
      expect(loads.getHostLoads()[LAPTOP]?.agents).toEqual([]);
    });

    it("keeps a warning pushed after the hello when the computer comes to the front", async () => {
      const loads = await import("@/features/hostLoad/hostLoadStore");
      const laptop = await laptopSays(calm);
      for (const listener of laptop.handlers.hostLoad) listener(warning);
      store.focusMachine(LAPTOP);
      await settle();
      expect(loads.getHostLoads()[LAPTOP]?.memory).toBe("severe");
      // And back again: the laptop's word stays its own.
      store.focusMachine("local");
      await settle();
      expect(loads.getHostLoads()[LAPTOP]?.memory).toBe("severe");
    });

    it("hides a computer's warning while its socket is down and shows it again when back", async () => {
      const loads = await import("@/features/hostLoad/hostLoadStore");
      const laptop = await laptopSays(warning);
      expect(
        loads.loadCulprit(loads.getHostLoads(), scopedThreadId(LAPTOP, "t_1"), "local"),
      ).not.toBeNull();
      // The socket dropped; the client retries.
      for (const listener of laptop.handlers.status) {
        listener({ ...online(), status: "degraded", attempt: 1 });
      }
      expect(loads.getHostLoads()[LAPTOP]).toBeUndefined();
      expect(
        loads.loadCulprit(loads.getHostLoads(), scopedThreadId(LAPTOP, "t_1"), "local"),
      ).toBeNull();
      // Back: what it said shows again until its next hello says more.
      for (const listener of laptop.handlers.status) listener(online());
      expect(loads.getHostLoads()[LAPTOP]?.memory).toBe("severe");
      // Gone for good: forgotten.
      for (const listener of laptop.handlers.status) listener({ ...online(), status: "offline" });
      for (const listener of laptop.handlers.status) listener(online());
      expect(loads.getHostLoads()[LAPTOP]).toBeUndefined();
    });
  });

  it("keeps each computer's number of unreadable threads, from its hello and its list (ADR-302)", async () => {
    const laptop = clientNamed("laptop");
    const numbers = () => [
      store.getState().damagedThreads,
      store.getState().elsewhere[LAPTOP]?.damagedThreads,
    ];
    // Neither says so: an older daemon, a guest, a device without full access.
    expect(numbers()).toEqual([null, null]);
    fake.damaged.local = 2;
    fake.damaged.laptop = 1;
    for (const listener of laptop.handlers.ready) {
      listener({ ...ready("host_laptop", "m_laptop", false), damagedThreads: 1 });
    }
    expect(numbers()).toEqual([null, 1]);
    await store.retryThreadList("local");
    expect(numbers()).toEqual([2, 1]);
    // One was repaired there: its next list says so, and the front's stays.
    fake.damaged.laptop = 0;
    await store.retryThreadList(LAPTOP);
    expect(numbers()).toEqual([2, 0]);
    // This device lost its full access: nothing is told any more.
    delete fake.damaged.local;
    await store.retryThreadList("local");
    expect(numbers()).toEqual([null, 0]);
    delete fake.damaged.laptop;
  });

  it("hears by itself of a conversation repaired on another device (ADR-325)", async () => {
    const laptop = clientNamed("laptop");
    const count = () => store.getState().elsewhere[LAPTOP]?.damagedThreads;
    const lists = () => laptop.requests.filter((body) => body.type === "list_threads").length;
    for (const listener of laptop.handlers.ready) {
      listener({ ...ready("host_laptop", "m_laptop", false), damagedThreads: 2 });
    }
    await settle();
    const says = (value: number) => {
      for (const listener of laptop.handlers.damaged) listener(value);
    };
    says(2);
    // A list asked for before the count changed says the old one.
    fake.damaged.laptop = 2;
    const asked = lists();
    const slow = store.retryThreadList(LAPTOP);
    fake.damaged.laptop = 1;
    says(1);
    expect(count()).toBe(1);
    await slow;
    expect(count()).toBe(1);
    // No event brings the conversation that can be read again: the list does.
    expect(lists()).toBe(asked + 2);
    await settle();
    // One more that cannot be read takes no list.
    const after = lists();
    says(3);
    expect(count()).toBe(3);
    expect(lists()).toBe(after);
    delete fake.damaged.laptop;
  });

  it("reads the list on the next hello when the one a repair asked for never came", async () => {
    const laptop = clientNamed("laptop");
    const lists = () => laptop.requests.filter((body) => body.type === "list_threads").length;
    const resumed = (damagedThreads: number): ReadyInfo => ({
      ...ready("host_laptop", "m_laptop", false),
      reconnected: true,
      resumedFrom: 40,
      journalId: "j_laptop",
      daemonBootId: "boot_l1",
      damagedThreads,
    });
    const hello = async (info: ReadyInfo) => {
      for (const listener of laptop.handlers.ready) listener(info);
      await settle();
    };
    fake.damaged.laptop = 2;
    await hello({ ...resumed(2), reconnected: false, resumedFrom: null });
    const listed = lists();
    // A resume that missed nothing keeps the list.
    await hello(resumed(2));
    expect(lists()).toBe(listed);

    const request = laptop.request as ReturnType<typeof vi.fn>;
    request.mockRejectedValueOnce(new Error("the connection went"));
    for (const listener of laptop.handlers.damaged) listener(1);
    await settle();
    // The hello says the number that is on screen, and the conversation is still missing.
    fake.damaged.laptop = 1;
    await hello(resumed(1));
    expect(lists()).toBe(listed + 1);
    await hello(resumed(1));
    expect(lists()).toBe(listed + 1);
    delete fake.damaged.laptop;
  });

  it("follows each computer's own Thread groups switch, on every device (ADR-145)", async () => {
    const local = clientNamed("local");
    const laptop = clientNamed("laptop");
    for (const listener of local.handlers.ready) {
      listener({ ...ready("host_desk", "m_desk"), threadGroups: false });
    }
    for (const listener of laptop.handlers.ready) {
      listener({ ...ready("host_laptop", "m_laptop", false), threadGroups: false });
    }
    await settle();
    // Another device turned it on for the laptop only.
    for (const listener of laptop.handlers.groups) listener(true);
    expect(store.getState().threadGroups).toBe(false);
    expect(store.getState().elsewhere[LAPTOP]?.threadGroups).toBe(true);
    for (const listener of local.handlers.groups) listener(true);
    expect(store.getState().threadGroups).toBe(true);
  });

  it("shows each computer's colour from its daemon and follows changes from any device (ADR-150)", async () => {
    const local = clientNamed("local");
    const laptop = clientNamed("laptop");
    for (const listener of laptop.handlers.ready) {
      listener({
        ...ready("host_laptop", "m_laptop", false),
        machineAppearance: true,
        appearance: { color: "violet" },
      });
    }
    await settle();
    expect(store.getState().machines[LAPTOP]).toMatchObject({
      color: "violet",
      colorSupported: true,
    });
    // Another device picked a new colour: the daemon's push lands on the
    // laptop only.
    for (const listener of laptop.handlers.appearance) listener({ color: "rose" });
    expect(store.getState().machines[LAPTOP]?.color).toBe("rose");
    expect(store.getState().machines.local?.color ?? null).toBeNull();
    // Picking one here asks that computer's own daemon, and shows its answer.
    const result = await store.setMachineColor(LAPTOP, "teal");
    expect(result).toEqual({ ok: true });
    expect(laptop.requests.at(-1)).toEqual({
      type: "set_machine_appearance",
      appearance: { color: "teal" },
    });
    expect(local.requests.some((body) => body.type === "set_machine_appearance")).toBe(false);
    expect(store.getState().machines[LAPTOP]?.color).toBe("teal");
    // Remembered on this device for when the laptop cannot be reached.
    expect(JSON.parse(window.localStorage.getItem("rein.machines.colors") ?? "{}")).toMatchObject({
      [LAPTOP]: "teal",
    });
  });

  it("keeps a remembered colour for an older daemon and marks it as unable to store one", async () => {
    window.localStorage.setItem("rein.machines.colors", JSON.stringify({ local: "moss" }));
    const local = clientNamed("local");
    for (const listener of local.handlers.ready) listener(ready("host_desk", "m_desk"));
    await settle();
    expect(store.getState().machines.local).toMatchObject({ colorSupported: false });
  });

  it("puts a front list that answers after another computer came to the front on its own computer", async () => {
    const local = clientNamed("local");
    let answer: (value: unknown) => void = () => undefined;
    (local.request as ReturnType<typeof vi.fn>).mockImplementationOnce(
      (body: Body) =>
        new Promise((resolve) => {
          local.requests.push(body);
          answer = resolve;
        }),
    );
    const loading = store.loadThreads();
    await settle();
    expect(local.requests.at(-1)?.type).toBe("list_threads");

    store.focusMachine(LAPTOP);
    answer({ type: "threads", threads: [thread("t_late", "host_desk", "Desktop, late")] });
    await loading;
    await settle();

    const state = store.getState();
    expect(state.focus).toBe(LAPTOP);
    expect(state.threads.t_late).toBeUndefined();
    expect(state.threads.t_1?.title).toBe("On the laptop");
    expect(state.elsewhere.local?.threads.t_late?.title).toBe("Desktop, late");
    expect(state.elsewhere.local?.loadingThreads).toBe(false);
  });

  it("drops a front list's error once another computer is in front", async () => {
    const local = clientNamed("local");
    let fail: (error: unknown) => void = () => undefined;
    (local.request as ReturnType<typeof vi.fn>).mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          fail = reject;
        }),
    );
    const loading = store.loadThreads();
    await settle();

    store.focusMachine(LAPTOP);
    fail(new Error("socket closed"));
    await loading;
    await settle();

    expect(store.getState().threadsError).toBeNull();
    expect(store.getState().threads.t_1?.title).toBe("On the laptop");
  });

  describe("a subagent's conversation that is open, which no list names", () => {
    const child = (name: string, hostId: string): ThreadSummary => ({
      ...thread("t_child", hostId, `Subagent on ${name}`),
      parent_thread_id: "t_1",
    });
    const answerWith = (name: string, summary: ThreadSummary) => {
      const app = clientNamed(name);
      const usual = fake.answerFor(name);
      app.request = vi.fn(async (body: Body) =>
        body.type === "get_thread" && body.thread_id === "t_child"
          ? { type: "thread", summary, events: [], next_seq: 0, more: false }
          : usual(body),
      );
    };

    it("stays there when the list is read again, in front and in the back", async () => {
      answerWith("local", child("local", "host_desk"));
      await store.loadThread("t_child");
      expect(store.getState().threads.t_child?.title).toBe("Subagent on local");
      await store.retryThreadList("local");
      expect(store.getState().threads.t_child?.title).toBe("Subagent on local");

      store.focusMachine(LAPTOP);
      await store.retryThreadList("local");
      expect(store.getState().elsewhere.local?.threads.t_child?.title).toBe("Subagent on local");
    });

    it("goes with the next list once its history is not held, as an ordinary thread does", async () => {
      answerWith("local", child("local", "host_desk"));
      await store.loadThread("t_child");
      fake.lists.local = [];
      const { t_child: _closed, ...logs } = store.getState().logs;
      store.store.setState({ ...store.getState(), logs });
      await store.retryThreadList("local");
      expect(store.getState().threads).toEqual({});
    });
  });

  describe("a background computer's list (ADR-204)", () => {
    function upsert(seq: number, summary: ThreadSummary): EventEnvelope {
      return { seq, event: { type: "thread_upserted", ...summary } } as EventEnvelope;
    }

    function hello(name: string, info: ReadyInfo): void {
      for (const listener of clientNamed(name).handlers.ready) listener(info);
    }

    it("keeps rows from events after its head and the objects of rows that did not change", async () => {
      const laptop = clientNamed("laptop");
      const before = store.getState().elsewhere[LAPTOP];
      const unchanged = before?.threads.t_1;
      expect(unchanged).toBeDefined();
      // A turn finished at seq 30 and a thread started at seq 31, while the
      // daemon read its list at head 20; one changed at seq 5 is left out.
      const working = { ...thread("t_busy", "host_laptop"), agent_state: "thinking" };
      const done = { ...working, agent_state: "idle", title: "finished" } as ThreadSummary;
      for (const listener of laptop.handlers.event) {
        listener(upsert(30, done));
        listener(upsert(31, thread("t_new", "host_laptop")));
        listener(upsert(5, thread("t_gone", "host_laptop")));
      }
      await settle();
      fake.lists.laptop = [
        thread("t_1", "host_laptop", "On the laptop"),
        working as unknown as ThreadSummary,
      ];
      fake.heads.laptop = 20;

      hello("laptop", ready("host_laptop", "m_laptop", false));
      await settle();

      const threads = store.getState().elsewhere[LAPTOP]?.threads ?? {};
      expect(threads.t_busy?.agent_state).toBe("idle");
      expect(threads.t_busy?.title).toBe("finished");
      expect(threads.t_new).toBeDefined();
      expect(threads.t_gone).toBeUndefined();
      expect(threads.t_1).toBe(unchanged);
    });

    it("drops another journal's rows when the computer comes back with a new one (ADR-094)", async () => {
      const laptop = clientNamed("laptop");
      hello("laptop", { ...ready("host_laptop", "m_laptop", false), journalId: "jrn_a" });
      await settle();
      // Journal A had gone far: its rows carry seqs far above journal B's head.
      for (const listener of laptop.handlers.event) {
        listener(upsert(40_000, thread("t_old", "host_laptop", "From journal A")));
      }
      await settle();
      expect(store.getState().elsewhere[LAPTOP]?.threads.t_old).toBeDefined();
      fake.lists.laptop = [thread("t_fresh", "host_laptop")];
      fake.heads.laptop = 50;

      // The same machine, with its journal recreated.
      hello("laptop", { ...ready("host_laptop", "m_laptop", false), journalId: "jrn_b" });
      await settle();

      const slice = store.getState().elsewhere[LAPTOP];
      expect(slice?.threads.t_old).toBeUndefined();
      expect(slice?.threads.t_1).toBeUndefined();
      expect(slice?.threads.t_fresh).toBeDefined();
      expect(slice?.threadSeqs.t_old).toBeUndefined();
    });

    it("drops a saved list from another journal once the computer's hello names a new one", async () => {
      fake.lists.studio = [thread("t_fresh", "host_studio")];
      fake.heads.studio = 50;
      store.keepMachine(
        STUDIO,
        { name: "Studio" },
        () => fake.makeClient("studio", fake.answerFor("studio")) as unknown as ReinClient,
      );
      // Its saved list, as `showSavedBackground` installs it, from journal A.
      const state = store.getState();
      const slice = state.elsewhere[STUDIO];
      if (!slice) throw new Error("no studio slice");
      store.store.setState({
        ...state,
        elsewhere: {
          ...state.elsewhere,
          [STUDIO]: {
            ...slice,
            threads: { t_old: thread("t_old", "host_studio", "From journal A") },
            threadSeqs: { t_old: 40_000 },
            loadingThreads: false,
            lastSyncAt: 1,
            savedData: { savedAt: 1, hostKey: "journal:jrn_a" },
          },
        },
      });
      const studio = clientNamed("studio");
      for (const listener of studio.handlers.status) listener(online());

      hello("studio", { ...ready("host_studio", "m_studio"), journalId: "jrn_b" });
      await settle();

      const shown = store.getState().elsewhere[STUDIO];
      expect(shown?.threads.t_old).toBeUndefined();
      expect(shown?.threads.t_fresh).toBeDefined();
      expect(shown?.threadSeqs.t_old).toBeUndefined();
      expect(shown?.savedData).toBeNull();
    });
  });

  it("lists both computers' threads once each, even with the same id", () => {
    const state = store.getState();
    const others = Object.entries(state.elsewhere).map(([key, slice]) => ({
      key,
      threads: slice.threads,
      hosts: slice.hosts,
    }));
    const merged = mergeMachineRows({ threads: state.threads, hosts: state.hosts }, others);
    const parts = inboxForState({ ...merged, ui: state.ui }, Date.now(), {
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

  it("publishes a reconnect's name under the account id in that same hello", async () => {
    const local = clientNamed("local");
    const named: Array<[string | null | undefined, string]> = [];
    const stop = store.onComputerNamed((key, name) => {
      named.push([store.sliceFor(key)?.daemonMachineId, name]);
    });
    for (const listener of local.handlers.ready) {
      listener({ ...ready("host_desk", "m_new"), computerName: "Studio" });
    }
    await settle();
    stop();
    expect(named).toEqual([["m_new", "Studio"]]);
  });

  it("names each computer as it names itself, live on every connection (ADR-141)", async () => {
    const laptop = clientNamed("laptop");
    const named: Array<[string, string]> = [];
    const stop = store.onComputerNamed((key, name) => named.push([key, name]));
    // The laptop's daemon says its name in its hello; Connect's older list
    // read afterwards does not take it back.
    for (const listener of laptop.handlers.ready) {
      listener({ ...ready("host_laptop", "m_laptop", false), computerName: "Big box" });
    }
    await settle();
    expect(store.getState().machines[LAPTOP]).toMatchObject({
      name: "Big box",
      hostName: "host_laptop",
      renameable: true,
    });
    store.keepMachine(LAPTOP, { name: "Laptop" }, () => {
      throw new Error("already connected");
    });
    expect(store.getState().machines[LAPTOP]?.name).toBe("Big box");

    // Renamed from another device: every connection hears it at once.
    for (const listener of laptop.handlers.event)
      listener({
        seq: 10,
        event: {
          type: "hosts_changed",
          hosts: [host("host_laptop")],
          computer_name: "Studio",
        },
      } as EventEnvelope);
    await settle();
    expect(store.getState().machines[LAPTOP]?.name).toBe("Studio");
    expect(named).toEqual([
      [LAPTOP, "Big box"],
      [LAPTOP, "Studio"],
    ]);

    // A rename rein-connect pushed is newer than what the computer said.
    store.noteMachineRenamed(LAPTOP, "Desk");
    expect(store.getState().machines[LAPTOP]?.name).toBe("Desk");
    stop();
  });

  it("names a computer whose daemon predates names after its host", () => {
    // The desktop's own daemon answered without a name.
    expect(store.getState().machines.local).toMatchObject({
      name: "host_desk",
      renameable: false,
    });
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

  it("settles a selection on each computer side by side and says once which did not (ADR-146)", async () => {
    const { shownToasts } = await import("@/test/toasts");
    const { ReinRequestError } = await import("@/lib/client/errors");
    const local = clientNamed("local");
    const laptop = clientNamed("laptop");
    // The desktop holds its first answer: the laptop and the desktop's second
    // thread are asked meanwhile.
    let answerFirst: (value: unknown) => void = () => undefined;
    local.request = vi.fn((body: Body) => {
      local.requests.push(body);
      if (body.type === "settle_thread" && body.thread_id === "t_1") {
        return new Promise((resolve) => {
          answerFirst = resolve;
        });
      }
      return Promise.resolve({ type: "ok" });
    });
    laptop.request = vi.fn(async (body: Body) => {
      laptop.requests.push(body);
      if (body.type === "settle_thread") {
        throw new ReinRequestError({
          code: "conflict",
          message: "A turn is running.",
          retryable: false,
        } as never);
      }
      return { type: "ok" };
    });
    const before = shownToasts().length;
    const settling = store.runBulkThreadAction("settle", [
      "t_1",
      scopedThreadId(LAPTOP, "t_1"),
      "t_2",
    ]);
    await settle();
    const settles = (client: FakeClient) =>
      client.requests.filter((body) => body.type === "settle_thread").map((body) => body.thread_id);
    // Neither the desktop's slow first answer nor the laptop holds up the rest.
    expect(settles(local)).toEqual(["t_1", "t_2"]);
    expect(settles(laptop)).toEqual(["t_1"]);
    answerFirst({ type: "ok" });
    const done = await settling;
    expect(settles(local)).toEqual(["t_1", "t_2"]);
    expect([...done]).toEqual(["t_1", "t_2"]);
    const raised = shownToasts().slice(before);
    // One notice for the failure, naming the computer and its reason, and no
    // toast per thread; the settled ones still get their one Undo.
    const failure = raised.filter((toast) => toast.variant === "error");
    expect(failure).toEqual([
      expect.objectContaining({
        title: "2 of 3 threads settled",
        description: "1 thread on Laptop did not change. A turn is running.",
      }),
    ]);
    expect(raised.map((toast) => toast.title)).toContain("Settled 2 threads");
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

  it("targets the background computer's observed turn on Send now", async () => {
    const laptop = clientNamed("laptop");
    const thread = store.getState().elsewhere[LAPTOP]?.threads.t_1;
    if (!thread) throw new Error("missing laptop thread");
    store.upsertThreadOn(LAPTOP, { ...thread, active_turn_id: "laptop_turn" });
    await store.sendQueuedNow(scopedThreadId(LAPTOP, "t_1"), "row");
    expect(laptop.requests).toContainEqual(
      expect.objectContaining({
        type: "queue_message",
        thread_id: "t_1",
        action: { type: "send_now", turn_id: "laptop_turn" },
      }),
    );
  });

  it("sends a reply queued on a computer through it after another comes to the front", async () => {
    const laptop = clientNamed("laptop");
    const local = clientNamed("local");
    store.focusMachine(LAPTOP);
    for (const listener of laptop.handlers.status) listener({ ...online(), status: "offline" });
    expect(await store.sendMessage("t_1", "from the laptop")).toBe("queued");
    // Send and next: the desktop is in front before the laptop answers.
    store.focusMachine("local");
    for (const listener of laptop.handlers.status) listener(online());
    await settle();
    await settle();

    expect(laptop.requests).toContainEqual(
      expect.objectContaining({ type: "send_message", thread_id: "t_1", text: "from the laptop" }),
    );
    expect(local.requests.some((body) => body.type === "send_message")).toBe(false);
    // Its row is the laptop's, marked sent there; the desktop's thread of the
    // same id shows nothing of it.
    expect(store.getState().elsewhere[LAPTOP]?.logs.t_1?.pending).toEqual([
      expect.objectContaining({ text: "from the laptop", sending: false, waiting: false }),
    ]);
    expect(store.getState().logs.t_1?.pending ?? []).toEqual([]);
  });

  it("never reports a reply as Not sent because another computer is in front", async () => {
    const laptop = clientNamed("laptop");
    store.focusMachine(LAPTOP);
    for (const listener of laptop.handlers.status) listener({ ...online(), status: "offline" });
    expect(await store.sendMessage("t_1", "still waiting")).toBe("queued");
    store.focusMachine("local");
    await settle();
    // The laptop is still out of reach: the reply waits on its row there.
    expect(store.getState().elsewhere[LAPTOP]?.logs.t_1?.pending).toEqual([
      expect.objectContaining({ text: "still waiting", waiting: true }),
    ]);
    expect(store.getState().elsewhere[LAPTOP]?.logs.t_1?.pending[0]?.unsent).toBeFalsy();
    await settle();
    // Nothing was sent to the desktop's daemon under the laptop's id, and the
    // reply was not given up on: once the laptop answers, it goes there.
    expect(clientNamed("local").requests.some((body) => body.type === "send_message")).toBe(false);
    for (const listener of laptop.handlers.status) listener(online());
    await settle();
    await settle();
    expect(laptop.requests).toContainEqual(
      expect.objectContaining({ type: "send_message", text: "still waiting" }),
    );
  });

  it("marks and clears an action on the computer it was sent to", async () => {
    const laptop = clientNamed("laptop");
    let answer: (value: unknown) => void = () => undefined;
    laptop.request = vi.fn((body: Body) => {
      laptop.requests.push(body);
      return new Promise((resolve) => {
        answer = resolve;
      });
    });
    const settling = store.settleThread(scopedThreadId(LAPTOP, "t_1"));
    expect(store.getState().elsewhere[LAPTOP]?.pendingActions.t_1).toBe("settle");
    expect(Object.values(store.getState().pendingActions).filter(Boolean)).toEqual([]);
    // The laptop comes to the front while its answer is on the way.
    store.focusMachine(LAPTOP);
    expect(store.getState().pendingActions.t_1).toBe("settle");
    answer({ type: "ok" });
    await settling;
    const state = store.getState();
    expect(state.pendingActions.t_1).toBeUndefined();
    expect(Object.values(state.elsewhere.local?.pendingActions ?? {}).filter(Boolean)).toEqual([]);
  });

  it("asks for thread extras on the thread's own computer", async () => {
    const extras = await import("@/features/threads/extras");
    const laptop = clientNamed("laptop");
    const local = clientNamed("local");
    const side = { ...thread("t_side", "host_laptop", "A side question"), side_chat_of: "t_1" };
    laptop.request = vi.fn(async (body: Body) => {
      laptop.requests.push(body);
      if (body.type === "start_side_chat") {
        return { type: "thread_forked", thread_id: "t_side", summary: side };
      }
      if (body.type === "regenerate_thread_title") {
        return {
          type: "thread_renamed",
          summary: thread("t_1", "host_laptop", "A better title"),
        };
      }
      return { type: "ok" };
    });

    await extras.regenerateTitle(scopedThreadId(LAPTOP, "t_1"));
    expect(laptop.requests).toContainEqual({ type: "regenerate_thread_title", thread_id: "t_1" });
    expect(store.getState().elsewhere[LAPTOP]?.threads.t_1?.title).toBe("A better title");
    expect(store.getState().threads.t_1?.title).toBe("On the desktop");

    const id = await extras.startSideChat(scopedThreadId(LAPTOP, "t_1"), null, "why?");
    expect(id).toBe(scopedThreadId(LAPTOP, "t_side"));
    expect(laptop.requests).toContainEqual(
      expect.objectContaining({ type: "start_side_chat", thread_id: "t_1" }),
    );
    expect(local.requests.some((body) => body.type.includes("side_chat"))).toBe(false);
    expect(store.getState().elsewhere[LAPTOP]?.threads.t_side).toBeDefined();
    expect(store.getState().threads.t_side).toBeUndefined();
    // In the merged list the side chat names its own thread, on its own computer.
    const merged = mergedRows(store.getState());
    expect(merged.threads[scopedThreadId(LAPTOP, "t_side")]?.side_chat_of).toBe(
      scopedThreadId(LAPTOP, "t_1"),
    );
  });

  it("opens a side chat named by a notification on its own computer", async () => {
    const { openThreadOrSideChat } = await import("@/features/sideChats/navigation");
    const sideChats = await import("@/features/sideChats/sideChatStore");
    const side = { ...thread("t_side", "host_laptop"), side_chat_of: "t_1" };
    const laptop = clientNamed("laptop");
    for (const listener of laptop.handlers.event)
      listener({ seq: 20, event: { type: "thread_upserted", ...side } } as EventEnvelope);
    await settle();

    openThreadOrSideChat(scopedThreadId(LAPTOP, "t_side"));
    const state = store.getState();
    expect(state.focus).toBe(LAPTOP);
    expect(state.ui.route.kind).toBe("thread");
    expect(["t_1", "t_side"]).toContain(
      state.ui.route.kind === "thread" ? state.ui.route.threadId : null,
    );
    expect(sideChats.selectedSideChat("t_1")).toBe("t_side");
    // The desktop's thread of the same id keeps no choice of the laptop's.
    store.focusMachine("local");
    expect(sideChats.selectedSideChat("t_1")).toBeUndefined();
  });

  it("drops the MCP approvals of the computer that left the front", async () => {
    const mcp = await import("@/features/mcp/store");
    mcp.setMcpRequesterForTests(() => new Promise(() => undefined));
    mcp.ensureMcpEvents();
    mcp.applyMcpEvent({
      type: "mcp_share_approval_requested",
      approval: {
        approval_id: "ap_1",
        machine: "host_desk",
        server: "playwright",
        tool: "browse",
        arguments_preview: "{}",
        requested_at: "2026-01-01T00:00:00.000Z",
        expires_at: "2099-01-01T00:00:00.000Z",
      },
    } as never);
    expect(mcp.getMcpState().approvals).toHaveLength(1);
    // A computer that has not answered yet: no hello to replay, nothing read.
    store.keepMachine(
      "machine:m_box",
      { name: "Box" },
      () => fake.makeClient("box", fake.answerFor("box")) as unknown as ReinClient,
    );
    store.focusMachine("machine:m_box");
    expect(mcp.getMcpState().approvals).toEqual([]);
    mcp.stopMcpEvents();
    mcp.setMcpRequesterForTests(null);
  });

  it("keeps a background computer's feature frames out of the front's stores", async () => {
    const frames = await import("@/lib/client/frames");
    const models = await import("@/features/models/modelStore");
    const schedules = await import("@/features/schedules/store");
    const usage = await import("@/features/usage/usageStore");
    models.startModelWatch();
    usage.startUsageWatch();
    // Task frames come from every computer (Settings lists each one's tasks,
    // ADR-159); a list takes only its own computer's, as Settings routes them.
    const stopSchedules = frames.onScheduleFrame((event, source) => {
      if (frames.frameMachine(source, "local") === "local") schedules.applyScheduleEvent(event);
    });
    const local = clientNamed("local");
    const laptop = clientNamed("laptop");
    const catalog = {
      harness: "claude_code",
      status: "ready",
      models: [
        { id: "laptop-only", display_name: null, description: null, is_default: true, efforts: [] },
      ],
      source: { kind: "harness" },
      fetched_at: "2026-01-01T00:00:00.000Z",
      error: null,
      refreshing: false,
      revision: 999,
    } as never;
    const task = { task_id: "task_laptop", name: "Laptop task" } as never;
    const limit = {
      harness: "claude_code",
      thread_id: "t_1",
      observed_at: "2026-01-01T00:00:00.000Z",
    } as never;
    const modelsBefore = models.getModelState();
    const schedulesBefore = schedules.getSchedulesState();
    const usageBefore = usage.getUsageState();
    const listsBefore = local.requests.filter((body) => body.type === "list_threads").length;
    const laptopListsBefore = laptop.requests.filter((body) => body.type === "list_threads").length;

    frames.emitHarnessModelsFrame(laptop, catalog);
    frames.emitScheduleFrame(laptop, { kind: "upserted", task });
    frames.emitUsageFrame(laptop, { type: "schedule_changed", schedule: null });
    frames.emitUsageFrame(laptop, { type: "limit_status", status: limit });
    frames.emitUsageFrame(laptop, {
      type: "usage_tick",
      thread_id: "t_1",
      run_id: "r_1",
      usage: { input_tokens: 1, output_tokens: 1 },
      tps: 1,
      elapsed_ms: 1,
      tool_ms: 0,
      at: "2026-01-01T00:00:00.000Z",
    } as never);
    await settle();

    expect(models.getModelState()).toBe(modelsBefore);
    expect(schedules.getSchedulesState()).toBe(schedulesBefore);
    expect(usage.getUsageState()).toBe(usageBefore);
    expect(local.requests.filter((body) => body.type === "list_threads")).toHaveLength(listsBefore);
    expect(laptop.requests.filter((body) => body.type === "list_threads")).toHaveLength(
      laptopListsBefore,
    );

    // The same frames from the computer in front land.
    frames.emitScheduleFrame(local, { kind: "upserted", task });
    expect(schedules.getSchedulesState().tasks).toHaveLength(1);
    frames.emitUsageFrame(local, { type: "schedule_changed", schedule: null });
    await settle();
    expect(local.requests.filter((body) => body.type === "list_threads").length).toBe(
      listsBefore + 1,
    );
    stopSchedules();
  });

  it("opens the new-thread chooser without moving any computer to the front (ADR-134)", () => {
    store.openNewThread();
    expect(store.getState().focus).toBe("local");
    expect(store.getState().ui.newThreadChooserOpen).toBe(true);
  });

  it("opens a project's draft on its own computer at once, reading nothing again", async () => {
    const laptop = clientNamed("laptop");
    const before = laptop.requests.length;
    expect(
      store.openNewThreadOn(
        { machine: LAPTOP, host: "host_laptop", workspace: "/work/api" },
        { project: "repo:example.com/api" },
      ),
    ).toBe(true);
    await settle();
    const state = store.getState();
    expect(state.focus).toBe(LAPTOP);
    expect(state.ui.newThreadOpen).toBe(true);
    expect(state.ui.newThreadPreset).toEqual({
      host: "host_laptop",
      workspace: "/work/api",
      project: "repo:example.com/api",
      machine: LAPTOP,
    });
    expect(laptop.requests.slice(before).some((body) => body.type === "list_threads")).toBe(false);
  });

  it("keeps the selection on the same row when another computer comes to the front", () => {
    store.openThread("t_1");
    store.navigate({ kind: "inbox" });
    expect(store.getState().ui.selectedThreadId).toBe("t_1");
    store.focusMachine(LAPTOP);
    // The desktop's thread is scoped now; the laptop's own t_1 is another row.
    expect(store.getState().ui.selectedThreadId).toBe(scopedThreadId("local", "t_1"));
    store.focusMachine("local");
    expect(store.getState().ui.selectedThreadId).toBe("t_1");
  });

  it("uses a computer chosen in the hosts menu at once, with the open thread kept on its own (ADR-134)", () => {
    store.openThread("t_1");
    expect(store.bringMachineToFront(LAPTOP)).toBe(true);
    // The desktop's thread stays open and working, with its computer in
    // front for it; the laptop is the one in use already.
    let state = store.getState();
    expect(state.ui.route).toEqual({ kind: "thread", threadId: "t_1" });
    expect(state.focus).toBe("local");
    expect(store.machineInUse(state)).toBe(LAPTOP);
    // New chats start on it.
    expect(window.localStorage.getItem("rein.machines.new-thread")).toBe(LAPTOP);
    // Leaving the thread brings it to the front.
    store.navigate({ kind: "inbox" });
    state = store.getState();
    expect(state.focus).toBe(LAPTOP);
    expect(state.chosenMachine).toBeNull();
  });

  it("opens Add project on the computer the hosts menu chose behind an open thread, then the thread again", () => {
    store.openThread("t_1");
    store.bringMachineToFront(LAPTOP);
    store.openAddProject();
    // The dialog lists and adds on the laptop now.
    expect(store.getState().focus).toBe(LAPTOP);
    expect(store.getState().ui.addProjectOpen).toBe(true);
    store.closeAddProject();
    const state = store.getState();
    expect(state.focus).toBe("local");
    expect(state.ui.route).toEqual({ kind: "thread", threadId: "t_1" });
    // The laptop is still the one in use.
    expect(store.machineInUse(state)).toBe(LAPTOP);
    expect(window.localStorage.getItem("rein.machines.new-thread")).toBe(LAPTOP);
  });

  it("keeps a draft open on its own computer when the hosts menu chooses another (ADR-134)", () => {
    store.openNewThread({ host: "host_desk", workspace: "/home/desk/api" });
    expect(store.bringMachineToFront(LAPTOP)).toBe(true);
    let state = store.getState();
    // Never moved to the laptop's daemon with the desktop's folder.
    expect(state.focus).toBe("local");
    expect(state.ui.newThreadOpen).toBe(true);
    expect(state.ui.newThreadPreset).toEqual({
      host: "host_desk",
      workspace: "/home/desk/api",
      machine: "local",
    });
    expect(store.machineInUse(state)).toBe(LAPTOP);
    store.closeNewThread();
    state = store.getState();
    expect(state.focus).toBe(LAPTOP);
  });

  it("closes a draft when its computer leaves the front any other way (ADR-134)", () => {
    // The start screen's own draft follows the front: it closes, and the
    // start screen opens the new computer's own.
    store.openNewThread({ host: "host_desk", workspace: "/home/desk/api", auto: true });
    expect(store.bringMachineToFront(LAPTOP)).toBe(true);
    const state = store.getState();
    expect(state.focus).toBe(LAPTOP);
    expect(state.ui.newThreadOpen).toBe(false);
    // A draft of the computer that goes is closed too.
    store.openNewThread({ host: "host_laptop", workspace: "/Users/lap/api" });
    store.focusMachine("local");
    expect(store.getState().ui.newThreadOpen).toBe(false);
  });

  it("moves a draft only through its own computer choice, into that computer's folder", () => {
    store.openNewThread({ host: "host_desk", workspace: "/home/desk/api" });
    expect(
      store.openNewThreadOn(
        { machine: LAPTOP, host: "host_laptop", workspace: "/Users/lap/api" },
        { carry: { text: "hello" } },
      ),
    ).toBe(true);
    const state = store.getState();
    expect(state.focus).toBe(LAPTOP);
    expect(state.ui.newThreadOpen).toBe(true);
    expect(state.ui.newThreadPreset).toEqual({
      host: "host_laptop",
      workspace: "/Users/lap/api",
      carry: { text: "hello" },
      machine: LAPTOP,
    });
  });

  it("binds every draft to the computer whose host it names, whatever is in front (ADR-134)", () => {
    // A plain host of a computer in the back brings that computer forward.
    expect(store.openNewThread({ host: "host_laptop", workspace: "/Users/lap/new" })).toBe(true);
    let state = store.getState();
    expect(state.focus).toBe(LAPTOP);
    expect(state.ui.newThreadPreset).toMatchObject({ host: "host_laptop", machine: LAPTOP });
    // A merged-list host (scoped to its computer) loses its scope.
    store.closeNewThread();
    store.focusMachine("local");
    expect(
      store.openNewThread({ host: scopedHostId(LAPTOP, "host_laptop"), workspace: "/Users/lap/x" }),
    ).toBe(true);
    state = store.getState();
    expect(state.focus).toBe(LAPTOP);
    expect(state.ui.newThreadPreset).toMatchObject({ host: "host_laptop", machine: LAPTOP });
    // A host no connected computer has is refused, never opened on the front.
    store.closeNewThread();
    expect(store.openNewThread({ host: "host_gone", workspace: "/x" })).toBe(false);
    expect(store.getState().ui.newThreadOpen).toBe(false);
  });

  it("continues Add project into a draft on the computer it added on, after a switch (ADR-134)", async () => {
    const { beginAddThenThread, markAdded } = await import("@/features/newThread/continueAfterAdd");
    const { moveDraftAfterAdd } = await import("@/features/threads/groups");
    // A desktop thread is open; New thread → Add project… → the laptop.
    store.openThread("t_1");
    beginAddThenThread(moveDraftAfterAdd());
    store.openAddProject();
    expect(store.moveFrontNow(LAPTOP, { park: true })).toBe(true);
    markAdded(
      {
        id: "p_new",
        host: "host_laptop",
        path: "/Users/lap/new",
        name: "new",
        created_at: "2026-01-01T00:00:00Z",
        git: true,
      } as never,
      LAPTOP,
    );
    store.closeAddProject();
    const state = store.getState();
    // The draft is the laptop's, with the laptop in front; the desktop's
    // thread does not come back over it.
    expect(state.focus).toBe(LAPTOP);
    expect(state.ui.route.kind).toBe("inbox");
    expect(state.ui.newThreadOpen).toBe(true);
    expect(state.ui.newThreadPreset).toEqual({
      host: "host_laptop",
      workspace: "/Users/lap/new",
      machine: LAPTOP,
    });
  });

  it("continues Add project on its computer even with another in front by then", async () => {
    const { beginAddThenThread, markAdded } = await import("@/features/newThread/continueAfterAdd");
    const { moveDraftAfterAdd } = await import("@/features/threads/groups");
    beginAddThenThread(moveDraftAfterAdd());
    store.openAddProject();
    // Added on the laptop (a clone it finished, say) while the desktop is in front.
    markAdded(
      {
        id: "p_new",
        host: "host_laptop",
        path: "/Users/lap/new",
        name: "new",
        created_at: "2026-01-01T00:00:00Z",
        git: true,
      } as never,
      LAPTOP,
    );
    store.closeAddProject();
    const state = store.getState();
    expect(state.focus).toBe(LAPTOP);
    expect(state.ui.newThreadPreset).toMatchObject({ host: "host_laptop", machine: LAPTOP });
  });

  it("opens nothing when Add project closes without an add", async () => {
    const { beginAddThenThread, pendingAdd } = await import(
      "@/features/newThread/continueAfterAdd"
    );
    const { moveDraftAfterAdd } = await import("@/features/threads/groups");
    beginAddThenThread(moveDraftAfterAdd());
    store.openAddProject();
    store.closeAddProject();
    expect(store.getState().ui.newThreadOpen).toBe(false);
    expect(pendingAdd()).toBeNull();
  });

  it("reopens a thread Add project's computer choice closed underneath", () => {
    store.openThread("t_1");
    store.openAddProject();
    expect(store.moveFrontNow(LAPTOP, { park: true })).toBe(true);
    expect(store.getState().focus).toBe(LAPTOP);
    store.closeAddProject();
    const state = store.getState();
    expect(state.focus).toBe("local");
    expect(state.ui.route).toEqual({ kind: "thread", threadId: "t_1" });
  });

  it("reopens a draft Add project's computer choice closed underneath, on its own computer", () => {
    store.openNewThread({ host: "host_desk", workspace: "/home/desk/api" });
    store.openAddProject();
    expect(store.moveFrontNow(LAPTOP, { park: true })).toBe(true);
    expect(store.getState().ui.newThreadOpen).toBe(false);
    store.closeAddProject();
    const state = store.getState();
    expect(state.focus).toBe("local");
    expect(state.ui.newThreadPreset).toMatchObject({ host: "host_desk", machine: "local" });
    expect(store.machineInUse(state)).toBe(LAPTOP);
  });

  it("slows the front's probes and holds folding while the phone is put away (ADR-221)", async () => {
    const local = clientNamed("local");
    const laptop = clientNamed("laptop");
    expect(local.background).toBe(false);
    store.setAppAway(true);
    // Every computer probes at the background rate while nobody looks.
    expect(local.background).toBe(true);
    expect(laptop.background).toBe(true);
    const renamed = thread("t_1", "host_desk", "Renamed while away");
    for (const send of local.handlers.event) {
      send({ seq: 9, event: { type: "thread_upserted", ...renamed } } as EventEnvelope);
    }
    await new Promise((resolve) => setTimeout(resolve, 50));
    // Nothing folded for nobody: it waits for the app to come back.
    expect(store.queuedEventCountForTests()).toBe(1);
    expect(store.getState().threads.t_1?.title).toBe("On the desktop");

    store.setAppAway(false);
    expect(store.queuedEventCountForTests()).toBe(0);
    expect(store.getState().threads.t_1?.title).toBe("Renamed while away");
    expect(local.background).toBe(false);
    // The computer not in front stays in the background.
    expect(laptop.background).toBe(true);
  });

  it("stops every computer's redials while put away, except where a reply waits (ADR-297)", async () => {
    const holds: Record<string, (() => boolean) | null> = {};
    for (const name of ["local", "laptop"]) {
      clientNamed(name).holdRetries = (needed: (() => boolean) | null) => {
        holds[name] = needed;
      };
    }
    // A reply written while the laptop was out of reach.
    for (const listener of clientNamed("laptop").handlers.status) {
      listener({ ...online(), status: "degraded" });
    }
    void store.sendMessage(scopedThreadId(LAPTOP, "t_1"), "On my way");
    store.setAppAway(true);
    expect(holds.local?.()).toBe(false);
    expect(holds.laptop?.()).toBe(true);

    // Sent: nothing waits for the laptop any more.
    for (const listener of clientNamed("laptop").handlers.status) listener(online());
    await vi.waitFor(() => expect(holds.laptop?.()).toBe(false));

    store.setAppAway(false);
    expect(holds).toEqual({ local: null, laptop: null });
  });

  it("keeps a computer brought to the front at the background rate while put away", () => {
    store.setAppAway(true);
    store.focusMachine(LAPTOP);
    expect(clientNamed("laptop").background).toBe(true);
    store.setAppAway(false);
    expect(clientNamed("laptop").background).toBe(false);
    expect(clientNamed("local").background).toBe(true);
  });

  describe("a tapped phone alert opens its thread on its own computer (ADR-221)", () => {
    it("brings the alert's computer to the front instead of asking the one in front", async () => {
      const local = clientNamed("local");
      const laptop = clientNamed("laptop");
      expect(store.getState().focus).toBe("local");
      store.openLinkedThread({ threadId: "t_1", machineId: "m_laptop" });
      await settle();
      const state = store.getState();
      expect(state.focus).toBe(LAPTOP);
      expect(state.ui.route).toEqual({ kind: "thread", threadId: "t_1" });
      expect(state.threads.t_1?.title).toBe("On the laptop");
      expect(
        laptop.requests.some((body) => body.type === "get_thread" && body.thread_id === "t_1"),
      ).toBe(true);
      expect(local.requests.some((body) => body.type === "get_thread")).toBe(false);
    });

    it("opens on the computer in front when the alert names it", async () => {
      // The desktop's own daemon is machine m_desk on the account.
      store.openLinkedThread({ threadId: "t_1", machineId: "m_desk" });
      await settle();
      const state = store.getState();
      expect(state.focus).toBe("local");
      expect(state.ui.route).toEqual({ kind: "thread", threadId: "t_1" });
      expect(state.threads.t_1?.title).toBe("On the desktop");
    });

    it("opens an older alert with no computer on the computer in front", async () => {
      store.openLinkedThread({ threadId: "t_1", machineId: null });
      await settle();
      expect(store.getState().focus).toBe("local");
      expect(store.getState().ui.route).toEqual({ kind: "thread", threadId: "t_1" });
    });

    it("waits for a computer that is not kept yet, then opens there", async () => {
      const route = store.getState().ui.route;
      store.openLinkedThread({ threadId: "t_s", machineId: "m_studio" });
      await settle();
      // Nothing is asked of the computer in front meanwhile.
      expect(store.getState().ui.route).toEqual(route);
      expect(store.getState().focus).toBe("local");
      await keepStudio();
      const state = store.getState();
      expect(state.focus).toBe(STUDIO);
      expect(state.ui.route).toEqual({ kind: "thread", threadId: "t_s" });
    });

    it("gives up waiting once the person opens another thread", async () => {
      store.openLinkedThread({ threadId: "t_s", machineId: "m_studio" });
      store.openThread("t_1");
      await keepStudio();
      const state = store.getState();
      expect(state.focus).toBe("local");
      expect(state.ui.route).toEqual({ kind: "thread", threadId: "t_1" });
    });

    it("says quietly that a computer never connected here is not on this device", async () => {
      const { shownToasts } = await import("@/test/toasts");
      vi.useFakeTimers();
      try {
        const before = shownToasts().length;
        const route = store.getState().ui.route;
        store.openLinkedThread({ threadId: "t_x", machineId: "m_elsewhere" });
        vi.advanceTimersByTime(store.LINKED_COMPUTER_WAIT_MS - 1);
        expect(shownToasts().slice(before)).toHaveLength(0);
        vi.advanceTimersByTime(1);
        const raised = shownToasts().slice(before);
        expect(raised).toHaveLength(1);
        expect(raised[0]?.variant).toBe("info");
        expect(store.getState().ui.route).toEqual(route);
        expect(store.getState().focus).toBe("local");
      } finally {
        vi.useRealTimers();
      }
    });

    it("says so at once on a warm tap for a computer this device does not keep", async () => {
      const { toast } = await import("sonner");
      // The same words replace the toast an earlier test raised, so count
      // what is on screen from a clean slate rather than the history.
      toast.dismiss();
      const onScreen = () => toast.getToasts().filter((entry) => "type" in entry);
      // The store's own copy: modules are reset before each test.
      const { noteKeptAccountMachines } = await import("./keptMachines");
      vi.useFakeTimers();
      noteKeptAccountMachines(new Set(["m_laptop", "m_desk"]));
      try {
        const route = store.getState().ui.route;
        store.openLinkedThread({ threadId: "t_x", machineId: "m_elsewhere" });
        const raised = onScreen();
        expect(raised).toHaveLength(1);
        expect(raised[0] && "type" in raised[0] ? raised[0].type : null).toBe("info");
        expect(store.getState().ui.route).toEqual(route);
        // Nothing keeps waiting behind the toast.
        toast.dismiss();
        vi.advanceTimersByTime(store.LINKED_COMPUTER_WAIT_MS);
        expect(onScreen()).toHaveLength(0);
      } finally {
        noteKeptAccountMachines(null);
        vi.useRealTimers();
      }
    });

    it("still waits on a warm tap for a computer this device keeps but has not reached", async () => {
      const { noteKeptAccountMachines } = await import("./keptMachines");
      noteKeptAccountMachines(new Set(["m_laptop", "m_desk", "m_studio"]));
      try {
        store.openLinkedThread({ threadId: "t_s", machineId: "m_studio" });
        await keepStudio();
        expect(store.getState().focus).toBe(STUDIO);
        expect(store.getState().ui.route).toEqual({ kind: "thread", threadId: "t_s" });
      } finally {
        noteKeptAccountMachines(null);
      }
    });
  });

  /** A third computer, kept in the background with one thread. */
  async function keepStudio(): Promise<FakeClient> {
    fake.lists.studio = [thread("t_s", "host_studio", "On the studio")];
    store.keepMachine(
      STUDIO,
      { name: "Studio" },
      () => fake.makeClient("studio", fake.answerFor("studio")) as unknown as ReinClient,
    );
    const studio = clientNamed("studio");
    for (const listener of studio.handlers.status) listener(online());
    for (const listener of studio.handlers.ready) listener(ready("host_studio", "m_studio", false));
    await settle();
    return studio;
  }

  const draftStart = (host: string, workspacePath: string, machine?: string) => ({
    host,
    harness: "claude_code" as const,
    workspacePath,
    model: "claude-sonnet-4-5",
    prompt: "hello",
    fromDraft: true,
    ...(machine ? { machine } : {}),
  });

  it("moves a draft to a third computer in one step, whatever the hosts menu chose meanwhile (ADR-134)", async () => {
    const studio = await keepStudio();
    // A draft on the desktop; the hosts menu chooses the laptop behind it;
    // the draft's own computer choice then picks the studio.
    store.openNewThread({ host: "host_desk", workspace: "/home/desk/api" });
    store.bringMachineToFront(LAPTOP);
    expect(store.getState().chosenMachine).toBe(LAPTOP);
    expect(
      store.openNewThreadOn({ machine: STUDIO, host: "host_studio", workspace: "/srv/api" }),
    ).toBe(true);
    const state = store.getState();
    // The studio is in front with the draft bound to it: the laptop never
    // took the front in between, and the newer choice is the one in use.
    expect(state.focus).toBe(STUDIO);
    expect(state.ui.newThreadOpen).toBe(true);
    expect(state.ui.newThreadPreset).toMatchObject({ host: "host_studio", machine: STUDIO });
    expect(state.chosenMachine).toBeNull();
    expect(store.machineInUse(state)).toBe(STUDIO);
    // Start goes to the studio's own daemon, and nowhere else.
    await store.startThread({
      ...draftStart("host_studio", "/srv/api", STUDIO),
      runtimeMode: "full_access",
    });
    const created = (client: FakeClient) =>
      client.requests.filter((body) => body.type === "create_thread");
    expect(created(studio)).toHaveLength(1);
    expect(created(studio)[0]).toMatchObject({
      host: "host_studio",
      workspace_path: "/srv/api",
      runtime_mode: "full_access",
    });
    expect(created(clientNamed("laptop"))).toHaveLength(0);
    expect(created(clientNamed("local"))).toHaveLength(0);
  });

  it("opens another computer's thread without the hosts menu's choice taking the front under it", async () => {
    await keepStudio();
    store.openNewThread({ host: "host_desk", workspace: "/home/desk/api" });
    store.bringMachineToFront(LAPTOP);
    store.openThread(scopedThreadId(STUDIO, "t_s"));
    const state = store.getState();
    expect(state.focus).toBe(STUDIO);
    expect(state.ui.route).toEqual({ kind: "thread", threadId: "t_s" });
    // The laptop still waits for the thread to be left.
    expect(store.machineInUse(state)).toBe(LAPTOP);
  });

  it("refuses a start whose draft is no longer the one on screen, and sends nothing", async () => {
    store.openNewThread({ host: "host_desk", workspace: "/home/desk/api" });
    // Typed for the laptop, but the desktop's draft is the one in front.
    const moved = await store.startThread(draftStart("host_laptop", "/Users/lap/api", LAPTOP));
    expect(moved.ok).toBe(false);
    // The desktop's draft, but another folder than the one it is bound to.
    const elsewhere = await store.startThread(draftStart("host_desk", "/home/desk/other", "local"));
    expect(elsewhere.ok).toBe(false);
    // A host the draft's computer does not have.
    const foreign = await store.startThread(draftStart("host_laptop", "/home/desk/api", "local"));
    expect(foreign.ok).toBe(false);
    for (const client of fake.made) {
      expect(client.requests.some((body) => body.type === "create_thread")).toBe(false);
    }
    expect(store.getState().ui.newThreadOpen).toBe(true);
  });

  it("keeps the hosts menu's choice for new chats over a start that answers after it", async () => {
    const local = clientNamed("local");
    let answer: (value: unknown) => void = () => undefined;
    const request = local.request as ReturnType<typeof vi.fn<(body: Body) => Promise<unknown>>>;
    const usual = request.getMockImplementation();
    request.mockImplementation(async (body: Body) => {
      if (body.type !== "create_thread") return usual?.(body);
      local.requests.push(body);
      return new Promise((resolve) => {
        answer = resolve;
      });
    });
    store.openNewThread({ host: "host_desk", workspace: "/home/desk/api" });
    const started = store.startThread(draftStart("host_desk", "/home/desk/api", "local"));
    await settle();
    // While the desktop's start runs, the hosts menu chooses the laptop.
    store.bringMachineToFront(LAPTOP);
    expect(window.localStorage.getItem("rein.machines.new-thread")).toBe(LAPTOP);
    answer({ type: "ok" });
    await started;
    expect(window.localStorage.getItem("rein.machines.new-thread")).toBe(LAPTOP);
  });

  it("keeps a draft placed on another computer for new chats over a start that answers after it (ADR-134)", async () => {
    const local = clientNamed("local");
    let answer: (value: unknown) => void = () => undefined;
    const request = local.request as ReturnType<typeof vi.fn<(body: Body) => Promise<unknown>>>;
    const usual = request.getMockImplementation();
    request.mockImplementation(async (body: Body) => {
      if (body.type !== "create_thread") return usual?.(body);
      local.requests.push(body);
      return new Promise((resolve) => {
        answer = resolve;
      });
    });
    store.openNewThread({ host: "host_desk", workspace: "/home/desk/api" });
    const started = store.startThread(draftStart("host_desk", "/home/desk/api", "local"));
    await settle();
    // While the desktop's start runs, a laptop project's New thread places a
    // draft there: the newest choice of computer.
    expect(store.openNewThread({ host: "host_laptop", workspace: "/Users/lap/api" })).toBe(true);
    expect(window.localStorage.getItem("rein.machines.new-thread")).toBe(LAPTOP);
    answer({ type: "ok" });
    await started;
    expect(window.localStorage.getItem("rein.machines.new-thread")).toBe(LAPTOP);
  });

  it("keeps a hosts-menu choice made before Start over the draft's computer for new chats (ADR-134)", async () => {
    // A desktop draft; the hosts menu chooses the laptop behind it; then the
    // desktop draft is started. The laptop stays where new chats start.
    store.openNewThread({ host: "host_desk", workspace: "/home/desk/api" });
    store.bringMachineToFront(LAPTOP);
    expect(store.getState().chosenMachine).toBe(LAPTOP);
    await store.startThread(draftStart("host_desk", "/home/desk/api", "local"));
    expect(window.localStorage.getItem("rein.machines.new-thread")).toBe(LAPTOP);
    expect(store.machineInUse()).toBe(LAPTOP);
  });

  it("lets a hosts-menu choice after a start that already answered name where new chats start", async () => {
    store.openNewThread({ host: "host_desk", workspace: "/home/desk/api" });
    await store.startThread(draftStart("host_desk", "/home/desk/api", "local"));
    expect(window.localStorage.getItem("rein.machines.new-thread")).toBe("local");
    store.bringMachineToFront(LAPTOP);
    expect(window.localStorage.getItem("rein.machines.new-thread")).toBe(LAPTOP);
  });

  it("takes a draft placed on the computer in front after a hosts-menu choice as the newer choice", async () => {
    // A desktop thread is open; the hosts menu chooses the laptop behind it;
    // then a desktop project's New thread places a draft on the desktop.
    store.openThread("t_1");
    store.bringMachineToFront(LAPTOP);
    expect(store.machineInUse()).toBe(LAPTOP);
    store.openNewThread({ host: "host_desk", workspace: "/home/desk/api" });
    const placed = store.getState();
    expect(placed.focus).toBe("local");
    expect(placed.chosenMachine).toBeNull();
    expect(store.machineInUse(placed)).toBe("local");
    expect(window.localStorage.getItem("rein.machines.new-thread")).toBe("local");
    await store.startThread(draftStart("host_desk", "/home/desk/api", "local"));
    expect(window.localStorage.getItem("rein.machines.new-thread")).toBe("local");
  });

  it("names the computer of a thread started from the start screen's own draft for new chats", async () => {
    window.localStorage.setItem("rein.machines.new-thread", LAPTOP);
    store.openNewThread({ host: "host_desk", workspace: "/home/desk/api", auto: true });
    expect(window.localStorage.getItem("rein.machines.new-thread")).toBe(LAPTOP);
    await store.startThread(draftStart("host_desk", "/home/desk/api", "local"));
    expect(window.localStorage.getItem("rein.machines.new-thread")).toBe("local");
  });

  it("brings a parked thread back over the start screen's own draft, with the start screen mounted", async () => {
    await import("@/lib/i18n");
    const { act, cleanup, render } = await import("@testing-library/react");
    const { createElement } = await import("react");
    const { InboxStart } = await import("@/features/newThread/InboxStart");
    // A desktop thread; Add project; the dialog's computer choice: laptop.
    store.openThread("t_1");
    store.openAddProject();
    expect(store.moveFrontNow(LAPTOP, { park: true })).toBe(true);
    // The start screen under the dialog opens the laptop's own draft.
    act(() => {
      render(createElement(InboxStart));
    });
    expect(store.getState().ui.newThreadOpen).toBe(true);
    expect(store.getState().ui.newThreadPreset?.auto).toBe(true);
    act(() => {
      store.closeAddProject();
    });
    const state = store.getState();
    expect(state.focus).toBe("local");
    expect(state.ui.route).toEqual({ kind: "thread", threadId: "t_1" });
    expect(store.machineInUse(state)).toBe(LAPTOP);
    cleanup();
  });

  describe("a selection across computers (ADR-146)", () => {
    const laptopT1 = scopedThreadId(LAPTOP, "t_1");
    const sent = (client: FakeClient, type: string) =>
      client.requests.filter((body) => body.type === type);
    /** The desktop gets a second thread, so a batch on it has two. */
    function addDesktopThread(patch: Partial<ThreadSummary> = {}): void {
      store.upsertThreadOn("local", { ...thread("t_2", "host_desk", "Second"), ...patch });
    }
    async function pick(...ids: string[]) {
      const selection = await import("@/features/threads/selection");
      selection.startThreadSelectMode(ids[0]);
      for (const id of ids.slice(1)) selection.toggleThreadPicked(id);
      return selection;
    }
    async function ui() {
      await import("@/lib/i18n");
      const testing = await import("@testing-library/react");
      const { createElement } = await import("react");
      const bulk = await import("@/components/inbox/BulkThreadActions");
      const menu = await import("@/components/ui/menu");
      const { UnpinConfirmDialog } = await import("@/components/inbox/UnpinConfirmDialog");
      /** A picked row's menu, opened from its ⋯ as the sidebar does. */
      const openMenu = async () => {
        testing.render(
          createElement(
            menu.Menu,
            null,
            createElement(menu.MenuTrigger, null, "More"),
            createElement(menu.MenuContent, null, createElement(bulk.BulkMenuItems)),
          ),
        );
        await testing.act(async () => {
          testing.fireEvent.click(testing.screen.getByText("More"));
        });
      };
      return { ...testing, createElement, bulk, openMenu, UnpinConfirmDialog };
    }

    it("sends each picked thread to its own computer from the menu, though both are t_1", async () => {
      const { act, cleanup, fireEvent, screen, openMenu } = await ui();
      const local = clientNamed("local");
      const laptop = clientNamed("laptop");
      await pick("t_1", laptopT1);
      await openMenu();
      expect(screen.getByText("2 threads selected")).toBeTruthy();
      await act(async () => {
        fireEvent.click(screen.getByRole("menuitem", { name: "Settle" }));
      });
      await settle();
      expect(sent(local, "settle_thread")).toEqual([{ type: "settle_thread", thread_id: "t_1" }]);
      expect(sent(laptop, "settle_thread")).toEqual([{ type: "settle_thread", thread_id: "t_1" }]);
      cleanup();
    });

    it("pins from the phone's Select bar on each computer, in the list's order above the top pin", async () => {
      const { act, cleanup, fireEvent, render, screen, createElement, bulk } = await ui();
      const local = clientNamed("local");
      const laptop = clientNamed("laptop");
      // Today's top pin, on the desktop.
      addDesktopThread({ pinned: true, pin_order_key: "m", section: "pinned" });
      const selection = await pick("t_1", laptopT1);
      const order = selection.pickedThreadIds();
      render(createElement(bulk.PhoneSelectBar));
      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Pin" }));
      });
      await settle();
      const [desk] = sent(local, "pin_thread");
      const [lap] = sent(laptop, "pin_thread");
      expect(desk?.thread_id).toBe("t_1");
      expect(lap?.thread_id).toBe("t_1");
      expect(sent(local, "pin_thread")).toHaveLength(1);
      expect(sent(laptop, "pin_thread")).toHaveLength(1);
      const keyFor = (id: string) => (id === "t_1" ? desk : lap)?.order_key as string;
      // Both sort above "m", the first in the list's order on top.
      const [first, second] = order.map(keyFor) as [string, string];
      expect(order).toHaveLength(2);
      expect(first < second).toBe(true);
      expect(second < "m").toBe(true);
      cleanup();
    });

    it("keeps a batch and its Undo on the computer it started on when another comes to the front", async () => {
      const { undoLatestThreadAction } = await import("@/lib/threadUndo");
      const local = clientNamed("local");
      const laptop = clientNamed("laptop");
      addDesktopThread();
      // The desktop holds its first answer, so the switch lands mid-batch.
      let answerFirst: (value: unknown) => void = () => undefined;
      local.request = vi.fn((body: Body) => {
        local.requests.push(body);
        if (body.type === "settle_thread" && body.thread_id === "t_1") {
          return new Promise((resolve) => {
            answerFirst = resolve;
          });
        }
        return Promise.resolve({ type: "ok" });
      });
      const settling = store.runBulkThreadAction("settle", ["t_1", "t_2"]);
      await settle();
      store.focusMachine(LAPTOP);
      answerFirst({ type: "ok" });
      // The answer keeps the ids it was given.
      expect([...(await settling)]).toEqual(["t_1", "t_2"]);
      expect(sent(local, "settle_thread").map((body) => body.thread_id)).toEqual(["t_1", "t_2"]);
      expect(sent(laptop, "settle_thread")).toEqual([]);
      // Undo with the laptop in front still un-settles the desktop's two.
      expect(undoLatestThreadAction()).toBe(true);
      await settle();
      await settle();
      expect(
        sent(local, "unsettle_thread")
          .map((body) => body.thread_id)
          .sort(),
      ).toEqual(["t_1", "t_2"]);
      expect(sent(laptop, "unsettle_thread")).toEqual([]);
    });

    it("clears the selection when another computer comes to the front", async () => {
      const selection = await pick("t_1", laptopT1);
      expect(selection.getThreadSelection().keys.size).toBe(2);
      store.focusMachine(LAPTOP);
      expect(selection.getThreadSelection().keys.size).toBe(0);
    });

    it("shapes each request for its own computer's daemon, whichever is in front", async () => {
      const local = clientNamed("local");
      const laptop = clientNamed("laptop");
      // A current desktop in front, an older laptop behind it.
      store.patchMachine(LAPTOP, () => ({ threadLifecycle: 1 }));
      await store.runBulkThreadAction("settle", ["t_1", laptopT1]);
      expect(sent(local, "settle_thread")).toEqual([{ type: "settle_thread", thread_id: "t_1" }]);
      expect(sent(laptop, "settle_thread")).toEqual([]);
      expect(sent(laptop, "set_thread_tab")).toEqual([
        { type: "set_thread_tab", thread_id: "t_1", tab: "settled", pinned: false },
      ]);
      // And the reverse: an older desktop in front, a current laptop.
      store.patchMachine(LAPTOP, () => ({ threadLifecycle: 3 }));
      store.patchMachine("local", () => ({ threadLifecycle: 1 }));
      local.requests.length = 0;
      laptop.requests.length = 0;
      await store.runBulkThreadAction("pin", ["t_1", laptopT1]);
      expect(sent(local, "pin_thread")).toEqual([]);
      expect(sent(local, "set_thread_tab")).toEqual([
        { type: "set_thread_tab", thread_id: "t_1", tab: "working", pinned: true },
      ]);
      expect(sent(laptop, "pin_thread")).toEqual([
        expect.objectContaining({ type: "pin_thread", thread_id: "t_1" }),
      ]);
      // A selection plans each thread by its own computer's daemon too.
      const { pickedTargets } = await import("@/components/inbox/BulkThreadActions");
      await pick("t_1", laptopT1);
      expect(pickedTargets().map(({ id, lifecycle }) => [id, lifecycle])).toEqual(
        expect.arrayContaining([
          [scopedThreadId("local", "t_1"), false],
          [laptopT1, true],
        ]),
      );
    });

    it("moves past every picked thread when the open one is among them", async () => {
      const { actOnPicked, pickedTargets } = await import("@/components/inbox/BulkThreadActions");
      const { planBulk } = await import("@/lib/threadBulk");
      const { onManualPlacement } = await import("@/features/notifications/placement");
      addDesktopThread();
      store.upsertThreadOn("local", thread("t_3", "host_desk", "Third"));
      store.openThread("t_1");
      // Named now: "t_1" is the laptop's own once that is in front.
      const settled = ["t_1", "t_2"].map((id) => store.fixedThreadId(id));
      const placed: string[] = [];
      onManualPlacement((id) => placed.push(id));
      const selection = await import("@/features/threads/selection");
      // The first Cmd-click takes in the open thread with the clicked one.
      selection.toggleThreadPicked("t_2");
      expect([...selection.pickedThreadIds()].sort()).toEqual(["t_1", "t_2"]);
      // The settled projections come later, as a daemon's own frames do.
      actOnPicked("settle", planBulk(pickedTargets(), { now: Date.now() }));
      // The next unpicked row is the laptop's t_1: it comes to the front, so
      // its route reads "t_1" too, and only its computer tells the two apart.
      await vi.waitFor(() => expect(store.getState().focus).toBe(LAPTOP));
      const route = store.getState().ui.route;
      expect(route).toEqual({ kind: "thread", threadId: "t_1" });
      expect(settled).not.toContain(store.fixedThreadId("t_1"));
      expect(store.fixedThreadId("t_1")).toBe(laptopT1);
      // Only the desktop's two were settled, and they are named by their computer.
      await vi.waitFor(() => expect(placed).toEqual(settled));
      const settles = (name: string) => sent(clientNamed(name), "settle_thread");
      expect(settles("local").map((body) => body.thread_id)).toEqual(["t_1", "t_2"]);
      expect(settles("laptop")).toEqual([]);
    });

    it("never moves on to a thread the same press settles on another computer", async () => {
      const { actOnPicked, pickedTargets } = await import("@/components/inbox/BulkThreadActions");
      const { planBulk } = await import("@/lib/threadBulk");
      addDesktopThread();
      store.upsertThreadOn("local", thread("t_3", "host_desk", "Third"));
      store.openThread("t_1");
      const left = store.fixedThreadId("t_3");
      const selection = await import("@/features/threads/selection");
      for (const id of ["t_2", laptopT1]) selection.toggleThreadPicked(id);
      expect([...selection.pickedThreadIds()].sort()).toEqual(["t_1", laptopT1, "t_2"].sort());
      actOnPicked("settle", planBulk(pickedTargets(), { now: Date.now() }));
      await settle();
      // One row is left, and it is the one opened, on its own computer.
      const { route } = store.getState().ui;
      expect(route).toEqual({ kind: "thread", threadId: "t_3" });
      expect(store.fixedThreadId("t_3")).toBe(left);
    });

    it.each([
      ["settle", "unsettle_thread"],
      ["unpin", "pin_thread"],
      ["snooze", null],
    ] as const)(
      "undoes a single %s on its own computer after another comes to the front",
      async (kind, undoType) => {
        const { undoLatestThreadAction } = await import("@/lib/threadUndo");
        const local = clientNamed("local");
        const laptop = clientNamed("laptop");
        if (kind === "unpin") {
          store.upsertThreadOn("local", {
            ...thread("t_1", "host_desk", "On the desktop"),
            pinned: true,
            pin_order_key: "c",
            section: "pinned",
          } as ThreadSummary);
        }
        if (kind === "settle") expect(await store.settleThread("t_1")).toBe(true);
        if (kind === "unpin") expect(await store.unpinThread("t_1")).toBe(true);
        if (kind === "snooze") {
          expect(
            await store.snoozeThread("t_1", new Date(Date.now() + 3_600_000).toISOString()),
          ).toBe(true);
        }
        await settle();
        const before = local.requests.length;
        laptop.requests.length = 0;
        store.focusMachine(LAPTOP);
        expect(undoLatestThreadAction()).toBe(true);
        await settle();
        await settle();
        const undone = local.requests.slice(before).filter((body) => body.thread_id === "t_1");
        expect(undone.length).toBeGreaterThan(0);
        if (undoType) expect(undone.map((body) => body.type)).toContain(undoType);
        expect(laptop.requests.filter((body) => body.thread_id !== undefined)).toEqual([]);
      },
    );

    it("undoes a batch on an older computer by its own requests, and on a current one by its own", async () => {
      const { undoLatestThreadAction } = await import("@/lib/threadUndo");
      const local = clientNamed("local");
      const laptop = clientNamed("laptop");
      store.patchMachine(LAPTOP, () => ({ threadLifecycle: 1 }));
      await store.runBulkThreadAction("settle", ["t_1", laptopT1]);
      await settle();
      store.focusMachine(LAPTOP);
      expect(undoLatestThreadAction()).toBe(true);
      await settle();
      await settle();
      expect(sent(local, "unsettle_thread")).toEqual([
        expect.objectContaining({ type: "unsettle_thread", thread_id: "t_1" }),
      ]);
      expect(sent(laptop, "unsettle_thread")).toEqual([]);
      // The older laptop gets its tab back, the one it had before.
      const tabs = sent(laptop, "set_thread_tab");
      expect(tabs).toHaveLength(2);
      expect(tabs[1]).toEqual(
        expect.objectContaining({ type: "set_thread_tab", thread_id: "t_1", tab: "working" }),
      );
    });

    it("offers a row's lifecycle items by its own computer's daemon, whichever is in front", async () => {
      const { act, cleanup, fireEvent, render, screen, createElement } = await ui();
      const menu = await import("@/components/ui/menu");
      const { ThreadMenuItems } = await import("@/components/inbox/ThreadMenu");
      const laptopRow = { ...thread("t_1", "host_laptop", "On the laptop"), thread_id: laptopT1 };
      const openFor = async () => {
        render(
          createElement(
            menu.Menu,
            null,
            createElement(menu.MenuTrigger, null, "More"),
            createElement(
              menu.MenuContent,
              null,
              createElement(ThreadMenuItems, { thread: laptopRow, shortcuts: false }),
            ),
          ),
        );
        await act(async () => {
          fireEvent.click(screen.getByText("More"));
        });
      };
      // A current desktop in front, an older laptop: no Auto-settle for its row.
      store.patchMachine(LAPTOP, () => ({ threadLifecycle: 1 }));
      await openFor();
      expect(screen.queryByText("Auto-settle behavior")).toBeNull();
      cleanup();
      // An older desktop in front, a current laptop: its row offers it.
      store.patchMachine(LAPTOP, () => ({ threadLifecycle: 3 }));
      store.patchMachine("local", () => ({ threadLifecycle: 1 }));
      await openFor();
      expect(screen.queryByText("Auto-settle behavior")).not.toBeNull();
      cleanup();
    });

    it("asks once before a bulk Unpin, keeps the selection on Cancel, and undoes all of it", async () => {
      const {
        act,
        cleanup,
        fireEvent,
        render,
        screen,
        createElement,
        openMenu,
        UnpinConfirmDialog,
      } = await ui();
      const { setConfirmUnpin } = await import("@/features/threads/settings");
      const { undoLatestThreadAction } = await import("@/lib/threadUndo");
      const local = clientNamed("local");
      const laptop = clientNamed("laptop");
      setConfirmUnpin(true);
      store.upsertThreadOn("local", {
        ...thread("t_1", "host_desk", "On the desktop"),
        pinned: true,
        pin_order_key: "c",
        section: "pinned",
      } as ThreadSummary);
      store.upsertThreadOn(LAPTOP, {
        ...thread("t_1", "host_laptop", "On the laptop"),
        pinned: true,
        pin_order_key: "g",
        section: "pinned",
      } as ThreadSummary);
      const selection = await pick("t_1", laptopT1);
      render(createElement(UnpinConfirmDialog));
      await openMenu();
      await act(async () => {
        fireEvent.click(screen.getByRole("menuitem", { name: "Unpin" }));
      });
      // One question for both; nothing sent yet, and the selection waits.
      expect(screen.getAllByRole("alertdialog")).toHaveLength(1);
      expect(screen.getByText("Unpin 2 threads?")).toBeTruthy();
      expect(selection.getThreadSelection().keys.size).toBe(2);
      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
      });
      expect(sent(local, "unpin_thread")).toEqual([]);
      expect(sent(laptop, "unpin_thread")).toEqual([]);
      expect(selection.getThreadSelection().keys.size).toBe(2);
      cleanup();
      // Again, and Unpin this time.
      render(createElement(UnpinConfirmDialog));
      await openMenu();
      await act(async () => {
        fireEvent.click(screen.getByRole("menuitem", { name: "Unpin" }));
      });
      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Unpin thread" }));
      });
      await settle();
      expect(selection.getThreadSelection().keys.size).toBe(0);
      expect(sent(local, "unpin_thread")).toEqual([{ type: "unpin_thread", thread_id: "t_1" }]);
      expect(sent(laptop, "unpin_thread")).toEqual([{ type: "unpin_thread", thread_id: "t_1" }]);
      // One Undo pins both back, each on its own computer at its old place.
      expect(undoLatestThreadAction()).toBe(true);
      await settle();
      await settle();
      expect(sent(local, "pin_thread")).toEqual([
        expect.objectContaining({ thread_id: "t_1", order_key: "c" }),
      ]);
      expect(sent(laptop, "pin_thread")).toEqual([
        expect.objectContaining({ thread_id: "t_1", order_key: "g" }),
      ]);
      cleanup();
      setConfirmUnpin(false);
    });
  });

  it("splits merged ids back into computer and thread", () => {
    expect(splitThreadId("t_9")).toEqual({ machine: null, threadId: "t_9" });
    expect(splitThreadId(scopedThreadId(LAPTOP, "t_9"))).toEqual({
      machine: LAPTOP,
      threadId: "t_9",
    });
  });
});

describe("every computer's projects (ADR-134)", () => {
  beforeEach(async () => {
    window.localStorage.clear();
    window.history.replaceState(null, "", "/");
    fake.made.length = 0;
    vi.resetModules();
    store = await import("./appStore");
    fake.lists.local = [];
    fake.lists.laptop = [thread("t_9", "host_laptop", "On the laptop")];
    fake.projects.local = [];
    for (const key of Object.keys(fake.projectAnswers)) delete fake.projectAnswers[key];
    fake.projects.laptop = [
      {
        id: "p1",
        host: "host_laptop",
        path: "/Users/lap/api",
        name: "api",
        created_at: "2026-01-01T00:00:00Z",
        git: true,
      },
    ];
    fake.homes.local = "/home/desk";
    fake.homes.laptop = "/Users/lap";
    store.startConnection();
    const local = clientNamed("local");
    for (const listener of local.handlers.status) listener(online());
    for (const listener of local.handlers.ready) listener(ready("host_desk", "m_desk"));
    await settle();
    store.keepMachine(
      LAPTOP,
      { name: "Laptop" },
      () => fake.makeClient("laptop", fake.answerFor("laptop")) as unknown as ReinClient,
    );
    const laptop = clientNamed("laptop");
    for (const listener of laptop.handlers.status) listener(online());
    for (const listener of laptop.handlers.ready) listener(ready("host_laptop", "m_laptop"));
    await settle();
  });

  const listed = (name: string) =>
    clientNamed(name).requests.filter((body) => body.type === "list_projects").length;

  it("reads each computer's projects once, and a switch reads nothing again", async () => {
    const projects = await import("@/features/projects/store");
    projects.ensureProjectSync();
    await settle();
    await settle();
    let state = projects.getProjectsState();
    expect(state.projects).toEqual([]);
    expect(state.byMachine[LAPTOP]?.projects.map((project) => project.name)).toEqual(["api"]);
    // Each computer's own home folder, never the first daemon's.
    expect(state.home).toBe("/home/desk");
    expect(state.byMachine[LAPTOP]?.home).toBe("/Users/lap");
    expect(listed("local")).toBe(1);
    expect(listed("laptop")).toBe(1);

    store.focusMachine(LAPTOP);
    await settle();
    state = projects.getProjectsState();
    expect(state.projects.map((project) => project.name)).toEqual(["api"]);
    expect(state.home).toBe("/Users/lap");
    expect(listed("local")).toBe(1);
    expect(listed("laptop")).toBe(1);
  });

  it("shows another computer's projects in the sidebar while the one in front has none", async () => {
    const projects = await import("@/features/projects/store");
    projects.ensureProjectSync();
    await settle();
    await settle();
    const state = store.getState();
    const merged = Object.values(mergedRows(state).threads);
    const groups = projects.projectGroupsFor(state, merged, merged);
    // The laptop's registered project and its thread's folder; nothing of the desktop's.
    const api = groups.find((group) => group.name === "api");
    expect(api?.members.map((member) => member.machine)).toEqual([LAPTOP]);
    expect(
      groups.every((group) => group.members.every((member) => member.machine === LAPTOP)),
    ).toBe(true);
  });

  it("starts without the projects of a computer that went, when the next one with its key fails", async () => {
    const projects = await import("@/features/projects/store");
    const { tellThreadsForgotten } = await import("./cache/forgotten");
    const { keptDataTarget } = await import("./refusals");
    projects.ensureProjectSync();
    await settle();
    await settle();
    expect(projects.getProjectsState().byMachine[LAPTOP]?.projects).toHaveLength(1);
    const target = keptDataTarget(LAPTOP);
    tellThreadsForgotten((gone) => gone === target);
    expect(projects.getProjectsState().byMachine[LAPTOP]).toBeUndefined();
    fake.projectAnswers.laptop = [
      () => {
        throw new Error("offline for a moment");
      },
    ];
    for (const listener of clientNamed("laptop").handlers.ready) {
      listener(ready("host_laptop", "m_laptop"));
    }
    await settle();
    await settle();
    const entry = projects.getProjectsState().byMachine[LAPTOP];
    expect(entry?.failed).toBe(true);
    expect(entry?.projects).toEqual([]);
  });

  it("reads a computer's projects once per connection, also after a failed list", async () => {
    const projects = await import("@/features/projects/store");
    projects.ensureProjectSync();
    await settle();
    await settle();
    expect(listed("laptop")).toBe(1);
    // The laptop reconnects: its list may have changed while it was away.
    fake.projectAnswers.laptop = [
      () => {
        throw new Error("offline for a moment");
      },
    ];
    const laptop = clientNamed("laptop");
    for (const listener of laptop.handlers.ready) listener(ready("host_laptop", "m_laptop"));
    await settle();
    await settle();
    expect(listed("laptop")).toBe(2);
    expect(projects.getProjectsState().byMachine[LAPTOP]?.failed).toBe(true);
    // The next connection reads it again, though the host is the same.
    for (const listener of laptop.handlers.ready) listener(ready("host_laptop", "m_laptop"));
    await settle();
    await settle();
    expect(listed("laptop")).toBe(3);
    const entry = projects.getProjectsState().byMachine[LAPTOP];
    expect(entry?.failed).toBe(false);
    expect(entry?.projects.map((project) => project.name)).toEqual(["api"]);
    // The desktop's list was not read again for the laptop's connections.
    expect(listed("local")).toBe(1);
    projects.stopProjectSyncForTests();
  });

  it("asks again a little later when a list fails", async () => {
    const projects = await import("@/features/projects/store");
    projects.ensureProjectSync();
    await settle();
    await settle();
    vi.useFakeTimers();
    try {
      fake.projectAnswers.laptop = [
        () => {
          throw new Error("busy");
        },
      ];
      const laptop = clientNamed("laptop");
      for (const listener of laptop.handlers.ready) listener(ready("host_laptop", "m_laptop"));
      await vi.advanceTimersByTimeAsync(0);
      expect(listed("laptop")).toBe(2);
      expect(projects.getProjectsState().byMachine[LAPTOP]?.failed).toBe(true);
      await vi.advanceTimersByTimeAsync(projects.PROJECT_RETRY_MS[0] ?? 0);
      expect(listed("laptop")).toBe(3);
      expect(projects.getProjectsState().byMachine[LAPTOP]?.failed).toBe(false);
    } finally {
      projects.stopProjectSyncForTests();
      vi.useRealTimers();
    }
  });

  it("drops a list answer a newer request superseded", async () => {
    const projects = await import("@/features/projects/store");
    projects.ensureProjectSync();
    await settle();
    await settle();
    let answerFirst: (value: unknown) => void = () => undefined;
    const stale = {
      id: "p_old",
      host: "host_laptop",
      path: "/Users/lap/old",
      name: "old",
      created_at: "2026-01-01T00:00:00Z",
      git: false,
    };
    fake.projectAnswers.laptop = [
      () =>
        new Promise((resolve) => {
          answerFirst = resolve;
        }),
    ];
    const laptop = clientNamed("laptop");
    // A connection whose answer is slow, then another that answers at once.
    for (const listener of laptop.handlers.ready) listener(ready("host_laptop", "m_laptop"));
    for (const listener of laptop.handlers.ready) listener(ready("host_laptop", "m_laptop"));
    await settle();
    expect(projects.getProjectsState().byMachine[LAPTOP]?.projects.map((p) => p.name)).toEqual([
      "api",
    ]);
    answerFirst({ type: "projects", projects: [stale] });
    await settle();
    expect(projects.getProjectsState().byMachine[LAPTOP]?.projects.map((p) => p.name)).toEqual([
      "api",
    ]);
    projects.stopProjectSyncForTests();
  });

  it("never lets a list asked before a finished clone erase it", async () => {
    const projects = await import("@/features/projects/store");
    projects.ensureProjectSync();
    await settle();
    await settle();
    let answerFirst: (value: unknown) => void = () => undefined;
    fake.projectAnswers.laptop = [
      () =>
        new Promise((resolve) => {
          answerFirst = resolve;
        }),
    ];
    const laptop = clientNamed("laptop");
    // A new connection asks for the list; it is slow to answer.
    for (const listener of laptop.handlers.ready) listener(ready("host_laptop", "m_laptop"));
    await settle();
    const cloned = {
      id: "p_clone",
      host: "host_laptop",
      path: "/Users/lap/cloned",
      name: "cloned",
      created_at: "2026-01-01T00:00:00Z",
      git: true,
    };
    // The clone finishes meanwhile; the daemon's list has it from now on.
    fake.projects.laptop = [...(fake.projects.laptop ?? []), cloned];
    projects.rememberProject(cloned as never, LAPTOP);
    await settle();
    // The snapshot taken before the clone ended answers last, without it.
    answerFirst({ type: "projects", projects: [] });
    await settle();
    expect(
      projects
        .getProjectsState()
        .byMachine[LAPTOP]?.projects.map((p) => p.name)
        .sort(),
    ).toEqual(["api", "cloned"]);
    projects.stopProjectSyncForTests();
  });

  it("remembers a project's computer when a thread starts there, however the draft opened", async () => {
    const projects = await import("@/features/projects/store");
    fake.projects.laptop = [
      {
        id: "p1",
        host: "host_laptop",
        path: "/Users/lap/api",
        name: "api",
        created_at: "2026-01-01T00:00:00Z",
        git: true,
        repo: "github.com/acme/api",
      },
    ];
    projects.ensureProjectSync();
    await settle();
    await settle();
    store.focusMachine(LAPTOP);
    // The chooser's draft: no project key, no places.
    store.openNewThread({ host: "host_laptop", workspace: "/Users/lap/api" });
    await store.startThread({
      host: "host_laptop",
      harness: "claude_code",
      workspacePath: "/Users/lap/api",
      model: "claude-sonnet-4-5",
      prompt: "hello",
      fromDraft: true,
    });
    expect(projects.projectMachine("repo:github.com/acme/api")).toBe(LAPTOP);
    projects.stopProjectSyncForTests();
  });

  it("forgets a computer's projects when it is no longer connected", async () => {
    const projects = await import("@/features/projects/store");
    projects.ensureProjectSync();
    await settle();
    await settle();
    store.releaseMachine(LAPTOP);
    await settle();
    expect(projects.getProjectsState().byMachine[LAPTOP]).toBeUndefined();
  });
});

describe("each computer streams only its own open threads (ADR-114, ADR-115)", () => {
  const BOX = "machine:m_box";

  /** Every set a client sent with `watch_threads`, in order. */
  function watches(name: string): string[][] {
    return clientNamed(name)
      .requests.filter((body) => body.type === "watch_threads")
      .map((body) => body.thread_ids as string[]);
  }

  function lastWatch(name: string): string[] | undefined {
    return watches(name).at(-1);
  }

  /** What the next subscribe on this client would name. */
  function subscribeSet(name: string): readonly string[] {
    const follow = clientNamed(name).follow as (() => readonly string[]) | null;
    if (!follow) throw new Error(`${name} names no follow set`);
    return follow();
  }

  function listCount(name: string): number {
    return clientNamed(name).requests.filter((body) => body.type === "list_threads").length;
  }

  /** A handshake, whose subscribe named the set the client follows then, as the real one does. */
  function connect(name: string, info: ReadInfoPatch, hostId: string, machineId: string | null) {
    const app = clientNamed(name);
    for (const listener of app.handlers.status) listener(online());
    const followedThreads = [...subscribeSet(name)].sort();
    for (const listener of app.handlers.ready)
      listener({ ...ready(hostId, machineId), followedThreads, ...info });
  }

  type ReadInfoPatch = Partial<ReadyInfo>;

  beforeEach(async () => {
    window.localStorage.clear();
    window.history.replaceState(null, "", "/");
    fake.made.length = 0;
    vi.resetModules();
    store = await import("./appStore");
    fake.lists.local = [thread("t_1", "host_desk", "On the desktop")];
    fake.lists.laptop = [
      thread("t_1", "host_laptop", "Laptop one"),
      thread("t_2", "host_laptop", "Laptop two"),
    ];
    fake.lists.box = [thread("t_5", "host_box", "On the box")];
    store.startConnection();
    connect("local", { journalId: "j_desk", daemonBootId: "boot_desk" }, "host_desk", "m_desk");
    await settle();
    store.keepMachine(
      LAPTOP,
      { name: "Laptop" },
      () => fake.makeClient("laptop", fake.answerFor("laptop")) as unknown as ReinClient,
    );
    connect(
      "laptop",
      { journalId: "j_laptop", daemonBootId: "boot_l1" },
      "host_laptop",
      "m_laptop",
    );
    store.keepMachine(
      BOX,
      { name: "Box" },
      () => fake.makeClient("box", fake.answerFor("box")) as unknown as ReinClient,
    );
    connect("box", { journalId: "j_box", daemonBootId: "boot_box" }, "host_box", "m_box");
    await settle();
  });

  it("has each computer follow only the threads open for it", async () => {
    store.openThread("t_1");
    await settle();
    expect(lastWatch("local")).toEqual(["t_1"]);

    // The laptop's own t_2, opened from the merged list: it comes to the
    // front, and the desktop keeps following the log it still holds.
    store.openThread(scopedThreadId(LAPTOP, "t_2"));
    await settle();
    expect(store.getState().focus).toBe(LAPTOP);
    expect(lastWatch("laptop")).toEqual(["t_2"]);
    expect(lastWatch("local")).toEqual(["t_1"]);
    // The same id on the other computer is never named to the wrong one.
    expect(watches("local").flat()).not.toContain("t_2");
    expect(watches("laptop").flat()).not.toContain("t_1");
    // And a reconnect's subscribe names each computer's own set.
    expect(subscribeSet("local")).toEqual(["t_1"]);
    expect(subscribeSet("laptop")).toEqual(["t_2"]);
    expect(subscribeSet("box")).toEqual([]);
  });

  it("checks both computers' sets again when the front changes", async () => {
    store.openThread("t_1");
    await settle();
    store.focusMachine(LAPTOP);
    await settle();
    // The desktop's held log went to the back with it: still followed there.
    expect(store.getState().elsewhere.local?.logs.t_1).toBeDefined();
    expect(subscribeSet("local")).toEqual(["t_1"]);
    expect(subscribeSet("laptop")).toEqual([]);

    // The desktop's copy changes while it is in the back: only it is told.
    const laptopSent = watches("laptop").length;
    store.patchMachine("local", () => ({ logs: {} }));
    await settle();
    expect(lastWatch("local")).toEqual([]);
    expect(watches("laptop")).toHaveLength(laptopSent);

    // Opening on the laptop, now in front, tells the laptop alone.
    store.openThread("t_1");
    await settle();
    expect(lastWatch("laptop")).toEqual(["t_1"]);
    expect(lastWatch("local")).toEqual([]);

    // And back: each keeps its own set, sent to its own daemon.
    store.focusMachine("local");
    store.ensureThread("t_1");
    await settle();
    expect(lastWatch("local")).toEqual(["t_1"]);
    expect(lastWatch("laptop")).toEqual(["t_1"]);
  });

  it("follows nothing on a computer in the back whose threads nobody has open", async () => {
    // Its subscribe named the empty set: summaries and the kinds always sent
    // are all it streams, and opening threads elsewhere never changes that.
    expect(subscribeSet("box")).toEqual([]);
    store.openThread("t_1");
    store.openThread(scopedThreadId(LAPTOP, "t_2"));
    await settle();
    expect(watches("box").flat()).toEqual([]);
    expect(subscribeSet("box")).toEqual([]);
  });

  it("tells a computer that followed every thread to follow none", async () => {
    // A hello that named no set (the connection followed every thread).
    const box = clientNamed("box");
    for (const listener of box.handlers.ready)
      listener({ ...ready("host_box", "m_box"), journalId: "j_box", followedThreads: null });
    await settle();
    expect(lastWatch("box")).toEqual([]);
  });

  it("sends a daemon its own ids, never a merged-list id", async () => {
    store.openThread(scopedThreadId(LAPTOP, "t_2"));
    await settle();
    // A scoped id held by mistake names nothing on this daemon.
    const state = store.getState();
    const log = state.logs.t_2;
    if (!log) throw new Error("no log for t_2");
    store.store.setState({
      ...state,
      logs: { ...state.logs, [scopedThreadId(BOX, "t_5")]: log },
    });
    await settle();
    for (const name of ["local", "laptop", "box"]) {
      for (const set of watches(name)) for (const id of set) expect(id).not.toContain("@@");
      for (const id of subscribeSet(name)) expect(id).not.toContain("@@");
    }
    expect(lastWatch("laptop")).toEqual(["t_2"]);
  });

  it("keeps a background computer's list across its own restart only for the same run", async () => {
    expect(listCount("laptop")).toBe(1);
    const frontLists = listCount("local");

    // A quick reconnect to the same daemon run: its list is kept.
    connect(
      "laptop",
      { reconnected: true, resumedFrom: 40, journalId: "j_laptop", daemonBootId: "boot_l1" },
      "host_laptop",
      "m_laptop",
    );
    await settle();
    expect(listCount("laptop")).toBe(1);
    expect(store.getState().elsewhere[LAPTOP]?.threads.t_2?.title).toBe("Laptop two");

    // The same run, and one more that cannot be read or one less: read again.
    fake.damaged.laptop = 1;
    const resumed = (from: number): Partial<ReadyInfo> => ({
      reconnected: true,
      resumedFrom: from,
      journalId: "j_laptop",
      daemonBootId: "boot_l1",
      damagedThreads: 1,
    });
    connect("laptop", resumed(40), "host_laptop", "m_laptop");
    await settle();
    expect(listCount("laptop")).toBe(2);
    connect("laptop", resumed(40), "host_laptop", "m_laptop");
    await settle();
    expect(listCount("laptop")).toBe(2);
    delete fake.damaged.laptop;

    // The laptop's daemon restarted: its list is read again.
    connect(
      "laptop",
      { reconnected: true, resumedFrom: 41, journalId: "j_laptop", daemonBootId: "boot_l2" },
      "host_laptop",
      "m_laptop",
    );
    await settle();
    expect(listCount("laptop")).toBe(3);
    // That list is the new run's own, so the next resume keeps it.
    connect(
      "laptop",
      { reconnected: true, resumedFrom: 42, journalId: "j_laptop", daemonBootId: "boot_l2" },
      "host_laptop",
      "m_laptop",
    );
    await settle();
    expect(listCount("laptop")).toBe(3);

    // None of that touched the desktop's list, or its own warm resume.
    expect(listCount("local")).toBe(frontLists);
    connect(
      "local",
      { reconnected: true, resumedFrom: 9, journalId: "j_desk", daemonBootId: "boot_desk" },
      "host_desk",
      "m_desk",
    );
    await settle();
    expect(listCount("local")).toBe(frontLists);

    // Brought to the front, the laptop keeps its marks: a resume to the
    // same run keeps its list there too.
    store.focusMachine(LAPTOP);
    connect(
      "laptop",
      { reconnected: true, resumedFrom: 43, journalId: "j_laptop", daemonBootId: "boot_l2" },
      "host_laptop",
      "m_laptop",
    );
    await settle();
    expect(listCount("laptop")).toBe(3);
  });

  describe("a background computer's open log after a reconnect (ADR-297)", () => {
    const later = {
      type: "turn_started",
      thread_id: "t_2",
      started_at: "2026-01-02T00:00:00.000Z",
    };

    /** t_2 opened on the laptop, which then went to the back. */
    async function leftOpen(): Promise<void> {
      store.openThread(scopedThreadId(LAPTOP, "t_2"));
      await settle();
      store.focusMachine("local");
      await settle();
    }

    function replay(seq: number, turnId: string): void {
      const envelope = { seq, event: { ...later, turn_id: turnId }, replayed: true };
      for (const listener of clientNamed("laptop").handlers.event) {
        listener(envelope as unknown as EventEnvelope);
      }
    }

    function log() {
      return store.getState().elsewhere[LAPTOP]?.logs.t_2;
    }

    it("stays live when the subscribe replayed its gap", async () => {
      await leftOpen();
      replay(50, "u_gap");
      connect(
        "laptop",
        { reconnected: true, resumedFrom: 49, journalId: "j_laptop", daemonBootId: "boot_l1" },
        "host_laptop",
        "m_laptop",
      );
      replay(51, "u_live");
      await settle();
      expect(log()?.cached).toBeUndefined();
      expect(log()?.turns.map((turn) => turn.id)).toEqual(["u_gap", "u_live"]);
    });

    it("stops at its own cursor when the subscribe did not name it", async () => {
      await leftOpen();
      const before = log()?.nextSeq;
      replay(50, "u_gap");
      connect(
        "laptop",
        {
          reconnected: true,
          resumedFrom: 49,
          journalId: "j_laptop",
          daemonBootId: "boot_l1",
          followedThreads: [],
        },
        "host_laptop",
        "m_laptop",
      );
      await settle();
      expect(log()).toMatchObject({ cached: true, nextSeq: before });
    });
  });

  it("ends a read the computer came back from an older backup under, and reads from the start (ADR-297)", async () => {
    store.focusMachine(LAPTOP);
    store.openThread("t_2");
    await settle();
    const laptop = clientNamed("laptop");
    const reads = () => laptop.requests.filter((body) => body.type === "get_thread");
    const journal = { journalId: "j_laptop", daemonBootId: "boot_l1" };
    for (const listener of laptop.handlers.event) {
      listener({
        seq: 50,
        event: { type: "turn_started", thread_id: "t_2", turn_id: "u_lost" },
      } as unknown as EventEnvelope);
    }
    await settle();
    expect(store.getState().logs.t_2?.nextSeq).toBeGreaterThan(20);

    // The catch-up after a drop is under way when the restored daemon answers.
    const request = laptop.request as (body: unknown) => unknown;
    let late: (value: unknown) => void = () => undefined;
    laptop.request = ((body: { type: string }) => {
      if (body.type !== "get_thread") return request(body);
      laptop.request = request;
      laptop.requests.push(body as never);
      return new Promise((resolve) => {
        late = resolve;
      });
    }) as never;
    void store.loadThread("t_2", store.getState().logs.t_2?.nextSeq);
    expect(store.getState().logs.t_2?.loading).toBe(true);
    laptop.requests.length = 0;

    fake.heads.laptop = 20;
    connect(
      "laptop",
      { ...journal, reconnected: true, snapshotRequired: true, daemonBootId: "boot_l2" },
      "host_laptop",
      "m_laptop",
    );
    await settle();
    expect(reads()).toEqual([expect.objectContaining({ thread_id: "t_2", since_seq: 0 })]);
    const whole = store.getState().logs.t_2;
    expect(whole).toMatchObject({ loading: false, loaded: true, turns: [], nextSeq: 0 });

    // What the ended read still answers changes nothing.
    late({
      type: "thread",
      summary: thread("t_2", "host_laptop", "Late"),
      events: [],
      next_seq: 51,
      more: false,
    });
    await settle();
    expect(store.getState().logs.t_2).toBe(whole);
  });

  it("puts the list of a computer opened while it was read on its rows", async () => {
    const laptop = clientNamed("laptop");
    const request = laptop.request as (body: unknown) => unknown;
    let answer: (value: unknown) => void = () => undefined;
    laptop.request = ((body: { type: string }) => {
      if (body.type !== "list_threads") return request(body);
      laptop.request = request;
      return new Promise((resolve) => {
        answer = resolve;
      });
    }) as never;
    connect(
      "laptop",
      { reconnected: true, journalId: "j_laptop", daemonBootId: "boot_l9" },
      "host_laptop",
      "m_laptop",
    );
    await settle();
    // Between its hello and its list, the person opens it.
    expect(store.focusMachine(LAPTOP)).toBe(true);
    answer({
      type: "threads",
      threads: [thread("t_new", "host_laptop", "Made meanwhile")],
      head_seq: 900,
    });
    await settle();
    expect(Object.keys(store.getState().threads)).toEqual(["t_new"]);
    expect(store.getState()).toMatchObject({ loadingThreads: false, savedData: null });
  });

  it("reads a background computer restored from an older backup again whole (ADR-297)", async () => {
    store.openThread(scopedThreadId(LAPTOP, "t_2"));
    await settle();
    const send = (seq: number, event: Record<string, unknown>) => {
      for (const listener of clientNamed("laptop").handlers.event) {
        listener({ seq, event } as unknown as EventEnvelope);
      }
    };
    send(50, { type: "turn_started", thread_id: "t_2", turn_id: "u_lost" });
    send(51, { type: "thread_upserted", ...thread("t_gone", "host_laptop", "Not in the backup") });
    await settle();
    store.focusMachine("local");
    await settle();

    // The same journal, but it ends at 20: the daemon asks for a reload.
    fake.heads.laptop = 20;
    connect(
      "laptop",
      {
        reconnected: true,
        snapshotRequired: true,
        journalId: "j_laptop",
        daemonBootId: "boot_l2",
      },
      "host_laptop",
      "m_laptop",
    );
    await settle();
    const laptop = store.getState().elsewhere[LAPTOP];
    expect(laptop?.threads.t_gone).toBeUndefined();
    expect(laptop?.logs.t_2).toMatchObject({ cached: true, truncated: true });

    clientNamed("laptop").requests.length = 0;
    store.openThread(scopedThreadId(LAPTOP, "t_2"));
    await settle();
    // From the start, never from a cursor the restored journal has not reached.
    expect(clientNamed("laptop").requests.filter((body) => body.type === "get_thread")).toEqual([
      expect.objectContaining({ thread_id: "t_2", since_seq: 0 }),
    ]);
    expect(store.getState().logs.t_2?.turns).toEqual([]);
  });

  describe("a thread started here whose computer then went to the back", () => {
    /** `get_thread` requests for `threadId` a client sent. */
    function reads(name: string, threadId: string): number {
      return clientNamed(name).requests.filter(
        (body) => body.type === "get_thread" && body.thread_id === threadId,
      ).length;
    }

    /**
     * Starts a thread on the desktop whose `create_thread` stays unanswered
     * until `answer` is called, then brings the laptop to the front.
     */
    async function startThenLeave() {
      store.store.setState({ ...store.getState(), threadLifecycle: 5 });
      const summary = thread("t_new", "host_desk", "Fix the build");
      fake.lists.local = [...(fake.lists.local ?? []), summary];
      const local = clientNamed("local");
      const answerLocal = fake.answerFor("local");
      let reply: (body: unknown) => void = () => undefined;
      let lose: (error: unknown) => void = () => undefined;
      (local.request as ReturnType<typeof vi.fn>).mockImplementation(async (body: Body) => {
        local.requests.push(body);
        if (body.type !== "create_thread") return answerLocal(body);
        return new Promise((resolve, reject) => {
          reply = resolve;
          lose = reject;
        });
      });
      const started = store.startThread({
        host: "host_desk" as never,
        harness: "claude_code",
        workspacePath: "~/code",
        model: "claude-sonnet-4-5",
        prompt: "Fix the build",
      });
      await settle();
      const tempId = Object.keys(store.getState().threads).find((id) =>
        id.startsWith("local-thread-"),
      );
      if (!tempId) throw new Error("no optimistic row");
      expect(store.openedThreadsForTests()).toContain(tempId);
      const create = local.requests.find((body) => body.type === "create_thread");
      const startId = create?.start_id as string | undefined;
      if (!startId) throw new Error("the start carried no start id");
      store.focusMachine(LAPTOP);
      await settle();
      const upsert = () => {
        for (const listener of local.handlers.event)
          listener({
            seq: 50,
            event: { type: "thread_upserted", ...summary, start_id: startId },
          } as EventEnvelope);
      };
      const answer = async () => {
        reply({ type: "thread_created", thread_id: "t_new", summary });
        await started;
        await settle();
      };
      return { tempId, startId, started, upsert, answer, lose: (error: unknown) => lose(error) };
    }

    it("asks for a lost answer again, though the computer in front by then has an older rein", async () => {
      const { startId, started, answer, lose } = await startThenLeave();
      const { ReinRequestError, clientProto } = await import("@/lib/client/errors");
      const starts = () =>
        clientNamed("local").requests.filter((body) => body.type === "create_thread");
      expect(store.getState().threadLifecycle).toBeLessThan(5);
      expect(starts()).toHaveLength(1);
      lose(new ReinRequestError(clientProto("internal", "closed")));
      await vi.waitFor(() => expect(starts()).toHaveLength(2), { timeout: 3_000 });
      expect(starts().map((body) => body.start_id)).toEqual([startId, startId]);
      await answer();
      expect(await started).toEqual({ ok: true });
    });

    it.each(["its summary", "the answer"])(
      "keeps words typed while it started on its own computer, though %s comes with another in front",
      async (first) => {
        const { drafts } = await import("@/lib/drafts");
        const { tempId, upsert, answer } = await startThenLeave();
        drafts.writeThreadDraft("host_desk", tempId, "typed while it started");
        if (first === "its summary") upsert();
        else await answer();
        await settle();
        store.focusMachine("local");
        await settle();
        expect(drafts.readThreadDraft("host_desk", "t_new")).toBe("typed while it started");
      },
    );

    it("reads a start its summary adopted in the back on its own computer, once in front", async () => {
      const { upsert, answer } = await startThenLeave();
      upsert();
      await settle();
      expect(store.getState().elsewhere.local?.logs.t_new).toBeDefined();
      // The laptop's `t_new`, if any, is another thread: it is never read.
      expect(reads("laptop", "t_new")).toBe(0);
      expect(reads("local", "t_new")).toBe(0);

      store.focusMachine("local");
      await settle();
      expect(reads("local", "t_new")).toBe(1);
      expect(reads("laptop", "t_new")).toBe(0);
      await answer();
    });

    it("never reads a start from the front when adopting it in the back threw", async () => {
      const { upsert, answer } = await startThenLeave();
      const { onThreadDraftMoved } = await import("@/lib/drafts");
      // Moving the start's draft to its real id fails mid-adoption (a tray
      // that can't persist), so the fold throws after the start was adopted.
      const stop = onThreadDraftMoved(() => {
        throw new Error("storage refused");
      });
      upsert();
      expect(() => store.flushEvents()).not.toThrow();
      stop();
      // The next flush, of an event from the computer in front, must not
      // read the start there: the laptop's `t_new` is another thread.
      const laptop = clientNamed("laptop");
      for (const listener of laptop.handlers.event)
        listener({
          seq: 60,
          event: {
            type: "thread_upserted",
            ...thread("t_2", "host_laptop", "Another on the laptop"),
          },
        } as EventEnvelope);
      store.flushEvents();
      await settle();
      expect(reads("laptop", "t_new")).toBe(0);

      store.focusMachine("local");
      await settle();
      expect(reads("laptop", "t_new")).toBe(0);
      await answer();
    });

    it("reads a start its reply adopted in the back on its own computer, once in front", async () => {
      const { answer } = await startThenLeave();
      await answer();
      expect(store.getState().elsewhere.local?.logs.t_new).toBeDefined();
      expect(reads("laptop", "t_new")).toBe(0);
      expect(reads("local", "t_new")).toBe(0);

      store.focusMachine("local");
      await settle();
      expect(reads("local", "t_new")).toBe(1);
      expect(reads("laptop", "t_new")).toBe(0);
    });

    it("asks the start's own connection, not the one in front, whether to read it again", async () => {
      // An older daemon in front follows every thread; the desktop in the
      // back follows only its own, so its adopted start must be read again.
      const { upsert, answer } = await startThenLeave();
      clientNamed("laptop").threadWatch = false;
      upsert();
      await settle();
      expect(reads("laptop", "t_new")).toBe(0);
      store.focusMachine("local");
      await settle();
      expect(reads("local", "t_new")).toBe(1);
      await answer();
    });

    it.each(["summary", "reply"] as const)(
      "keeps the start's place in its own computer's opened order (adopted by its %s)",
      async (adopt) => {
        const { tempId, upsert, answer } = await startThenLeave();
        if (adopt === "summary") upsert();
        else await answer();
        await settle();
        // The laptop's opened order is its own; nothing of the desktop's lands in it.
        expect(store.openedThreadsForTests()).not.toContain("t_new");
        expect(store.openedThreadsForTests()).not.toContain(tempId);

        store.focusMachine("local");
        await settle();
        // The new thread kept its place under its real id, so the cap does
        // not drop it first as a log the person never opened.
        expect(store.openedThreadsForTests()).toContain("t_new");
        expect(store.openedThreadsForTests()).not.toContain(tempId);
        if (adopt === "summary") await answer();
      },
    );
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

describe("replies held across a restart (ADR-093, ADR-115)", () => {
  function holdReply(hostId: string, threadId: string, reply: Record<string, unknown>) {
    window.localStorage.setItem(
      `rein.heldReplies.v1.${hostId}.${threadId}`,
      JSON.stringify([
        {
          attachments: [],
          at: "2026-01-01T00:00:00.000Z",
          since: Date.now(),
          maybeSent: false,
          maybeSentUnkeyed: false,
          status: "waiting",
          ...reply,
        },
      ]),
    );
  }

  async function boot(list: unknown[] = [thread("t_1", "host_desk", "On the desktop")]) {
    fake.made.length = 0;
    fake.lists.local = list;
    fake.lists.laptop = [thread("t_1", "host_laptop", "On the laptop")];
    vi.resetModules();
    store = await import("./appStore");
    store.startConnection();
    const local = clientNamed("local");
    for (const listener of local.handlers.status) listener(online());
    for (const listener of local.handlers.ready) listener(ready("host_desk", "m_desk"));
    await settle();
  }

  beforeEach(() => {
    window.localStorage.clear();
    window.history.replaceState(null, "", "/");
  });

  it("brings a background computer's reply back on its own row and sends it there", async () => {
    holdReply("host_laptop", "t_1", {
      clientMessageId: "c_laptop",
      text: "kept for the laptop",
      daemonMachineId: "m_laptop",
      machine: LAPTOP,
    });
    await boot();
    const local = clientNamed("local");
    expect(store.getState().logs.t_1?.pending ?? []).toEqual([]);
    store.keepMachine(
      LAPTOP,
      { name: "Laptop" },
      () => fake.makeClient("laptop", fake.answerFor("laptop")) as unknown as ReinClient,
    );
    expect(store.getState().elsewhere[LAPTOP]?.logs.t_1?.pending).toEqual([
      expect.objectContaining({ text: "kept for the laptop", waiting: true }),
    ]);
    const laptop = clientNamed("laptop");
    for (const listener of laptop.handlers.status) listener(online());
    for (const listener of laptop.handlers.ready) listener(ready("host_laptop", "m_laptop"));
    await settle();
    await settle();
    expect(laptop.requests).toContainEqual(
      expect.objectContaining({ type: "send_message", client_message_id: "c_laptop" }),
    );
    expect(local.requests.some((body) => body.type === "send_message")).toBe(false);
  });

  describe("a steer held across a reload (ADR-297)", () => {
    const steer = { clientMessageId: "c_steer", text: "use the other API", steer: true };
    const sentSteers = () =>
      clientNamed("local").requests.filter((body) => body.type === "send_message");
    /** The desktop's t_1, running `turn` or nothing by the time its list is read. */
    const bootRunning = async (turn: string | null) => {
      const list = [{ ...thread("t_1", "host_desk", "On the desktop"), active_turn_id: turn }];
      await boot(list);
      await vi.waitFor(() => expect(store.getState().lastSyncAt).not.toBeNull());
      await settle();
      await settle();
    };

    it("still steers the turn it was meant for", async () => {
      holdReply("host_desk", "t_1", { ...steer, observedTurn: "u_1" });
      await bootRunning("u_1");
      expect(sentSteers()).toEqual([
        expect.objectContaining({ steer: true, turn_id: "u_1", client_message_id: "c_steer" }),
      ]);
    });

    it.each([
      ["nothing runs any more", null],
      ["another turn runs", "u_2"],
    ])("keeps the text for the person when %s", async (_why, turn) => {
      holdReply("host_desk", "t_1", { ...steer, observedTurn: "u_1" });
      await bootRunning(turn);
      expect(sentSteers()).toEqual([]);
      const row = store.getState().logs.t_1?.pending[0];
      expect(row).toMatchObject({ text: "use the other API", unsent: true, uncertain: false });
      // Their Retry sends it, as the new message it now is.
      store.retryUnsentMessage("t_1", row?.id ?? "");
      await settle();
      await settle();
      expect(sentSteers()).toEqual([
        expect.objectContaining({ steer: false, text: "use the other API" }),
      ]);
    });
  });

  it("offers a reply its computer never took, and forgets it only when asked (ADR-297)", async () => {
    holdReply("host_laptop", "t_1", {
      clientMessageId: "c_laptop",
      text: "kept for the laptop",
      machine: LAPTOP,
      status: "gaveUp",
    });
    await boot();
    // The laptop is not even connected.
    expect(store.undeliveredReplies("local")).toEqual([]);
    const [reply] = store.undeliveredReplies(LAPTOP);
    expect(reply).toMatchObject({ text: "kept for the laptop" });
    const stored = () => window.localStorage.getItem("rein.heldReplies.v1.host_laptop.t_1");
    expect(stored()).toContain("kept for the laptop");
    store.discardUndeliveredReply(LAPTOP, reply?.id ?? "");
    expect(store.undeliveredReplies(LAPTOP)).toEqual([]);
    expect(stored()).toBeNull();
  });

  it("reads a reply kept before computers were told apart as the one in front's", async () => {
    holdReply("host_desk", "t_1", {
      clientMessageId: "c_old",
      text: "from an older version",
      daemonMachineId: "m_desk",
    });
    await boot();
    await settle();
    const local = clientNamed("local");
    expect(local.requests).toContainEqual(
      expect.objectContaining({ type: "send_message", client_message_id: "c_old" }),
    );
    expect(store.getState().logs.t_1?.pending).toEqual([
      expect.objectContaining({ text: "from an older version" }),
    ]);
    const stored = window.localStorage.getItem("rein.heldReplies.v1.host_desk.t_1");
    expect(stored).toBeNull();
  });
});

describe("the computer a new thread starts on", () => {
  const on =
    (...keys: string[]) =>
    (key: string) =>
      keys.includes(key);

  it("prefers the last one used only while it is online", () => {
    expect(
      defaultNewThreadMachine(
        [LOCAL_MACHINE, LAPTOP],
        LOCAL_MACHINE,
        on(LOCAL_MACHINE, LAPTOP),
        LAPTOP,
      ),
    ).toBe(LAPTOP);
    expect(
      defaultNewThreadMachine([LOCAL_MACHINE, LAPTOP], LAPTOP, on(LOCAL_MACHINE), LAPTOP),
    ).toBe(LOCAL_MACHINE);
  });

  it("falls back on one that is online when this device has no daemon", () => {
    const box = "machine:m_box";
    expect(defaultNewThreadMachine([LAPTOP, box], LAPTOP, on(box), LAPTOP)).toBe(box);
    expect(defaultNewThreadMachine([LAPTOP, box], LAPTOP, on(), null)).toBe(LAPTOP);
  });
});
