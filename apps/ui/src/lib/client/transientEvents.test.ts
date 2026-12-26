import { readdirSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

import type { ClientFrame, Event, ResponseBody, ServerFrame, SubagentView } from "@/gen";
import { ReinClient, TRANSIENT_EVENTS } from "./client";
import type { EventEnvelope, Transport, TransportHandlers } from "./types";

const SERVER = new URL("../../../../../crates/rein-daemon/src/server", import.meta.url);

/**
 * The event types the daemon's connection code builds itself, read from its
 * source. Journaled events are built elsewhere and only pass through it, so
 * these are the ones it sends without journaling.
 */
function sentWithoutJournal(): string[] {
  const nested = readdirSync(SERVER, { recursive: true, encoding: "utf8" })
    .filter((name) => name.endsWith(".rs"))
    .map((name) => `${SERVER.href}/${name.replaceAll("\\", "/")}`);
  const found = new Set<string>();
  for (const file of [`${SERVER.href}.rs`, ...nested]) {
    const source = readFileSync(new URL(file), "utf8");
    const code = source.split(/#\[cfg\(test\)\]\r?\nmod \w+ \{/)[0] ?? "";
    // Not `HubEvent::…`, `ServerFrame::Event` or another crate's own events.
    for (const [, name] of code.matchAll(/(?<!\w)Event::([A-Z]\w*)/g)) {
      found.add((name as string).replace(/(?<!^)[A-Z]/g, "_$&").toLowerCase());
    }
  }
  return [...found].sort();
}

/** An `error` answers a bad binary frame, but the daemon journals a thread's errors too. */
const unjournaled = sentWithoutJournal().filter((type) => type !== "error");

/** Answers `hello`; each test answers `subscribe` when it is ready to. */
class TestTransport implements Transport {
  readonly kind = "mock" as const;
  subscribeId: number | null = null;
  private handlers: TransportHandlers | null = null;

  connect(handlers: TransportHandlers): void {
    this.handlers = handlers;
    handlers.onOpen();
  }

  send(data: string | ArrayBuffer | Uint8Array): void {
    if (typeof data !== "string") return;
    const frame = JSON.parse(data) as ClientFrame;
    if (frame.body.type === "subscribe") this.subscribeId = frame.id;
    if (frame.body.type !== "hello") return;
    this.reply(frame.id, {
      type: "hello",
      protocol_version: 1,
      server_version: "test",
      device_id: "dev_test",
      daemon_machine_id: null,
      local_host: "host_test",
      hosts: [],
      daemon_timezone: "UTC",
      journal_id: "jrn_test",
    } as ResponseBody);
  }

  close(): void {}

  reply(id: number, body: ResponseBody): void {
    this.frame({ kind: "response", id, result: { Ok: body } });
  }

  subscribed(head: number, extra: { snapshot_required?: boolean } = {}): void {
    if (this.subscribeId === null) throw new Error("the client has not subscribed");
    this.reply(this.subscribeId, {
      type: "subscribed",
      replay_through: head,
      ...extra,
    } as ResponseBody);
  }

  emit(seq: number, event: Event): void {
    this.frame({ kind: "event", seq, event } as ServerFrame);
  }

  private frame(frame: ServerFrame): void {
    this.handlers?.onMessage(JSON.stringify(frame));
  }
}

async function settle(): Promise<void> {
  for (let index = 0; index < 10; index += 1) await Promise.resolve();
}

async function connect(since: number | null = null) {
  const transport = new TestTransport();
  const client = new ReinClient({
    transportFactory: () => transport,
    reconnect: { baseMs: 1, jitter: 0, maxAttempts: 1 },
    transportLabel: "mock",
  });
  const events: EventEnvelope[] = [];
  client.onEvent((envelope) => events.push(envelope));
  if (since !== null) {
    client.seedCursor(Promise.resolve({ journalId: "jrn_test", seq: since }));
    await settle();
  }
  client.start();
  await settle();
  return { client, transport, events };
}

const journaled = (state: "thinking" | "done"): Event => ({
  type: "agent_state_changed",
  thread_id: "t1",
  state,
});

const subagent = (
  type: "subagent_spawned" | "subagent_updated" | "subagent_finished",
  state: SubagentView["state"],
): Event => ({
  type,
  parent_thread_id: "t1",
  subagent: { subagent_id: "sa_1", parent_thread_id: "t1", state } as SubagentView,
});

const states = (events: EventEnvelope[]) =>
  events.map(({ seq, event }) =>
    "parent_thread_id" in event && "subagent" in event ? [seq, event.subagent.state] : [seq],
  );

describe("events the daemon does not journal", () => {
  it("are exactly the ones the client treats as transient", () => {
    // Failing here? The daemon started (or stopped) sending an event with
    // `ForwardFrame::transient`. Add it to TRANSIENT_EVENTS in client.ts, or an
    // up-to-date app drops it.
    expect([...TRANSIENT_EVENTS].sort()).toEqual(unjournaled);
    expect(TRANSIENT_EVENTS.has("error")).toBe(false);
  });

  it.each(unjournaled)("delivers every %s without moving the cursor", async (type) => {
    const { client, transport, events } = await connect();
    transport.subscribed(0);
    await settle();
    const event = { type } as Event;

    transport.emit(5, journaled("thinking"));
    // Two changes while the app is up to date.
    transport.emit(5, event);
    transport.emit(5, event);
    // The daemon's own cursor can be a step ahead of the frames it queued: the
    // journaled event with that sequence is still on its way.
    transport.emit(6, event);
    expect(client.cursor()).toEqual({ journalId: "jrn_test", seq: 5 });
    transport.emit(6, journaled("done"));

    expect(events.map((envelope) => [envelope.seq, envelope.event.type])).toEqual([
      [5, "agent_state_changed"],
      [5, type],
      [5, type],
      [6, type],
      [6, "agent_state_changed"],
    ]);
    expect(client.cursor()).toEqual({ journalId: "jrn_test", seq: 6 });
    client.stop();
  });

  it("delivers a live change at once while a replay is still held", async () => {
    const { client, transport, events } = await connect(40);
    transport.emit(42, subagent("subagent_updated", "running"));
    transport.emit(41, subagent("subagent_spawned", "starting"));
    transport.emit(42, journaled("thinking"));
    transport.emit(43, subagent("subagent_finished", "completed"));
    // Held, it would be lost if the connection dropped now.
    expect(states(events)).toEqual([[42, "running"]]);
    transport.subscribed(42);
    await settle();

    // The older states follow it; the subagent store reads its lists again.
    expect(states(events)).toEqual([[42, "running"], [41, "starting"], [42], [43, "completed"]]);
    // It is news, not history, and it took no journaled event's place.
    expect(events.map((envelope) => envelope.replayed === true)).toEqual([
      false,
      true,
      true,
      false,
    ]);
    expect(client.cursor()).toEqual({ journalId: "jrn_test", seq: 43 });
    client.stop();
  });

  it("keeps a live change that arrives before a snapshot answer", async () => {
    const { client, transport, events } = await connect(40);
    transport.emit(3000, subagent("subagent_updated", "running"));
    transport.subscribed(3000, { snapshot_required: true });
    await settle();

    expect(states(events)).toEqual([[3000, "running"]]);
    expect(client.cursor()).toEqual({ journalId: "jrn_test", seq: 3000 });
    client.stop();
  });
});
