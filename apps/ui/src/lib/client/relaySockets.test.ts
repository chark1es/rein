import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { LinkQuality, RelayPace, relayLink } from "./linkPace";
import { onRelayPresence } from "./relayPresence";
import {
  IDLE_SOCKET_MS,
  MAX_SESSIONS_PER_SOCKET,
  type RelayChannel,
  RelaySocketPool,
} from "./relaySockets";

class FakeSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;
  static readonly instances: FakeSocket[] = [];

  readyState = FakeSocket.CONNECTING;
  bufferedAmount = 0;
  binaryType = "blob";
  readonly sent: string[] = [];
  onopen: (() => void) | null = null;
  onmessage: ((message: { data: unknown }) => void) | null = null;
  onclose: ((event: { code: number; reason: string }) => void) | null = null;

  constructor(readonly url: string) {
    FakeSocket.instances.push(this);
  }

  accept(): void {
    this.readyState = FakeSocket.OPEN;
    this.onopen?.();
  }

  receive(message: unknown): void {
    this.onmessage?.({ data: JSON.stringify(message) });
  }

  drop(code: number, reason: string): void {
    this.readyState = FakeSocket.CLOSED;
    this.onclose?.({ code, reason });
  }

  send(data: string): void {
    this.sent.push(data);
  }

  close(): void {
    this.readyState = FakeSocket.CLOSED;
  }
}

const socketAt = (index: number) => FakeSocket.instances[index] as FakeSocket;
const flush = () => vi.advanceTimersByTimeAsync(0);
const mint = vi.fn(async (): Promise<string | null> => "wss://relay.invalid/relay");

/** Joins and starts, as a transport path does. */
async function use(pool: RelaySocketPool, connId: string, avoid?: RelayChannel) {
  const channel = await pool.join(connId, mint, avoid);
  const seen = { opens: 0, messages: [] as unknown[], closes: [] as number[] };
  channel.onopen = () => {
    seen.opens += 1;
    channel.send(`open ${connId}`);
  };
  channel.onmessage = (event) => seen.messages.push(JSON.parse(event.data as string));
  channel.onclose = (event) => seen.closes.push(event.code);
  channel.start(() => {
    throw new Error("unexpected stale reservation");
  });
  await flush();
  return { channel, seen };
}

beforeEach(() => {
  vi.useFakeTimers();
  FakeSocket.instances.length = 0;
  mint.mockClear();
  vi.stubGlobal("WebSocket", FakeSocket);
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("shared relay sockets", () => {
  it("dials once for computers that connect together, up to the limit", async () => {
    const pool = new RelaySocketPool();
    const ids = Array.from({ length: MAX_SESSIONS_PER_SOCKET + 1 }, (_, index) => `c${index}`);
    const users = await Promise.all(ids.map((id) => use(pool, id)));
    expect(FakeSocket.instances).toHaveLength(2);
    expect(mint).toHaveBeenCalledTimes(2);
    socketAt(0).accept();
    expect(users.map(({ seen }) => seen.opens)).toEqual([1, 1, 0]);
  });

  it("shares first-record grace only between siblings without refreshing either path", async () => {
    const pool = new RelaySocketPool();
    const a = await use(pool, "a");
    socketAt(0).accept();
    const b = await use(pool, "b");
    const c = await use(pool, "c");
    const reader = new RelayPace(new LinkQuality());
    const idle = new RelayPace(new LinkQuality(), () => b.channel.siblingBulk);
    const waking = new RelayPace(new LinkQuality(), () => b.channel.siblingBulk);
    for (const pace of [reader, idle, waking]) {
      pace.activate(true, 0);
      pace.realRtt(50, 50);
    }
    a.channel.expectingBulk = () => reader.expectingBulk(50);
    const finish = reader.expectBulk();
    expect(a.channel.siblingBulk).toBe(false);
    expect(b.channel.siblingBulk).toBe(true);
    expect(c.channel.siblingBulk).toBe(false);
    waking.woke(100);
    expect(waking.gaveUp(1_601, undefined)).toBe(true);
    const asked = { deadline: 4_001, buffered: 0, dialing: false };
    idle.settle(1_400, asked);
    for (let at = 2_400; at <= 26_400; at += 1_000) {
      const heardAgo = at < 8_192 ? at : at % 8_192;
      expect(idle.gaveUp(at, heardAgo)).toBe(false);
      idle.settle(at, asked);
      expect(idle.now(at)).toBeLessThan(asked.deadline);
    }
    expect(idle.freshMs).toBe(4_000);
    expect(idle.gaveUp(26_401, 100)).toBe(true);
    finish(false);
    expect(b.channel.siblingBulk).toBe(false);
  });

  it("opens on a live socket at once and routes by conn_id", async () => {
    const pool = new RelaySocketPool();
    const first = await use(pool, "a");
    socketAt(0).accept();
    const second = await use(pool, "b");
    expect(mint).toHaveBeenCalledTimes(1);
    expect(second.seen.opens).toBe(1);

    const frame = { type: "frame", frame: { conn_id: "b", kind: "data", payload: "" } };
    socketAt(0).receive(frame);
    expect(first.seen.messages).toEqual([]);
    expect(second.seen.messages).toEqual([frame]);

    second.channel.close();
    expect(JSON.parse(socketAt(0).sent.at(-1) ?? "")).toMatchObject({
      conn_id: "b",
      kind: "close",
    });
    expect(socketAt(0).readyState).toBe(FakeSocket.OPEN);
  });

  it("never applies an ambiguous offline refusal to several machines", async () => {
    const pool = new RelaySocketPool();
    const a = await use(pool, "a");
    socketAt(0).accept();
    const b = await use(pool, "b");
    const refused = { type: "error", error: { code: "daemon_offline" } };
    socketAt(0).receive(refused);
    expect(a.seen.messages).toEqual([]);
    expect(b.seen.messages).toEqual([]);
    socketAt(0).receive({ ...refused, conn_id: "b" });
    expect(a.seen.messages).toEqual([]);
    expect(b.seen.messages).toEqual([{ ...refused, conn_id: "b" }]);
  });

  it("ignores a late unscoped refusal after the pending open was cancelled", async () => {
    const pool = new RelaySocketPool();
    const a = await use(pool, "a");
    socketAt(0).accept();
    a.channel.close();
    const b = await use(pool, "b");
    const refused = { type: "error", error: { code: "daemon_offline" } };
    socketAt(0).receive(refused);
    expect(b.seen.messages).toEqual([]);
    socketAt(0).receive({ ...refused, conn_id: "b" });
    expect(b.seen.messages).toEqual([{ ...refused, conn_id: "b" }]);
  });

  it.each(["handoff", "silence", "busy", "sleep"])(
    "rechecks a reservation after %s",
    async (reason) => {
      const pool = new RelaySocketPool();
      const first = await use(pool, "a");
      socketAt(0).accept();
      const reserved = await pool.join("b", mint);
      if (reason === "handoff") relayLink.networkChanged();
      if (reason === "silence") first.channel.distrust();
      if (reason === "busy") socketAt(0).bufferedAmount = 128 * 1024;
      if (reason === "sleep") await vi.advanceTimersByTimeAsync(6_000);
      const retry = vi.fn();
      reserved.onopen = vi.fn();
      reserved.start(retry);
      await flush();
      expect(retry).toHaveBeenCalledTimes(1);
      expect(reserved.onopen).not.toHaveBeenCalled();
      expect(reserved.readyState).toBe(WebSocket.CLOSED);
    },
  );

  it("accounts for a sibling upload ahead of a ping even after the OS takes it", async () => {
    const pool = new RelaySocketPool();
    const a = await use(pool, "a");
    socketAt(0).accept();
    const b = await use(pool, "b");
    const pace = new RelayPace(new LinkQuality());
    pace.activate(true, 0);
    pace.realRtt(50, 50);
    a.channel.send("x".repeat(32 * 1024));
    b.channel.send("ping");
    const aheadMs = b.channel.aheadMs;
    expect(aheadMs).toBeGreaterThan(4_000);
    expect(b.channel.bufferedAmount).toBe(0);
    const input = { deadline: 4_001, buffered: 0, dialing: false, aheadMs };
    pace.settle(1_400, input);
    a.channel.send("x".repeat(128 * 1024));
    expect(b.channel.aheadMs).toBe(aheadMs);
    for (let at = 2_400; at <= 6_400; at += 1_000) {
      expect(pace.gaveUp(at, undefined)).toBe(false);
      expect(pace.now(at)).toBeLessThan(input.deadline);
    }
    pace.heard(6_410, 90);
    expect(pace.gaveUp(6_411, undefined)).toBe(false);

    const waking = new RelayPace(new LinkQuality());
    waking.activate(true, 0);
    waking.woke(100);
    waking.settle(100, input);
    expect(waking.gaveUp(1_601, undefined)).toBe(true);
  });

  it("excludes later sibling writes and dials around an upload", async () => {
    const pool = new RelaySocketPool();
    const a = await use(pool, "a");
    socketAt(0).accept();
    const b = await use(pool, "b");
    a.channel.send("request");
    b.channel.send("x".repeat(128 * 1024));
    socketAt(0).bufferedAmount = 128 * 1024;
    expect(a.channel.bufferedAmount).toBe(0);
    expect(b.channel.bufferedAmount).toBe(128 * 1024);
    await use(pool, "c");
    expect(FakeSocket.instances).toHaveLength(2);
  });

  it("checks a recently used socket again on a different network", async () => {
    const pool = new RelaySocketPool();
    await use(pool, "a");
    socketAt(0).accept();
    relayLink.networkChanged();
    const next = use(pool, "b");
    await flush();
    expect(JSON.parse(socketAt(0).sent.at(-1) ?? "")).toMatchObject({ kind: "ping" });
    await vi.advanceTimersByTimeAsync(250);
    await next;
    expect(FakeSocket.instances).toHaveLength(2);
  });

  it("lets the second machine join a dial begun by the first handoff listener", async () => {
    const pool = new RelaySocketPool();
    const handoff = new Event("online");
    await vi.advanceTimersByTimeAsync(1_000);
    relayLink.networkChanged(handoff);
    const first = await use(pool, "a");
    relayLink.networkChanged(handoff);
    const second = await use(pool, "b");
    expect(mint).toHaveBeenCalledTimes(1);
    socketAt(0).accept();
    expect(first.seen.opens).toBe(1);
    expect(second.seen.opens).toBe(1);
  });

  it("keeps a sleeping computer's timeout local when the relay answers", async () => {
    const pool = new RelaySocketPool();
    const { channel } = await use(pool, "sleeping");
    const socket = socketAt(0);
    socket.accept();
    await vi.advanceTimersByTimeAsync(4_100);
    const trouble = vi.spyOn(relayLink, "noteTrouble");
    try {
      channel.distrust();
      channel.close();
      expect(socket.readyState).toBe(WebSocket.OPEN);
      socket.receive({ type: "pong" });
      await vi.advanceTimersByTimeAsync(300);
      expect(trouble).not.toHaveBeenCalled();
      await use(pool, "awake");
      expect(FakeSocket.instances).toHaveLength(1);
    } finally {
      trouble.mockRestore();
      pool.retire();
    }
  });

  it("does not immediately reuse a socket whose wake probe went unanswered", async () => {
    const pool = new RelaySocketPool();
    const a = await use(pool, "a");
    socketAt(0).accept();
    await vi.advanceTimersByTimeAsync(1_600);
    a.channel.distrust();
    a.channel.close();
    await use(pool, "b");
    expect(FakeSocket.instances).toHaveLength(2);
  });

  it("pings a quiet socket, and replaces one that does not answer", async () => {
    const pool = new RelaySocketPool();
    await use(pool, "a");
    socketAt(0).accept();
    await vi.advanceTimersByTimeAsync(5_000);

    const answered = use(pool, "b");
    await flush();
    expect(JSON.parse(socketAt(0).sent.at(-1) ?? "")).toMatchObject({ kind: "ping" });
    socketAt(0).receive({ type: "frame", frame: { conn_id: "", kind: "ping", payload: "" } });
    const second = await answered;
    expect(second.seen.opens).toBe(1);
    second.channel.close();
    expect(FakeSocket.instances).toHaveLength(1);

    await vi.advanceTimersByTimeAsync(5_000);
    const silent = use(pool, "c");
    await vi.advanceTimersByTimeAsync(250);
    await silent;
    expect(FakeSocket.instances).toHaveLength(2);
  });

  it("never puts a replacement on the socket it replaces", async () => {
    const pool = new RelaySocketPool();
    const old = await use(pool, "a");
    socketAt(0).accept();
    await use(pool, "b", old.channel);
    expect(FakeSocket.instances).toHaveLength(2);
  });

  it("tells every session how the socket closed", async () => {
    const pool = new RelaySocketPool();
    const users = [await use(pool, "a"), await use(pool, "b")];
    socketAt(0).accept();
    socketAt(0).drop(1012, "relay_restarting");
    expect(users.map(({ seen }) => seen.closes)).toEqual([[1012], [1012]]);
  });

  it("keeps receiving presence for the account while the socket is idle", async () => {
    const pool = new RelaySocketPool();
    const heard: boolean[] = [];
    const stop = onRelayPresence((presence) => heard.push(presence.online));
    const { channel } = await use(pool, "a");
    socketAt(0).accept();
    channel.close();
    for (const online of [false, true]) {
      socketAt(0).receive({ type: "presence", presence: { machine_id: "m", online } });
    }
    stop();
    expect(heard).toEqual([false, true]);
    await vi.advanceTimersByTimeAsync(IDLE_SOCKET_MS);
    expect(socketAt(0).readyState).toBe(FakeSocket.CLOSED);
  });

  it("closes immediately at sign-out and forwards no more account events", async () => {
    const pool = new RelaySocketPool();
    await use(pool, "a");
    socketAt(0).accept();
    pool.retire();
    expect(socketAt(0).readyState).toBe(FakeSocket.CLOSED);
    expect(socketAt(0).onmessage).toBeNull();
    await expect(pool.join("b", mint)).rejects.toThrow();
  });

  it("passes on why no socket could be dialed", async () => {
    const pool = new RelaySocketPool();
    const refused = new Error("signed out");
    mint.mockRejectedValueOnce(refused);
    await expect(pool.join("a", mint)).rejects.toBe(refused);
    await use(pool, "b");
    expect(FakeSocket.instances).toHaveLength(1);
  });
});
