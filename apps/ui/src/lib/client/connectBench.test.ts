import { describe, expect, it } from "vitest";
import type { ClientFrame, ResponseBody, ServerFrame } from "@/gen";
import { ReinClient } from "./client";
import type { Transport, TransportHandlers } from "./types";

const ENABLED = process.env.REIN_CONNECT_BENCH === "1";

function percentile(sorted: number[], pct: number): number {
  if (sorted.length === 0) return 0;
  const idx = Math.min(sorted.length - 1, Math.round((pct / 100) * (sorted.length - 1)));
  return sorted[idx] ?? 0;
}

function summarize(label: string, samples: number[]): void {
  const sorted = [...samples].sort((a, b) => a - b);
  const p50 = percentile(sorted, 50);
  const p95 = percentile(sorted, 95);
  const min = sorted[0] ?? 0;
  const max = sorted[sorted.length - 1] ?? 0;
  console.log(
    `BENCH ${label}: n=${sorted.length} p50=${p50.toFixed(2)}ms p95=${p95.toFixed(2)}ms min=${min.toFixed(2)}ms max=${max.toFixed(2)}ms`,
  );
}

/**
 * Simulates a daemon connection with ordered one-way wire latency (each frame
 * travels `oneWayMs` client->daemon and `oneWayMs` daemon->client, plus
 * TCP/WS open = 2 * oneWayMs). Strictly processes frames in arrival order,
 * matching `crates/rein-daemon/src/server.rs`.
 */
class DelayedMockTransport implements Transport {
  readonly kind = "mock" as const;
  private handlers: TransportHandlers | null = null;
  private closed = false;
  private helloDone = false;
  private chain = Promise.resolve();
  private timers = new Set<ReturnType<typeof setTimeout>>();

  constructor(private readonly oneWayMs: number) {}

  private schedule(ms: number, fn: () => void): void {
    const id = setTimeout(() => {
      this.timers.delete(id);
      if (!this.closed) fn();
    }, ms);
    this.timers.add(id);
  }

  connect(handlers: TransportHandlers): void {
    this.handlers = handlers;
    this.schedule(this.oneWayMs * 2, () => {
      this.handlers?.onOpen();
    });
  }

  send(data: string | ArrayBuffer | Uint8Array): void {
    if (typeof data !== "string" || this.closed) return;
    const frame = JSON.parse(data) as ClientFrame;
    // Queue per-frame with one-way client->daemon delay, preserving order.
    const arrivedAt = performance.now() + this.oneWayMs;
    this.chain = this.chain.then(async () => {
      const wait = Math.max(0, arrivedAt - performance.now());
      if (wait > 0) await new Promise((r) => this.schedule(wait, () => r(undefined)));
      if (this.closed) return;
      let body: ResponseBody;
      if (!this.helloDone && frame.body.type !== "hello") {
        const reply: ServerFrame = {
          kind: "response",
          id: frame.id,
          result: {
            Err: {
              code: "unauthorized",
              message: "the connection has not completed the Hello handshake",
              hint: null,
            },
          },
        };
        this.schedule(this.oneWayMs, () => {
          this.handlers?.onMessage(JSON.stringify(reply));
        });
        return;
      }
      if (frame.body.type === "hello") {
        this.helloDone = true;
        body = {
          type: "hello",
          protocol_version: 1,
          server_version: "2.7.0",
          device_id: "dev_bench",
          daemon_machine_id: null,
          local_host: "host_bench",
          hosts: [],
          daemon_timezone: "UTC",
          journal_id: "journal-bench-1",
          thread_watch: true,
        };
      } else if (frame.body.type === "subscribe") {
        body = { type: "subscribed", replay_through: 0 };
      } else if (frame.body.type === "list_threads") {
        body = { type: "threads", threads: [] };
      } else {
        body = { type: "hosts", hosts: [] };
      }
      const reply: ServerFrame = { kind: "response", id: frame.id, result: { Ok: body } };
      this.schedule(this.oneWayMs, () => {
        this.handlers?.onMessage(JSON.stringify(reply));
      });
    });
  }

  dropNow(): void {
    if (this.closed) return;
    this.closed = true;
    for (const id of this.timers) clearTimeout(id);
    this.timers.clear();
    this.handlers?.onClose({ code: 1006, reason: "socket dropped", wasClean: false });
  }

  close(): void {
    this.closed = true;
    for (const id of this.timers) clearTimeout(id);
    this.timers.clear();
  }
}

const EMPTY_FILTER = {
  tabs: [],
  host: null,
  harness: null,
  search: null,
  include_snoozed: false,
  include_children: false,
  include_side_chats: false,
};

describe.skipIf(!ENABLED)("ReinClient connect timing benchmark", () => {
  it("measures initial connect and socket-drop reconnect at 50ms one-way RTT", async () => {
    const runs = Number(process.env.REIN_BENCH_RUNS ?? "20");
    const oneWayMs = 50;

    // 1. Initial connect -> ready + first list_threads
    const initialSamples: number[] = [];
    for (let i = 0; i < runs; i += 1) {
      const t0 = performance.now();
      const client = new ReinClient({
        url: "ws://127.0.0.1:1/ws",
        transportFactory: () => new DelayedMockTransport(oneWayMs),
        device: {
          device_id: "dev_bench",
          name: "Bench",
          platform: "web",
          app_version: "2.7.0",
        },
      });
      client.seedCursor(
        new Promise((resolve) =>
          setTimeout(() => resolve({ journalId: "journal-bench-1", seq: 0 }), 5),
        ),
      );
      client.start();
      await Promise.all([
        new Promise<void>((resolve) => {
          client.onReady(() => resolve());
        }),
        client.request(
          { type: "list_threads", filter: EMPTY_FILTER },
          { pipelineAfterHello: true },
        ),
      ]);
      initialSamples.push(performance.now() - t0);
      client.stop();
    }
    summarize("TS_ReinClient_connect_oneway_50ms", initialSamples);
    expect(initialSamples.length).toBe(runs);

    // 2. Socket drop -> reconnect -> ready + list_threads (independent drops)
    const reconnectSamples: number[] = [];
    for (let i = 0; i < runs; i += 1) {
      const ref: { transport: DelayedMockTransport | null } = { transport: null };
      const client = new ReinClient({
        url: "ws://127.0.0.1:1/ws",
        transportFactory: () => {
          const next = new DelayedMockTransport(oneWayMs);
          ref.transport = next;
          return next;
        },
        device: {
          device_id: "dev_bench",
          name: "Bench",
          platform: "web",
          app_version: "2.7.0",
        },
      });
      let onNextReady: (() => void) | null = null;
      client.onReady(() => {
        onNextReady?.();
      });
      await new Promise<void>((resolve) => {
        onNextReady = resolve;
        client.start();
      });

      const t0 = performance.now();
      const readyAgain = new Promise<void>((resolve) => {
        onNextReady = resolve;
      });
      ref.transport?.dropNow();
      await Promise.all([
        readyAgain,
        client.request(
          { type: "list_threads", filter: EMPTY_FILTER },
          { pipelineAfterHello: true },
        ),
      ]);
      reconnectSamples.push(performance.now() - t0);
      client.stop();
    }
    summarize("TS_ReinClient_reconnect_drop_oneway_50ms", reconnectSamples);
    expect(reconnectSamples.length).toBe(runs);
  }, 60_000);
});
