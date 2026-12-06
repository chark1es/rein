import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ClientRequest, ResponseBody, ThreadSummary } from "@/gen";
import type { CursorSeed, ReadyInfo } from "@/lib/client/types";

import { memoryBackend } from "./cache/backend";
import { ThreadCache } from "./cache/threadCache";
import { createThreadLog, type StreamTurn, type ThreadLog } from "./projection";

/**
 * Boot from saved threads and catch up after a gap (ADR-094), against a fake
 * client: what the app shows before the daemon answers, what it asks for once
 * it does, and what it writes back.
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
  const client = {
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
    start: () => undefined,
    stop: () => undefined,
    seedCursor: (seed: Promise<unknown>) => seeds.push(seed),
    cursor: () => ({ ...cursor }),
  };
  return { handlers, answers, request, seeds, cursor, client };
});

vi.mock("@/lib/client/config", () => ({
  createClientFromEnv: () => fake.client,
  readBootConfig: () => ({ remote: false, secure: false, mock: false }),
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
    journalId: "jrn_a",
    snapshotRequired: false,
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
  for (let index = 0; index < 30; index += 1) await Promise.resolve();
}

/** A cache holding one saved host (`local` → journal jrn_a) and a log for t1. */
async function savedCache(): Promise<ThreadCache> {
  const cache = new ThreadCache(memoryBackend());
  await cache.saveHost("local", {
    hostKey: "journal:jrn_a",
    journalId: "jrn_a",
    machineId: null,
    cursor: 40,
    threads: [summary("t1", "Saved one"), summary("t2", "Saved two")],
    threadSeqs: { t1: 38, t2: 40 },
    hosts: [],
    localHostId: "host_a",
  });
  await cache.saveLogs("journal:jrn_a", [{ threadId: "t1", log: savedLog([turn("u1")], 38) }]);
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

beforeEach(() => {
  vi.resetModules();
  fake.request.mockClear();
  fake.answers.clear();
  fake.seeds.length = 0;
  fake.handlers.ready = null;
  fake.cursor.journalId = "jrn_a";
  fake.cursor.seq = 0;
  fake.answers.set("list_threads", () => ({
    type: "threads",
    threads: [summary("t1", "Live one"), summary("t3", "Live three")],
  }));
  fake.answers.set(
    "get_thread",
    (body): ResponseBody => ({
      type: "thread",
      summary: summary(String(body.thread_id), "Live one"),
      events: [
        {
          seq: 41,
          event: {
            type: "turn_started",
            thread_id: String(body.thread_id),
            turn_id: "u2",
            started_at: "2026-12-02T00:00:00.000Z",
          },
        },
      ],
      next_seq: 41,
      more: false,
    }),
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
    expect(state.savedData).toMatchObject({ hostKey: "journal:jrn_a" });
    expect(state.lastSyncAt).toBe(state.savedData?.savedAt);
    // Nothing was asked of a daemon yet.
    expect(fake.request).not.toHaveBeenCalled();
  });

  it("hands the first subscribe the cursor the list was saved at", async () => {
    await boot(await savedCache());
    expect(fake.seeds).toHaveLength(1);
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
    const log = app.getState().logs.t1;
    expect(log?.turns.map((kept) => kept.id)).toEqual(["u1"]);
    expect(log).toMatchObject({ loaded: true, cached: true, nextSeq: 38 });
    expect(sent("get_thread")).toEqual([]);
  });
});

describe("catching up once connected", () => {
  it("replaces the saved list and reads only the open thread's gap", async () => {
    const app = await boot(await savedCache(), "t1");
    connect(ready());
    await flush();

    const state = app.getState();
    expect(state.savedData).toBeNull();
    expect(Object.values(state.threads).map((thread) => thread.title)).toEqual([
      "Live one",
      "Live three",
    ]);
    expect(sent("get_thread")).toEqual([
      expect.objectContaining({ thread_id: "t1", since_seq: 38 }),
    ]);
    const log = state.logs.t1;
    expect(log?.cached).toBeUndefined();
    expect(log?.nextSeq).toBe(41);
    expect(log?.turns.map((kept) => kept.id)).toEqual(["u1", "u2"]);
  });

  it("reloads a trimmed saved log whole instead of extending it", async () => {
    // Two turns, a budget that keeps one.
    const big = { ...turn("old"), items: [{ text: "x".repeat(3_000) }] } as unknown as StreamTurn;
    const recent = {
      ...turn("new"),
      items: [{ text: "y".repeat(3_000) }],
    } as unknown as StreamTurn;
    const trimmed = new ThreadCache(memoryBackend(), Date.now, {
      logsPerHost: 50,
      logBytes: 4_000,
      totalBytes: 50 * 1024 * 1024,
      listThreads: 1_000,
      maxAgeMs: 30 * 24 * 60 * 60 * 1000,
    });
    await trimmed.saveHost("local", {
      hostKey: "journal:jrn_a",
      journalId: "jrn_a",
      machineId: null,
      cursor: 40,
      threads: [summary("t1")],
      threadSeqs: {},
      hosts: [],
      localHostId: "host_a",
    });
    await trimmed.saveLogs("journal:jrn_a", [{ threadId: "t1", log: savedLog([big, recent], 30) }]);
    const app = await boot(trimmed, "t1");
    expect(app.getState().logs.t1).toMatchObject({ cached: true, truncated: true });

    connect(ready());
    await flush();
    expect(sent("get_thread")).toEqual([
      expect.objectContaining({ thread_id: "t1", since_seq: 0 }),
    ]);
    // The reload built the log from the daemon's events alone.
    expect(app.getState().logs.t1?.turns.map((kept) => kept.id)).toEqual(["u2"]);
    expect(app.getState().logs.t1?.truncated).toBeUndefined();
  });

  it("drops saved logs that belong to another daemon", async () => {
    const app = await boot(await savedCache(), "t1");
    expect(app.getState().logs.t1?.cached).toBe(true);
    connect(ready({ journalId: "jrn_other" }));
    await flush();

    // The saved log was never caught up from a cursor of another journal.
    expect(sent("get_thread")).toEqual([
      expect.objectContaining({ thread_id: "t1", since_seq: 0 }),
    ]);
    expect(app.getState().logs.t1?.turns.map((kept) => kept.id)).toEqual(["u2"]);
  });

  it("reloads every open thread when the daemon skipped the gap", async () => {
    const app = await boot(new ThreadCache(memoryBackend()));
    connect(ready());
    await flush();
    app.store.setState({
      ...app.getState(),
      logs: { t1: savedLog([turn("u1")], 38) },
    });
    fake.request.mockClear();

    // The daemon came back on the same journal but answered snapshot_required.
    connect(ready({ snapshotRequired: true }));
    await flush();
    expect(sent("list_threads")).toHaveLength(1);
    expect(sent("get_thread")).toEqual([
      expect.objectContaining({ thread_id: "t1", since_seq: 38 }),
    ]);
  });

  it("does not fold live events into a saved log it has not caught up", async () => {
    const app = await boot(await savedCache(), "t1");
    const before = app.getState().logs.t1;
    const next = app.applyEvent(app.getState(), {
      seq: 45,
      event: {
        type: "turn_started",
        thread_id: "t1",
        turn_id: "u9",
        started_at: "2026-12-02T00:00:00.000Z",
      },
    });
    expect(next.logs.t1).toBe(before);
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
    const saved = await cache.loadTarget("local");
    expect(saved?.cursor).toBe(52);
    expect(saved?.threads.map((thread) => thread.title)).toEqual(["Live one", "Live three"]);
    expect((await cache.loadLog("journal:jrn_a", "t1"))?.nextSeq).toBe(52);
    expect(await cache.loadLog("journal:jrn_a", "elsewhere")).toBeNull();
  });

  it("saves nothing for a daemon without an identity", async () => {
    vi.useFakeTimers();
    const cache = new ThreadCache(memoryBackend());
    await boot(cache);
    connect(ready({ journalId: null, daemonMachineId: null }));
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(await cache.loadTarget("local")).toBeNull();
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
    expect(await cache.loadTarget("local")).toBeNull();
  });

  it("forgets a daemon that refused this device", async () => {
    const cache = await savedCache();
    const app = await boot(cache);
    expect(app.getState().savedData).not.toBeNull();
    fake.handlers.status?.({
      status: "offline",
      attempt: 0,
      transport: "mock",
      lastConnectedAt: null,
      lastEventAt: null,
      latencyMs: null,
      error: { code: "unauthorized", message: "revoked", hint: null },
    });
    await flush();
    expect(app.getState().savedData).toBeNull();
    expect(app.getState().threads).toEqual({});
    expect(await cache.loadTarget("local")).toBeNull();
    expect(await cache.loadHost("journal:jrn_a")).toBeNull();
  });
});
