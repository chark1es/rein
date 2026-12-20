import { describe, expect, it } from "vitest";

import type { ClientFrame, Event, ResponseBody, ServerFrame } from "@/gen";
import { ReinClient } from "./client";
import { DaemonClock, offsetFromSample } from "./daemonClock";
import type { ReadyInfo, Transport, TransportHandlers } from "./types";

const MINUTE = 60_000;

describe("offsetFromSample", () => {
  it("keeps the offset nearest 0 inside the round trip", () => {
    // Stamped inside the window: the clocks agree as far as anyone can tell.
    expect(
      offsetFromSample({ daemonNowMs: 1_050, requestedAtMs: 1_000, receivedAtMs: 1_100 }),
    ).toBe(0);
    // Ahead of the answer's arrival: the daemon runs at least that far ahead.
    expect(
      offsetFromSample({
        daemonNowMs: 1_100 + 5 * MINUTE,
        requestedAtMs: 1_000,
        receivedAtMs: 1_100,
      }),
    ).toBe(5 * MINUTE);
    // Behind the request: it runs at least that far behind.
    expect(
      offsetFromSample({
        daemonNowMs: 1_000 - 3 * MINUTE,
        requestedAtMs: 1_000,
        receivedAtMs: 1_100,
      }),
    ).toBe(-3 * MINUTE);
  });

  it("is unknown when the daemon did not say its clock", () => {
    expect(offsetFromSample({ daemonNowMs: undefined, requestedAtMs: 1, receivedAtMs: 2 })).toBe(
      null,
    );
    expect(offsetFromSample({ daemonNowMs: Number.NaN, requestedAtMs: 1, receivedAtMs: 2 })).toBe(
      null,
    );
  });
});

describe("DaemonClock", () => {
  it("moves this device's time onto the daemon's clock", () => {
    const clock = new DaemonClock();
    expect(clock.toDaemon(10_000)).toBe(10_000);
    clock.record({ daemonNowMs: 10_000 - 4 * MINUTE, requestedAtMs: 10_000, receivedAtMs: 10_000 });
    expect(clock.toDaemon(20_000)).toBe(20_000 - 4 * MINUTE);
  });

  it("raises a lagging offset when a daemon time arrives from its future", () => {
    // A WSL clock lagged 4 minutes at the hello, then caught up after the
    // host woke: a turn it starts now is stamped on the right time.
    const clock = new DaemonClock();
    clock.record({ daemonNowMs: 10_000 - 4 * MINUTE, requestedAtMs: 10_000, receivedAtMs: 10_000 });
    clock.observe(50_000, 50_000);
    expect(clock.offset).toBe(0);
    expect(clock.toDaemon(60_000)).toBe(60_000);
  });

  it("never lowers the offset from an older time", () => {
    const clock = new DaemonClock();
    clock.record({ daemonNowMs: 10_000 + MINUTE, requestedAtMs: 10_000, receivedAtMs: 10_000 });
    // A turn that started a while ago says nothing about the clock now.
    clock.observe(5_000, 20_000);
    expect(clock.offset).toBe(MINUTE);
  });

  it("leaves an older daemon's times on this device's clock", () => {
    // No hello reading: nothing to raise, so a stray stamp cannot invent one.
    const clock = new DaemonClock();
    clock.observe(10_000 + 9 * MINUTE, 10_000);
    expect(clock.offset).toBe(0);
    // A daemon that stops saying its clock (an older build after a rollback)
    // forgets the reading it gave before.
    clock.record({ daemonNowMs: 10_000 + MINUTE, requestedAtMs: 10_000, receivedAtMs: 10_000 });
    clock.record({ daemonNowMs: undefined, requestedAtMs: 20_000, receivedAtMs: 20_000 });
    expect(clock.offset).toBe(0);
  });
});

// ---------------------------------------------------------------------------
// Through a client
// ---------------------------------------------------------------------------

type Reply = (body: ResponseBody) => void;

class ClockTransport implements Transport {
  readonly kind = "mock" as const;
  handlers: TransportHandlers | null = null;
  readonly sent: ClientFrame[] = [];

  constructor(private readonly onSend: (frame: ClientFrame, reply: Reply) => void) {}

  connect(handlers: TransportHandlers): void {
    this.handlers = handlers;
    handlers.onOpen();
  }

  send(data: string | ArrayBuffer | Uint8Array): void {
    if (typeof data !== "string") return;
    const frame = JSON.parse(data) as ClientFrame;
    this.sent.push(frame);
    this.onSend(frame, (body) =>
      this.frame({ kind: "response", id: frame.id, result: { Ok: body } }),
    );
  }

  close(): void {}

  emit(seq: number, event: Event): void {
    this.frame({ kind: "event", seq, event } as ServerFrame);
  }

  frame(serverFrame: ServerFrame): void {
    this.handlers?.onMessage(JSON.stringify(serverFrame));
  }

  drop(): void {
    this.handlers?.onClose({ code: 1006, reason: "", wasClean: false });
  }
}

function hello(daemonNow: string | undefined): ResponseBody {
  return {
    type: "hello",
    protocol_version: 1,
    server_version: "test",
    device_id: "dev_test",
    daemon_machine_id: null,
    local_host: "host_test",
    hosts: [],
    daemon_timezone: "UTC",
    ...(daemonNow === undefined ? {} : { daemon_now: daemonNow }),
  };
}

function turnStarted(at: number): Event {
  return {
    type: "turn_started",
    thread_id: "t1",
    turn_id: "turn_1",
    started_at: new Date(at).toISOString(),
  };
}

/** A client whose daemon answers each hello with `skewMs()` added to this device's clock. */
function skewedClient(
  skewMs: () => number | undefined,
  onSubscribe?: (transport: ClockTransport, reply: Reply) => void,
) {
  const transports: ClockTransport[] = [];
  const client = new ReinClient({
    transportFactory: () => {
      const transport: ClockTransport = new ClockTransport((frame, reply) => {
        if (frame.body.type === "hello") {
          const skew = skewMs();
          reply(hello(skew === undefined ? undefined : new Date(Date.now() + skew).toISOString()));
        } else if (frame.body.type === "subscribe") {
          if (onSubscribe) onSubscribe(transport, reply);
          else reply({ type: "subscribed", replay_through: 0 });
        }
      });
      transports.push(transport);
      return transport;
    },
    reconnect: { baseMs: 1, jitter: 0, maxAttempts: 4 },
    transportLabel: "mock",
  });
  const ready = () =>
    new Promise<ReadyInfo>((resolve) => {
      const off = client.onReady((info) => {
        off();
        resolve(info);
      });
    });
  return { client, transports, ready };
}

/** Within a second: the round trip on a loaded test box. */
function near(actual: number, expected: number): void {
  expect(Math.abs(actual - expected)).toBeLessThan(1_000);
}

describe("ReinClient daemon clock", () => {
  it("compares on the daemon's clock from its hello", async () => {
    const { client, ready } = skewedClient(() => -6 * MINUTE);
    const first = ready();
    client.start();
    await first;
    const now = Date.now();
    near(client.toDaemonClock(now), now - 6 * MINUTE);
    client.stop();
  });

  it("stays on this device's clock for a daemon that does not say", async () => {
    const { client, ready } = skewedClient(() => undefined);
    const first = ready();
    client.start();
    await first;
    expect(client.toDaemonClock(123_456)).toBe(123_456);
    client.stop();
  });

  it("raises a lagging clock from a live turn start, never from a replayed one", async () => {
    // The hello found the daemon 10 minutes behind (a WSL clock before it
    // caught up); the second socket replays a turn start stamped later.
    let replay: ((transport: ClockTransport, reply: Reply) => void) | null = null;
    const { client, transports, ready } = skewedClient(
      () => -10 * MINUTE,
      (transport, reply) => {
        if (replay) replay(transport, reply);
        else reply({ type: "subscribed", replay_through: 0 });
      },
    );
    const first = ready();
    client.start();
    await first;
    transports[0]?.emit(1, turnStarted(Date.now() - 20 * MINUTE));
    near(client.toDaemonClock(Date.now()), Date.now() - 10 * MINUTE);

    replay = (transport, reply) => {
      // History: it may predate a correction, so it moves nothing.
      transport.emit(2, turnStarted(Date.now() + 3 * MINUTE));
      reply({ type: "subscribed", replay_through: 2 });
    };
    const second = ready();
    transports[0]?.drop();
    await second;
    near(client.toDaemonClock(Date.now()), Date.now() - 10 * MINUTE);

    // Live: the daemon's clock has caught up to at least this.
    transports[1]?.emit(3, turnStarted(Date.now()));
    near(client.toDaemonClock(Date.now()), Date.now());
    client.stop();
  });
});
