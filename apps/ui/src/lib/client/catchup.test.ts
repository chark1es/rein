import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ClientFrame, ResponseBody, ServerFrame } from "@/gen";

import { ReinClient } from "./client";
import type { CursorSeed, EventEnvelope, ReadyInfo, Transport, TransportHandlers } from "./types";

/**
 * Cold-start catch-up (ADR-094): a saved cursor seeds the first subscribe,
 * only on its own journal, and a daemon that skips the gap is reloaded from.
 */

type Subscribe = Extract<ClientFrame["body"], { type: "subscribe" }>;
type Hello = Extract<ResponseBody, { type: "hello" }>;

class Daemon implements Transport {
  readonly kind = "mock" as const;
  handlers: TransportHandlers | null = null;
  readonly subscribes: Subscribe[] = [];
  /** What this daemon's hello says besides. */
  offers: Partial<Hello> = {};

  constructor(
    private readonly journalId: string | null,
    private readonly answer: (subscribe: Subscribe) => ResponseBody,
    private readonly before?: (daemon: Daemon) => void,
  ) {}

  connect(handlers: TransportHandlers): void {
    this.handlers = handlers;
    handlers.onOpen();
  }

  send(data: string | ArrayBuffer | Uint8Array): void {
    if (typeof data !== "string") return;
    const frame = JSON.parse(data) as ClientFrame;
    if (frame.body.type === "hello") {
      this.reply(frame.id, {
        type: "hello",
        protocol_version: 1,
        server_version: "test",
        device_id: "dev_test",
        daemon_machine_id: null,
        local_host: "host_test",
        hosts: [],
        daemon_timezone: "Europe/Berlin",
        ...(this.journalId ? { journal_id: this.journalId } : {}),
        ...this.offers,
      });
      return;
    }
    if (frame.body.type === "subscribe") {
      this.subscribes.push(frame.body);
      this.before?.(this);
      this.reply(frame.id, this.answer(frame.body));
    }
  }

  close(): void {}

  emit(seq: number, threadId = "t1"): void {
    this.frame({
      kind: "event",
      seq,
      event: { type: "agent_state_changed", thread_id: threadId, state: "thinking" },
    } as ServerFrame);
  }

  damaged(count: number): void {
    this.frame({ kind: "damaged_thread_count_changed", count });
  }

  drop(): void {
    this.handlers?.onClose({ code: 1006, reason: "", wasClean: false });
  }

  private reply(id: number, body: ResponseBody): void {
    this.frame({ kind: "response", id, result: { Ok: body } });
  }

  private frame(frame: ServerFrame): void {
    this.handlers?.onMessage(JSON.stringify(frame));
  }
}

function boot(daemons: Daemon[]) {
  const sockets: Daemon[] = [];
  const events: EventEnvelope[] = [];
  const ready: ReadyInfo[] = [];
  const client = new ReinClient({
    transportFactory: () => {
      const next = daemons[sockets.length] ?? daemons[daemons.length - 1];
      if (!next) throw new Error("no daemon");
      sockets.push(next);
      return next;
    },
    reconnect: { baseMs: 1, jitter: 0, maxAttempts: 4 },
    transportLabel: "mock",
  });
  client.onEvent((envelope) => events.push(envelope));
  client.onReady((info) => ready.push(info));
  return { client, events, ready };
}

async function settle(): Promise<void> {
  for (let index = 0; index < 20; index += 1) await Promise.resolve();
  await new Promise((resolve) => setTimeout(resolve, 0));
  for (let index = 0; index < 20; index += 1) await Promise.resolve();
}

const replayed = (through: number): ResponseBody => ({
  type: "subscribed",
  replay_through: through,
});

describe("saved cursor", () => {
  it("resumes a first connect from the saved cursor on the same journal", async () => {
    const daemon = new Daemon(
      "jrn_a",
      () => replayed(50),
      (socket) => socket.emit(45),
    );
    const { client, events, ready } = boot([daemon]);
    client.seedCursor(Promise.resolve<CursorSeed>({ journalId: "jrn_a", seq: 40 }));
    client.start();
    await settle();

    expect(daemon.subscribes[0]).toMatchObject({ since_seq: 40, accepts_snapshot: true });
    // The gap arrives as history, not news.
    expect(events).toEqual([expect.objectContaining({ seq: 45, replayed: true })]);
    // The daemon accepted the saved cursor: transcripts may follow on from it.
    expect(ready[0]).toMatchObject({
      journalId: "jrn_a",
      snapshotRequired: false,
      resumedFrom: 40,
    });
    expect(client.cursor()).toEqual({ journalId: "jrn_a", seq: 50 });
  });

  it("starts at the live edge when the saved cursor is from another journal", async () => {
    const daemon = new Daemon("jrn_b", () => replayed(7));
    const { client, ready } = boot([daemon]);
    client.seedCursor(Promise.resolve<CursorSeed>({ journalId: "jrn_a", seq: 40 }));
    client.start();
    await settle();

    expect(daemon.subscribes[0]).toMatchObject({ since_seq: null });
    expect(ready[0]?.resumedFrom).toBeNull();
  });

  it("never seeds a daemon that reports no journal", async () => {
    const daemon = new Daemon(null, () => replayed(7));
    const { client } = boot([daemon]);
    client.seedCursor(Promise.resolve<CursorSeed>({ journalId: "jrn_a", seq: 40 }));
    client.start();
    await settle();

    expect(daemon.subscribes[0]).toMatchObject({ since_seq: null });
  });

  it("goes live without a seed that never arrives", async () => {
    vi.useFakeTimers();
    try {
      const daemon = new Daemon("jrn_a", () => replayed(7));
      const { client, ready } = boot([daemon]);
      client.seedCursor(new Promise<CursorSeed | null>(() => undefined));
      client.start();
      await vi.advanceTimersByTimeAsync(100);
      expect(daemon.subscribes).toHaveLength(0);
      await vi.advanceTimersByTimeAsync(200);

      expect(daemon.subscribes[0]).toMatchObject({ since_seq: null });
      expect(ready).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("snapshot required", () => {
  it("skips the gap the daemon would not replay and says to reload", async () => {
    const daemon = new Daemon(
      "jrn_a",
      () => ({ type: "subscribed", replay_through: 5_000, snapshot_required: true }),
      // Queued before the answer, at or below the head: covered by the reload.
      (socket) => socket.emit(4_000),
    );
    const { client, events, ready } = boot([daemon]);
    client.seedCursor(Promise.resolve<CursorSeed>({ journalId: "jrn_a", seq: 40 }));
    client.start();
    await settle();

    expect(ready[0]?.snapshotRequired).toBe(true);
    // A skipped gap confirms no cursor.
    expect(ready[0]?.resumedFrom).toBeNull();
    expect(events).toEqual([]);
    expect(client.cursor().seq).toBe(5_000);

    // Live events above the head flow as news.
    daemon.emit(5_001);
    expect(events).toEqual([expect.objectContaining({ seq: 5_001 })]);
    expect(events[0]?.replayed).toBeUndefined();
  });

  it("drops its cursor when the daemon's journal changed between sockets", async () => {
    const first = new Daemon(
      "jrn_a",
      () => replayed(90),
      (socket) => socket.emit(90),
    );
    const second = new Daemon(
      "jrn_b",
      () => replayed(3),
      (socket) => {
        // Live on the new journal before hello has reset the old cursor.
        if (socket.subscribes.length === 1) socket.emit(4);
      },
    );
    vi.useFakeTimers();
    try {
      const { client, events, ready } = boot([first, second]);
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      expect(client.cursor().seq).toBe(90);

      first.drop();
      // The reconnect backoff is 1 ms in this harness.
      await vi.advanceTimersByTimeAsync(20);

      // A new journal's sequences start over: any optimistic pipelined
      // subscribe is superseded by a live-edge subscribe (`since_seq: null`),
      // and no cursor of the old journal is offered as confirmed.
      expect(second.subscribes.at(-1)).toMatchObject({ since_seq: null });
      expect(ready[1]).toMatchObject({
        journalId: "jrn_b",
        snapshotRequired: true,
        resumedFrom: null,
      });
      expect(events.map((event) => event.seq)).toEqual([90, 4]);
      expect(client.cursor()).toEqual({ journalId: "jrn_b", seq: 4 });
      second.emit(5);
      expect(events.at(-1)).toMatchObject({ seq: 5 });
    } finally {
      vi.useRealTimers();
    }
  });

  it("treats a head below its cursor as a reset, as an older daemon answers it", async () => {
    // An older daemon (no journal id, no `snapshot_required`) whose journal
    // was wiped answers a cursor of 500 with its own head, 3, and nothing else.
    const first = new Daemon(
      null,
      () => replayed(500),
      (socket) => socket.emit(500),
    );
    const second = new Daemon(null, () => replayed(3));
    vi.useFakeTimers();
    try {
      const { client, events, ready } = boot([first, second]);
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      expect(client.cursor().seq).toBe(500);

      first.drop();
      await vi.advanceTimersByTimeAsync(20);

      expect(second.subscribes[0]).toMatchObject({ since_seq: 500 });
      expect(ready[1]).toMatchObject({ snapshotRequired: true, resumedFrom: null });
      expect(client.cursor().seq).toBe(3);
      // The new journal's events are delivered, not dropped as "already seen".
      second.emit(4);
      expect(events.at(-1)).toMatchObject({ seq: 4 });
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("the run that issued a cursor (ADR-325)", () => {
  const run = (
    bootId: string,
    answer: (subscribe: Subscribe) => ResponseBody,
    before?: (daemon: Daemon) => void,
    offers: Partial<Hello> = { resume_boot_ids: true },
  ) => {
    const daemon = new Daemon("jrn_a", answer, before);
    daemon.offers = { daemon_boot_id: bootId, ...offers };
    return daemon;
  };
  /** A first run that issued cursor 90, then `next` in its place. */
  async function restart(next: Daemon, first = run("boot_A", () => replayed(90))) {
    const booted = boot([first, next]);
    booted.client.start();
    await vi.advanceTimersByTimeAsync(1);
    expect(booted.client.cursor()).toEqual({ journalId: "jrn_a", seq: 90, bootId: "boot_A" });
    first.drop();
    await vi.advanceTimersByTimeAsync(20);
    return booted;
  }
  /** A journal that went back to 80 and has other work up to 125 by now. */
  const restored = (offers?: Partial<Hello>) =>
    run(
      "boot_B",
      ({ since_boot_id }) =>
        since_boot_id
          ? { type: "subscribed", replay_through: 125, snapshot_required: true }
          : replayed(125),
      (socket) => socket.emit(100),
      offers,
    );

  beforeEach(() => void vi.useFakeTimers());
  afterEach(() => void vi.useRealTimers());

  it("is named to another run, which then says that its history was replaced", async () => {
    const next = restored();
    const { client, events, ready } = await restart(next);

    // The first went out with the hello, which had not offered it yet.
    expect(next.subscribes[0]).not.toHaveProperty("since_boot_id");
    expect(next.subscribes[1]).toMatchObject({ since_seq: 90, since_boot_id: "boot_A" });
    expect(ready[1]).toMatchObject({ snapshotRequired: true, resumedFrom: null });
    // Nothing of the other history was taken for the gap.
    expect(events).toEqual([]);
    expect(client.cursor()).toEqual({ journalId: "jrn_a", seq: 125, bootId: "boot_B" });
    client.stop();
  });

  it("replays only the gap after an ordinary restart, once", async () => {
    const next = run(
      "boot_B",
      () => replayed(95),
      (socket) => socket.emit(95),
    );
    const { client, events, ready } = await restart(next);
    expect(events).toEqual([expect.objectContaining({ seq: 95, replayed: true })]);
    expect(ready[1]).toMatchObject({ snapshotRequired: false, resumedFrom: 90 });
    expect(client.cursor()).toEqual({ journalId: "jrn_a", seq: 95, bootId: "boot_B" });
    client.stop();
  });

  it("asks once where the same run answers, and where none is offered", async () => {
    const same = run("boot_A", () => replayed(90));
    const again = await restart(same);
    expect(same.subscribes).toHaveLength(1);
    again.client.stop();

    const older = restored({});
    const { client, ready } = await restart(older);
    expect(older.subscribes).toHaveLength(1);
    expect(older.subscribes[0]).not.toHaveProperty("since_boot_id");
    expect(ready[1]).toMatchObject({ snapshotRequired: false, resumedFrom: 90 });
    client.stop();
  });

  it("stays the one that issued it until another has answered", async () => {
    const first = run("boot_A", () => replayed(90));
    // Its hello arrives, and the socket goes before it answered.
    const lost = run("boot_B", () => replayed(0));
    lost.send = (data) => {
      const frame = JSON.parse(String(data)) as ClientFrame;
      if (frame.body.type === "hello") Daemon.prototype.send.call(lost, data);
      else queueMicrotask(() => lost.drop());
    };
    const next = restored();
    const { client } = boot([first, lost, next]);
    client.start();
    await vi.advanceTimersByTimeAsync(1);
    first.drop();
    await vi.advanceTimersByTimeAsync(50);
    expect(next.subscribes.at(-1)).toMatchObject({ since_seq: 90, since_boot_id: "boot_A" });
    client.stop();
  });

  it("comes back with a cursor saved on this device", async () => {
    const next = restored();
    const { client, ready } = boot([next]);
    client.seedCursor(
      Promise.resolve<CursorSeed>({ journalId: "jrn_a", seq: 90, bootId: "boot_A" }),
    );
    await vi.advanceTimersByTimeAsync(0);
    client.start();
    await vi.advanceTimersByTimeAsync(1);
    expect(next.subscribes.at(-1)).toMatchObject({ since_seq: 90, since_boot_id: "boot_A" });
    expect(ready[0]?.snapshotRequired).toBe(true);
    client.stop();
  });

  it("keeps the run of a saved cursor whose first subscribe was never answered", async () => {
    // The same run says hello, and its socket goes before it answers.
    const lost = run("boot_A", () => replayed(0));
    lost.send = (data) => {
      const frame = JSON.parse(String(data)) as ClientFrame;
      if (frame.body.type === "hello") Daemon.prototype.send.call(lost, data);
      else setTimeout(() => lost.drop(), 1);
    };
    const next = restored();
    const { client } = boot([lost, next]);
    client.seedCursor(
      Promise.resolve<CursorSeed>({ journalId: "jrn_a", seq: 90, bootId: "boot_A" }),
    );
    await vi.advanceTimersByTimeAsync(0);
    client.start();
    await vi.advanceTimersByTimeAsync(50);
    expect(next.subscribes.at(-1)).toMatchObject({ since_seq: 90, since_boot_id: "boot_A" });
    client.stop();
  });

  it("says when the journal ends before the cursor", async () => {
    const next = run("boot_B", () => ({
      type: "subscribed",
      replay_through: 80,
      snapshot_required: true,
    }));
    const { client, ready } = await restart(next);
    expect(ready[1]?.historyReplaced).toBe(true);
    client.stop();
    const longGap = await restart(restored());
    expect(longGap.ready[1]?.historyReplaced).toBeUndefined();
    longGap.client.stop();
  });
});

describe("the number of unreadable threads (ADR-325)", () => {
  const offering = (offers: Partial<Hello>) => {
    const daemon = new Daemon(
      "jrn_a",
      () => replayed(50),
      (socket) => socket.emit(45),
    );
    daemon.offers = { thread_recovery: true, damaged_thread_count: 2, ...offers };
    return daemon;
  };

  it("is asked for from this client's own cursor, and heard as it changes", async () => {
    const daemon = offering({ thread_recovery_counts: true });
    const { client, events, ready } = boot([daemon]);
    const counts: number[] = [];
    client.onDamagedThreadsChanged((count) => counts.push(count));
    client.seedCursor(Promise.resolve<CursorSeed>({ journalId: "jrn_a", seq: 40 }));
    client.start();
    await settle();

    expect(ready[0]?.damagedThreads).toBe(2);
    expect(daemon.subscribes.map((body) => body.watch_damaged_threads)).toEqual([undefined, true]);
    // From the live edge the daemon could skip an event it had not sent yet.
    expect(daemon.subscribes[1]?.since_seq).toBe(50);
    daemon.damaged(0);
    expect(counts).toEqual([0]);
    // What it sends again is not news twice, and the replay is long closed.
    expect(events).toHaveLength(1);
    daemon.emit(51);
    expect(events.at(-1)).toMatchObject({ seq: 51 });
    client.stop();
  });

  it("is not asked of a daemon that does not offer it", async () => {
    const daemon = offering({});
    const { client } = boot([daemon]);
    client.start();
    await settle();
    expect(daemon.subscribes).toHaveLength(1);
    client.stop();
  });
});
