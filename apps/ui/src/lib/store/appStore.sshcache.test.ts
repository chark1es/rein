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
    const handlers: Handlers = {
      status: [],
      event: [],
      ready: [],
      available: [],
      groups: [],
      appearance: [],
      hostLoad: [],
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
      // A store of an earlier test still hears the page come into view.
      reconnectNow: () => undefined,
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
  const projects: Record<string, unknown[]> = {};
  const homes: Record<string, string> = {};
  /** One-off answers to `list_projects`, in order, before the usual one. */
  const projectAnswers: Record<string, Array<() => unknown>> = {};
  const answerFor =
    (name: string): Answer =>
    (body) => {
      if (body.type === "list_threads") return { type: "threads", threads: lists[name] ?? [] };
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
  return { made, makeClient, lists, projects, homes, projectAnswers, answerFor };
});

vi.mock("@/lib/client/config", () => ({
  createClientFromEnv: () => fake.makeClient("local", fake.answerFor("local")),
  // Only the desktop's own way in is the loopback connector's (ADR-142).
  isLoopbackConnector: (client: { name?: string }) => client.name === "local",
  isMockConnector: () => false,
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

const LAPTOP = "machine:m_laptop";
const BOX = "ssh:0123456789abcdef";
/** What the laptop is saved under: its journal, and whose that is. */
const LAPTOP_HOST = `journal:jrn_laptop@@${LAPTOP}`;

/** A hello that names its journal, so the device could save it by that key. */
function journalReady(hostId: string, machineId: string | null, journalId: string): ReadyInfo {
  return { ...ready(hostId, machineId), journalId };
}

function connectClient(name: string, info: ReadyInfo): void {
  const client = clientNamed(name);
  for (const listener of client.handlers.status) listener(online());
  for (const listener of client.handlers.ready) listener(info);
}

async function flush(): Promise<void> {
  for (let index = 0; index < 30; index += 1) await Promise.resolve();
  store.flushEvents();
}

describe("a computer added over SSH is never saved on this device (ADR-142)", () => {
  let cache: import("./cache/threadCache").ThreadCache;

  const boot = async () => {
    window.localStorage.clear();
    window.history.replaceState(null, "", "/");
    fake.made.length = 0;
    vi.resetModules();
    store = await import("./appStore");
    const { ThreadCache } = await import("./cache/threadCache");
    const { memoryBackend } = await import("./cache/backend");
    cache = new ThreadCache(memoryBackend());
    store.setThreadCacheForTests(cache);
    fake.lists.local = [thread("t_1", "host_desk", "On the desktop")];
    fake.lists.laptop = [thread("t_2", "host_laptop", "On the laptop")];
    fake.lists.box = [thread("t_3", "host_box", "On the SSH computer")];
    store.startConnection();
    connectClient("local", journalReady("host_desk", "m_desk", "jrn_desk"));
    await flush();
    store.keepMachine(
      LAPTOP,
      { name: "Laptop" },
      () => fake.makeClient("laptop", fake.answerFor("laptop")) as unknown as ReinClient,
    );
    store.keepMachine(
      BOX,
      { name: "box" },
      () => fake.makeClient("box", fake.answerFor("box")) as unknown as ReinClient,
    );
    connectClient("laptop", journalReady("host_laptop", "m_laptop", "jrn_laptop"));
    connectClient("box", journalReady("host_box", null, "jrn_box"));
    await flush();
  };
  beforeEach(boot);

  it("writes no background list of it, while another computer's is saved", async () => {
    expect(store.getState().elsewhere[BOX]?.threads.t_3?.title).toBe("On the SSH computer");
    await vi.waitFor(async () => expect(await cache.loadHost(LAPTOP_HOST)).not.toBeNull());
    expect(await cache.loadHost(`journal:jrn_box@@${BOX}`)).toBeNull();
  });

  it("keeps two computers with one journal apart, and removes one without the other", async () => {
    const CLONE = "machine:m_clone";
    fake.lists.clone = [thread("t_4", "host_laptop", "On the restored copy")];
    store.keepMachine(
      CLONE,
      { name: "Laptop" },
      () => fake.makeClient("clone", fake.answerFor("clone")) as unknown as ReinClient,
    );
    connectClient("clone", journalReady("host_laptop", "m_clone", "jrn_laptop"));
    await flush();
    const cloneHost = `journal:jrn_laptop@@${CLONE}`;
    const titles = async (hostKey: string) =>
      (await cache.loadHost(hostKey))?.threads.map((row) => row.title) ?? null;
    await vi.waitFor(async () => expect(await titles(cloneHost)).toEqual(["On the restored copy"]));
    await vi.waitFor(async () => expect(await titles(LAPTOP_HOST)).toEqual(["On the laptop"]));

    // Images and unsaved work follow the same name.
    const { forgetSavedTarget, savedImageHost } = await import("./cache/instance");
    expect(savedImageHost(clientNamed("clone"))).toBe(cloneHost);
    const { useWorkOwner } = await import("./cache/keptWork");
    const { renderHook } = await import("@testing-library/react");
    const workOf = (key: string) => renderHook(() => useWorkOwner(key)).result.current;
    expect(workOf(LAPTOP)?.hostKey).toBe(LAPTOP_HOST);
    expect(workOf(CLONE)?.hostKey).toBe(cloneHost);

    await forgetSavedTarget(LAPTOP);
    expect(await titles(LAPTOP_HOST)).toBeNull();
    expect(await titles(cloneHost)).toEqual(["On the restored copy"]);
    expect(workOf(LAPTOP)).toBeNull();
    expect(workOf(CLONE)?.stillWanted()).toBe(true);
  });

  /** A thread's summary as the computer sends it live. */
  function upsert(name: string, seq: number, summary: ThreadSummary): void {
    for (const listener of clientNamed(name).handlers.event) {
      listener({ seq, event: { type: "thread_upserted", ...summary } } as unknown as EventEnvelope);
    }
  }

  /** By the journal, on the one computer here that has it. This device's own is known by no more. */
  const savedAs = {
    jrn_laptop: LAPTOP_HOST,
    jrn_box: `journal:jrn_box@@${BOX}`,
    jrn_desk: "journal:jrn_desk@@journal:jrn_desk",
  };
  const savedTitles = async (journal: keyof typeof savedAs) =>
    (await cache.loadHost(savedAs[journal]))?.threads.map((row) => row.title) ?? null;

  it("keeps the saved copy of a computer in the background current while it changes (ADR-297)", async () => {
    vi.useFakeTimers();
    try {
      // From the start: the wait for the next save begins with the first list.
      await boot();
      expect(await savedTitles("jrn_laptop")).toEqual(["On the laptop"]);
      upsert("laptop", 5, thread("t_2", "host_laptop", "Finished"));
      upsert("box", 5, thread("t_3", "host_box", "Finished"));
      await flush();
      await vi.advanceTimersByTimeAsync(20_000);
      expect(await savedTitles("jrn_laptop")).toEqual(["On the laptop"]);
      await vi.advanceTimersByTimeAsync(11_000);
      await flush();
      expect(await savedTitles("jrn_laptop")).toEqual(["Finished"]);
      expect(await savedTitles("jrn_box")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("saves what the computer said, not a change it has not confirmed (ADR-296)", async () => {
    await vi.waitFor(async () =>
      expect(await savedTitles("jrn_laptop")).toEqual(["On the laptop"]),
    );
    const { shownThread } = await import("./pendingPatches");
    const { scopedThreadId } = await import("./machines");
    // The laptop never answers the rename.
    clientNamed("laptop").request = (() => new Promise(() => undefined)) as never;
    void store.renameThread(scopedThreadId(LAPTOP, "t_2"), "My own name");
    const laptop = store.getState().elsewhere[LAPTOP];
    if (!laptop) throw new Error("no laptop");
    expect(shownThread(laptop, "t_2")?.title).toBe("My own name");

    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    try {
      // Something of its own to save, beside the rename.
      upsert("laptop", 6, thread("t_4", "host_laptop", "Another"));
      document.dispatchEvent(new Event("visibilitychange"));
      await vi.waitFor(async () =>
        expect((await savedTitles("jrn_laptop"))?.sort()).toEqual(["Another", "On the laptop"]),
      );
    } finally {
      visibility.mockRestore();
    }
  });

  it("saves nothing more once another tab of this device signed out", async () => {
    await vi.waitFor(async () =>
      expect(await savedTitles("jrn_laptop")).toEqual(["On the laptop"]),
    );
    // What the other tab leaves: an empty store, and its mark.
    await cache.clearAll();
    window.localStorage.setItem("rein.saved.forgotten", "elsewhere");
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    try {
      upsert("laptop", 6, thread("t_2", "host_laptop", "After"));
      document.dispatchEvent(new Event("visibilitychange"));
      // A new hello does not start its saves again either.
      connectClient("laptop", journalReady("host_laptop", "m_laptop", "jrn_laptop"));
      await flush();
      document.dispatchEvent(new Event("visibilitychange"));
      await flush();
      expect(await savedTitles("jrn_laptop")).toBeNull();
      expect(await savedTitles("jrn_desk")).toBeNull();
    } finally {
      visibility.mockRestore();
    }
  });

  /** The laptop's connection stops on `error`. */
  const refuse = async (error: unknown) => {
    for (const listener of clientNamed("laptop").handlers.status) {
      listener({ ...online(), status: "offline", error });
    }
    await flush();
  };

  it.each([
    ["is not paired", "unauthorized", "unauthorized"],
    ["was revoked", "forbidden", "forbidden"],
    ["is refused by the daemon's own words", "forbidden", null],
  ] as const)(
    "hides a computer in the background when this device %s, and deletes nothing",
    async (_why, code, kind) => {
      const { clientProto } = await import("@/lib/client/errors");
      await vi.waitFor(async () =>
        expect(await savedTitles("jrn_laptop")).toEqual(["On the laptop"]),
      );
      await refuse(kind ? clientProto(code, kind) : { code, message: "no", hint: null });
      expect(store.getState().elsewhere[LAPTOP]?.threads).toEqual({});
      expect(store.getState().elsewhere[LAPTOP]?.logs).toEqual({});
      expect(await savedTitles("jrn_laptop")).toEqual(["On the laptop"]);
      expect(await cache.loadTarget(LAPTOP)).not.toBeNull();
      const { keptDataAccess } = await import("./refusals");
      expect(keptDataAccess(LAPTOP)).toBe("hide");
      expect(keptDataAccess("local")).toBe("use");

      // It accepts this device again: its list is back by itself, and is saved again.
      fake.lists.laptop = [thread("t_2", "host_laptop", "Back")];
      connectClient("laptop", journalReady("host_laptop", "m_laptop", "jrn_laptop"));
      await flush();
      expect(keptDataAccess(LAPTOP)).toBe("use");
      expect(store.getState().elsewhere[LAPTOP]?.threads.t_2?.title).toBe("Back");
      await vi.waitFor(async () => expect(await savedTitles("jrn_laptop")).toEqual(["Back"]));
    },
  );

  describe.each([
    ["in the background", "laptop", "host_laptop", () => store.getState().elsewhere[LAPTOP]],
    ["in front", "local", "host_desk", () => store.getState()],
  ] as const)("what a computer %s sent around its refusal (ADR-297)", (_where, name, on, shown) => {
    const refused = async () => {
      const { clientProto } = await import("@/lib/client/errors");
      const error = clientProto("unauthorized", "unauthorized");
      return () => {
        for (const listener of clientNamed(name).handlers.status) {
          listener({ ...online(), status: "offline", error });
        }
      };
    };

    it("stays away when it waits for its frame as the refusal comes", async () => {
      const refuseIt = await refused();
      upsert(name, 9, thread("t_late", on, "Private"));
      expect(store.queuedEventCountForTests()).toBe(1);
      refuseIt();
      expect(store.queuedEventCountForTests()).toBe(0);
      // Asked again before the frame: the state alone would let the event through.
      for (const listener of clientNamed(name).handlers.status) {
        listener({ ...online(), status: "connecting" });
      }
      store.flushEvents();
      expect(shown()?.threads).toEqual({});
    });

    it("stays away when it comes after the refusal, whoever listens", async () => {
      const refuseIt = await refused();
      const heard = vi.fn();
      const stop = store.onAnyMachineEvent(heard);
      refuseIt();
      upsert(name, 9, thread("t_late", on, "Private"));
      store.flushEvents();
      stop();
      expect(shown()?.threads).toEqual({});
      expect(heard).not.toHaveBeenCalled();
    });

    it("leaves what another computer sent in the queue", async () => {
      const refuseIt = await refused();
      upsert("box", 9, thread("t_box", "host_box", "Of the box"));
      upsert(name, 9, thread("t_late", on, "Private"));
      refuseIt();
      store.flushEvents();
      expect(store.getState().elsewhere[BOX]?.threads.t_box?.title).toBe("Of the box");
      expect(shown()?.threads).toEqual({});
    });

    it("stays away when a list or a queue is answered as the refusal comes", async () => {
      const refuseIt = await refused();
      const app = clientNamed(name);
      const answers: Array<() => void> = [];
      app.request = ((body: Body) =>
        new Promise((resolve) => {
          answers.push(() =>
            resolve(
              body.type === "list_threads"
                ? { type: "threads", threads: [thread("t_late", on, "Private")] }
                : { type: "thread_queue", queued: [], total: 0, next_offset: 0, revision: 9 },
            ),
          );
        })) as never;
      const key = name === "local" ? "local" : LAPTOP;
      const { scopedThreadId } = await import("./machines");
      const reads = [
        store.retryThreadList(key),
        store.loadThreadQueue(name === "local" ? "t_1" : scopedThreadId(key, "t_2")),
      ];
      expect(answers).toHaveLength(2);
      for (const answer of answers) answer();
      refuseIt();
      await Promise.all(reads);
      expect(shown()?.threads).toEqual({});
      expect(shown()?.queues).toEqual({});
    });
  });

  it("keeps everything of a computer that says it revoked this device, out of sight, for 7 days", async () => {
    const { saveImage, loadSavedImage, replaceSavedImages, savedImageHost } = await import(
      "./cache/instance"
    );
    const { ImageCache } = await import("./cache/imageCache");
    const { memoryBackend } = await import("./cache/backend");
    const { saveMachines, savedMachineIds } = await import("@/features/remote/savedMachines");
    replaceSavedImages(
      new ImageCache(memoryBackend(), { totalBytes: 100, imageBytes: 100, maxAgeMs: 60_000 }),
    );
    await vi.waitFor(async () =>
      expect(await savedTitles("jrn_laptop")).toEqual(["On the laptop"]),
    );
    const image = { hostKey: LAPTOP_HOST, id: "img", thumbnail: true };
    await saveImage(image, { bytes: new Uint8Array(3), mime: "image/png" });
    const descriptor = {
      connectUrl: "https://connect.example",
      machineId: "m_laptop",
      machineName: "Laptop",
      daemonNoiseKey: "key",
      addresses: [],
      online: true,
      relay: true,
    };
    saveMachines({ userId: "u", deviceId: "d", connectUrl: "https://connect.example" }, [
      { descriptor, accountTrusted: true },
    ]);

    const { clientProto } = await import("@/lib/client/errors");
    const laptop = clientNamed("laptop");
    expect(savedImageHost(laptop)).toBe(LAPTOP_HOST);
    await refuse(clientProto("forbidden", "forbidden"));
    expect(store.getState().elsewhere[LAPTOP]?.threads).toEqual({});
    // Its images are not looked for either.
    expect(savedImageHost(laptop)).toBeNull();
    expect(store.getState().elsewhere[LAPTOP]).toMatchObject({
      loadingThreads: false,
      connection: { error: { code: "forbidden" } },
    });
    // All of it is still on the device, its way in too.
    expect(await savedTitles("jrn_laptop")).toEqual(["On the laptop"]);
    expect(await loadSavedImage(image)).not.toBeNull();
    expect(savedMachineIds()).toEqual(["m_laptop"]);

    // Refused all week: another refusal then deletes what came from it.
    const { REFUSED_KEEP_MS, keptDataAccess } = await import("./refusals");
    const now = Date.now();
    const clock = vi.spyOn(Date, "now").mockReturnValue(now + REFUSED_KEEP_MS + 1_000);
    try {
      for (const listener of laptop.handlers.status)
        listener({ ...online(), status: "connecting" });
      await refuse(clientProto("forbidden", "forbidden"));
      expect(keptDataAccess(LAPTOP)).toBe("delete");
      await vi.waitFor(async () => expect(await cache.loadTarget(LAPTOP)).toBeNull());
      expect(await savedTitles("jrn_laptop")).toBeNull();
      expect(await loadSavedImage(image)).toBeNull();
    } finally {
      clock.mockRestore();
    }
    // The others keep theirs.
    expect(store.getState().threads.t_1?.title).toBe("On the desktop");
  });

  it("goes on with a computer it is connected to when another tab was refused", async () => {
    const { keptDataAccess } = await import("./refusals");
    window.localStorage.setItem(
      "rein.refused.computers",
      JSON.stringify({ [LAPTOP]: { computer: LAPTOP, since: 1, name: "Laptop", host: null } }),
    );
    expect(keptDataAccess(LAPTOP)).toBe("delete");
    window.dispatchEvent(new StorageEvent("storage", { key: "rein.refused.computers" }));
    expect(keptDataAccess(LAPTOP)).toBe("use");
    expect(await cache.loadTarget(LAPTOP)).not.toBeNull();
  });

  it("asks a computer that refuses again, less and less often (ADR-297)", async () => {
    const { clientProto } = await import("@/lib/client/errors");
    const laptop = clientNamed("laptop");
    const reconnectNow = vi.fn();
    Object.assign(laptop, { reconnectNow });
    vi.useFakeTimers();
    try {
      await refuse(clientProto("forbidden", "forbidden"));
      await vi.advanceTimersByTimeAsync(29_000);
      expect(reconnectNow).not.toHaveBeenCalled();
      await vi.advanceTimersByTimeAsync(1_000);
      expect(reconnectNow).toHaveBeenCalledTimes(1);
      // Coming back to the app asks at once.
      document.dispatchEvent(new Event("visibilitychange"));
      expect(reconnectNow).toHaveBeenCalledTimes(2);

      // Accepted: nothing is asked any more.
      connectClient("laptop", journalReady("host_laptop", "m_laptop", "jrn_laptop"));
      await flush();
      document.dispatchEvent(new Event("visibilitychange"));
      await vi.advanceTimersByTimeAsync(20 * 60_000);
      expect(reconnectNow).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("goes on saving a computer after another one was removed", async () => {
    await vi.waitFor(async () =>
      expect(await savedTitles("jrn_laptop")).toEqual(["On the laptop"]),
    );
    const { forgetSavedTarget } = await import("./cache/instance");
    await forgetSavedTarget("machine:m_elsewhere");
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    try {
      upsert("laptop", 6, thread("t_2", "host_laptop", "Still saved"));
      document.dispatchEvent(new Event("visibilitychange"));
      await vi.waitFor(async () =>
        expect(await savedTitles("jrn_laptop")).toEqual(["Still saved"]),
      );

      // Its own removal stops its saves, for good.
      await forgetSavedTarget("machine:m_laptop");
      upsert("laptop", 7, thread("t_2", "host_laptop", "Removed"));
      document.dispatchEvent(new Event("visibilitychange"));
      await flush();
      expect(await savedTitles("jrn_laptop")).toBeNull();
    } finally {
      visibility.mockRestore();
    }
  });

  it("shows the saved lists of computers kept together in one go (ADR-297)", async () => {
    for (const id of ["one", "two"]) {
      await cache.saveHost(`machine:m_${id}`, {
        hostKey: `journal:jrn_${id}`,
        journalId: `jrn_${id}`,
        machineId: `m_${id}`,
        cursor: 1,
        threads: [thread("t_9", `host_${id}`, `Saved on ${id}`)],
        threadSeqs: {},
        hosts: [],
        localHostId: `host_${id}`,
      });
    }
    const read = cache.loadTarget.bind(cache);
    let release: () => void = () => undefined;
    const slow = new Promise<void>((resolve) => {
      release = resolve;
    });
    vi.spyOn(cache, "loadTarget").mockImplementation(async (target) => {
      if (target === "machine:m_two") await slow;
      return read(target);
    });
    const shown = (id: string) => store.getState().elsewhere[`machine:m_${id}`]?.threads.t_9?.title;
    for (const id of ["one", "two"]) {
      store.keepMachine(
        `machine:m_${id}`,
        { name: id },
        () => fake.makeClient(id, fake.answerFor(id)) as unknown as ReinClient,
      );
    }
    await flush();
    // The first is read, and waits a moment for the other.
    expect(shown("one")).toBeUndefined();
    release();
    await vi.waitFor(() => expect(shown("two")).toBe("Saved on two"));
    expect(shown("one")).toBe("Saved on one");
  });

  it("keeps chat images only for a computer whose threads are saved here (ADR-297)", async () => {
    const { savedImageHost } = await import("./cache/instance");
    expect(savedImageHost(clientNamed("laptop"))).toBe(LAPTOP_HOST);
    // Added over SSH, and this device's own daemon.
    expect(savedImageHost(clientNamed("box"))).toBeNull();
    expect(savedImageHost(clientNamed("local"))).toBeNull();
    // In front as in the background.
    store.focusMachine(LAPTOP);
    expect(savedImageHost(clientNamed("laptop"))).toBe(LAPTOP_HOST);
    store.focusMachine(BOX);
    expect(savedImageHost(clientNamed("box"))).toBeNull();
    // Another client of nobody's.
    expect(savedImageHost({})).toBeNull();
  });

  it("writes every computer at once when the page is hidden, and nothing after a sign-out", async () => {
    await vi.waitFor(async () =>
      expect(await savedTitles("jrn_laptop")).toEqual(["On the laptop"]),
    );
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    try {
      // Still in the queue: it is folded before anything is written.
      upsert("laptop", 6, thread("t_2", "host_laptop", "Hidden now"));
      document.dispatchEvent(new Event("visibilitychange"));
      await vi.waitFor(async () => expect(await savedTitles("jrn_laptop")).toEqual(["Hidden now"]));
      expect(await savedTitles("jrn_box")).toBeNull();

      const { forgetSavedThreads } = await import("./cache/instance");
      await forgetSavedThreads();
      upsert("laptop", 7, thread("t_2", "host_laptop", "After"));
      document.dispatchEvent(new Event("visibilitychange"));
      await flush();
      expect(await savedTitles("jrn_laptop")).toBeNull();
    } finally {
      visibility.mockRestore();
    }
  });

  it("neither shows nor writes anything saved while it is in front", async () => {
    // An older build saved this daemon's list under its journal.
    await cache.saveHost(null, {
      hostKey: "journal:jrn_box",
      journalId: "jrn_box",
      machineId: null,
      cursor: 1,
      threads: [thread("t_old", "host_box", "Saved before")],
      threadSeqs: {},
      hosts: [],
      localHostId: "host_box",
    });
    vi.useFakeTimers();
    try {
      expect(store.focusMachine(BOX)).toBe(true);
      // Its hello again in front: nothing saved stands in for its list.
      (clientNamed("box").replayReady as (info: ReadyInfo) => void)(
        journalReady("host_box", null, "jrn_box"),
      );
      await flush();
      expect(store.getState().threads.t_old).toBeUndefined();
      expect(store.getState().savedData).toBeNull();
      store.store.setState({
        ...store.getState(),
        threads: { t_9: thread("t_9", "host_box", "New") },
      });
      await vi.advanceTimersByTimeAsync(10_000);
      await flush();
    } finally {
      vi.useRealTimers();
    }
    const saved = await cache.loadHost("journal:jrn_box");
    expect(saved?.threads.map((row) => row.thread_id)).toEqual(["t_old"]);

    // Remove forgets what the older build left.
    await store.forgetSavedThreadsOf(BOX);
    expect(await cache.loadHost("journal:jrn_box")).toBeNull();
  });
});

describe("This computer's controls reach this desktop's own daemon alone (ADR-142)", () => {
  const ADMIN = new Set([
    "get_network_access",
    "set_network_access",
    "create_direct_pairing",
    "cancel_direct_pairing",
    "list_direct_devices",
    "revoke_direct_device",
  ]);
  const adminTypes = (name: string) =>
    clientNamed(name)
      .requests.filter((body) => ADMIN.has(body.type))
      .map((body) => body.type);

  beforeEach(async () => {
    window.localStorage.clear();
    fake.made.length = 0;
    vi.resetModules();
    store = await import("./appStore");
    store.startConnection();
    connectClient("local", journalReady("host_desk", "m_desk", "jrn_desk"));
    await flush();
    store.keepMachine(
      BOX,
      { name: "box" },
      () => fake.makeClient("box", fake.answerFor("box")) as unknown as ReinClient,
    );
    connectClient("box", journalReady("host_box", null, "jrn_box"));
    await flush();
    // The desktop shell names the journal its own daemon keeps, and the
    // local connector's hello names the same one: proven (ADR-142).
    const own = await import("@/features/remote/ownDaemon");
    own.setOwnDaemonShellForTests(async () => ({ journal_id: "jrn_desk" }));
    clientNamed("local").cursor = () => ({ journalId: "jrn_desk", seq: 0 });
    clientNamed("box").cursor = () => ({ journalId: "jrn_desk", seq: 0 });
    await own.proveOwnDaemon();
  });

  it("while an SSH computer is in front, and after this one is back", async () => {
    const network = await import("@/features/remote/networkAccessStore");
    network.resetNetworkAccessStoreForTests();
    const all = async () => {
      await network.loadNetworkAccess();
      await network.setNetworkAccess(true);
      await network.createDirectPairing([]);
      await network.loadDirectDevices();
      await network.revokeDirectDevice("ab".repeat(32));
      await network.cancelDirectPairing();
    };
    expect(store.focusMachine(BOX)).toBe(true);
    expect(network.localClient()).toBe(clientNamed("local"));
    await all();
    expect(store.focusMachine("local")).toBe(true);
    await all();
    expect(adminTypes("box")).toEqual([]);
    expect(adminTypes("local")).toHaveLength(12);
  });

  it("asks nothing when this desktop's own daemon is not connected", async () => {
    const network = await import("@/features/remote/networkAccessStore");
    network.resetNetworkAccessStoreForTests();
    expect(store.focusMachine(BOX)).toBe(true);
    store.releaseMachine("local");
    expect(network.localClient()).toBeNull();
    expect(await network.setNetworkAccess(true)).toBe(false);
    expect(await network.createDirectPairing([])).toBeNull();
    expect(adminTypes("box")).toEqual([]);
  });
});
