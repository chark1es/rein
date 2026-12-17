import { afterEach, describe, expect, it, vi } from "vitest";
import type { ClientFrame, ResponseBody, ServerFrame, ThreadSummary } from "@/gen";
import { ReinClient } from "@/lib/client/client";
import type { Transport, TransportHandlers } from "@/lib/client/types";

class OrderedTestTransport implements Transport {
  readonly kind = "mock" as const;
  handlers: TransportHandlers | null = null;
  sent: ClientFrame[] = [];
  closed = false;

  constructor(
    private readonly onSend?: (frame: ClientFrame, transport: OrderedTestTransport) => void,
  ) {}

  connect(handlers: TransportHandlers): void {
    this.handlers = handlers;
    queueMicrotask(() => {
      if (!this.closed) this.handlers?.onOpen();
    });
  }

  send(data: string | ArrayBuffer | Uint8Array): void {
    if (typeof data !== "string") return;
    const frame = JSON.parse(data) as ClientFrame;
    this.sent.push(frame);
    this.onSend?.(frame, this);
  }

  deliver(frame: ServerFrame): void {
    this.handlers?.onMessage(JSON.stringify(frame));
  }

  reply(id: number, body: ResponseBody): void {
    this.deliver({ kind: "response", id, result: { Ok: body } });
  }

  drop(code = 1006, reason = "network drop"): void {
    this.closed = true;
    this.handlers?.onClose({ code, reason, wasClean: false });
  }

  close(): void {
    this.closed = true;
  }
}

function sampleThread(id: string, title: string): ThreadSummary {
  return {
    thread_id: id,
    title,
    tab: "inbox",
    host_id: "host_local",
    host_name: "local",
    harness: "claude",
    model: "claude-sonnet-4-6",
    workspace: "/tmp/repo",
    status: "idle",
    unread: false,
    updated_at: "2026-12-17T00:00:00Z",
    created_at: "2026-12-17T00:00:00Z",
    pinned: false,
    snoozed_until: null,
    waiting_on: null,
    archived: false,
    worktree_branch: null,
    parent_thread_id: null,
    child_count: 0,
    queued_count: 0,
    side_chat_count: 0,
    side_chat_of: null,
    order_key: null,
    group_id: null,
    active_placement: null,
  } as unknown as ThreadSummary;
}

const settle = async (ticks = 8) => {
  for (let i = 0; i < ticks; i += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
};

describe("appStore production connect pipelining and replay ordering (ADR-178)", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.resetModules();
  });

  it("pipelines hello, subscribe, and list_threads in one flight on cold start and preserves replay order", async () => {
    const transports: OrderedTestTransport[] = [];
    const held: Array<() => void> = [];
    const client = new ReinClient({
      url: "ws://127.0.0.1:47800/ws",
      reconnect: { baseMs: 1, maxMs: 5, jitter: 0, maxAttempts: 5 },
      transportFactory: () => {
        const transport = new OrderedTestTransport((frame, current) => {
          const isFirst = transports.length === 1;
          if (isFirst) {
            held.push(() => {
              if (frame.body.type === "hello") {
                current.reply(frame.id, {
                  type: "hello",
                  protocol_version: 1,
                  server_version: "2.8.0",
                  device_id: "dev_1",
                  daemon_machine_id: "m_1",
                  daemon_boot_id: "boot_1",
                  local_host: "host_local",
                  hosts: [],
                  daemon_timezone: "UTC",
                  journal_id: "jrn_1",
                  thread_watch: true,
                });
              } else if (frame.body.type === "subscribe") {
                current.reply(frame.id, {
                  type: "subscribed",
                  replay_through: 10,
                  snapshot_required: false,
                });
              } else if (frame.body.type === "list_threads") {
                current.reply(frame.id, {
                  type: "threads",
                  threads: [sampleThread("thr_1", "Initial title")],
                });
              }
            });
          } else if (frame.body.type === "hello") {
            current.reply(frame.id, {
              type: "hello",
              protocol_version: 1,
              server_version: "2.8.0",
              device_id: "dev_1",
              daemon_machine_id: "m_1",
              daemon_boot_id: transports.length === 3 ? "boot_2" : "boot_1",
              local_host: "host_local",
              hosts: [],
              daemon_timezone: "UTC",
              journal_id: "jrn_1",
              thread_watch: true,
            });
          } else if (frame.body.type === "subscribe") {
            if (transports.length === 3) {
              held.push(() =>
                current.reply(frame.id, {
                  type: "subscribed",
                  replay_through: 12,
                  snapshot_required: false,
                }),
              );
              return;
            }
            // Replay seq 12 before Subscribed so warm resume folds the gap.
            current.deliver({
              kind: "event",
              seq: 12,
              event: {
                type: "thread_upserted",
                ...sampleThread("thr_1", "After drop"),
              },
            });
            current.reply(frame.id, {
              type: "subscribed",
              replay_through: 12,
              snapshot_required: false,
            });
          }
        });
        transports.push(transport);
        return transport;
      },
    });

    vi.doMock("@/lib/client/config", () => ({
      createClientFromEnv: () => client,
      readBootConfig: () => ({
        url: "ws://127.0.0.1:47800/ws",
        token: null,
        remote: false,
        secure: false,
        localSecure: false,
        mock: false,
        pairing: null,
      }),
    }));

    const store = await import("./appStore");
    store.startConnection();
    await settle();

    // Cold start sent hello, subscribe (with thread_ids from appStore's
    // followThreads provider), and list_threads in ONE flight before any reply.
    expect(transports[0]?.sent.map((frame) => frame.body.type)).toEqual([
      "hello",
      "subscribe",
      "list_threads",
    ]);
    expect(transports[0]?.sent[1]?.body).toMatchObject({
      type: "subscribe",
      since_seq: null,
      thread_ids: [],
    });

    for (const answer of held) answer();
    await settle();

    // Only one list_threads RPC was ever sent on cold start.
    expect(transports[0]?.sent.filter((frame) => frame.body.type === "list_threads")).toHaveLength(
      1,
    );
    expect(store.getState().threads.thr_1?.title).toBe("Initial title");

    // A live event arriving after Threads folds cleanly on top of the list.
    transports[0]?.deliver({
      kind: "event",
      seq: 11,
      event: {
        type: "thread_upserted",
        ...sampleThread("thr_1", "Live update"),
      },
    });
    await new Promise((resolve) => setTimeout(resolve, 40));
    await settle();
    expect(store.getState().threads.thr_1?.title).toBe("Live update");

    // Warm socket drop: pipelines hello + subscribe(since_seq: 11) in one
    // flight, skips list_threads (ADR-114), and folds the replayed gap event.
    transports[0]?.drop();
    await new Promise((resolve) => setTimeout(resolve, 60));
    await settle();

    expect(transports).toHaveLength(2);
    expect(transports[1]?.sent.slice(0, 2).map((frame) => frame.body.type)).toEqual([
      "hello",
      "subscribe",
    ]);
    expect(transports[1]?.sent.filter((frame) => frame.body.type === "list_threads")).toHaveLength(
      0,
    );
    expect(transports[1]?.sent[1]?.body).toMatchObject({
      type: "subscribe",
      since_seq: 11,
      thread_ids: [],
    });
    expect(store.getState().threads.thr_1?.title).toBe("After drop");

    // On a changed boot id the warm list survives until Hello. Match the
    // two flights measured in connect_timing's daemon restart benchmark.
    held.length = 0;
    transports[1]?.drop();
    await vi.waitFor(() => expect(held).toHaveLength(1));
    await settle();
    const restartRequests = () => transports[2]?.sent.map((frame) => frame.body.type);
    expect(restartRequests()).toEqual(["hello", "subscribe"]);
    held[0]?.();
    await settle();
    expect(restartRequests()).toEqual(["hello", "subscribe", "watch_threads", "list_threads"]);

    client.stop();
  });
});
