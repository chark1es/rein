import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ClientFrame, Event, ResponseBody, ServerFrame, ThreadSummary } from "@/gen";
import type { Transport, TransportHandlers } from "@/lib/client/types";

/**
 * The app store on the real `ReinClient`, against a daemon double that answers
 * `subscribe` and `get_thread` the way `crates/rein-daemon` does: a subscribe
 * replays journal rows above the cursor and answers the head it served
 * (`replay_through`, which an older daemon reports even when the cursor is
 * past it); `get_thread` answers the rows above `since_seq` with `next_seq`
 * the last row's sequence, or `since_seq` when there are none.
 */

type Row = { seq: number; threadId: string; event: Event };

class Journal {
  rows: Row[] = [];
  readonly sockets: Socket[] = [];

  head(): number {
    return this.rows.at(-1)?.seq ?? 0;
  }

  append(row: Row): void {
    this.rows.push(row);
    for (const socket of this.sockets) socket.live(row);
  }
}

class Socket implements Transport {
  readonly kind = "mock" as const;
  handlers: TransportHandlers | null = null;
  private subscribed = false;

  constructor(private readonly journal: Journal) {}

  connect(handlers: TransportHandlers): void {
    this.handlers = handlers;
    this.journal.sockets.push(this);
    handlers.onOpen();
  }

  send(data: string | ArrayBuffer | Uint8Array): void {
    if (typeof data !== "string") return;
    const frame = JSON.parse(data) as ClientFrame;
    const body = frame.body as Record<string, unknown>;
    const reply = (answer: ResponseBody) =>
      this.frame({ kind: "response", id: frame.id, result: { Ok: answer } } as ServerFrame);
    switch (body.type) {
      case "hello":
        // An older daemon: no journal id, no `snapshot_required`.
        reply({
          type: "hello",
          protocol_version: 1,
          server_version: "2.2.0",
          device_id: "dev_test",
          daemon_machine_id: "m_1",
          local_host: "host_a",
          hosts: [],
          daemon_timezone: "UTC",
        } as ResponseBody);
        return;
      case "subscribe": {
        const since = (body.since_seq as number | null) ?? null;
        const head = this.journal.head();
        if (since !== null) {
          for (const row of this.journal.rows) {
            if (row.seq > since && row.seq <= head) this.event(row);
          }
        }
        this.subscribed = true;
        reply({ type: "subscribed", replay_through: head } as ResponseBody);
        return;
      }
      case "list_threads":
        reply({ type: "threads", threads: [summary("t1")] } as ResponseBody);
        return;
      case "get_thread": {
        const since = body.since_seq as number;
        const events = this.journal.rows
          .filter((row) => row.threadId === body.thread_id && row.seq > since)
          .map((row) => ({ seq: row.seq, event: row.event }));
        reply({
          type: "thread",
          summary: summary("t1"),
          events,
          next_seq: events.at(-1)?.seq ?? since,
          more: false,
        } as ResponseBody);
        return;
      }
      default:
        reply({ type: "ack" } as ResponseBody);
    }
  }

  live(row: Row): void {
    if (this.subscribed) this.event(row);
  }

  close(): void {
    this.drop();
  }

  drop(): void {
    const index = this.journal.sockets.indexOf(this);
    if (index >= 0) this.journal.sockets.splice(index, 1);
    this.subscribed = false;
    this.handlers?.onClose({ code: 1006, reason: "", wasClean: false });
  }

  private event(row: Row): void {
    this.frame({ kind: "event", seq: row.seq, event: row.event } as ServerFrame);
  }

  private frame(frame: ServerFrame): void {
    this.handlers?.onMessage(JSON.stringify(frame));
  }
}

const daemon = vi.hoisted(() => ({ journal: null as unknown }));

vi.mock("@/lib/client/config", async () => {
  const { ReinClient } = await import("@/lib/client/client");
  return {
    createClientFromEnv: () =>
      new ReinClient({
        transportFactory: () => new Socket(daemon.journal as Journal),
        reconnect: { baseMs: 1, jitter: 0, maxAttempts: 4 },
        transportLabel: "mock",
      }),
    readBootConfig: () => ({ remote: true, secure: false, mock: false }),
  };
});

vi.mock("@/features/remote/active", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/features/remote/active")>()),
  readActiveRemote: () => ({ machineId: "m_1" }),
}));

function summary(threadId: string): ThreadSummary {
  return {
    thread_id: threadId,
    title: threadId,
    host: "host_a",
    last_activity: "2026-12-01T00:00:00.000Z",
    queued_count: 0,
  } as ThreadSummary;
}

function started(turnId: string): Event {
  return {
    type: "turn_started",
    thread_id: "t1",
    turn_id: turnId,
    started_at: "2026-12-02T00:00:00.000Z",
  } as Event;
}

beforeEach(() => {
  vi.resetModules();
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("a daemon whose journal was wiped while the app was connected", () => {
  it("rebuilds the open thread from the new journal and keeps its live events", async () => {
    const old = new Journal();
    old.rows = [
      { seq: 498, threadId: "t1", event: started("old-1") },
      { seq: 499, threadId: "t1", event: started("old-2") },
      { seq: 500, threadId: "t1", event: started("old-3") },
    ];
    daemon.journal = old;

    const app = await import("./appStore");
    app.setThreadCacheForTests(null);
    app.store.setState({
      ...app.getState(),
      ui: { ...app.getState().ui, route: { kind: "thread", threadId: "t1" } },
    });
    app.startConnection();
    await vi.advanceTimersByTimeAsync(50);
    expect(app.getState().logs.t1?.turns.map((turn) => turn.id)).toEqual([
      "old-1",
      "old-2",
      "old-3",
    ]);

    // The daemon comes back on a new journal whose head (3) is below the
    // cursor this client reached (500). It answers the subscribe with its head.
    const fresh = new Journal();
    fresh.rows = [
      { seq: 1, threadId: "t1", event: started("new-1") },
      { seq: 3, threadId: "t1", event: started("new-2") },
    ];
    daemon.journal = fresh;
    old.sockets[0]?.drop();
    await vi.advanceTimersByTimeAsync(50);

    // Rebuilt from the new journal, not extended from 500 (which would show
    // the old transcript as live forever).
    expect(app.getState().logs.t1?.turns.map((turn) => turn.id)).toEqual(["new-1", "new-2"]);

    // A live event of the new journal, below the old cursor, is applied.
    fresh.append({ seq: 4, threadId: "t1", event: started("new-3") });
    await vi.advanceTimersByTimeAsync(50);
    expect(app.getState().logs.t1?.turns.map((turn) => turn.id)).toEqual([
      "new-1",
      "new-2",
      "new-3",
    ]);
    expect(app.getState().logs.t1?.nextSeq).toBe(4);
  });
});
