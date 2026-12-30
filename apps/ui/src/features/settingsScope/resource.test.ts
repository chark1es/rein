import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Sent = { type: string; [key: string]: unknown };

/**
 * Computers as this device knows them: whether each is usually on (as its
 * hello said, remembered), and a client for each that is connected or
 * reconnecting.
 */
const fake = vi.hoisted(() => {
  const alwaysOn: Record<string, boolean> = {};
  const clients: Record<string, unknown> = {};
  const toasts: { title: string }[] = [];
  return { alwaysOn, clients, toasts };
});

vi.mock("@/lib/store/appStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/appStore")>();
  return {
    ...actual,
    clientFor: (key: string) => fake.clients[key] ?? null,
    pushToast: (toast: { title: string }) => fake.toasts.push(toast),
  };
});

vi.mock("@/lib/store/machines", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/store/machines")>();
  return { ...actual, readAlwaysOn: () => ({ ...fake.alwaysOn }) };
});

import { tellThreadsForgotten } from "@/lib/store/cache/forgotten";
import {
  loadScoped,
  resetScopedResourcesForTests,
  SAVE_REACH_MS,
  type ScopedResource,
  saveScoped,
  scopedValue,
} from "./resource";

type Value = { enabled: boolean };

const resource: ScopedResource<Value> = {
  id: "test-setting",
  supported: () => true,
  read: async (client) => {
    await (client as unknown as FakeClient).request({ type: "get" });
    return (client as unknown as FakeClient).stored;
  },
  write: async (client, next) => {
    await (client as unknown as FakeClient).request({ type: "set", next });
    (client as unknown as FakeClient).stored = next;
    return next;
  },
};

type FakeClient = {
  sent: Sent[];
  stored: Value;
  request: (body: Sent) => Promise<unknown>;
  getSnapshot: () => { status: string };
  reachableWithin: (waitMs: number) => Promise<boolean>;
  onStatus: (listener: (snapshot: { status: string }) => void) => () => void;
  /** The connection now shows `status` (the handshake is unchanged). */
  setStatus: (status: string) => void;
  /** Requests of this type are held without an answer, as on a link that just died. */
  holding: Set<string>;
  /** Answers the held requests of this type. */
  release: (type: string) => void;
};

/**
 * A computer's client. One that is up answers at once. One that is
 * reconnecting finishes its handshake after `reconnectsInMs` (never, when
 * `null`); a request on it waits for that as long as the client's own 10 s
 * request timeout, as `ReinClient.request` does.
 */
function computer(
  key: string,
  options: {
    status: string;
    alwaysOn?: boolean | null;
    reconnectsInMs?: number | null;
    /**
     * Still handshaken while not "online": a relay transport keeps its
     * session while every path is down and only shows "degraded" (ADR-091).
     */
    handshaken?: boolean;
  },
): FakeClient {
  const { alwaysOn = null, reconnectsInMs = null, handshaken = false } = options;
  let status = options.status;
  if (alwaysOn === null) delete fake.alwaysOn[key];
  else fake.alwaysOn[key] = alwaysOn;
  const listeners = new Set<(snapshot: { status: string }) => void>();
  const held = new Map<string, (() => void)[]>();
  const startedAt = Date.now();
  const upIn = (limitMs: number) =>
    new Promise<boolean>((resolve) => {
      if (handshaken || options.status === "online") return resolve(true);
      if (reconnectsInMs === null) return void setTimeout(() => resolve(false), limitMs);
      const left = Math.max(0, startedAt + reconnectsInMs - Date.now());
      setTimeout(
        () => {
          // A finished handshake shows "online", as `ReinClient` does.
          if (left <= limitMs) status = "online";
          resolve(left <= limitMs);
        },
        Math.min(left, limitMs),
      );
    });
  const client: FakeClient = {
    sent: [],
    stored: { enabled: false },
    request: async (body) => {
      if (!(await upIn(10_000))) throw new Error("handshake timeout");
      client.sent.push(body);
      if (client.holding.has(body.type)) {
        return new Promise((resolve) => {
          const waiting = held.get(body.type) ?? [];
          waiting.push(() => resolve({ type: "ok" }));
          held.set(body.type, waiting);
        });
      }
      return { type: "ok" };
    },
    getSnapshot: () => ({ status }),
    reachableWithin: (waitMs) => upIn(waitMs),
    onStatus: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    setStatus: (next) => {
      status = next;
      for (const listener of [...listeners]) listener({ status: next });
    },
    holding: new Set(),
    release: (type) => {
      client.holding.delete(type);
      for (const answer of held.get(type) ?? []) answer();
      held.delete(type);
    },
  };
  fake.clients[key] = client;
  return client;
}

const target = (key: string) => ({ key, name: key }) as Parameters<typeof saveScoped>[1][number];

beforeEach(() => {
  vi.useFakeTimers();
  resetScopedResourcesForTests();
  for (const key of Object.keys(fake.alwaysOn)) delete fake.alwaysOn[key];
  for (const key of Object.keys(fake.clients)) delete fake.clients[key];
  fake.toasts.length = 0;
});

afterEach(() => {
  vi.useRealTimers();
});

describe("saveScoped on every computer", () => {
  it("names a computer that is still reconnecting instead of waiting out its timeout", async () => {
    const desk = computer("desk", { status: "online" });
    const laptop = computer("laptop", { status: "degraded" });
    let answer: boolean | undefined;
    void saveScoped(resource, [target("desk"), target("laptop")], { enabled: true }).then(
      (saved) => {
        answer = saved;
      },
    );
    await vi.advanceTimersByTimeAsync(SAVE_REACH_MS);
    // The save answered within the short wait, not the request's 10 s (and
    // 10 s more for the write).
    expect(answer).toBe(false);
    expect(desk.stored).toEqual({ enabled: true });
    expect(laptop.sent).toEqual([]);
    expect(fake.toasts).toHaveLength(1);
  });

  it("still saves on a computer whose reconnect finishes within the wait", async () => {
    const laptop = computer("laptop", { status: "connecting", reconnectsInMs: 1_000 });
    let answer: boolean | undefined;
    void saveScoped(resource, [target("laptop")], { enabled: true }).then((saved) => {
      answer = saved;
    });
    await vi.advanceTimersByTimeAsync(SAVE_REACH_MS);
    expect(answer).toBe(true);
    expect(laptop.stored).toEqual({ enabled: true });
    expect(fake.toasts).toHaveLength(0);
  });

  it("names a computer that is often offline and asleep at once, without asking it", async () => {
    computer("desk", { status: "online" });
    const laptop = computer("laptop", { status: "degraded", alwaysOn: false, reconnectsInMs: 500 });
    let answer: boolean | undefined;
    void saveScoped(resource, [target("desk"), target("laptop")], { enabled: true }).then(
      (saved) => {
        answer = saved;
      },
    );
    await vi.advanceTimersByTimeAsync(0);
    expect(answer).toBe(false);
    expect(laptop.sent).toEqual([]);
  });

  it("names a computer whose link drops during the read, and never writes to it", async () => {
    // The laptop was up when Save was pressed, then slept: the read it was
    // sent is lost, and the client would send it again after a reconnect for
    // as long as the request's 10 s last.
    const laptop = computer("laptop", { status: "online" });
    laptop.holding.add("get");
    let answer: boolean | undefined;
    void saveScoped(resource, [target("laptop")], { enabled: true }).then((saved) => {
      answer = saved;
    });
    await vi.advanceTimersByTimeAsync(0);
    laptop.setStatus("degraded");
    await vi.advanceTimersByTimeAsync(SAVE_REACH_MS - 1);
    expect(answer).toBeUndefined();
    await vi.advanceTimersByTimeAsync(1);
    expect(answer).toBe(false);
    expect(laptop.sent.map((body) => body.type)).toEqual(["get"]);
    expect(fake.toasts).toHaveLength(1);
  });

  it("names a computer whose transport is degraded but still handshaken, without writing", async () => {
    // The relay transport kept its session while every path went down, so
    // the handshake is done and only the status says "degraded". The read
    // goes into the dead session and is never answered.
    const laptop = computer("laptop", { status: "degraded", handshaken: true });
    laptop.holding.add("get");
    let answer: boolean | undefined;
    void saveScoped(resource, [target("laptop")], { enabled: true }).then((saved) => {
      answer = saved;
    });
    await vi.advanceTimersByTimeAsync(SAVE_REACH_MS - 1);
    expect(answer).toBeUndefined();
    await vi.advanceTimersByTimeAsync(1);
    expect(answer).toBe(false);
    expect(laptop.sent.map((body) => body.type)).toEqual(["get"]);
    expect(laptop.stored).toEqual({ enabled: false });
    expect(fake.toasts).toHaveLength(1);
  });

  it("names a computer that went silent while still showing online, without writing", async () => {
    const laptop = computer("laptop", { status: "online" });
    laptop.holding.add("get");
    let answer: boolean | undefined;
    void saveScoped(resource, [target("laptop")], { enabled: true }).then((saved) => {
      answer = saved;
    });
    await vi.advanceTimersByTimeAsync(SAVE_REACH_MS);
    expect(answer).toBe(false);
    expect(laptop.sent.map((body) => body.type)).toEqual(["get"]);
    // A read answered after the save gave up never leads to a write.
    laptop.release("get");
    await vi.advanceTimersByTimeAsync(SAVE_REACH_MS * 4);
    expect(laptop.sent.map((body) => body.type)).toEqual(["get"]);
    expect(laptop.stored).toEqual({ enabled: false });
    expect(fake.toasts).toHaveLength(1);
  });

  it("saves when a slow read answers within the wait", async () => {
    const laptop = computer("laptop", { status: "online" });
    laptop.holding.add("get");
    let answer: boolean | undefined;
    void saveScoped(resource, [target("laptop")], { enabled: true }).then((saved) => {
      answer = saved;
    });
    await vi.advanceTimersByTimeAsync(SAVE_REACH_MS - 1_000);
    laptop.release("get");
    await vi.advanceTimersByTimeAsync(0);
    expect(answer).toBe(true);
    expect(laptop.stored).toEqual({ enabled: true });
    expect(fake.toasts).toHaveLength(0);
  });

  it("sends no write when the link drops between the read and the write", async () => {
    const laptop = computer("laptop", { status: "online" });
    laptop.holding.add("get");
    let answer: boolean | undefined;
    void saveScoped(resource, [target("laptop")], { enabled: true }).then((saved) => {
      answer = saved;
    });
    await vi.advanceTimersByTimeAsync(0);
    // The read is answered just as the link goes down.
    laptop.setStatus("degraded");
    laptop.release("get");
    await vi.advanceTimersByTimeAsync(0);
    expect(answer).toBe(false);
    expect(laptop.sent.map((body) => body.type)).toEqual(["get"]);
    expect(laptop.stored).toEqual({ enabled: false });
    expect(fake.toasts).toHaveLength(1);
  });

  it("sends no write to another computer that came between the read and the write", async () => {
    const laptop = computer("laptop", { status: "online" });
    laptop.holding.add("get");
    let answer: boolean | undefined;
    void saveScoped(resource, [target("laptop")], { enabled: true }).then((saved) => {
      answer = saved;
    });
    await vi.advanceTimersByTimeAsync(0);
    // The read is answered, and by then another one is at that address.
    Object.assign(laptop, { computer: 2 });
    laptop.release("get");
    await vi.advanceTimersByTimeAsync(0);
    expect(answer).toBe(false);
    expect(laptop.sent.map((body) => body.type)).toEqual(["get"]);
    expect(laptop.stored).toEqual({ enabled: false });
    expect(fake.toasts).toHaveLength(1);
  });

  it("saves on an often-offline computer while it is connected", async () => {
    const desk = computer("desk", { status: "online", alwaysOn: false });
    const answer = saveScoped(resource, [target("desk")], { enabled: true });
    await vi.advanceTimersByTimeAsync(0);
    await expect(answer).resolves.toBe(true);
    expect(desk.stored).toEqual({ enabled: true });
  });

  it("keeps both of two changes made on one page at the same time", async () => {
    type Pair = { settle: boolean; carryOn: boolean };
    let stored: Pair = { settle: true, carryOn: false };
    // A few turns of the event loop, whatever the clock of these tests does.
    const later = async () => {
      for (let turn = 0; turn < 5; turn += 1) await Promise.resolve();
    };
    const pair: ScopedResource<Pair> = {
      id: "test-pair",
      supported: () => true,
      read: async () => {
        await later();
        return { ...stored };
      },
      write: async (_client, next) => {
        await later();
        stored = { ...next };
        return stored;
      },
    };
    fake.clients.both = {
      getSnapshot: () => ({ status: "online" }),
      reachableWithin: async () => true,
      onStatus: () => () => undefined,
    };
    const computer = [{ key: "both", name: "atlas", online: true, front: true }] as never;
    const saved = await Promise.all([
      saveScoped(pair, computer, { settle: false }),
      saveScoped(pair, computer, { carryOn: true }),
    ]);
    expect(saved).toEqual([true, true]);
    expect(stored).toEqual({ settle: false, carryOn: true });
  });
});

describe("a computer that goes", () => {
  it("takes its values with it, and a save that ends later leaves none", async () => {
    const desk = computer("desk", { status: "online" });
    await loadScoped(resource, "desk");
    expect(scopedValue(resource, "desk")).toEqual({ enabled: false });
    desk.holding.add("set");
    const saving = saveScoped(resource, [target("desk")], { enabled: true });
    await vi.waitFor(() => expect(desk.sent.map(({ type }) => type)).toContain("set"));
    tellThreadsForgotten((gone) => gone === "desk");
    expect(scopedValue(resource, "desk")).toBeNull();
    desk.release("set");
    await saving;
    expect(scopedValue(resource, "desk")).toBeNull();
  });
});
