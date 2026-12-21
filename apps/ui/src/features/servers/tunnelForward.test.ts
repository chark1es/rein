import { afterEach, describe, expect, it, vi } from "vitest";
import type { LocalServersView, TunnelCloseReason } from "@/gen";
import { BinaryKind, decodeBinaryFrame, encodeBinaryFrame } from "@/lib/client/binary";
import type { ReinClient } from "@/lib/client/client";
import { ReinRequestError } from "@/lib/client/errors";
import { emitLocalServersFrame } from "@/lib/client/frames";
import type { ConnectionSnapshot } from "@/lib/client/types";
import {
  decodeForwardEvents,
  type ForwardBridge,
  type ForwardEvent,
  fromBase64,
  type SocksBridge,
  toBase64,
} from "@/lib/platform/portForward";
import {
  GONE_GRACE_MS,
  keepForBrowser,
  openForwardKeys,
  openPlan,
  RETIRE_MS,
  serverPreview,
  showForwardedPage,
} from "./openServer";
import { resetServersStore, watchedThreads } from "./serversStore";
import { linkFor, startForward, startSocks, type TunnelLink } from "./tunnelForward";

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

/** A shell forward the test drives: events are pushed, calls are recorded. */
function fakeBridge(listening: { port?: number; localhost?: boolean } = {}) {
  let deliver: ((events: ForwardEvent[]) => void) | null = null;
  const queued: ForwardEvent[][] = [];
  const calls: string[] = [];
  const writes: Array<{ conn: number; bytes: Uint8Array }> = [];
  /** The port each listen asked for. */
  const prefers: Array<number | undefined> = [];
  /** Credit calls held until the test lets them go. */
  const heldCredits: Array<() => void> = [];
  let holdCredits = false;
  const bridge: ForwardBridge = {
    listen: async (prefer) => {
      prefers.push(prefer);
      return {
        forward: 7,
        port: listening.port ?? 54321,
        ...(listening.localhost ? { localhost: true } : {}),
      };
    },
    next: () =>
      new Promise((resolve) => {
        const ready = queued.shift();
        if (ready) resolve(ready);
        else deliver = resolve;
      }),
    write: async (_forward, conn, bytes) => {
      writes.push({ conn, bytes });
    },
    credit: async (_forward, conn, total) => {
      calls.push(`credit ${conn} ${total}`);
      if (holdCredits) await new Promise<void>((resolve) => heldCredits.push(resolve));
    },
    eof: async (_forward, conn) => {
      calls.push(`eof ${conn}`);
    },
    close: async (_forward, conn) => {
      calls.push(`close ${conn}`);
    },
    stop: async (forward) => {
      calls.push(`stop ${forward}`);
    },
  };
  return {
    bridge,
    calls,
    writes,
    prefers,
    holdCredits: () => {
      holdCredits = true;
    },
    releaseCredits: () => {
      holdCredits = false;
      for (const done of heldCredits.splice(0)) done();
    },
    push(events: ForwardEvent[]) {
      if (deliver) {
        const resolve = deliver;
        deliver = null;
        resolve(events);
      } else {
        queued.push(events);
      }
    },
  };
}

/** A client's tunnel side the test drives. */
function fakeLink() {
  const sent: ReturnType<typeof decodeBinaryFrame>[] = [];
  const closedStreams: number[] = [];
  let binary: ((data: ArrayBuffer) => void) | null = null;
  let closed: ((streamId: number, reason: TunnelCloseReason) => void) | null = null;
  let down: (() => void) | null = null;
  let nextStream = 40;
  const link: TunnelLink = {
    open: vi.fn(async () => ++nextStream),
    close: (streamId) => closedStreams.push(streamId),
    send: (frame) => sent.push(decodeBinaryFrame(frame)),
    onBinary: (listener) => {
      binary = listener;
      return () => {
        binary = null;
      };
    },
    onClosed: (listener) => {
      closed = listener;
      return () => {
        closed = null;
      };
    },
    onDown: (listener) => {
      down = listener;
      return () => {
        down = null;
      };
    },
  };
  return {
    link,
    sent,
    closedStreams,
    fromDaemon(kind: number, streamId: number, seq: number, payload = new Uint8Array()) {
      const bytes = encodeBinaryFrame({
        kind: kind as 7 | 8,
        streamId,
        seq,
        payload,
      });
      binary?.(
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer,
      );
    },
    tunnelClosed: (streamId: number) => closed?.(streamId, { kind: "closed" }),
    goDown: () => down?.(),
  };
}

const bytes = (text: string) => new TextEncoder().encode(text);

describe("decodeForwardEvents", () => {
  it("reads every kind and drops a torn tail", () => {
    const raw = Uint8Array.from([
      1, 1, 0, 0, 0, 0, 0, 0, 0, 2, 1, 0, 0, 0, 2, 0, 0, 0, 104, 105, 3, 1, 0, 0, 0, 0, 0, 0, 0, 4,
      2, 0, 0, 0, 5, 0, 0, 0, 114, 101, 115, 101, 116, 2, 9, 0, 0, 0, 9, 0, 0, 0, 1,
    ]);
    expect(decodeForwardEvents(raw.buffer)).toEqual([
      { kind: "opened", conn: 1 },
      { kind: "data", conn: 1, bytes: bytes("hi") },
      { kind: "eof", conn: 1 },
      { kind: "closed", conn: 2, message: "reset" },
    ]);
  });

  it("reads a lost listener, and the same answer as base64 text", () => {
    const raw = Uint8Array.from([
      1, 3, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 0, 4, 0, 0, 0, 103, 111, 110, 101,
    ]);
    const expected = [
      { kind: "opened", conn: 3 },
      { kind: "lost", message: "gone" },
    ];
    expect(decodeForwardEvents(raw)).toEqual(expected);
    expect(decodeForwardEvents(toBase64(raw))).toEqual(expected);
    expect(fromBase64(toBase64(raw))).toEqual(raw);
  });
});

describe("decodeForwardEvents for SOCKS (ADR-216)", () => {
  it("reads a SOCKS request's port", () => {
    const raw = Uint8Array.from([6, 3, 0, 0, 0, 2, 0, 0, 0, 0x35, 0x14]);
    expect(decodeForwardEvents(raw)).toEqual([{ kind: "connect", conn: 3, port: 5173 }]);
    // A request without its two port bytes is not read as one.
    expect(decodeForwardEvents(Uint8Array.from([6, 3, 0, 0, 0, 1, 0, 0, 0, 0x35]))).toEqual([]);
  });
});

describe("startSocks (ADR-216)", () => {
  /** A SOCKS listener the test drives, logging answers among the link's frames. */
  function socksShell(log: string[]) {
    const shell = fakeBridge();
    const keys: string[] = [];
    const bridge: SocksBridge = {
      ...shell.bridge,
      socks: async (key) => {
        keys.push(key);
        return { forward: 9, port: 41000 };
      },
      answer: async (_forward, conn, granted) => {
        log.push(`answer ${conn} ${granted}`);
      },
    };
    return { ...shell, bridge, keys };
  }

  it("carries a page on one port and its API on another, and refuses an unlisted port", async () => {
    const log: string[] = [];
    const shell = socksShell(log);
    const daemon = fakeLink();
    const send = daemon.link.send;
    daemon.link.send = (frame) => {
      const decoded = decodeBinaryFrame(frame);
      log.push(`frame ${decoded?.kind} ${decoded?.streamId} ${decoded?.seq}`);
      send(frame);
    };
    const listed = new Set([5173, 8000]);
    const routes: number[] = [];
    await startSocks({
      bridge: shell.bridge,
      key: "computer:box",
      route: (port) => {
        routes.push(port);
        return listed.has(port) ? { link: daemon.link, threadId: "t1", port } : null;
      },
    });
    expect(shell.keys).toEqual(["computer:box"]);

    // The page on 5173 (its request already written), its API on 8000, and
    // a port nobody listed.
    shell.push([
      { kind: "connect", conn: 1, port: 5173 },
      { kind: "data", conn: 1, bytes: bytes("GET /") },
      { kind: "connect", conn: 2, port: 8000 },
      { kind: "connect", conn: 3, port: 22 },
    ]);
    for (let i = 0; i < 4; i += 1) await flush();
    expect(routes).toEqual([5173, 8000, 22]);
    expect(daemon.link.open).toHaveBeenCalledWith("t1", 5173);
    expect(daemon.link.open).toHaveBeenCalledWith("t1", 8000);
    expect(daemon.link.open).toHaveBeenCalledTimes(2);
    // Each request is granted once its tunnel is open, and only then does
    // the daemon hear its first ack; the page's held bytes follow it.
    expect(log[0]).toBe("answer 3 false");
    expect([...log].sort()).toEqual(
      [
        "answer 3 false",
        "answer 1 true",
        "answer 2 true",
        `frame ${BinaryKind.TunnelAck} 41 0`,
        `frame ${BinaryKind.TunnelData} 41 0`,
        `frame ${BinaryKind.TunnelAck} 42 0`,
      ].sort(),
    );
    const at = (entry: string) => log.indexOf(entry);
    expect(at("answer 1 true")).toBeLessThan(at(`frame ${BinaryKind.TunnelAck} 41 0`));
    expect(at(`frame ${BinaryKind.TunnelAck} 41 0`)).toBeLessThan(
      at(`frame ${BinaryKind.TunnelData} 41 0`),
    );
    expect(at("answer 2 true")).toBeLessThan(at(`frame ${BinaryKind.TunnelAck} 42 0`));
    const request = daemon.sent.find(
      (frame) => frame?.kind === BinaryKind.TunnelData && frame.streamId === 41,
    );
    expect(new TextDecoder().decode(request?.payload)).toBe("GET /");

    // Each server's answer reaches its own connection.
    daemon.fromDaemon(BinaryKind.TunnelData, 41, 0, bytes("page"));
    daemon.fromDaemon(BinaryKind.TunnelData, 42, 0, bytes("api"));
    await flush();
    expect(shell.writes).toEqual([
      { conn: 1, bytes: bytes("page") },
      { conn: 2, bytes: bytes("api") },
    ]);
  });

  it("refuses a request whose tunnel the computer refuses", async () => {
    const log: string[] = [];
    const shell = socksShell(log);
    const daemon = fakeLink();
    daemon.link.open = vi.fn(async () => {
      throw new ReinRequestError({ code: "forbidden", message: "not listed", hint: null });
    });
    await startSocks({
      bridge: shell.bridge,
      key: "agent:t9",
      route: (port) => ({ link: daemon.link, threadId: "t1", port }),
    });
    shell.push([{ kind: "connect", conn: 4, port: 5173 }]);
    for (let i = 0; i < 4; i += 1) await flush();
    expect(log).toEqual(["answer 4 false"]);
    expect(daemon.sent).toEqual([]);
  });

  it("closes a refused connection only once its refusal is written", async () => {
    const log: string[] = [];
    const shell = socksShell(log);
    let written = (): void => undefined;
    // The shell takes a while to write the reply.
    shell.bridge.answer = async (_forward, conn, granted) => {
      log.push(`answer ${conn} ${granted}`);
      await new Promise<void>((resolve) => {
        written = resolve;
      });
      log.push(`answered ${conn}`);
    };
    const close = shell.bridge.close;
    shell.bridge.close = async (forward, conn) => {
      log.push(`close ${conn}`);
      await close(forward, conn);
    };
    const daemon = fakeLink();
    daemon.link.open = vi.fn(async () => {
      throw new ReinRequestError({ code: "forbidden", message: "not listed", hint: null });
    });
    await startSocks({
      bridge: shell.bridge,
      key: "computer:box",
      route: (port) => ({ link: daemon.link, threadId: "t1", port }),
    });
    shell.push([{ kind: "connect", conn: 5, port: 5173 }]);
    for (let i = 0; i < 4; i += 1) await flush();
    // Nothing closes the socket while the reply is on its way.
    expect(log).toEqual(["answer 5 false"]);
    written();
    for (let i = 0; i < 4; i += 1) await flush();
    expect(log).toEqual(["answer 5 false", "answered 5", "close 5"]);
  });

  it("stops a lost listener and says so, so its key gets a new one", async () => {
    const shell = socksShell([]);
    const lost = vi.fn();
    await startSocks({
      bridge: shell.bridge,
      key: "computer:box",
      route: () => null,
      onLost: lost,
    });
    shell.push([{ kind: "lost", message: "gone" }]);
    for (let i = 0; i < 4; i += 1) await flush();
    expect(lost).toHaveBeenCalledTimes(1);
    expect(shell.calls).toContain("stop 9");
  });
});

describe("openPlan", () => {
  const view = (patch: Partial<LocalServersView> = {}) =>
    ({ discovery: "on", tunnel: "available", ...patch }) as LocalServersView;
  const bridge = fakeBridge().bridge;
  const base = { sameComputer: false, demo: false, hosted: false, bridge };

  it("opens localhost on the same computer and a forward elsewhere", () => {
    expect(openPlan({ ...base, view: view(), sameComputer: true }).kind).toBe("local");
    expect(openPlan({ ...base, view: view() }).kind).toBe("tunnel");
  });

  it("says why a server cannot open", () => {
    const reason = (plan: ReturnType<typeof openPlan>) =>
      plan.kind === "blocked" ? plan.reason : plan.kind;
    expect(reason(openPlan({ ...base, view: view(), hosted: true }))).toBe("hosted");
    expect(reason(openPlan({ ...base, view: view(), bridge: null }))).toBe("noShell");
    expect(reason(openPlan({ ...base, view: view({ tunnel: "turned_off" }) }))).toBe("turnedOff");
    expect(reason(openPlan({ ...base, view: view({ tunnel: "not_permitted" }) }))).toBe(
      "notPermitted",
    );
    expect(reason(openPlan({ ...base, view: view({ discovery: "off_by_environment" }) }))).toBe(
      "discoveryOff",
    );
    // The same computer needs no tunnel, so its setting does not matter.
    expect(
      reason(openPlan({ ...base, view: view({ tunnel: "turned_off" }), sameComputer: true })),
    ).toBe("local");
  });

  it("forwards a WSL distro's servers, whose localhost is not this device's", () => {
    const wsl = { ...base, sameComputer: true, sharesLoopback: false };
    expect(openPlan({ ...wsl, view: view() }).kind).toBe("tunnel");
    // Without the tunnel, this device's localhost relay, as before.
    expect(openPlan({ ...wsl, view: view({ tunnel: "turned_off" }) }).kind).toBe("local");
    expect(openPlan({ ...wsl, view: view(), bridge: null }).kind).toBe("local");
  });
});

describe("startForward", () => {
  it("opens a tunnel per connection, holds early bytes, and carries both ways with credit", async () => {
    const shell = fakeBridge();
    const daemon = fakeLink();
    const forward = await startForward({
      link: daemon.link,
      bridge: shell.bridge,
      threadId: "t1",
      port: 5173,
    });
    expect(forward.localPort).toBe(54321);

    // The page connects and writes before the tunnel is open.
    shell.push([
      { kind: "opened", conn: 1 },
      { kind: "data", conn: 1, bytes: bytes("GET /") },
    ]);
    await flush();
    await flush();
    expect(daemon.link.open).toHaveBeenCalledWith("t1", 5173);
    // The first ack (0), then the held request.
    expect(daemon.sent.map((frame) => [frame?.kind, frame?.streamId, frame?.seq])).toEqual([
      [BinaryKind.TunnelAck, 41, 0],
      [BinaryKind.TunnelData, 41, 0],
    ]);
    expect(new TextDecoder().decode(daemon.sent[1]?.payload)).toBe("GET /");

    // The server answers: written to the page, then acknowledged.
    daemon.fromDaemon(BinaryKind.TunnelData, 41, 0, bytes("HTTP/1.1 200"));
    await flush();
    expect(shell.writes).toEqual([{ conn: 1, bytes: bytes("HTTP/1.1 200") }]);
    expect(daemon.sent.at(-1)).toMatchObject({ kind: BinaryKind.TunnelAck, seq: 12 });

    // The daemon's ack of page bytes becomes the shell's credit.
    daemon.fromDaemon(BinaryKind.TunnelAck, 41, 5);
    await flush();
    expect(shell.calls).toContain("credit 1 5");

    // The server's EOF reaches the page; the tunnel's close ends the socket.
    daemon.fromDaemon(BinaryKind.TunnelData, 41, 12);
    await flush();
    expect(shell.calls).toContain("eof 1");
    daemon.tunnelClosed(41);
    await flush();
    expect(shell.calls).toContain("close 1");
    expect(forward.connections()).toBe(0);

    forward.stop();
    expect(shell.calls).toContain("stop 7");
  });

  it("closes the page's sockets when the connection drops, and the tunnel when the page closes", async () => {
    const shell = fakeBridge();
    const daemon = fakeLink();
    const forward = await startForward({
      link: daemon.link,
      bridge: shell.bridge,
      threadId: "t1",
      port: 5173,
    });
    shell.push([
      { kind: "opened", conn: 1 },
      { kind: "opened", conn: 2 },
    ]);
    await flush();
    await flush();
    expect(forward.connections()).toBe(2);
    shell.push([{ kind: "closed", conn: 1, message: null }]);
    await flush();
    expect(daemon.closedStreams).toEqual([41]);
    daemon.goDown();
    expect(shell.calls).toContain("close 2");
    expect(forward.connections()).toBe(0);
    forward.stop();
  });

  it("asks for the server's port and loads at localhost when the shell checked IPv6", async () => {
    const shell = fakeBridge({ port: 5173, localhost: true });
    const daemon = fakeLink();
    const forward = await startForward({
      link: daemon.link,
      bridge: shell.bridge,
      threadId: "t1",
      port: 5173,
    });
    expect(shell.prefers).toEqual([5173]);
    expect(forward.origin).toBe("http://localhost:5173");
    forward.stop();
    // An older shell says nothing: the explicit IPv4 address, as before.
    const old = fakeBridge();
    const before = await startForward({
      link: daemon.link,
      bridge: old.bridge,
      threadId: "t1",
      port: 5173,
      prefer: 6000,
    });
    expect(old.prefers).toEqual([6000]);
    expect(before.origin).toBe("http://127.0.0.1:54321");
    before.stop();
  });

  it("stops itself and says so when the shell's listener is lost", async () => {
    const shell = fakeBridge();
    const daemon = fakeLink();
    const onLost = vi.fn();
    const forward = await startForward({
      link: daemon.link,
      bridge: shell.bridge,
      threadId: "t1",
      port: 5173,
      onLost,
    });
    shell.push([{ kind: "opened", conn: 1 }]);
    await flush();
    await flush();
    shell.push([{ kind: "lost", message: "gone" }]);
    await flush();
    expect(onLost).toHaveBeenCalledOnce();
    expect(shell.calls).toContain("stop 7");
    expect(forward.connections()).toBe(0);
  });

  it("acknowledges a burst of writes once, and keeps one credit call in flight", async () => {
    const shell = fakeBridge();
    const daemon = fakeLink();
    const forward = await startForward({
      link: daemon.link,
      bridge: shell.bridge,
      threadId: "t1",
      port: 5173,
    });
    shell.push([{ kind: "opened", conn: 1 }]);
    await flush();
    await flush();
    const acks = () =>
      daemon.sent
        .filter((frame) => frame?.kind === BinaryKind.TunnelAck)
        .map((frame) => frame?.seq);
    expect(acks()).toEqual([0]);
    // Three chunks arrive together: one ack covers them.
    daemon.fromDaemon(BinaryKind.TunnelData, 41, 0, bytes("aaaa"));
    daemon.fromDaemon(BinaryKind.TunnelData, 41, 4, bytes("bbbb"));
    daemon.fromDaemon(BinaryKind.TunnelData, 41, 8, bytes("cc"));
    await flush();
    await flush();
    expect(shell.writes).toHaveLength(3);
    expect(acks()).toEqual([0, 10]);
    // The daemon's acks while a credit call is out: only the newest follows.
    shell.holdCredits();
    daemon.fromDaemon(BinaryKind.TunnelAck, 41, 5);
    daemon.fromDaemon(BinaryKind.TunnelAck, 41, 9);
    daemon.fromDaemon(BinaryKind.TunnelAck, 41, 12);
    await flush();
    expect(shell.calls.filter((call) => call.startsWith("credit"))).toEqual(["credit 1 5"]);
    shell.releaseCredits();
    await flush();
    await flush();
    expect(shell.calls.filter((call) => call.startsWith("credit"))).toEqual([
      "credit 1 5",
      "credit 1 12",
    ]);
    forward.stop();
  });

  it("drops a connection whose tunnel is refused", async () => {
    const shell = fakeBridge();
    const daemon = fakeLink();
    vi.mocked(daemon.link.open).mockRejectedValueOnce(new Error("refused"));
    const forward = await startForward({
      link: daemon.link,
      bridge: shell.bridge,
      threadId: "t1",
      port: 5173,
    });
    shell.push([{ kind: "opened", conn: 1 }]);
    await flush();
    await flush();
    expect(shell.calls).toContain("close 1");
    expect(daemon.sent).toEqual([]);
    forward.stop();
  });
});

/**
 * A client as the tunnel and the forward registry use it: answers
 * `open_tunnel` with the next stream id, and lets the test drive its status,
 * session end, tunnel closes, stop and incoming frames.
 */
function fakeClient() {
  const listeners = {
    binary: new Set<(data: ArrayBuffer) => void>(),
    closed: new Set<(closed: { streamId: number; reason: TunnelCloseReason }) => void>(),
    status: new Set<(snapshot: ConnectionSnapshot) => void>(),
    sessionEnd: new Set<() => void>(),
    stop: new Set<() => void>(),
    ready: new Set<() => void>(),
  };
  const on =
    <T>(set: Set<T>) =>
    (listener: T) => {
      set.add(listener);
      return () => set.delete(listener);
    };
  let nextStream = 60;
  const sent: ReturnType<typeof decodeBinaryFrame>[] = [];
  const requests: unknown[] = [];
  const refuse = { next: null as ReinRequestError | null };
  /** What the computer lists for each thread, and whether it may tunnel. */
  const listing = {
    ports: [5173, 3000] as number[],
    tunnel: "available" as LocalServersView["tunnel"],
  };
  const viewOf = (threadId: string): LocalServersView => ({
    thread_id: threadId,
    servers: listing.ports.map((port) => ({
      port,
      all_interfaces: false,
      process_name: "node",
      pid: 42,
      source: { kind: "agent" as const },
    })),
    discovery: "on",
    tunnel: listing.tunnel,
  });
  const client = {
    localServers: true,
    request: vi.fn(async (body: { request: { type: string; thread_id?: string | null } }) => {
      requests.push(body);
      if (body.request.type === "watch" && body.request.thread_id) {
        return { type: "local_servers", view: viewOf(body.request.thread_id) };
      }
      if (body.request.type !== "open_tunnel") return { type: "ack" };
      const error = refuse.next;
      refuse.next = null;
      if (error) throw error;
      return { type: "tunnel_opened", stream_id: ++nextStream };
    }),
    sendBinary: (frame: Uint8Array) => sent.push(decodeBinaryFrame(frame)),
    onBinary: on(listeners.binary),
    onTunnelClosed: on(listeners.closed),
    onStatus: on(listeners.status),
    onSessionEnd: on(listeners.sessionEnd),
    onStop: on(listeners.stop),
    onReady: on(listeners.ready),
    getSnapshot: () => ({ status: "online" }),
  };
  return {
    client: client as unknown as ReinClient,
    sent,
    requests,
    refuse,
    listing,
    /** The computer pushes its current list of `threadId`. */
    push(threadId = "t1") {
      emitLocalServersFrame(client, viewOf(threadId));
    },
    /** What the client asked about lists, as `watch t1` / `unwatch t1`. */
    watches: () =>
      (requests as Array<{ request: { type: string; thread_id?: string | null } }>)
        .map((body) => body.request)
        .filter((request) => request.type === "watch" || request.type === "unwatch")
        .map((request) => `${request.type} ${request.thread_id ?? "-"}`),
    status(status: string) {
      for (const listener of [...listeners.status]) {
        listener({ status } as unknown as ConnectionSnapshot);
      }
    },
    endSession: () => {
      for (const listener of [...listeners.sessionEnd]) listener();
    },
    stop: () => {
      for (const listener of [...listeners.stop]) listener();
    },
    tunnelClosed(streamId: number, reason: TunnelCloseReason) {
      for (const listener of [...listeners.closed]) listener({ streamId, reason });
    },
    fromDaemon(kind: number, streamId: number, seq: number, payload = new Uint8Array()) {
      const bytes = encodeBinaryFrame({ kind: kind as 7 | 8, streamId, seq, payload });
      const buffer = bytes.buffer.slice(
        bytes.byteOffset,
        bytes.byteOffset + bytes.byteLength,
      ) as ArrayBuffer;
      for (const listener of [...listeners.binary]) listener(buffer);
    },
  };
}

const forbidden = () =>
  new ReinRequestError({
    code: "forbidden",
    message: "port 5173 is not a server this thread started",
    hint: null,
  } as unknown as ConstructorParameters<typeof ReinRequestError>[0]);

describe("a forward across a degraded path", () => {
  it("keeps the page's socket and tunnel through degraded, and drops both when the session ends", async () => {
    const shell = fakeBridge();
    const daemon = fakeClient();
    const forward = await startForward({
      link: linkFor(daemon.client),
      bridge: shell.bridge,
      threadId: "t1",
      port: 5173,
    });
    // A page's WebSocket: open, and in use.
    shell.push([{ kind: "opened", conn: 1 }]);
    await flush();
    await flush();
    expect(forward.connections()).toBe(1);

    // The path degrades and comes back on the same encrypted session.
    daemon.status("degraded");
    daemon.status("online");
    expect(forward.connections()).toBe(1);
    expect(shell.calls).not.toContain("close 1");
    // The socket still carries the server's bytes, and acknowledges them.
    daemon.fromDaemon(BinaryKind.TunnelData, 61, 0, bytes("hmr"));
    await flush();
    expect(shell.writes).toEqual([{ conn: 1, bytes: bytes("hmr") }]);
    expect(daemon.sent.at(-1)).toMatchObject({ kind: BinaryKind.TunnelAck, seq: 3 });

    // The session itself ends: the daemon's streams are gone with it, so
    // the page's socket closes here too.
    daemon.endSession();
    expect(shell.calls).toContain("close 1");
    expect(forward.connections()).toBe(0);
    forward.stop();
  });
});

describe("forward lifetime", () => {
  // Timers drive the grace and retire waits; promises settle on a zero step.
  const settle = () => vi.advanceTimersByTimeAsync(0);

  afterEach(() => {
    resetServersStore();
    vi.useRealTimers();
  });

  async function opened(
    daemon: ReturnType<typeof fakeClient>,
    port = 5173,
    where: "here" | "browser" = "browser",
  ) {
    const shell = fakeBridge();
    const preview = serverPreview(
      daemon.client,
      "t1",
      { port },
      { kind: "tunnel", bridge: shell.bridge },
      where,
    );
    await settle();
    expect((await preview).via).toBe("tunnel");
    await settle();
    return shell;
  }

  it("keeps a forward whose server drops out of one push and comes back", async () => {
    vi.useFakeTimers();
    const daemon = fakeClient();
    const shell = await opened(daemon);
    // The forward follows its own thread, with no panel open.
    expect(daemon.watches()).toEqual(["watch t1"]);
    // The server restarts on save: one scan misses it, the next sees it.
    daemon.listing.ports = [3000];
    daemon.push();
    await vi.advanceTimersByTimeAsync(GONE_GRACE_MS / 2);
    daemon.listing.ports = [5173, 3000];
    daemon.push();
    await vi.advanceTimersByTimeAsync(GONE_GRACE_MS * 2);
    expect(shell.calls).not.toContain("stop 7");
    expect(openForwardKeys(daemon.client)).toEqual(["t1|5173"]);
    // And it still serves: a new page connection gets a tunnel.
    shell.push([{ kind: "opened", conn: 1 }]);
    await settle();
    expect(daemon.sent.at(-1)).toMatchObject({ kind: BinaryKind.TunnelAck, seq: 0 });
    daemon.stop();
  });

  it("keeps a forward through one refused open while its server restarts", async () => {
    vi.useFakeTimers();
    const daemon = fakeClient();
    const shell = await opened(daemon);
    // The page's live-reload client reconnects in the gap and is refused.
    daemon.refuse.next = forbidden();
    shell.push([{ kind: "opened", conn: 1 }]);
    await settle();
    expect(shell.calls).toContain("close 1");
    await vi.advanceTimersByTimeAsync(GONE_GRACE_MS * 2);
    // The list never lost it: the forward stays.
    expect(shell.calls).not.toContain("stop 7");
    expect(openForwardKeys(daemon.client)).toEqual(["t1|5173"]);
    daemon.stop();
  });

  it("stops a forward whose server stays gone past the grace, with no panel or stream", async () => {
    vi.useFakeTimers();
    const daemon = fakeClient();
    const gone = await opened(daemon, 5173);
    const kept = await opened(daemon, 3000);
    expect(openForwardKeys(daemon.client).sort()).toEqual(["t1|3000", "t1|5173"]);
    daemon.listing.ports = [3000];
    daemon.push();
    await vi.advanceTimersByTimeAsync(GONE_GRACE_MS - 100);
    expect(gone.calls).not.toContain("stop 7");
    await vi.advanceTimersByTimeAsync(200);
    expect(gone.calls).toContain("stop 7");
    expect(kept.calls).not.toContain("stop 7");
    expect(openForwardKeys(daemon.client)).toEqual(["t1|3000"]);
    // The last forward goes when the tunnel is turned off, at once, and the
    // thread is unwatched once nothing follows it.
    daemon.listing.tunnel = "turned_off";
    daemon.push();
    await settle();
    expect(kept.calls).toContain("stop 7");
    await vi.advanceTimersByTimeAsync(300);
    expect(watchedThreads(daemon.client)).toEqual([]);
    expect(daemon.watches()).toEqual(["watch t1", "unwatch t1"]);
  });

  it("stops a refused forward whose server is gone once the grace ends", async () => {
    vi.useFakeTimers();
    const daemon = fakeClient();
    const shell = await opened(daemon);
    daemon.listing.ports = [];
    daemon.refuse.next = forbidden();
    shell.push([{ kind: "opened", conn: 1 }]);
    await settle();
    // The refusal alone does not stop it.
    expect(shell.calls).not.toContain("stop 7");
    daemon.push();
    await vi.advanceTimersByTimeAsync(GONE_GRACE_MS + 100);
    expect(shell.calls).toContain("stop 7");
  });

  it("retires an in-app forward once no view shows its page", async () => {
    vi.useFakeTimers();
    const daemon = fakeClient();
    const shell = await opened(daemon, 5173, "here");
    // The panel shows the page, then the phone sheet closes.
    const release = showForwardedPage(daemon.client, "t1", 5173);
    await vi.advanceTimersByTimeAsync(RETIRE_MS * 2);
    expect(shell.calls).not.toContain("stop 7");
    release();
    await vi.advanceTimersByTimeAsync(RETIRE_MS + 100);
    expect(shell.calls).toContain("stop 7");
    expect(openForwardKeys(daemon.client)).toEqual([]);
    await vi.advanceTimersByTimeAsync(300);
    expect(watchedThreads(daemon.client)).toEqual([]);
  });

  it("keeps a forward handed to the system browser without a view", async () => {
    vi.useFakeTimers();
    const daemon = fakeClient();
    const shell = await opened(daemon, 5173, "here");
    const release = showForwardedPage(daemon.client, "t1", 5173);
    keepForBrowser(daemon.client, "t1", 5173);
    release();
    await vi.advanceTimersByTimeAsync(RETIRE_MS * 4);
    expect(shell.calls).not.toContain("stop 7");
    expect(openForwardKeys(daemon.client)).toEqual(["t1|5173"]);
    daemon.stop();
    await settle();
    expect(shell.calls).toContain("stop 7");
  });

  it("asks for the port a forward had when it is made again", async () => {
    vi.useFakeTimers();
    const daemon = fakeClient();
    const first = await opened(daemon);
    expect(first.prefers).toEqual([5173]);
    daemon.listing.ports = [];
    daemon.push();
    await vi.advanceTimersByTimeAsync(GONE_GRACE_MS + 100);
    expect(first.calls).toContain("stop 7");
    daemon.listing.ports = [5173];
    // The server's port was taken here, so the first forward got 54321;
    // the next one asks for 54321 again, keeping the page's origin.
    const again = await opened(daemon);
    expect(again.prefers).toEqual([54321]);
    daemon.stop();
  });

  it("starts a stopped forward again on the next open, as Reload does", async () => {
    vi.useFakeTimers();
    const daemon = fakeClient();
    const first = await opened(daemon);
    // A restart longer than the grace stops the forward.
    daemon.listing.ports = [];
    daemon.push();
    await vi.advanceTimersByTimeAsync(GONE_GRACE_MS + 100);
    expect(first.calls).toContain("stop 7");
    // The server is back; opening again gives a live forward.
    daemon.listing.ports = [5173];
    const again = await opened(daemon);
    expect(openForwardKeys(daemon.client)).toEqual(["t1|5173"]);
    again.push([{ kind: "opened", conn: 1 }]);
    await settle();
    expect(daemon.sent.at(-1)).toMatchObject({ kind: BinaryKind.TunnelAck, seq: 0 });
    daemon.stop();
  });

  it("keeps a shown page's view across a turned-off tunnel, so its next forward stays", async () => {
    vi.useFakeTimers();
    const daemon = fakeClient();
    const first = await opened(daemon, 5173, "here");
    const release = showForwardedPage(daemon.client, "t1", 5173);
    // The host turns the tunnel off while the page's live-reload socket is
    // open, then on again; the page is still on screen.
    daemon.tunnelClosed(61, { kind: "turned_off" });
    await settle();
    expect(first.calls).toContain("stop 7");
    expect(openForwardKeys(daemon.client)).toEqual([]);
    // Reload (or the page itself) opens a forward again: it is kept while
    // the page shows, and it serves.
    const again = await opened(daemon, 5173, "here");
    await vi.advanceTimersByTimeAsync(RETIRE_MS * 3);
    expect(again.calls).not.toContain("stop 7");
    expect(openForwardKeys(daemon.client)).toEqual(["t1|5173"]);
    again.push([{ kind: "opened", conn: 1 }]);
    await settle();
    expect(daemon.sent.at(-1)).toMatchObject({ kind: BinaryKind.TunnelAck, seq: 0 });
    // Once the page goes, the forward retires.
    release();
    await vi.advanceTimersByTimeAsync(RETIRE_MS + 100);
    expect(again.calls).toContain("stop 7");
    daemon.stop();
  });

  it("stops every forward when a tunnel closes as turned off, and when the client stops", async () => {
    vi.useFakeTimers();
    const daemon = fakeClient();
    const shell = await opened(daemon);
    daemon.tunnelClosed(61, { kind: "turned_off" });
    await settle();
    expect(shell.calls).toContain("stop 7");
    expect(openForwardKeys(daemon.client)).toEqual([]);

    const again = await opened(daemon);
    expect(openForwardKeys(daemon.client)).toEqual(["t1|5173"]);
    daemon.stop();
    await settle();
    expect(again.calls).toContain("stop 7");
    expect(openForwardKeys(daemon.client)).toEqual([]);
  });
});
