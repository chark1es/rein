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

import {
  resetScopedResourcesForTests,
  SAVE_REACH_MS,
  type ScopedResource,
  saveScoped,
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
  /** Tells the save's listener the connection is now `status`. */
  setStatus: (status: string) => void;
  /** Requests of this type are held without an answer, as on a link that just died. */
  holding: Set<string>;
};

/**
 * A computer's client. One that is up answers at once. One that is
 * reconnecting finishes its handshake after `reconnectsInMs` (never, when
 * `null`); a request on it waits for that as long as the client's own 10 s
 * request timeout, as `ReinClient.request` does.
 */
function computer(
  key: string,
  options: { status: string; alwaysOn?: boolean | null; reconnectsInMs?: number | null },
): FakeClient {
  const { status, alwaysOn = null, reconnectsInMs = null } = options;
  if (alwaysOn === null) delete fake.alwaysOn[key];
  else fake.alwaysOn[key] = alwaysOn;
  const listeners = new Set<(snapshot: { status: string }) => void>();
  const startedAt = Date.now();
  const upIn = (limitMs: number) =>
    new Promise<boolean>((resolve) => {
      if (status === "online") return resolve(true);
      if (reconnectsInMs === null) return void setTimeout(() => resolve(false), limitMs);
      const left = Math.max(0, startedAt + reconnectsInMs - Date.now());
      setTimeout(() => resolve(left <= limitMs), Math.min(left, limitMs));
    });
  const client: FakeClient = {
    sent: [],
    stored: { enabled: false },
    request: async (body) => {
      if (!(await upIn(10_000))) throw new Error("handshake timeout");
      client.sent.push(body);
      if (client.holding.has(body.type)) return new Promise(() => undefined);
      return { type: "ok" };
    },
    getSnapshot: () => ({ status }),
    reachableWithin: (waitMs) => upIn(waitMs),
    onStatus: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    setStatus: (next) => {
      for (const listener of [...listeners]) listener({ status: next });
    },
    holding: new Set(),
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

  it("keeps waiting for a read whose link comes back in time", async () => {
    const laptop = computer("laptop", { status: "online" });
    laptop.holding.add("get");
    let answer: boolean | undefined;
    void saveScoped(resource, [target("laptop")], { enabled: true }).then((saved) => {
      answer = saved;
    });
    await vi.advanceTimersByTimeAsync(0);
    laptop.setStatus("degraded");
    await vi.advanceTimersByTimeAsync(SAVE_REACH_MS - 1_000);
    laptop.setStatus("online");
    await vi.advanceTimersByTimeAsync(SAVE_REACH_MS * 2);
    // Nothing named it unreached: the read is still the request's to finish.
    expect(answer).toBeUndefined();
    expect(fake.toasts).toHaveLength(0);
  });

  it("saves on an often-offline computer while it is connected", async () => {
    const desk = computer("desk", { status: "online", alwaysOn: false });
    const answer = saveScoped(resource, [target("desk")], { enabled: true });
    await vi.advanceTimersByTimeAsync(0);
    await expect(answer).resolves.toBe(true);
    expect(desk.stored).toEqual({ enabled: true });
  });
});
