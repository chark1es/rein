import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  ClientRequest,
  Event,
  HostSummary,
  QueuedMessage,
  ResponseBody,
  ThreadSummary,
} from "@/gen";
import type { CursorSeed, EventEnvelope, ReadyInfo } from "@/lib/client/types";

import { memoryBackend } from "./cache/backend";
import { CACHE_LIMITS, savedLogFrom, ThreadCache } from "./cache/threadCache";
import { createThreadLog, foldEvent, type StreamTurn, type ThreadLog } from "./projection";

/**
 * Boot from saved threads and catch up after a gap (ADR-094), against a fake
 * client: what the app shows before the daemon answers, what it asks for once
 * it does, and what it writes back. Two rules run through it: saved data is
 * bound to an identity the device trusts (rule A), and a transcript only
 * follows on from a cursor the daemon confirmed on the same journal (rule B).
 */

const fake = vi.hoisted(() => {
  const handlers: {
    ready: ((info: unknown) => void) | null;
    status: ((snapshot: unknown) => void) | null;
  } = { ready: null, status: null };
  const answers = new Map<string, (request: Record<string, unknown>) => unknown>();
  const request = vi.fn(async (body: Record<string, unknown>) => {
    const answer = answers.get(String(body.type));
    if (!answer) throw new Error(`unexpected ${String(body.type)}`);
    return answer(body);
  });
  const seeds: Array<Promise<unknown>> = [];
  const cursor = { journalId: "jrn_a" as string | null, seq: 0 };
  const config = {
    remote: true,
    secure: false,
    localSecure: false,
    mock: false,
    pairing: null as string | null,
  };
  const active: { current: { machineId: string } | null } = { current: { machineId: "m_1" } };
  const pinned: { current: string | null } = { current: null };
  /** What the store names for each subscribe (`followThreads`, ADR-114). */
  const followed: { provider: (() => readonly string[]) | null } = { provider: null };
  const client = {
    /** `hello.thread_watch` of the daemon reached (ADR-114). */
    threadWatch: false,
    threadTail: false,
    followThreads: (provider: () => readonly string[]) => {
      followed.provider = provider;
    },
    request,
    onStatus: (listener: (snapshot: unknown) => void) => {
      handlers.status = listener;
      return () => undefined;
    },
    onEvent: () => () => undefined,
    onReady: (listener: (info: unknown) => void) => {
      handlers.ready = listener;
      return () => undefined;
    },
    onHostUpdateAvailable: () => () => undefined,
    onHostLoad: () => () => undefined,
    onThreadGroupsChanged: () => () => undefined,
    onMachineAppearance: () => () => undefined,
    start: () => undefined,
    stop: () => undefined,
    renewSession: vi.fn(),
    seedCursor: (seed: Promise<unknown>) => seeds.push(seed),
    cursor: () => ({ ...cursor }),
  };
  return { handlers, answers, request, seeds, cursor, config, active, pinned, client, followed };
});

vi.mock("@/lib/client/config", () => ({
  createClientFromEnv: () => fake.client,
  readBootConfig: () => ({ ...fake.config }),
}));

vi.mock("@/features/remote/active", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/features/remote/active")>()),
  readActiveRemote: () => fake.active.current,
}));

vi.mock("@/lib/client/secure", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/client/secure")>()),
  pinnedDaemonKey: () => fake.pinned.current,
}));

type AppStore = typeof import("./appStore");

function summary(threadId: string, title = threadId): ThreadSummary {
  return {
    thread_id: threadId,
    title,
    host: "host_a",
    last_activity: "2026-12-01T00:00:00.000Z",
    queued_count: 0,
  } as ThreadSummary;
}

function turn(id: string): StreamTurn {
  return {
    id,
    startedAt: "2026-12-01T00:00:00.000Z",
    status: "completed",
    items: [],
    usage: null,
    changes: null,
  };
}

function savedLog(turns: StreamTurn[], nextSeq: number): ThreadLog {
  return { ...createThreadLog(), turns, nextSeq, loaded: true };
}

function started(threadId: string, turnId: string): Event {
  return {
    type: "turn_started",
    thread_id: threadId,
    turn_id: turnId,
    started_at: "2026-12-02T00:00:00.000Z",
  } as Event;
}

function ready(overrides: Partial<ReadyInfo> = {}): ReadyInfo {
  return {
    reconnected: false,
    hosts: [],
    localHostId: "host_a",
    daemonTimezone: "",
    threadLifecycle: 2,
    serverVersion: "test",
    deviceId: "dev_test",
    daemonMachineId: null,
    selfUpdate: null,
    journalId: "jrn_a",
    snapshotRequired: false,
    // The daemon accepted the saved cursor (40) and replayed after it.
    resumedFrom: 40,
    followedThreads: null,
    daemonBootId: "boot_a",
    ...overrides,
  };
}

/** Says the socket is up, then completes the handshake, as the client does. */
function connect(info: ReadyInfo): void {
  fake.handlers.status?.({
    status: "online",
    attempt: 0,
    transport: "mock",
    lastConnectedAt: 1,
    lastEventAt: null,
    latencyMs: null,
    error: null,
  });
  fake.handlers.ready?.(info);
}

function sent(type: ClientRequest["type"]): Array<Record<string, unknown>> {
  return fake.request.mock.calls
    .map(([body]) => body as Record<string, unknown>)
    .filter((body) => body.type === type);
}

async function flush(): Promise<void> {
  for (let index = 0; index < 60; index += 1) await Promise.resolve();
}

/** A page of `get_thread` for `threadId` carrying `events`. */
function page(
  threadId: string,
  events: Array<{ seq: number; event: Event }>,
  nextSeq: number,
): ResponseBody {
  return {
    type: "thread",
    summary: summary(threadId, "Live one"),
    events,
    next_seq: nextSeq,
    more: false,
  } as ResponseBody;
}

/** What the computer `machine:m_1` is saved under. */
const JRN_A = "journal:jrn_a@@machine:m_1";

const SAVED_HOST = {
  hostKey: JRN_A,
  journalId: "jrn_a",
  machineId: "m_1",
  cursor: 40,
  threads: [summary("t1", "Saved one"), summary("t2", "Saved two")],
  threadSeqs: { t1: 38, t2: 40 },
  hosts: [],
  localHostId: "host_a",
};

/** A cache where `target` points at journal jrn_a, with a saved log for t1. */
async function savedCache(target = "machine:m_1", limits = CACHE_LIMITS): Promise<ThreadCache> {
  const cache = new ThreadCache(memoryBackend(), Date.now, limits);
  const hostKey = `journal:jrn_a@@${target}`;
  await cache.saveHost(target, { ...SAVED_HOST, hostKey });
  await cache.saveLogs(hostKey, [{ threadId: "t1", log: savedLog([turn("u1")], 38) }]);
  return cache;
}

async function boot(cache: ThreadCache, route?: string): Promise<AppStore> {
  const app = await import("./appStore");
  app.setThreadCacheForTests(cache);
  if (route) {
    app.store.setState({
      ...app.getState(),
      ui: { ...app.getState().ui, route: { kind: "thread", threadId: route } },
    });
  }
  app.startConnection();
  await flush();
  return app;
}

/** Delivers one live journal event the way the event queue applies it. */
function live(app: AppStore, envelope: EventEnvelope): void {
  app.store.setState(app.applyEvent(app.getState(), envelope));
}

beforeEach(() => {
  vi.resetModules();
  fake.request.mockClear();
  fake.answers.clear();
  fake.seeds.length = 0;
  fake.handlers.ready = null;
  fake.handlers.status = null;
  fake.cursor.journalId = "jrn_a";
  fake.cursor.seq = 0;
  fake.config.remote = true;
  fake.config.secure = false;
  fake.config.localSecure = false;
  fake.config.pairing = null;
  fake.active.current = { machineId: "m_1" };
  fake.pinned.current = null;
  fake.client.threadWatch = false;
  fake.client.threadTail = false;
  fake.answers.set("watch_threads", () => ({ type: "ack" }));
  fake.answers.set("list_threads", () => ({
    type: "threads",
    threads: [summary("t1", "Live one"), summary("t3", "Live three")],
  }));
  fake.answers.set("get_thread", (body) =>
    page(String(body.thread_id), [{ seq: 41, event: started(String(body.thread_id), "u2") }], 41),
  );
});

afterEach(() => {
  vi.useRealTimers();
});

describe("boot from saved threads", () => {
  it("shows the saved list before the daemon answers, quietly marked as saved", async () => {
    const app = await boot(await savedCache());

    const state = app.getState();
    expect(Object.values(state.threads).map((thread) => thread.title)).toEqual([
      "Saved one",
      "Saved two",
    ]);
    expect(state.loadingThreads).toBe(false);
    expect(state.savedData).toMatchObject({ hostKey: JRN_A });
    expect(state.lastSyncAt).toBe(state.savedData?.savedAt);
    expect(fake.request).not.toHaveBeenCalled();
  });

  it("hands the first subscribe the cursor the list was saved at", async () => {
    await boot(await savedCache());
    await expect(fake.seeds[0] as Promise<CursorSeed | null>).resolves.toEqual({
      journalId: "jrn_a",
      seq: 40,
    });
  });

  it("shows nothing saved when there is nothing saved", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    expect(app.getState().savedData).toBeNull();
    expect(app.getState().threads).toEqual({});
    await expect(fake.seeds[0]).resolves.toBeNull();
  });

  it("shows the open thread's saved log at once, even offline", async () => {
    const app = await boot(await savedCache(), "t1");
    expect(app.getState().logs.t1).toMatchObject({
      loaded: true,
      cached: true,
      saved: true,
      nextSeq: 38,
    });
    expect(sent("get_thread")).toEqual([]);
  });

  it("keeps the list and the open thread that an older build saved, once it is connected too", async () => {
    const cache = new ThreadCache(memoryBackend());
    const hostKey = "journal:jrn_a";
    await cache.saveHost("machine:m_1", { ...SAVED_HOST, hostKey });
    await cache.saveLogs(hostKey, [{ threadId: "t1", log: savedLog([turn("u1")], 38) }]);
    const app = await boot(cache, "t1");
    await vi.waitFor(() => expect(app.getState().logs.t1).toMatchObject({ saved: true }));
    expect(app.getState().savedData).toMatchObject({ hostKey: JRN_A });
    // The hello names the same computer: nothing leaves the screen for it.
    fake.answers.set("list_threads", () => new Promise(() => undefined));
    connect(ready());
    expect(app.getState().logs.t1).toBeDefined();
    expect(Object.keys(app.getState().threads)).toEqual(["t1", "t2"]);
  });

  it("shows nothing saved for a daemon reached by address, which has no identity yet", async () => {
    // Saved data exists, but `local`, a `?daemon=` URL or a debug address
    // could be any computer: nothing is shown until its hello names it.
    fake.config.remote = false;
    fake.active.current = null;
    const app = await boot(await savedCache());
    expect(app.getState().savedData).toBeNull();
    expect(app.getState().threads).toEqual({});
    await expect(fake.seeds[0]).resolves.toBeNull();
  });

  it("binds a direct pairing's saved threads to its pinned daemon key", async () => {
    fake.config.remote = false;
    fake.config.secure = true;
    fake.config.localSecure = true;
    fake.active.current = null;
    fake.pinned.current = "key_a";
    const shown = await boot(await savedCache("paired:key_a"));
    expect(shown.getState().savedData).toMatchObject({ hostKey: "journal:jrn_a@@paired:key_a" });

    // Re-paired to another computer: its key is not the saved one.
    vi.resetModules();
    fake.pinned.current = "key_b";
    const other = await boot(await savedCache("paired:key_a"));
    expect(other.getState().savedData).toBeNull();
    expect(other.getState().threads).toEqual({});
  });

  it("drops the saved view when the person switches to another computer", async () => {
    const app = await boot(await savedCache(), "t1");
    const places = await import("./streamPlaces");
    places.rememberPlace("host_a", "t1", {
      atBottom: false,
      anchorKey: "u1",
      anchorDelta: 0,
      focusTurn: 0,
      measurements: [],
    });
    expect(app.getState().savedData).not.toBeNull();
    fake.active.current = { machineId: "m_2" };
    app.restartConnection();
    await flush();

    const state = app.getState();
    expect(state.savedData).toBeNull();
    expect(state.threads).toEqual({});
    expect(state.logs).toEqual({});
    expect(state.lastSyncAt).toBeNull();
    // Where the reader left the old computer's threads goes with them.
    expect(places.recallPlace("host_a", "t1")).toBeUndefined();
  });
});

describe("the first frame (ADR-297)", () => {
  const titles = (app: AppStore) =>
    Object.values(app.getState().threads).map((thread) => thread.title);

  it("has the saved threads before anything connects, put there once", async () => {
    const app = await import("./appStore");
    app.setThreadCacheForTests(await savedCache());
    await app.primeSavedThreads();
    expect(titles(app)).toEqual(["Saved one", "Saved two"]);
    expect(app.getState().loadingThreads).toBe(false);

    const shown = app.getState().threads;
    app.startConnection();
    await flush();
    expect(app.getState().threads).toBe(shown);
    await expect(fake.seeds[0]).resolves.toEqual({ journalId: "jrn_a", seq: 40 });
  });

  it("never waits long for a slow store, and shows its threads when they come", async () => {
    const cache = await savedCache();
    const saved = await cache.loadTarget("machine:m_1");
    let answer: (value: typeof saved) => void = () => undefined;
    const reads = vi.spyOn(cache, "loadTarget").mockImplementation(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    const app = await import("./appStore");
    app.setThreadCacheForTests(cache);
    vi.useFakeTimers();
    const primed = app.primeSavedThreads();
    await vi.advanceTimersByTimeAsync(150);
    await primed;
    expect(titles(app)).toEqual([]);

    app.startConnection();
    answer(saved);
    await flush();
    expect(titles(app)).toEqual(["Saved one", "Saved two"]);
    // The read already under way was enough.
    expect(reads).toHaveBeenCalledTimes(1);
  });

  it("does not show them for another computer that was selected while they were read", async () => {
    const cache = await savedCache();
    const saved = await cache.loadTarget("machine:m_1", "machine:m_1");
    let answer: (value: typeof saved) => void = () => undefined;
    vi.spyOn(cache, "loadTarget").mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    const app = await import("./appStore");
    app.setThreadCacheForTests(cache);
    const primed = app.primeSavedThreads();
    // Another tab picked it.
    fake.active.current = { machineId: "m_2" };
    answer(saved);
    await primed;
    expect(titles(app)).toEqual([]);
  });

  it("shows none of a computer that refused another tab while they were read", async () => {
    const cache = await savedCache();
    const saved = await cache.loadTarget("machine:m_1", "machine:m_1");
    let answer: (value: typeof saved) => void = () => undefined;
    vi.spyOn(cache, "loadTarget").mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    const app = await import("./appStore");
    const { noteRefusal } = await import("./refusals");
    app.setThreadCacheForTests(cache);
    const primed = app.primeSavedThreads();
    noteRefusal("machine:m_1", { name: "atlas", host: null });
    answer(saved);
    await primed;
    expect(titles(app)).toEqual([]);
  });

  it("takes them off again where another tab was refused before the app connects", async () => {
    const app = await import("./appStore");
    const { noteRefusal } = await import("./refusals");
    app.setThreadCacheForTests(await savedCache());
    await app.primeSavedThreads();
    expect(titles(app)).toEqual(["Saved one", "Saved two"]);
    noteRefusal("machine:m_1", { name: "atlas", host: null });
    app.startConnection();
    await flush();
    expect(titles(app)).toEqual([]);
    expect(app.getState().savedData).toBeNull();
  });

  it("takes them off again where the app then connects to another computer", async () => {
    const app = await import("./appStore");
    app.setThreadCacheForTests(await savedCache());
    await app.primeSavedThreads();
    expect(titles(app)).toEqual(["Saved one", "Saved two"]);
    fake.active.current = { machineId: "m_2" };
    app.startConnection();
    await flush();
    expect(titles(app)).toEqual([]);
    expect(app.getState().savedData).toBeNull();
  });

  it("leaves nothing of its hosts to another computer that stays out of reach", async () => {
    const cache = new ThreadCache(memoryBackend());
    const first = { host_id: "host_a", name: "atlas", online: true } as HostSummary;
    await cache.saveHost("machine:m_1", { ...SAVED_HOST, hosts: [first] });
    await cache.saveHost("machine:m_2", {
      ...SAVED_HOST,
      hostKey: "journal:jrn_b@@machine:m_2",
      journalId: "jrn_b",
      machineId: "m_2",
      hosts: [{ ...first, host_id: "host_b", name: "nova" }],
      localHostId: "host_b",
    });
    const app = await import("./appStore");
    app.setThreadCacheForTests(cache);
    await app.primeSavedThreads();
    expect(app.getState().localHostId).toBe("host_a");
    fake.active.current = { machineId: "m_2" };
    app.startConnection();
    expect(Object.keys(app.getState().hosts)).toEqual([]);
    expect(app.getState().localHostId).toBeNull();
    await flush();
    expect(Object.keys(app.getState().hosts)).toEqual(["host_b"]);
    expect(app.getState().localHostId).toBe("host_b");
  });

  it("shows nothing saved for a computer with no identity yet", async () => {
    fake.config.remote = false;
    fake.active.current = null;
    const app = await import("./appStore");
    app.setThreadCacheForTests(await savedCache());
    await app.primeSavedThreads();
    expect(titles(app)).toEqual([]);
  });
});

describe("catching up once connected", () => {
  it("keeps a reply that was not sent on screen as the saved and the live transcript come in", async () => {
    const said = (id: string): Event =>
      ({
        type: "item_completed",
        thread_id: "t1",
        turn_id: "turn_1",
        item: { kind: "message", item_id: id, role: "user", text: "arrived", attachments: [] },
      }) as Event;
    const transcript = foldEvent(createThreadLog(), said("item_client_c_2"));
    const cache = await savedCache();
    await cache.saveLogs(JRN_A, [
      { threadId: "t1", log: { ...transcript, nextSeq: 38, loaded: true } },
    ]);
    const kept = new Map(
      ["c_1", "c_2"].map((id) => [
        `rein.heldReplies.v1.host_a.t1.${id}`,
        JSON.stringify({
          clientMessageId: id,
          text: id === "c_1" ? "not sent" : "arrived",
          attachments: [],
          at: "2026-12-01T00:00:00.000Z",
          since: Date.now(),
          daemonMachineId: null,
          machine: "machine:m_1",
          maybeSent: id === "c_2",
          maybeSentUnkeyed: false,
          status: id === "c_1" ? "gaveUp" : "uncertain",
        }),
      ]),
    );
    const { setHeldReplyStorageForTests } = await import("./heldReplies");
    setHeldReplyStorageForTests({
      getItem: (key) => kept.get(key) ?? null,
      setItem: (key, value) => void kept.set(key, value),
      removeItem: (key) => void kept.delete(key),
      key: (index) => [...kept.keys()][index] ?? null,
      get length() {
        return kept.size;
      },
    });
    // The saved transcript is slower than the replies.
    const load = cache.loadLog.bind(cache);
    let land: () => void = () => undefined;
    const slow = new Promise<void>((resolve) => {
      land = resolve;
    });
    vi.spyOn(cache, "loadLog").mockImplementation(async (...asked) => {
      await slow;
      return load(...asked);
    });
    const app = await boot(cache, "t1");
    const rows = () => app.getState().logs.t1?.pending.map(({ text }) => text);
    expect(rows()).toContain("not sent");
    land();
    await vi.waitFor(() => expect(app.getState().logs.t1).toMatchObject({ saved: true }));
    // What the transcript has already is not shown beside it.
    expect(rows()).toEqual(["not sent"]);
    fake.answers.set("get_thread", () =>
      page("t1", [{ seq: 1, event: said("item_client_c_2") }], 41),
    );
    connect(ready());
    await vi.waitFor(() => expect(app.getState().logs.t1).toMatchObject({ nextSeq: 41 }));
    expect(app.getState().logs.t1?.saved).toBeUndefined();
    expect(rows()).toEqual(["not sent"]);
  });

  it("rebuilds a saved log from 0 even after a confirmed cursor, keeping the saved copy on screen until then", async () => {
    // A thread with an attachment and a finished tool call, as the daemon
    // sends it. The saved copy keeps neither the attachment id nor the output.
    const events: Array<{ seq: number; event: Event }> = [
      {
        seq: 1,
        event: {
          type: "item_completed",
          thread_id: "t1",
          turn_id: "turn_1",
          item: {
            kind: "message",
            item_id: "item_user_1",
            role: "user",
            text: "see attached",
            attachments: [
              { id: "att_1", name: "notes.txt", mime: "text/plain", size: 4, local_path: "/tmp/n" },
            ],
          },
        } as Event,
      },
      {
        seq: 2,
        event: {
          type: "tool_call",
          thread_id: "t1",
          turn_id: "turn_1",
          tool_call: {
            tool_call_id: "call_1",
            name: "Bash",
            status: "completed",
            summary: "ls",
            input: { command: "ls" },
            output: "README.md",
            started_at: "2026-12-01T00:00:00.000Z",
            completed_at: "2026-12-01T00:00:01.000Z",
          },
        } as Event,
      },
    ];
    let full = createThreadLog();
    for (const { seq, event } of events) full = { ...foldEvent(full, event), nextSeq: seq };
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost("machine:m_1", { ...SAVED_HOST, cursor: 2 });
    await cache.saveLogs(JRN_A, [{ threadId: "t1", log: { ...full, loaded: true } }]);
    const app = await boot(cache, "t1");
    const saved = app.getState().logs.t1;
    expect(saved).toMatchObject({ saved: true, cached: true });

    let onScreenDuringLoad: unknown = null;
    fake.answers.set("get_thread", (body) => {
      onScreenDuringLoad = app.getState().logs.t1;
      return page(
        "t1",
        events.filter((row) => row.seq > Number(body.since_seq)),
        2,
      );
    });
    // The daemon accepted the saved cursor (2): the log is still rebuilt.
    connect(ready({ resumedFrom: 2 }));
    await flush();

    expect(sent("get_thread")).toEqual([
      expect.objectContaining({ thread_id: "t1", since_seq: 0 }),
    ]);
    // The saved copy stayed on screen while the rebuild was read.
    expect(onScreenDuringLoad).toMatchObject({ saved: true, turns: saved?.turns });
    const rebuilt = app.getState().logs.t1;
    expect(rebuilt?.saved).toBeUndefined();
    expect(rebuilt?.cached).toBeUndefined();
    const items = rebuilt?.turns.flatMap((turn) => turn.items) ?? [];
    const message = items.find((item) => item.kind === "message");
    const tool = items.find((item) => item.kind === "tool");
    expect(message?.kind === "message" && message.attachments[0]?.id).toBe("att_1");
    expect(tool?.kind === "tool" && tool.toolCall.output).toBe("README.md");
  });

  it("rebuilds a saved log whole when the daemon confirmed no cursor", async () => {
    const app = await boot(await savedCache(), "t1");
    // The subscribe went live without the saved cursor (it came too late).
    connect(ready({ resumedFrom: null }));
    await flush();
    expect(sent("get_thread")).toEqual([
      expect.objectContaining({ thread_id: "t1", since_seq: 0 }),
    ]);
    expect(app.getState().logs.t1?.turns.map((kept) => kept.id)).toEqual(["u2"]);
  });

  it("rebuilds a saved log whole on a daemon known only by its machine", async () => {
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost("machine:m_1", { ...SAVED_HOST, hostKey: "machine:m_1", journalId: null });
    await cache.saveLogs("machine:m_1", [{ threadId: "t1", log: savedLog([turn("u1")], 38) }]);
    const app = await boot(cache, "t1");
    expect(app.getState().logs.t1?.saved).toBe(true);

    // An older daemon: no journal, so a wiped one cannot be told apart.
    connect(ready({ journalId: null, daemonMachineId: "m_1", resumedFrom: null }));
    await flush();
    expect(sent("get_thread")).toEqual([
      expect.objectContaining({ thread_id: "t1", since_seq: 0 }),
    ]);
  });

  it("reloads a trimmed saved log whole instead of extending it", async () => {
    const big = { ...turn("old"), items: [{ text: "x".repeat(3_000) }] } as unknown as StreamTurn;
    const recent = {
      ...turn("new"),
      items: [{ text: "y".repeat(3_000) }],
    } as unknown as StreamTurn;
    const cache = new ThreadCache(memoryBackend(), Date.now, { ...CACHE_LIMITS, logBytes: 4_000 });
    await cache.saveHost("machine:m_1", SAVED_HOST);
    await cache.saveLogs(JRN_A, [{ threadId: "t1", log: savedLog([big, recent], 30) }]);
    const app = await boot(cache, "t1");
    expect(app.getState().logs.t1).toMatchObject({ cached: true, truncated: true });

    connect(ready());
    await flush();
    expect(sent("get_thread")).toEqual([
      expect.objectContaining({ thread_id: "t1", since_seq: 0 }),
    ]);
    expect(app.getState().logs.t1?.turns.map((kept) => kept.id)).toEqual(["u2"]);
    expect(app.getState().logs.t1?.truncated).toBeUndefined();
  });

  it("recovers a saved tail-first log through its newest turns and its first older page (ADR-229)", async () => {
    // A log read from its newest turns is saved as cut short.
    const partial = { ...savedLog([turn("u7"), turn("u8")], 80), earlier: 60 };
    const saved = savedLogFrom(partial);
    expect(saved?.log.truncated).toBe(true);
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost("machine:m_1", SAVED_HOST);
    await cache.saveLogs(JRN_A, [{ threadId: "t1", log: partial }]);
    const tailClient = fake.client;
    tailClient.threadTail = true;
    try {
      fake.answers.set("get_thread", (body) =>
        body.before_seq === undefined
          ? {
              ...page("t1", [{ seq: 81, event: started("t1", "u9") }], 81),
              earlier: 70,
            }
          : page("t1", [{ seq: 65, event: started("t1", "u6") }], 65),
      );
      const app = await boot(cache, "t1");
      expect(app.getState().logs.t1).toMatchObject({ cached: true, truncated: true });

      connect(ready());
      await flush();
      // Read again from the start, which from this daemon is its newest turns.
      expect(sent("get_thread")).toEqual([
        expect.objectContaining({ thread_id: "t1", since_seq: 0, tail_turns: app.TAIL_TURNS }),
      ]);
      const reread = app.getState().logs.t1;
      expect(reread?.turns.map((kept) => kept.id)).toEqual(["u9"]);
      expect(reread?.earlier).toBe(70);
      expect(reread?.truncated).toBeUndefined();

      await app.loadEarlierTurns("t1");
      expect(sent("get_thread").at(-1)).toMatchObject({ since_seq: 0, before_seq: 70 });
      const joined = app.getState().logs.t1;
      expect(joined?.turns.map((kept) => kept.id)).toEqual(["u6", "u9"]);
      expect(joined?.earlier).toBeUndefined();
    } finally {
      tailClient.threadTail = false;
    }
  });

  it("drops everything shown from another daemon when the hello names a different journal", async () => {
    const app = await boot(await savedCache(), "t1");
    fake.answers.set("list_threads", () => new Promise(() => undefined));
    connect(ready({ journalId: "jrn_other" }));
    await flush();

    // Before the other daemon's list arrives, nothing of the saved one stays.
    const state = app.getState();
    expect(state.savedData).toBeNull();
    expect(state.threads).toEqual({});
    expect(state.threadSeqs).toEqual({});
    expect(state.lastSyncAt).toBeNull();
    expect(state.logs.t1?.saved).toBeUndefined();
  });

  it("rebuilds every open log when the daemon skipped the gap, whatever arrived since", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();
    app.store.setState({ ...app.getState(), logs: { t1: savedLog([turn("u1")], 38) } });
    fake.request.mockClear();
    let answerList: ((value: unknown) => void) | null = null;
    fake.answers.set("list_threads", () => new Promise((resolve) => (answerList = resolve)));

    // Reconnected; the gap after 38 was too long and was not replayed.
    connect(ready({ reconnected: true, snapshotRequired: true, resumedFrom: null }));
    // A live event above the head reaches the open thread before the list.
    live(app, { seq: 5_001, event: started("t1", "u9") });
    expect(app.getState().logs.t1?.nextSeq).toBe(38);

    (answerList as ((value: unknown) => void) | null)?.({
      type: "threads",
      threads: [summary("t1")],
    });
    await flush();
    // Rebuilt from 0, never "since 5001": no hole between 38 and the head.
    expect(sent("get_thread")).toEqual([
      expect.objectContaining({ thread_id: "t1", since_seq: 0 }),
    ]);
  });

  it("goes on from a saved cursor with the run that issued it", async () => {
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost("machine:m_1", { ...SAVED_HOST, bootId: "boot_old" });
    await boot(cache);
    expect(await fake.seeds.at(-1)).toEqual({ journalId: "jrn_a", seq: 40, bootId: "boot_old" });
  });

  it("asks for the end of the conversation on screen ahead of the list, once", async () => {
    const app = await boot(new ThreadCache(memoryBackend()), "t1");
    connect(ready());
    await flush();
    app.store.setState({ ...app.getState(), logs: { t1: savedLog([turn("u1")], 38) } });
    fake.request.mockClear();
    fake.answers.set("get_thread", () => page("t1", [], 5_000));

    connect(ready({ reconnected: true, snapshotRequired: true, resumedFrom: null }));
    await flush();
    const asked = fake.request.mock.calls.map(([body]) => body.type);
    expect(asked.filter((type) => type === "get_thread")).toHaveLength(1);
    expect(asked.indexOf("get_thread")).toBeLessThan(asked.indexOf("list_threads"));
    expect(sent("get_thread")[0]).toMatchObject({ thread_id: "t1", since_seq: 0 });
    // The turn that is gone is not on screen any more.
    expect(app.getState().logs.t1?.turns).toEqual([]);
  });

  it("drops the transcripts kept here only when the computer went back to a backup", async () => {
    const cache = await savedCache();
    await boot(cache);
    connect(ready({ snapshotRequired: true, resumedFrom: null }));
    await flush();
    expect(await cache.loadLog(JRN_A, "t1")).not.toBeNull();
    connect(
      ready({
        reconnected: true,
        snapshotRequired: true,
        historyReplaced: true,
        resumedFrom: null,
      }),
    );
    await flush();
    expect(await cache.loadLog(JRN_A, "t1")).toBeNull();
  });

  it("no longer vouches for the mode of a turn that ran through the gap", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    const { turnModeUnknown } = await import("./turnModes");
    connect(ready());
    await flush();
    const running = { ...summary("t1"), harness: "codex", active_turn_id: "u1" } as ThreadSummary;
    app.store.setState({ ...app.getState(), threads: { t1: running } });
    const id = app.fixedThreadId("t1");
    expect(turnModeUnknown(id)).toBe(false);
    fake.answers.set("list_threads", () =>
      Promise.resolve({ type: "threads", threads: [running] }),
    );
    connect(ready({ reconnected: true, resumedFrom: null, snapshotRequired: true }));
    await flush();
    // The list says what it said before, and nothing of what was in between.
    expect(turnModeUnknown(id)).toBe(true);
  });

  it("merges a live event that arrives during the load instead of losing it", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();
    app.store.setState({ ...app.getState(), logs: { t1: savedLog([turn("u1")], 38) } });
    fake.answers.set("get_thread", () => {
      // Delivered after the daemon read the page, before its answer arrives:
      // one the page already has (41) and one it does not (42).
      live(app, { seq: 41, event: started("t1", "u2") });
      live(app, { seq: 42, event: started("t1", "u3") });
      return page("t1", [{ seq: 41, event: started("t1", "u2") }], 41);
    });
    await app.loadThread("t1", 38);

    const log = app.getState().logs.t1;
    expect(log?.turns.map((kept) => kept.id)).toEqual(["u1", "u2", "u3"]);
    expect(log?.nextSeq).toBe(42);
    expect(log?.held).toBeUndefined();
  });

  it("never folds a live event into a saved log it has not caught up", async () => {
    const app = await boot(await savedCache(), "t1");
    const before = app.getState().logs.t1;
    live(app, { seq: 45, event: started("t1", "u9") });
    expect(app.getState().logs.t1).toBe(before);
  });

  it("drops a saved thread the daemon no longer has", async () => {
    const app = await boot(await savedCache(), "t1");
    // The store's own module graph (reset per test) owns the error class.
    const { ReinRequestError } = await import("@/lib/client/errors");
    fake.answers.set("get_thread", () => {
      throw new ReinRequestError({ code: "not_found", message: "gone", hint: null });
    });
    connect(ready());
    await flush();
    expect(app.getState().logs.t1?.saved).toBeUndefined();
  });
});

describe("saving a live view", () => {
  it("writes the list, cursor and loaded logs a few seconds after they change", async () => {
    vi.useFakeTimers();
    const cache = new ThreadCache(memoryBackend());
    const app = await boot(cache);
    connect(ready());
    await flush();
    app.store.setState({
      ...app.getState(),
      logs: {
        t1: savedLog([turn("u1"), turn("u2")], 52),
        // Left from a computer the app switched away from: not this daemon's.
        elsewhere: savedLog([turn("x1")], 9),
      },
    });
    fake.cursor.seq = 52;

    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    const saved = await cache.loadTarget("machine:m_1");
    expect(saved?.cursor).toBe(52);
    expect(saved?.threads.map((thread) => thread.title)).toEqual(["Live one", "Live three"]);
    expect((await cache.loadLog(JRN_A, "t1"))?.nextSeq).toBe(52);
    expect(await cache.loadLog(JRN_A, "elsewhere")).toBeNull();
  });

  it("writes only the cursor when nothing in the list changed", async () => {
    vi.useFakeTimers();
    const cache = new ThreadCache(memoryBackend());
    const saveHost = vi.spyOn(cache, "saveHost");
    const saveCursor = vi.spyOn(cache, "saveCursor");
    const app = await boot(cache);
    connect(ready());
    await flush();
    fake.cursor.seq = 50;
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(saveHost).toHaveBeenCalledTimes(1);

    // Events that moved the cursor but left every summary as it was.
    fake.cursor.seq = 60;
    app.store.setState({ ...app.getState() });
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(saveHost).toHaveBeenCalledTimes(1);
    expect(saveCursor).toHaveBeenCalledTimes(1);
    expect((await cache.loadTarget("machine:m_1"))?.cursor).toBe(60);

    // A changed summary writes the list again.
    const threads = app.getState().threads;
    app.store.setState({ ...app.getState(), threads: { ...threads } });
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(saveHost).toHaveBeenCalledTimes(2);
  });

  it("leaves a running turn's log out of the timed save, and writes it once the turn ends", async () => {
    vi.useFakeTimers();
    const cache = new ThreadCache(memoryBackend());
    const saveLogs = vi.spyOn(cache, "saveLogs");
    const app = await boot(cache);
    connect(ready());
    await flush();
    const running = { ...turn("u2"), status: "running" as const };
    app.store.setState({
      ...app.getState(),
      logs: { t1: savedLog([turn("u1"), running], 52) },
    });
    // A reply streams: the log changes on every flush, for many saves.
    for (let index = 0; index < 4; index += 1) {
      app.store.setState({
        ...app.getState(),
        logs: { t1: savedLog([turn("u1"), { ...running, items: [] }], 53 + index) },
      });
      await vi.advanceTimersByTimeAsync(5_000);
      await flush();
    }
    expect(saveLogs).not.toHaveBeenCalled();
    expect(await cache.loadLog(JRN_A, "t1")).toBeNull();

    // The turn ends: the next save writes it.
    app.store.setState({
      ...app.getState(),
      logs: { t1: savedLog([turn("u1"), turn("u2")], 60) },
    });
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(saveLogs).toHaveBeenCalledTimes(1);
    expect((await cache.loadLog(JRN_A, "t1"))?.nextSeq).toBe(60);
  });

  it("still writes a running turn's log once its last write is a minute old", async () => {
    // A desktop quit or a crash runs no save handler, and a turn may never
    // report its end: the minute bounds what the saved copy misses.
    vi.useFakeTimers();
    const cache = new ThreadCache(memoryBackend());
    const saveLogs = vi.spyOn(cache, "saveLogs");
    const app = await boot(cache);
    connect(ready());
    await flush();
    const running = { ...turn("u2"), status: "running" as const };
    const stream = async (seq: number, wait: number) => {
      app.store.setState({
        ...app.getState(),
        logs: { t1: savedLog([turn("u1"), { ...running, items: [] }], seq) },
      });
      await vi.advanceTimersByTimeAsync(wait);
      await flush();
    };
    // Four timed saves within the minute write nothing.
    for (let index = 0; index < 4; index += 1) await stream(52 + index, 5_000);
    expect(saveLogs).not.toHaveBeenCalled();

    // Past the minute, the next timed save writes it once.
    await vi.advanceTimersByTimeAsync(60_000);
    await stream(60, 5_000);
    expect(saveLogs).toHaveBeenCalledTimes(1);
    expect((await cache.loadLog(JRN_A, "t1"))?.nextSeq).toBe(60);

    // And the minute starts over from that write.
    await stream(61, 5_000);
    expect(saveLogs).toHaveBeenCalledTimes(1);
  });

  it("writes a running turn's log when the connection is rebuilt", async () => {
    // Putting the app away, switching computers and rebuilding the
    // connection share this full save; only the timed one waits.
    vi.useFakeTimers();
    const cache = new ThreadCache(memoryBackend());
    const app = await boot(cache);
    connect(ready());
    await flush();
    app.store.setState({
      ...app.getState(),
      logs: { t1: savedLog([turn("u1"), { ...turn("u2"), status: "running" }], 52) },
    });
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(await cache.loadLog(JRN_A, "t1")).toBeNull();

    app.restartConnection();
    await flush();
    expect((await cache.loadLog(JRN_A, "t1"))?.nextSeq).toBe(52);
  });

  it("saves nothing for a daemon without an identity", async () => {
    vi.useFakeTimers();
    const cache = new ThreadCache(memoryBackend());
    await boot(cache);
    connect(ready({ journalId: null, daemonMachineId: null }));
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
  });

  it("never writes one journal's rows under another before the new list arrives", async () => {
    vi.useFakeTimers();
    const cache = new ThreadCache(memoryBackend());
    const app = await boot(cache);
    connect(ready());
    await flush();
    app.store.setState({ ...app.getState(), logs: { t1: savedLog([turn("u1")], 38) } });

    // The same connection now reaches another journal, whose list is slow.
    let answerList: ((value: unknown) => void) | null = null;
    fake.answers.set("list_threads", () => new Promise((resolve) => (answerList = resolve)));
    fake.cursor.journalId = "jrn_b";
    connect(ready({ reconnected: true, journalId: "jrn_b", resumedFrom: null }));
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(await cache.loadHost("journal:jrn_b@@machine:m_1")).toBeNull();

    (answerList as ((value: unknown) => void) | null)?.({
      type: "threads",
      threads: [summary("b1", "Other one")],
    });
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    const saved = await cache.loadHost("journal:jrn_b@@machine:m_1");
    expect(saved?.threads.map((thread) => thread.thread_id)).toEqual(["b1"]);
    expect(await cache.loadLog("journal:jrn_b@@machine:m_1", "t1")).toBeNull();
  });

  it("never writes back what it showed after the saved threads were forgotten", async () => {
    vi.useFakeTimers();
    const cache = new ThreadCache(memoryBackend());
    await boot(cache);
    connect(ready());
    await flush();
    const { forgetSavedThreads } = await import("./cache/instance");
    await forgetSavedThreads();
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
  });

  it("hides what is saved of a daemon that refuses this device, and deletes nothing (ADR-297)", async () => {
    const cache = await savedCache();
    const app = await boot(cache);
    expect(app.getState().savedData).not.toBeNull();
    const { clientProto } = await import("@/lib/client/errors");
    const stopped = {
      status: "offline",
      attempt: 0,
      transport: "mock",
      lastConnectedAt: null,
      lastEventAt: null,
      latencyMs: null,
    };
    // Switched off for the account says nothing about this device.
    fake.handlers.status?.({ ...stopped, error: clientProto("forbidden", "relayHostDisabled") });
    await flush();
    expect(app.getState().savedData).not.toBeNull();

    fake.handlers.status?.({ ...stopped, error: clientProto("unauthorized", "unauthorized") });
    await flush();
    expect(app.getState().savedData).toBeNull();
    expect(app.getState().threads).toEqual({});
    expect(await cache.loadTarget("machine:m_1")).not.toBeNull();
    expect(await cache.loadHost(JRN_A)).not.toBeNull();
  });

  it("hides it as well when another tab was refused and this one has no connection", async () => {
    const cache = await savedCache();
    const app = await boot(cache);
    expect(app.getState().savedData).not.toBeNull();
    const { noteRefusal, refuses } = await import("./refusals");
    noteRefusal("machine:m_1", { name: "atlas", host: null });
    await flush();
    expect(app.getState().savedData).toBeNull();
    expect(app.getState().threads).toEqual({});
    expect(await cache.loadTarget("machine:m_1")).not.toBeNull();
    // This tab is let in: what the other one was told is over, here and there.
    connect(ready());
    expect(refuses("machine:m_1")).toBe(false);
  });

  it("hides what came before the first list too, and starts a session that may come back anew", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    live(app, {
      seq: 41,
      event: { type: "thread_upserted", ...summary("t1", "Came early") } as Event,
    });
    const { connection } = app.getState();
    app.store.setState({ ...app.getState(), connection: { ...connection, status: "degraded" } });
    expect(app.getState().lastSyncAt).toBeNull();
    expect(Object.keys(app.getState().threads)).toEqual(["t1"]);
    fake.client.renewSession.mockClear();
    const { noteRefusal } = await import("./refusals");
    noteRefusal("machine:m_1", { name: "atlas", host: null });
    expect(app.getState().threads).toEqual({});
    expect(fake.client.renewSession).toHaveBeenCalledTimes(1);
  });

  it("keeps a daemon that revoked this device hidden at the next start, until it accepts it", async () => {
    const cache = await savedCache();
    let app = await boot(cache);
    expect(app.getState().savedData).not.toBeNull();
    const { clientProto } = await import("@/lib/client/errors");
    fake.handlers.status?.({
      status: "offline",
      attempt: 0,
      transport: "mock",
      lastConnectedAt: null,
      lastEventAt: null,
      latencyMs: null,
      error: clientProto("forbidden", "forbidden"),
    });
    await flush();
    expect(app.getState().threads).toEqual({});

    vi.resetModules();
    // What the last run left in storage, which these tests do not have.
    const { noteRefusal } = await import("./refusals");
    noteRefusal("machine:m_1", { name: "atlas", host: null });
    app = await boot(cache);
    expect(app.getState().savedData).toBeNull();
    expect(app.getState().threads).toEqual({});
    // Its cursor is not used either.
    expect(await fake.seeds.at(-1)).toBeNull();
    expect(await cache.loadTarget("machine:m_1")).not.toBeNull();

    // Accepted: the saved list stands in while the live one is on its way.
    fake.answers.set("list_threads", () => new Promise(() => undefined));
    connect(ready());
    await flush();
    expect(Object.values(app.getState().threads).map((thread) => thread.title)).toEqual([
      "Saved one",
      "Saved two",
    ]);
  });
});

describe("identity edges (round 2)", () => {
  it("shows a daemon-by-address's saved list once its hello names the journal", async () => {
    fake.config.remote = false;
    fake.active.current = null;
    // Another computer has the same journal, as a restored copy does.
    const cache = await savedCache("machine:m_9");
    const own = "journal:jrn_a@@journal:jrn_a";
    const threads = [summary("t1", "Saved here"), summary("t2", "Saved two")];
    await cache.saveHost(null, { ...SAVED_HOST, hostKey: own, threads });
    const app = await boot(cache);
    expect(app.getState().savedData).toBeNull();

    let answerList: ((value: unknown) => void) | null = null;
    fake.answers.set("list_threads", () => new Promise((resolve) => (answerList = resolve)));
    connect(ready());
    await flush();
    // The hello named jrn_a: its saved list stands in while the list is slow.
    expect(app.getState().savedData).toMatchObject({ hostKey: own });
    expect(Object.values(app.getState().threads).map((thread) => thread.title)).toEqual([
      "Saved here",
      "Saved two",
    ]);

    (answerList as ((value: unknown) => void) | null)?.({
      type: "threads",
      threads: [summary("t1", "Live one")],
    });
    await flush();
    expect(app.getState().savedData).toBeNull();
    expect(Object.values(app.getState().threads).map((thread) => thread.title)).toEqual([
      "Live one",
    ]);
  });

  it("trusts no pin while a pairing link is being used", async () => {
    fake.config.remote = false;
    fake.config.secure = true;
    fake.config.localSecure = true;
    fake.config.pairing = "rein://pair?new";
    fake.active.current = null;
    fake.pinned.current = "key_a";
    const app = await boot(await savedCache("paired:key_a"));
    expect(app.getState().savedData).toBeNull();
    expect(app.cacheTarget()).toBeNull();
  });

  it("saves a fresh pairing's first session under its new pin", async () => {
    vi.useFakeTimers();
    fake.config.remote = false;
    fake.config.secure = true;
    fake.config.localSecure = true;
    fake.active.current = null;
    // Boot: the pairing is still pending, so there is no trusted pin yet.
    fake.pinned.current = null;
    const cache = new ThreadCache(memoryBackend());
    const app = await boot(cache);
    // The handshake wrote the new pin before the hello completed.
    fake.pinned.current = "key_new";
    connect(ready());
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect((await cache.loadTarget("paired:key_new"))?.hostKey).toBe(
      "journal:jrn_a@@paired:key_new",
    );
    expect(app.cacheTarget()).toBe("paired:key_new");
  });

  it("writes nothing back from a thread load that ends after a switch to another computer", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();
    let fail: ((error: unknown) => void) | null = null;
    fake.answers.set("get_thread", () => new Promise((_resolve, reject) => (fail = reject)));
    app.store.setState({ ...app.getState(), logs: { t1: savedLog([turn("u1")], 38) } });
    const load = app.loadThread("t1", 38);

    fake.active.current = { machineId: "m_2" };
    app.restartConnection();
    expect(app.getState().logs.t1).toBeUndefined();
    (fail as ((error: unknown) => void) | null)?.(new Error("socket closed"));
    await load;
    // The old computer's transcript and error stay gone.
    expect(app.getState().logs.t1).toBeUndefined();
    expect(app.getState().threadErrors.t1).toBeUndefined();
  });

  it("retries a trimmed saved log by rebuilding it, never by a partial read", async () => {
    const big = { ...turn("old"), items: [{ text: "x".repeat(3_000) }] } as unknown as StreamTurn;
    const recent = {
      ...turn("new"),
      items: [{ text: "y".repeat(3_000) }],
    } as unknown as StreamTurn;
    const cache = new ThreadCache(memoryBackend(), Date.now, { ...CACHE_LIMITS, logBytes: 4_000 });
    await cache.saveHost("machine:m_1", SAVED_HOST);
    await cache.saveLogs(JRN_A, [{ threadId: "t1", log: savedLog([big, recent], 30) }]);
    const app = await boot(cache, "t1");
    expect(app.getState().logs.t1?.truncated).toBe(true);
    fake.request.mockClear();
    app.retryThread("t1");
    await flush();
    expect(sent("get_thread")).toEqual([
      expect.objectContaining({ thread_id: "t1", since_seq: 0 }),
    ]);
  });

  it("marks a live log stale when its gap read fails, so it never stays live over a hole", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();
    app.store.setState({ ...app.getState(), logs: { t1: savedLog([turn("u1")], 38) } });
    fake.answers.set("get_thread", () => {
      throw new Error("socket closed");
    });
    await app.loadThread("t1", 38);
    expect(app.getState().logs.t1).toMatchObject({ loaded: true, loading: false, cached: true });
    // A live event is not folded over the hole.
    const before = app.getState().logs.t1;
    live(app, { seq: 50, event: started("t1", "u9") });
    expect(app.getState().logs.t1).toBe(before);
  });

  it("drops what a replaced journal left behind after a restart onto the same computer", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    fake.answers.set("list_threads", () => new Promise(() => undefined));
    connect(ready());
    await flush();
    app.store.setState({ ...app.getState(), logs: { t1: savedLog([turn("u1")], 38) } });

    // Same machine, new client; its daemon's journal was replaced.
    app.restartConnection();
    await flush();
    expect(app.getState().logs.t1).toBeDefined();
    connect(ready({ journalId: "jrn_b", resumedFrom: null }));
    await flush();
    expect(app.getState().logs.t1).toBeUndefined();
  });
});

describe("two tabs with a computer each", () => {
  it("keeps saving the computer this one is connected to, whichever the other picked", async () => {
    vi.useFakeTimers();
    const cache = new ThreadCache(memoryBackend());
    await cache.saveHost("machine:m_2", { ...SAVED_HOST, hostKey: "journal:jrn_b" });
    const app = await boot(cache);
    connect(ready({ daemonMachineId: "m_1" }));
    await flush();
    // The other tab picks its own computer; then this one reconnects.
    fake.active.current = { machineId: "m_2" };
    connect(ready({ reconnected: true, daemonMachineId: null }));
    await flush();
    app.store.setState({ ...app.getState(), threads: { t9: summary("t9") } });
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect((await cache.loadTarget("machine:m_1"))?.hostKey).toBe(JRN_A);
    expect((await cache.loadTarget("machine:m_2"))?.hostKey).toBe("journal:jrn_b");
  });
});

describe("switching computers (round 3)", () => {
  it("never points the new computer's target at the old computer's threads", async () => {
    const cache = new ThreadCache(memoryBackend());
    const app = await boot(cache);
    connect(ready());
    await flush();
    expect(Object.keys(app.getState().threads)).toEqual(["t1", "t3"]);

    // The switch writes the new active computer before the restart saves.
    fake.active.current = { machineId: "m_2" };
    app.restartConnection();
    await flush();

    expect(await cache.loadTarget("machine:m_2")).toBeNull();
    expect((await cache.loadTarget("machine:m_1"))?.hostKey).toBe(JRN_A);
    expect(app.getState().threads).toEqual({});
    expect(app.getState().savedData).toBeNull();
  });

  it("stops saving a computer that was removed from the account while connected", async () => {
    vi.useFakeTimers();
    const cache = new ThreadCache(memoryBackend());
    const app = await boot(cache);
    connect(ready({ daemonMachineId: "m_1" }));
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(await cache.loadHost(JRN_A)).not.toBeNull();

    const { forgetRemovedMachines } = await import("./cache/instance");
    forgetRemovedMachines(["m_other"]);
    await flush();
    // The list changes and the save timer fires: nothing is written back.
    app.store.setState({ ...app.getState(), threads: { t9: summary("t9") } });
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(await cache.loadHost(JRN_A)).toBeNull();
    expect(await cache.loadTarget("machine:m_1")).toBeNull();
  });
});

describe("opening a thread (ADR-101)", () => {
  /** A `get_thread` answer the test releases by hand. */
  function heldAnswer(): { release: () => void } {
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    fake.answers.set("get_thread", async (body) => {
      await gate;
      return page(
        String(body.thread_id),
        [{ seq: 41, event: started(String(body.thread_id), "u2") }],
        41,
      );
    });
    return { release };
  }

  it("asks the daemon at once and draws the saved copy meanwhile, then the live one", async () => {
    const app = await boot(await savedCache());
    connect(ready());
    await flush();
    const answer = heldAnswer();
    fake.request.mockClear();

    app.openThread("t1");
    // The read is on its way before the saved copy has been looked up: the
    // two no longer wait on each other.
    expect(sent("get_thread")).toEqual([
      { type: "get_thread", thread_id: "t1", since_seq: 0, skip_summaries: true },
    ]);
    await flush();
    expect(app.getState().logs.t1).toMatchObject({
      loaded: true,
      loading: true,
      cached: true,
      saved: true,
    });
    expect(app.getState().logs.t1?.turns.map((turn) => turn.id)).toEqual(["u1"]);

    // A live event during the read is held for it, not folded into the copy.
    live(app, { seq: 42, event: started("t1", "u3") } as EventEnvelope);
    expect(app.getState().logs.t1?.turns.map((turn) => turn.id)).toEqual(["u1"]);

    answer.release();
    await flush();
    const log = app.getState().logs.t1;
    expect(log).toMatchObject({ loaded: true, loading: false, nextSeq: 42 });
    expect(log?.cached).toBeUndefined();
    expect(log?.saved).toBeUndefined();
    expect(log?.turns.map((turn) => turn.id)).toEqual(["u2", "u3"]);
    expect(sent("get_thread")).toHaveLength(1);
  });

  it("keeps the saved copy, marked stale, when the read fails", async () => {
    const app = await boot(await savedCache());
    connect(ready());
    await flush();
    fake.answers.set("get_thread", async () => {
      await flush();
      throw new Error("relay dropped");
    });

    app.openThread("t1");
    await flush();
    await flush();
    const state = app.getState();
    expect(state.logs.t1).toMatchObject({ loaded: true, loading: false, cached: true });
    expect(state.logs.t1?.turns.map((turn) => turn.id)).toEqual(["u1"]);
    expect(state.threadErrors.t1).toBeDefined();
  });

  it("sends one visit per open, however many parts of the screen ask", async () => {
    const app = await boot(await savedCache());
    connect(ready());
    await flush();
    let answered: () => void = () => undefined;
    fake.answers.set(
      "visit_thread",
      () =>
        new Promise((resolve) => {
          answered = () => resolve({ type: "ack" });
        }),
    );
    fake.request.mockClear();

    app.openThread("t3");
    // The open thread visits again while it still reads unread.
    app.visitThread("t3");
    app.visitThread("t3");
    expect(sent("visit_thread")).toHaveLength(1);

    answered();
    await flush();
    // A later open is a new visit.
    app.visitThread("t3");
    expect(sent("visit_thread")).toHaveLength(2);
  });

  it("starts reading a thread the person is about to open, once", async () => {
    const app = await boot(await savedCache());
    connect(ready());
    await flush();
    fake.request.mockClear();

    app.prefetchThread("t3");
    app.prefetchThread("t3");
    await flush();
    expect(sent("get_thread")).toEqual([
      { type: "get_thread", thread_id: "t3", since_seq: 0, skip_summaries: true },
    ]);
    expect(app.getState().logs.t3).toMatchObject({ loaded: true, loading: false });
    // Opening it now reads nothing more: it is already warm.
    app.openThread("t3");
    await flush();
    expect(sent("get_thread")).toHaveLength(1);
    expect(app.getState().ui.route).toEqual({ kind: "thread", threadId: "t3" });

    // A thread this device does not list is not read on a hover.
    app.prefetchThread("t_unknown");
    await flush();
    expect(sent("get_thread")).toHaveLength(1);
  });
});

describe("reading ahead (ADR-101, round 1)", () => {
  it("respects data saver on a relay without slowing a local connection", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null }));
    await flush();
    fake.request.mockClear();
    const connection = app.getState().connection;
    vi.stubGlobal("navigator", { connection: { saveData: true } });
    try {
      fake.handlers.status?.({ ...connection, transport: "relay" });
      app.prefetchThread("t3");
      expect(sent("get_thread")).toEqual([]);
      fake.handlers.status?.({ ...connection, transport: "direct" });
      app.prefetchThread("t3");
      await flush();
      expect(sent("get_thread")).toHaveLength(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("does not resurrect an evicted speculative log when its cache read finishes", async () => {
    fake.client.threadWatch = true;
    const cache = await savedCache();
    const saved = await cache.loadLog(JRN_A, "t1");
    expect(saved).not.toBeNull();
    const app = await boot(cache);
    connect(ready());
    await flush();
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const read = vi.spyOn(cache, "loadLog").mockImplementationOnce(async () => {
      await gate;
      return saved;
    });
    app.prefetchThread("t1");
    await flush();
    expect(read).toHaveBeenCalled();
    expect(app.getState().logs.t1?.loaded).toBe(true);
    fake.handlers.status?.({ ...app.getState().connection, latencyMs: 800 });
    expect(app.getState().logs.t1).toBeUndefined();
    release();
    await flush();
    expect(app.getState().logs.t1).toBeUndefined();
    expect(fake.followed.provider?.()).toEqual([]);
  });

  it.each(["slow", "failed", "opened"])(
    "rechecks read-ahead between pages when %s",
    async (mode) => {
      fake.client.threadWatch = true;
      const app = await boot(new ThreadCache(memoryBackend()));
      connect(ready({ resumedFrom: null }));
      await flush();
      let release!: () => void;
      const gate = new Promise<void>((resolve) => {
        release = resolve;
      });
      let pages = 0;
      fake.answers.set("get_thread", async () => {
        await gate;
        if (mode === "failed") throw new Error("read interrupted");
        pages++;
        return { ...page("t3", [], pages), more: pages === 1 };
      });
      app.prefetchThread("t3");
      await flush();
      expect(fake.followed.provider?.()).toEqual(["t3"]);
      if (mode === "opened") app.openThread("t3");
      if (mode !== "failed")
        fake.handlers.status?.({ ...app.getState().connection, latencyMs: 800 });
      release();
      await flush();
      expect(sent("get_thread")).toHaveLength(mode === "opened" ? 2 : 1);
      expect(fake.followed.provider?.()).toEqual(mode === "opened" ? ["t3"] : []);
      expect(app.warmThreadsForTests()).not.toContain("t3");
    },
  );

  it("drops speculative subscriptions on a slow link and opens a smaller tail on demand", async () => {
    fake.client.threadWatch = true;
    fake.client.threadTail = true;
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null }));
    await flush();
    app.openThread("t1");
    await flush();
    app.prefetchThread("t3");
    await flush();
    expect(fake.followed.provider?.()).toEqual(["t1", "t3"]);

    const relay = { ...app.getState().connection, transport: "relay" };
    fake.request.mockClear();
    fake.handlers.status?.({ ...relay, latencyMs: 750 });
    expect(sent("watch_threads").at(-1)?.thread_ids).toEqual(["t1"]);
    app.prefetchThread("t3");
    expect(sent("get_thread")).toEqual([]);
    app.openThread("t3");
    await flush();
    expect(sent("get_thread")).toEqual([
      expect.objectContaining({ thread_id: "t3", tail_turns: 6 }),
    ]);

    fake.handlers.status?.({ ...relay, latencyMs: 40 });
    await app.loadThread("t3", 0, { fresh: true });
    expect(sent("get_thread").at(-1)?.tail_turns).toBe(app.TAIL_TURNS);
  });

  it("asks for the visible conversation first when several logs need to catch up", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null }));
    await flush();
    app.openThread("t1");
    await flush();
    app.openThread("t3");
    await flush();
    fake.request.mockClear();
    connect(ready({ reconnected: true, resumedFrom: 52 }));
    await flush();
    expect(sent("get_thread").map((body) => body.thread_id)).toEqual(["t3", "t1"]);
  });

  /** Lists `count` threads, `w0`…, beside the usual two. */
  function listMany(count: number): string[] {
    const ids = Array.from({ length: count }, (_, index) => `w${index}`);
    fake.answers.set("list_threads", () => ({
      type: "threads",
      threads: [summary("t1", "Live one"), ...ids.map((id) => summary(id))],
    }));
    return ids;
  }

  it("keeps only the newest few threads read ahead and never opened", async () => {
    const ids = listMany(10);
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();

    for (const id of ids) {
      app.prefetchThread(id);
      await flush();
    }
    const kept = ids.slice(-app.WARM_PREFETCH_MAX);
    expect([...app.warmThreadsForTests()]).toEqual(kept);
    expect(Object.keys(app.getState().logs).sort()).toEqual([...kept].sort());

    // Opening one makes it the person's: it leaves the read-ahead set and
    // is never trimmed as one.
    app.openThread(kept[0] as string);
    expect(app.warmThreadsForTests()).not.toContain(kept[0]);
    app.prefetchThread("t1");
    await flush();
    expect(app.getState().logs[kept[0] as string]?.loaded).toBe(true);

    // A trimmed thread is read again when it is opened.
    fake.request.mockClear();
    app.openThread("w0");
    await flush();
    expect(sent("get_thread")).toHaveLength(1);
    expect(app.getState().logs.w0?.loaded).toBe(true);
  });

  it("keeps the logs of the most recently opened threads only (ADR-114)", async () => {
    const ids = listMany(20);
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();

    for (const id of ids) {
      app.openThread(id);
      await flush();
    }
    const logs = Object.keys(app.getState().logs);
    expect(logs).toHaveLength(app.OPEN_LOGS_MAX);
    // The least recently opened went first; the one on screen stays.
    expect(logs).not.toContain("w0");
    expect(logs).toContain(ids.at(-1));
    expect([...app.openedThreadsForTests()]).toEqual(ids.slice(-app.OPEN_LOGS_MAX));

    // A dropped thread is read again when it is opened.
    fake.request.mockClear();
    app.openThread("w0");
    await flush();
    expect(sent("get_thread")).toHaveLength(1);
    expect(app.getState().logs.w0?.loaded).toBe(true);
    expect(Object.keys(app.getState().logs)).toHaveLength(app.OPEN_LOGS_MAX);
  });

  it("lets go of a saved log once the cap drops it from memory", async () => {
    vi.useFakeTimers();
    const ids = listMany(40);
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();

    for (const id of ids) {
      app.openThread(id);
      await flush();
      // Each opened log is written to the saved copy before the next opens.
      await vi.advanceTimersByTimeAsync(5_000);
      await flush();
    }
    expect(Object.keys(app.getState().logs)).toHaveLength(app.OPEN_LOGS_MAX);
    expect(app.savedLogRefCountForTests()).toBeLessThanOrEqual(app.OPEN_LOGS_MAX);
  });

  it("never counts a thread dropped from the read-ahead set as opened", async () => {
    const ids = listMany(10);
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();

    for (const id of ids) {
      app.prefetchThread(id);
      await flush();
    }
    // The four oldest were dropped unopened: they join neither set, so the
    // opened order (walked by every trim) only grows with real opens.
    expect([...app.warmThreadsForTests()]).toEqual(ids.slice(-app.WARM_PREFETCH_MAX));
    expect([...app.openedThreadsForTests()]).toEqual([]);
  });

  it("keeps the opened order to threads that still have a log", async () => {
    const ids = listMany(3);
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();
    for (const id of ids) {
      app.openThread(id);
      await flush();
    }
    // A log removed outside the trim (a forgotten thread) leaves the order at
    // the next open.
    const { w0: _gone, ...rest } = app.getState().logs;
    app.store.setState({ ...app.getState(), logs: rest });
    app.openThread("w2");
    expect([...app.openedThreadsForTests()]).toEqual(["w1", "w2"]);
  });

  it("never drops an opened thread that needs the person, however old", async () => {
    const ids = listMany(20);
    const needsYou = { ...summary("w2"), needs_attention: true } as ThreadSummary;
    fake.answers.set("list_threads", () => ({
      type: "threads",
      threads: [
        summary("t1", "Live one"),
        ...ids.map((id) => (id === "w2" ? needsYou : summary(id))),
      ],
    }));
    fake.answers.set("get_thread", (body) => {
      const threadId = String(body.thread_id);
      const events: Array<{ seq: number; event: Event }> = [
        { seq: 41, event: started(threadId, "u2") },
      ];
      // w0 waits on an approval, w1 on an answer to a question.
      if (threadId === "w0" || threadId === "w1") {
        events.push({
          seq: 42,
          event: {
            type: "approval_requested",
            thread_id: threadId,
            turn_id: "u2",
            approval_id: `appr_${threadId}`,
            subagent_id: null,
            kind: threadId === "w0" ? "command" : "question",
            prompt: "Go on?",
            options: [{ id: "yes", label: "Yes" }],
          } as Event,
        });
      }
      const answer = page(threadId, events, events.length + 40);
      return threadId === "w2" ? { ...answer, summary: needsYou } : answer;
    });
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();

    for (const id of ids) {
      app.openThread(id);
      await flush();
      // An edit of w3's prompt waits for its turn to finish.
      if (id === "w3") app.setUi({ queuedEdit: { threadId: "w3", messageId: "m1" } });
    }
    const logs = Object.keys(app.getState().logs);
    for (const kept of ["w0", "w1", "w2", "w3"]) expect(logs).toContain(kept);
    // The cap is met by dropping the oldest threads that need nothing.
    expect(logs).toHaveLength(app.OPEN_LOGS_MAX);
    expect(logs).not.toContain("w4");

    // Once the approval is answered, w0 is an ordinary old thread again.
    const w0 = app.getState().logs.w0;
    if (!w0) throw new Error("w0 should be kept");
    app.store.setState({
      ...app.getState(),
      logs: {
        ...app.getState().logs,
        w0: { ...w0, approvals: { appr_w0: { status: "resolved" } } },
      },
    });
    app.openThread("t1");
    await flush();
    expect(Object.keys(app.getState().logs)).not.toContain("w0");
  });

  it("does not write a thread read ahead to the saved copy until it is opened", async () => {
    vi.useFakeTimers();
    listMany(2);
    const cache = new ThreadCache(memoryBackend());
    const app = await boot(cache);
    connect(ready());
    await flush();

    app.prefetchThread("w0");
    await flush();
    expect(app.getState().logs.w0?.loaded).toBe(true);
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(await cache.loadLog(JRN_A, "w0")).toBeNull();

    app.openThread("w0");
    // A change to the log after the open is saved like any opened thread's
    // (once its turn ends: a running turn waits for that).
    live(app, { seq: 50, event: started("w0", "u9") } as EventEnvelope);
    live(app, {
      seq: 51,
      event: { type: "turn_completed", thread_id: "w0", turn_id: "u9", status: "completed" },
    } as EventEnvelope);
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect((await cache.loadLog(JRN_A, "w0"))?.nextSeq).toBe(51);
  });

  it("follows a page's next_seq past the last event it carried", async () => {
    // The daemon left summaries out after the last transcript event; the
    // cursor must still move past them, or the next read asks for them again.
    fake.answers.set("get_thread", (body) =>
      page(String(body.thread_id), [{ seq: 41, event: started(String(body.thread_id), "u2") }], 47),
    );
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();

    app.openThread("t3");
    await flush();
    expect(app.getState().logs.t3).toMatchObject({ loaded: true, nextSeq: 47 });
    expect(app.getState().threadSeqs.t3).toBeGreaterThanOrEqual(47);

    // A gap read after a reconnect starts from that cursor, not from 41.
    fake.request.mockClear();
    app.retryThread("t3");
    await flush();
    expect(sent("get_thread")).toEqual([
      { type: "get_thread", thread_id: "t3", since_seq: 47, skip_summaries: true },
    ]);
  });
});

describe("following only the threads on this device (ADR-114)", () => {
  /** Request types in the order they were sent. */
  function order(): string[] {
    return fake.request.mock.calls.map(([body]) => String((body as { type: string }).type));
  }

  it("names a thread to the daemon before reading it, and only the threads it holds", async () => {
    fake.client.threadWatch = true;
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null }));
    await flush();

    app.openThread("t1");
    await flush();
    const types = order();
    const read = types.indexOf("get_thread");
    const watch = types.lastIndexOf("watch_threads", read);
    expect(watch).toBeGreaterThanOrEqual(0);
    expect(watch).toBeLessThan(read);
    expect(sent("watch_threads").at(-1)).toEqual({ type: "watch_threads", thread_ids: ["t1"] });

    // Nothing changed: nothing is sent again.
    const before = sent("watch_threads").length;
    app.setQuery("x");
    await flush();
    expect(sent("watch_threads")).toHaveLength(before);
  });

  it("works the followed set out again only when the held logs change", async () => {
    fake.client.threadWatch = true;
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null }));
    await flush();
    app.openThread("t1");
    await flush();

    // Store changes that leave the logs alone (typing a search, a summary
    // update) reuse the set worked out for that logs map.
    const built = app.followedSetStats.built;
    for (let index = 0; index < 20; index += 1) app.setQuery(`q${index}`);
    app.store.setState({ ...app.getState(), threads: { ...app.getState().threads } });
    expect(app.followedSetStats.built).toBe(built);

    // A log let go of is a new logs map: worked out once more, and sent.
    app.store.setState({ ...app.getState(), logs: {} });
    expect(app.followedSetStats.built).toBe(built + 1);
    await flush();
    expect(sent("watch_threads").at(-1)).toEqual({ type: "watch_threads", thread_ids: [] });
  });

  it("asks nothing of a daemon that does not filter", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null }));
    await flush();
    app.openThread("t1");
    await flush();
    expect(sent("watch_threads")).toEqual([]);
  });

  it("keeps the list on a warm resume, and reads it after a skipped gap", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null }));
    await flush();
    expect(sent("list_threads")).toHaveLength(1);

    // The subscribe replayed every summary change since the cursor.
    connect(ready({ reconnected: true, resumedFrom: 52 }));
    await flush();
    expect(sent("list_threads")).toHaveLength(1);
    expect(app.getState().lastSyncAt).not.toBeNull();

    connect(ready({ reconnected: true, resumedFrom: null, snapshotRequired: true }));
    await flush();
    expect(sent("list_threads")).toHaveLength(2);
  });

  it("reads the list on a warm resume when another number of threads cannot be read (ADR-302)", async () => {
    const list = (damaged: number): ResponseBody => ({
      type: "threads",
      threads: [],
      damaged_thread_count: damaged,
    });
    fake.answers.set("list_threads", () => list(2));
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null, damagedThreads: 2 }));
    await flush();
    connect(ready({ reconnected: true, resumedFrom: 52, damagedThreads: 2 }));
    await flush();
    expect(sent("list_threads")).toHaveLength(1);

    // One was repaired from another device meanwhile: no event brought its row.
    fake.answers.set("list_threads", () => list(1));
    connect(ready({ reconnected: true, resumedFrom: 60, damagedThreads: 1 }));
    await flush();
    expect(sent("list_threads")).toHaveLength(2);
    connect(ready({ reconnected: true, resumedFrom: 61, damagedThreads: 1 }));
    await flush();
    expect(sent("list_threads")).toHaveLength(2);
    expect(app.getState().damagedThreads).toBe(1);
  });

  it("says nothing of one computer's unreadable threads once another takes its place", async () => {
    fake.answers.set("list_threads", () => new Promise(() => undefined));
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ damagedThreads: 2 }));
    await flush();
    expect(app.getState().damagedThreads).toBe(2);
    fake.active.current = { machineId: "m_2" };
    app.restartConnection();
    expect(app.getState().damagedThreads).toBeNull();
    expect(app.getState().daemonBootId).toBeNull();
  });

  it("reads the list again after the daemon restarted, or from one that names no boot", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null }));
    await flush();
    expect(sent("list_threads")).toHaveLength(1);

    // The same journal and a replayed gap, but a new daemon run: its restore
    // re-read fields (a branch, a linked worktree) it never journaled.
    connect(ready({ reconnected: true, resumedFrom: 52, daemonBootId: "boot_b" }));
    await flush();
    expect(sent("list_threads")).toHaveLength(2);

    // That list is the new run's own, so a resume onto it keeps it.
    connect(ready({ reconnected: true, resumedFrom: 60, daemonBootId: "boot_b" }));
    await flush();
    expect(sent("list_threads")).toHaveLength(2);

    // An older daemon names no boot: it is read every time, as before.
    connect(ready({ reconnected: true, resumedFrom: 70, daemonBootId: null }));
    await flush();
    connect(ready({ reconnected: true, resumedFrom: 80, daemonBootId: null }));
    await flush();
    expect(sent("list_threads")).toHaveLength(4);
    expect(app.getState().loadingThreads).toBe(false);
  });

  it("names the threads it holds for the subscribe, and adopts what it sent", async () => {
    fake.client.threadWatch = true;
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null, followedThreads: [] }));
    await flush();
    app.openThread("t1");
    await flush();
    // The client reads the set when it subscribes, so a reconnect's replay is
    // filtered from its first row.
    expect(fake.followed.provider?.()).toEqual(["t1"]);
    const before = sent("watch_threads").length;

    // The reconnect's subscribe carried the set: it is not sent again.
    connect(ready({ reconnected: true, resumedFrom: 52, followedThreads: ["t1"] }));
    await flush();
    expect(sent("watch_threads")).toHaveLength(before);

    // A subscribe that named an older set is brought up to date at once.
    connect(ready({ reconnected: true, resumedFrom: 53, followedThreads: [] }));
    await flush();
    expect(sent("watch_threads").at(-1)).toEqual({ type: "watch_threads", thread_ids: ["t1"] });
  });

  it("reads a thread it just started once more when the daemon filters", async () => {
    fake.client.threadWatch = true;
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null }));
    await flush();
    app.store.setState({
      ...app.getState(),
      threads: { ...app.getState().threads, tmp_1: summary("tmp_1", "Plan it") },
      logs: { ...app.getState().logs, tmp_1: { ...createThreadLog(), loaded: true } },
      pendingCreates: [{ tempId: "tmp_1", prompt: "Plan it", at: Date.now() }],
    });
    // Opened under its temporary id, as a start does (ADR-114 bounded logs).
    app.openThread("tmp_1");
    await flush();
    fake.request.mockClear();

    app.enqueueEventForTests({
      seq: 60,
      event: { type: "thread_upserted", ...summary("t_new", "Plan it") } as Event,
    });
    app.flushEvents();
    await flush();
    expect(sent("get_thread")).toEqual([
      { type: "get_thread", thread_id: "t_new", since_seq: 0, skip_summaries: true },
    ]);
    const types = order();
    expect(types.indexOf("watch_threads")).toBeLessThan(types.indexOf("get_thread"));
    // The real id takes the temporary one's place in both the opened order
    // and the followed set; the temporary id is never followed again.
    expect([...app.openedThreadsForTests()]).toEqual(["t_new"]);
    expect(sent("watch_threads").at(-1)).toEqual({ type: "watch_threads", thread_ids: ["t_new"] });
  });

  it("reads a thread it just started once more when the start's reply comes first", async () => {
    fake.client.threadWatch = true;
    fake.answers.set("create_thread", () => ({
      type: "thread_created",
      thread_id: "t_new",
      summary: summary("t_new", "Plan it"),
    }));
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null }));
    await flush();
    fake.request.mockClear();

    await app.startThread({
      host: "host_a",
      harness: "codex",
      workspacePath: "/w",
      model: "gpt",
      prompt: "Plan it",
      startId: "start_1",
    } as Parameters<AppStore["startThread"]>[0]);
    await flush();
    expect(sent("get_thread")).toEqual([
      { type: "get_thread", thread_id: "t_new", since_seq: 0, skip_summaries: true },
    ]);
    const types = order();
    expect(types.lastIndexOf("watch_threads", types.indexOf("get_thread"))).toBeGreaterThan(
      types.indexOf("create_thread"),
    );
    expect(sent("watch_threads").at(-1)).toEqual({ type: "watch_threads", thread_ids: ["t_new"] });
    expect([...app.openedThreadsForTests()]).toEqual(["t_new"]);
  });

  it("stops following a thread whose log the cap dropped, but never a pinned one", async () => {
    fake.client.threadWatch = true;
    const ids = Array.from({ length: 27 }, (_, index) => `w${index}`);
    const needsYou = { ...summary("w0"), needs_attention: true } as ThreadSummary;
    fake.answers.set("list_threads", () => ({
      type: "threads",
      threads: ids.map((id) => (id === "w0" ? needsYou : summary(id))),
    }));
    fake.answers.set("get_thread", (body) => {
      const threadId = String(body.thread_id);
      const answer = page(threadId, [{ seq: 41, event: started(threadId, "u1") }], 42);
      return threadId === "w0" ? { ...answer, summary: needsYou } : answer;
    });
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null }));
    await flush();

    for (const id of ids.slice(0, 20)) {
      app.openThread(id);
      await flush();
    }
    const followed = sent("watch_threads").at(-1)?.thread_ids as string[];
    // The set is exactly the logs held: the cap's drops leave it, the thread
    // that needs the person stays however old.
    expect(followed).toEqual(Object.keys(app.getState().logs).sort());
    expect(followed).toHaveLength(app.OPEN_LOGS_MAX);
    expect(followed).toContain("w0");
    expect(followed).not.toContain("w1");

    // A read-ahead log trimmed by its own cap leaves the set too.
    for (const id of ids.slice(20)) {
      app.prefetchThread(id);
      await flush();
    }
    const after = sent("watch_threads").at(-1)?.thread_ids as string[];
    expect(after).toEqual(Object.keys(app.getState().logs).sort());
    expect(after).toHaveLength(app.OPEN_LOGS_MAX + app.WARM_PREFETCH_MAX);
    expect(after).not.toContain("w20");
    expect(after).toContain("w26");
  });
});

describe("a reconnect that replayed the gap (ADR-297)", () => {
  /** The thread's journal: `get_thread` answers what is after `since_seq`. */
  const rows = [
    { seq: 41, event: started("t1", "u1") },
    { seq: 42, event: started("t1", "u2") },
    { seq: 43, event: started("t1", "u3") },
  ];
  let head = 41;

  /** t1 open and live at 41 on a daemon that filters, as `followed` says. */
  async function openThread(): Promise<AppStore> {
    head = 41;
    fake.client.threadWatch = true;
    fake.answers.set("get_thread", (body) => {
      const events = rows.filter(({ seq }) => seq > Number(body.since_seq) && seq <= head);
      return page("t1", events, events.at(-1)?.seq ?? Number(body.since_seq));
    });
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null, followedThreads: [] }));
    await flush();
    app.openThread("t1");
    await flush();
    expect(app.getState().logs.t1).toMatchObject({ loaded: true, nextSeq: 41 });
    fake.request.mockClear();
    return app;
  }

  /** The replay lands in the event queue, then the handshake ends. */
  function resume(app: AppStore, info: Partial<ReadyInfo>, replay: number[] = [42]): void {
    head = 42;
    for (const row of rows.filter(({ seq }) => replay.includes(seq))) {
      app.enqueueEventForTests({ ...row, replayed: true });
    }
    connect(ready({ reconnected: true, resumedFrom: 41, followedThreads: ["t1"], ...info }));
  }

  function turns(app: AppStore): string[] {
    return (app.getState().logs.t1?.turns ?? []).map((each) => each.id);
  }

  it("shows the replayed text at once and reads nothing", async () => {
    const app = await openThread();
    resume(app, {});
    // Already folded when the handshake ends, before any answer.
    expect(turns(app)).toEqual(["u1", "u2"]);
    await flush();
    expect(sent("get_thread")).toEqual([]);
    expect(app.getState().logs.t1?.cached).toBeUndefined();

    live(app, { seq: 43, event: started("t1", "u3") });
    expect(turns(app)).toEqual(["u1", "u2", "u3"]);
  });

  it.each([
    ["the daemon skipped the gap", { resumedFrom: null, snapshotRequired: true }, [], 0],
    ["the subscribe was refused", { resumedFrom: null }, [], 41],
    ["the subscribe did not name the thread", { followedThreads: [] }, [], 41],
    ["the daemon restarted", { daemonBootId: "boot_b" }, [42], 42],
    ["the daemon names no run", { daemonBootId: null }, [42], 42],
  ] as Array<[string, Partial<ReadyInfo>, number[], number]>)(
    "still reads the thread when %s",
    async (_why, info, replay, since) => {
      const app = await openThread();
      resume(app, info, replay);
      await flush();
      expect(sent("get_thread")[0]).toMatchObject({ thread_id: "t1", since_seq: since });
      expect(turns(app)).toEqual(["u1", "u2"]);
      expect(app.getState().logs.t1?.cached).toBeUndefined();
    },
  );

  it("reads from before the hole when the daemon never confirmed it followed the thread", async () => {
    fake.answers.set("watch_threads", () => {
      throw new Error("socket closed");
    });
    const app = await openThread();
    // 42 was left out of the live stream, so the resume starts after it.
    resume(app, { resumedFrom: 42 }, [43]);
    head = 43;
    // The replayed 43 is not folded over the missing 42.
    expect(app.getState().logs.t1?.nextSeq).toBe(41);
    await flush();
    expect(sent("get_thread")[0]).toMatchObject({ thread_id: "t1", since_seq: 41 });
    expect(turns(app)).toEqual(["u1", "u2", "u3"]);
  });

  it("reads an open thread again when its connection was replaced", async () => {
    const app = await openThread();
    app.restartConnection();
    head = 42;
    connect(ready({ resumedFrom: null, followedThreads: ["t1"] }));
    await flush();
    expect(sent("get_thread")[0]).toMatchObject({ thread_id: "t1", since_seq: 41 });
    expect(turns(app)).toEqual(["u1", "u2"]);
  });

  it("reads a log that was already stale before the drop", async () => {
    const app = await openThread();
    const log = app.getState().logs.t1 as ThreadLog;
    app.store.setState({ ...app.getState(), logs: { t1: { ...log, cached: true } } });
    resume(app, {});
    await flush();
    expect(sent("get_thread")[0]).toMatchObject({ thread_id: "t1", since_seq: 41 });
    expect(turns(app)).toEqual(["u1", "u2"]);
  });

  it("keeps the events of a log that was still loading for that load", async () => {
    const app = await openThread();
    const loading = app.loadThread("t1", 41);
    resume(app, {});
    await loading;
    await flush();
    expect(turns(app)).toEqual(["u1", "u2"]);
    expect(app.getState().logs.t1).toMatchObject({ loaded: true, loading: false, nextSeq: 42 });
  });
});

describe("queued messages across a new session (ADR-297)", () => {
  const row = (id: string) =>
    ({ message_id: id, text: id, attachments: [] }) as unknown as QueuedMessage;
  const listed = (queued: number, revision: number) => {
    fake.answers.set("list_threads", () => ({
      type: "threads",
      threads: [{ ...summary("t1"), queued_count: queued, queue_revision: revision }],
    }));
  };
  const ids = (app: AppStore) => app.getState().queues.t1?.queued.map((each) => each.message_id);

  /** t1 with one queued row at revision 9. */
  async function waiting(): Promise<AppStore> {
    listed(1, 9);
    fake.answers.set("get_thread_queue", () => ({
      type: "thread_queue",
      queued: [row("q_old")],
      total: 1,
      next_offset: 1,
      revision: 9,
    }));
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready({ resumedFrom: null }));
    await flush();
    expect(ids(app)).toEqual(["q_old"]);
    return app;
  }

  it("keeps the rows until the restarted daemon answers, whose revisions start lower", async () => {
    const app = await waiting();
    const empty = vi.fn();
    const stop = app.store.subscribe(() => {
      if (!ids(app)?.length) empty();
    });
    listed(1, 1);
    fake.answers.set("get_thread_queue", () => ({
      type: "thread_queue",
      queued: [row("q_new")],
      total: 1,
      next_offset: 1,
      revision: 1,
    }));
    connect(ready({ reconnected: true, resumedFrom: 41, daemonBootId: "boot_b" }));
    expect(ids(app)).toEqual(["q_old"]);
    await flush();
    expect(ids(app)).toEqual(["q_new"]);
    expect(app.getState().queues.t1?.revision).toBe(1);
    expect(empty).not.toHaveBeenCalled();
    stop();
  });

  it("drops the rows of a thread with nothing waiting any more", async () => {
    const app = await waiting();
    listed(0, 1);
    connect(ready({ reconnected: true, resumedFrom: 41, daemonBootId: "boot_b" }));
    await flush();
    expect(app.getState().queues.t1).toBeUndefined();
  });
});

describe("kept logs by size, and memory pressure (WP39)", () => {
  /** Lists `count` threads, `w0`…, whose logs are all the same size. */
  function listMany(count: number): string[] {
    const ids = Array.from({ length: count }, (_, index) => `w${index}`);
    fake.answers.set("list_threads", () => ({
      type: "threads",
      threads: [summary("t1", "Live one"), ...ids.map((id) => summary(id))],
    }));
    return ids;
  }

  afterEach(async () => {
    (await import("./appStore")).setKeptLogsBudgetForTests(null);
  });

  it("drops the least recently opened logs once together they pass the budget", async () => {
    const ids = listMany(6);
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();
    app.openThread("w0");
    await flush();
    const one = app.logBytes(app.getState().logs.w0 as ThreadLog);
    expect(one).toBeGreaterThan(0);
    // Room for three logs: far fewer than the count cap allows.
    app.setKeptLogsBudgetForTests(one * 3);

    for (const id of ids.slice(1)) {
      app.openThread(id);
      await flush();
    }
    expect(Object.keys(app.getState().logs).sort()).toEqual(["w3", "w4", "w5"]);
    expect([...app.openedThreadsForTests()]).toEqual(["w3", "w4", "w5"]);

    // A dropped thread is read again when it is opened.
    fake.request.mockClear();
    app.openThread("w0");
    await flush();
    expect(sent("get_thread")).toHaveLength(1);
    expect(Object.keys(app.getState().logs).sort()).toEqual(["w0", "w4", "w5"]);
  });

  it("never drops the thread on screen or one that needs the person for size", async () => {
    const ids = listMany(4);
    const needsYou = { ...summary("w1"), needs_attention: true } as ThreadSummary;
    fake.answers.set("list_threads", () => ({
      type: "threads",
      threads: ids.map((id) => (id === "w1" ? needsYou : summary(id))),
    }));
    fake.answers.set("get_thread", (body) => {
      const threadId = String(body.thread_id);
      const answer = page(threadId, [{ seq: 41, event: started(threadId, "u2") }], 41);
      return threadId === "w1" ? { ...answer, summary: needsYou } : answer;
    });
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();
    app.setKeptLogsBudgetForTests(1);
    for (const id of ids) {
      app.openThread(id);
      await flush();
    }
    expect(Object.keys(app.getState().logs).sort()).toEqual(["w1", "w3"]);
  });

  it("drops read-ahead logs before opened ones", async () => {
    const ids = listMany(4);
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();
    app.openThread("w0");
    await flush();
    app.openThread("w1");
    await flush();
    const one = app.logBytes(app.getState().logs.w0 as ThreadLog);
    app.setKeptLogsBudgetForTests(one * 3);
    app.prefetchThread("w2");
    await flush();
    app.prefetchThread("w3");
    await flush();
    // The newest read-ahead went over: the oldest read-ahead goes first.
    expect(Object.keys(app.getState().logs).sort()).toEqual(["w0", "w1", "w3"]);
    expect([...app.warmThreadsForTests()]).toEqual(["w3"]);
    expect(ids).toHaveLength(4);
  });

  it("lets go of every log it can read again when the system is short of memory", async () => {
    const ids = listMany(5);
    fake.answers.set("get_thread", (body) => {
      const threadId = String(body.thread_id);
      const events: Array<{ seq: number; event: Event }> = [
        { seq: 41, event: started(threadId, "u2") },
      ];
      // w1 waits on an approval: dropping it would hide a card the person must see.
      if (threadId === "w1") {
        events.push({
          seq: 42,
          event: {
            type: "approval_requested",
            thread_id: threadId,
            turn_id: "u2",
            approval_id: "appr_w1",
            subagent_id: null,
            kind: "command",
            prompt: "Go on?",
            options: [{ id: "yes", label: "Yes" }],
          } as Event,
        });
      }
      return page(threadId, events, events.length + 40);
    });
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();
    for (const id of ids.slice(0, 4)) {
      app.openThread(id);
      await flush();
    }
    app.prefetchThread("w4");
    await flush();
    // A computer in the back keeps a log that can be read again and one
    // with a message still on its way.
    const plain = savedLog([turn("u1")], 3);
    const sending = {
      ...savedLog([turn("u1")], 3),
      pending: [{ id: "p1" }],
    } as unknown as ThreadLog;
    app.store.setState({
      ...app.getState(),
      elsewhere: { m_2: { ...app.emptySlice(), logs: { b1: plain, b2: sending } } },
    });

    app.releaseKeptLogs();
    expect(Object.keys(app.getState().logs).sort()).toEqual(["w1", "w3"]);
    expect([...app.openedThreadsForTests()]).toEqual(["w1", "w3"]);
    expect([...app.warmThreadsForTests()]).toEqual([]);
    expect(Object.keys(app.getState().elsewhere.m_2?.logs ?? {})).toEqual(["b2"]);

    // A dropped thread opens again by reading it.
    fake.request.mockClear();
    app.openThread("w0");
    await flush();
    expect(sent("get_thread")).toHaveLength(1);
  });
  it("only drops read-ahead logs and what is over the budget on a trip to the background", async () => {
    const ids = listMany(5);
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();
    for (const id of ids.slice(0, 3)) {
      app.openThread(id);
      await flush();
    }
    app.prefetchThread("w3");
    await flush();
    app.prefetchThread("w4");
    await flush();
    expect(Object.keys(app.getState().logs).sort()).toEqual(["w0", "w1", "w2", "w3", "w4"]);

    app.trimKeptLogs();
    // Opened threads stay, so switching after coming back is instant.
    expect(Object.keys(app.getState().logs).sort()).toEqual(["w0", "w1", "w2"]);
    expect([...app.warmThreadsForTests()]).toEqual([]);
    expect([...app.openedThreadsForTests()]).toEqual(["w0", "w1", "w2"]);

    // Over the budget, the least recently opened go too; the screen stays.
    const one = app.logBytes(app.getState().logs.w0 as ThreadLog);
    app.setKeptLogsBudgetForTests(one * 2);
    app.trimKeptLogs();
    expect(Object.keys(app.getState().logs).sort()).toEqual(["w1", "w2"]);
  });
});

describe("whose a person's words are (ADR-323)", () => {
  /** Where a draft of `t1`, on the computer in front, is kept now. */
  const keptAs = async () => {
    const { draftStorageKey, parseDraftStorageKey } = await import("@/lib/drafts");
    return parseDraftStorageKey(draftStorageKey("thread", "host_a", "t1"))?.host;
  };

  it("says what this device pinned, before the computer answers and after", async () => {
    await boot(await savedCache());
    expect(await keptAs()).toBe("host_a@@machine:m_1");
    connect(ready());
    await flush();
    expect(await keptAs()).toBe("host_a@@machine:m_1");
  });

  it("says the pinned key of a daemon that names no journal", async () => {
    await boot(new ThreadCache(memoryBackend()));
    connect(ready({ journalId: null, daemonMachineId: null }));
    await flush();
    const { newThreadHost } = await import("@/lib/keptHost");
    expect(newThreadHost("host_a@@machine:m_1")).toBe("host_a@@machine:m_1");
    expect(newThreadHost("host_a")).toBe("host_a@@machine:m_1");
  });

  it("is one connection's alone for a daemon that says nothing, at an address", async () => {
    fake.config.remote = false;
    fake.active.current = null;
    const first = async () => {
      await boot(new ThreadCache(memoryBackend()));
      connect(ready({ journalId: null, daemonMachineId: null }));
      await flush();
      return (await import("@/lib/keptHost")).newThreadHost("host_a");
    };
    const one = await first();
    expect(one).toMatch(/^host_a@@once:/);
    // Each hello can be another computer's: the address answers, and says no more.
    const { newThreadHost } = await import("@/lib/keptHost");
    connect(ready({ journalId: null, daemonMachineId: null, reconnected: true }));
    await flush();
    const two = newThreadHost("host_a");
    expect(two).toMatch(/^host_a@@once:/);
    expect(two).not.toBe(one);
    vi.resetModules();
    expect(await first()).not.toBe(two);
  });
});
