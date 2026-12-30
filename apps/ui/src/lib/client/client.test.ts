import { afterEach, describe, expect, expectTypeOf, it, vi } from "vitest";
import { type DeviceStream, watchDevice } from "@/features/devices/deviceStream";
import {
  emulatorConfirmed,
  loadDevicesSettings,
  openDevicesPanel,
  refreshDevices,
  resetDevicesStore,
} from "@/features/devices/devicesStore";
import { removedAccounts } from "@/features/forge/removedAccounts";
import { draftForEnvelope } from "@/features/notifications/logic";
import { NOTIFICATION_DEFAULTS } from "@/features/notifications/settings";
import type {
  ClientFrame,
  ClientRequest,
  Event,
  ResponseBody,
  ServerFrame,
  SubagentLaunch,
  ThreadFilter,
  Topic,
} from "@/gen";
import { setLocalePreference } from "@/lib/i18n";
import { BinaryKind, encodeBinaryFrame } from "./binary";
import {
  APP_RESUMED_EVENT,
  appPausedMs,
  CREDENTIALS_CHANGED_EVENT,
  chunkText,
  isIdempotent,
  LONG_BACKGROUND_MS,
  NETWORK_CHANGED_EVENT,
  neverDispatched,
  outcomeUnknown,
  ReinClient,
  type ResponseOf,
} from "./client";
import { diagnoseConnection } from "./connectionStatus";
import { clientSource, errorWords, ReinRequestError } from "./errors";
import {
  onAccountLimitsFrame,
  onHarnessModelsFrame,
  onScheduleFrame,
  onUsageFrame,
  setFrameFront,
} from "./frames";
import { relayLink } from "./linkPace";
import type { EventEnvelope, ReadyInfo, Transport, TransportHandlers } from "./types";
import { isProtocolToken } from "./ws";

type Reply = (body: ResponseBody) => void;

class FakeTransport implements Transport {
  readonly kind = "mock" as const;
  readonly sent: ClientFrame[] = [];
  /** Every string frame as sent, including chunk envelopes. */
  readonly raw: string[] = [];
  handlers: TransportHandlers | null = null;
  closed = false;
  /** When false, frames other than hello are ignored. */
  answerAll = true;
  replyHello = true;
  /** Extra hello fields, such as a capability. */
  hello: Record<string, unknown> = {};

  constructor(readonly onSend?: (frame: ClientFrame, reply: Reply) => boolean) {}

  connect(handlers: TransportHandlers): void {
    this.handlers = handlers;
    handlers.onOpen();
  }

  /** The id of the first request of a type, which a test then answers. */
  sentId(type: string): ClientFrame["id"] {
    const frame = this.sent.find((sent) => sent.body.type === type);
    if (!frame) throw new Error(`no ${type} was sent`);
    return frame.id;
  }

  send(data: string | ArrayBuffer | Uint8Array): void {
    if (typeof data !== "string") return;
    this.raw.push(data);
    const envelope = JSON.parse(data) as ClientFrame & { chunk?: unknown };
    // A chunked request's pieces are joined by the daemon; this transport
    // only needs to record them.
    if (envelope.chunk !== undefined) return;
    const frame = envelope as ClientFrame;
    this.sent.push(frame);
    const reply: Reply = (body) => this.reply(frame.id, body);
    if (this.onSend?.(frame, reply)) return;
    if (frame.body.type === "hello") {
      if (!this.replyHello) return;
      reply({
        type: "hello",
        protocol_version: 1,
        server_version: "test",
        device_id: "dev_test",
        daemon_machine_id: null,
        local_host: "host_test",
        hosts: [],
        daemon_timezone: "Europe/Berlin",
        ...this.hello,
      } as ResponseBody);
      return;
    }
    if (!this.answerAll) return;
    if (frame.body.type === "subscribe") reply({ type: "subscribed", replay_through: 0 });
    if (frame.body.type === "list_hosts") reply({ type: "hosts", hosts: [] });
    if (frame.body.type === "send_message" || frame.body.type === "create_thread") {
      reply({ type: "ack" });
    }
  }

  close(): void {
    this.closed = true;
  }

  reply(id: number, body: ResponseBody): void {
    this.frame({ kind: "response", id, result: { Ok: body } });
  }

  fail(id: number, code: "internal" | "unsupported" = "internal"): void {
    this.frame({
      kind: "response",
      id,
      result: { Err: { code, message: "nope", hint: null } },
    });
  }

  emit(seq: number, event: Event): void {
    this.frame({ kind: "event", seq, event } as ServerFrame);
  }

  frame(serverFrame: ServerFrame): void {
    this.handlers?.onMessage(JSON.stringify(serverFrame));
  }

  drop(code = 1006, reason = ""): void {
    this.handlers?.onClose({ code, reason, wasClean: false });
  }
}

/** A socket that opens then immediately drops without answering hello. */
class DeadTransport extends FakeTransport {
  override connect(handlers: TransportHandlers): void {
    this.handlers = handlers;
    this.answerAll = false;
    this.replyHello = false;
    handlers.onOpen();
    handlers.onClose({ code: 1006, reason: "refused", wasClean: false });
  }
}

/** A socket whose connection never completes: `onOpen` does not fire. */
class PendingTransport extends FakeTransport {
  override connect(handlers: TransportHandlers): void {
    this.handlers = handlers;
  }
}

type Harness = {
  client: ReinClient;
  transports: FakeTransport[];
  events: EventEnvelope[];
};

type HarnessOptions = {
  requestTimeoutMs?: number;
  topics?: Topic[];
  reconnect?: { baseMs: number; maxMs?: number; jitter: number; maxAttempts?: number };
};

function harness(
  factory?: (context: { attempt: number }) => FakeTransport,
  options: HarnessOptions = {},
): Harness {
  const transports: FakeTransport[] = [];
  const events: EventEnvelope[] = [];
  const client = new ReinClient({
    transportFactory: (context) => {
      const transport = factory?.(context) ?? new FakeTransport();
      transports.push(transport);
      return transport;
    },
    ...(options.requestTimeoutMs === undefined
      ? {}
      : { requestTimeoutMs: options.requestTimeoutMs }),
    ...(options.topics ? { topics: options.topics } : {}),
    reconnect: options.reconnect ?? { baseMs: 1, jitter: 0, maxAttempts: 4 },
    transportLabel: "mock",
  });
  client.onEvent((envelope) => events.push(envelope));
  return { client, transports, events };
}

async function settle(): Promise<void> {
  for (let index = 0; index < 6; index += 1) await Promise.resolve();
}

const EMPTY_FILTER: ThreadFilter = {
  tabs: [],
  host: null,
  harness: null,
  search: null,
  include_snoozed: true,
  include_children: false,
  include_side_chats: false,
};

function approvalEvent(approvalId: string): Event {
  return {
    type: "approval_requested",
    thread_id: "t1",
    turn_id: "turn_1",
    approval_id: approvalId,
    subagent_id: null,
    kind: "command",
    prompt: "npm test",
    options: [],
  };
}

function notificationOptions() {
  return {
    threads: {},
    settings: NOTIFICATION_DEFAULTS,
    focus: {
      windowFocused: false,
      openThreadId: null,
      connection: "online" as const,
    },
  };
}

function createBody(): Omit<Extract<ClientRequest, { type: "create_thread" }>, "type"> {
  return {
    host: "host_a",
    harness: "claude_code",
    agent_id: null,
    workspace_path: "/work/repo",
    model: "opus",
    prompt: "hello",
    attachments: [],
    runtime_mode: "approval_required",
    reasoning_effort: null,
    fast: false,
    worktree: null,
  };
}

describe("ReinClient", () => {
  it("reports the daemon's connect machine from hello", async () => {
    type HelloBody = Extract<ResponseBody, { type: "hello" }>;
    const hello = (daemonMachineId: string | null): HelloBody => ({
      type: "hello",
      protocol_version: 1,
      server_version: "test",
      device_id: "dev_test",
      daemon_machine_id: daemonMachineId,
      local_host: "host_test",
      hosts: [],
      daemon_timezone: "Europe/Berlin",
    });
    const readyWith = async (body: ResponseBody): Promise<ReadyInfo> => {
      const { client } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "hello") return false;
            reply(body);
            return true;
          }),
      );
      const ready = new Promise<ReadyInfo>((resolve) => client.onReady(resolve));
      client.start();
      return ready;
    };

    expect((await readyWith(hello("m_atlas"))).daemonMachineId).toBe("m_atlas");
    // An older daemon omits the field; the client reports no machine rather
    // than an undefined value reaching the notifier.
    const { daemon_machine_id: _omitted, ...older } = hello("m_atlas");
    expect((await readyWith(older as ResponseBody)).daemonMachineId).toBeNull();
  });

  it("reports the thread-lifecycle model and unreadable threads from hello, and what an older daemon omits", async () => {
    const hello: ResponseBody = {
      type: "hello",
      protocol_version: 1,
      server_version: "test",
      device_id: "dev_test",
      daemon_machine_id: null,
      local_host: "host_test",
      hosts: [],
      daemon_timezone: "Europe/Berlin",
    };
    const readyWith = async (body: ResponseBody): Promise<ReadyInfo> => {
      const { client } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "hello") return false;
            reply(body);
            return true;
          }),
      );
      const ready = new Promise<ReadyInfo>((resolve) => client.onReady(resolve));
      client.start();
      return ready;
    };
    expect((await readyWith(hello)).threadLifecycle).toBe(1);
    expect((await readyWith({ ...hello, thread_lifecycle: 2 })).threadLifecycle).toBe(2);
    // The number of unreadable threads counts only where this device may see them.
    const damaged = { ...hello, damaged_thread_count: 2 };
    expect((await readyWith(damaged)).damagedThreads).toBeNull();
    expect((await readyWith({ ...damaged, thread_recovery: true })).damagedThreads).toBe(2);
    expect((await readyWith({ ...hello, thread_recovery: true })).damagedThreads).toBe(0);
  });

  it("refuses account-limit requests at once when the daemon predates them", async () => {
    // The default hello omits `account_limits`, like a daemon from before it.
    const { client, transports } = harness(undefined, { requestTimeoutMs: 60_000 });
    client.start();
    const started = Date.now();
    const error = await client
      .request({ type: "get_account_limits", refresh: false })
      .catch((caught: unknown) => caught);
    expect(Date.now() - started).toBeLessThan(5_000);
    expect(error).toBeInstanceOf(ReinRequestError);
    expect((error as ReinRequestError).proto.code).toBe("unsupported");
    expect(clientSource((error as ReinRequestError).proto)?.kind).toBe("accountLimitsUnsupported");
    // Nothing the older daemon would answer with an unmatched id was sent.
    const sent = transports[0]?.sent ?? [];
    expect(sent.map((frame) => frame.body.type)).not.toContain("get_account_limits");
    await expect(client.request({ type: "get_account_limits_settings" })).rejects.toBeInstanceOf(
      ReinRequestError,
    );
    client.stop();

    // A daemon that reports the capability is asked.
    const current = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type === "hello") {
            reply({
              type: "hello",
              protocol_version: 1,
              server_version: "test",
              device_id: "dev_test",
              daemon_machine_id: null,
              local_host: "host_test",
              hosts: [],
              daemon_timezone: "Europe/Berlin",
              account_limits: true,
            });
            return true;
          }
          if (frame.body.type !== "get_account_limits_settings") return false;
          reply({ type: "account_limits_settings", settings: { refresh_interval: "off" } });
          return true;
        }),
    );
    current.client.start();
    const answer = await current.client.request({ type: "get_account_limits_settings" });
    expect(answer.type).toBe("account_limits_settings");
    current.client.stop();
  });

  it("refuses memory requests at once when the daemon has no memory", async () => {
    // The default hello omits `memory`, like a daemon from before it.
    const { client, transports } = harness(undefined, { requestTimeoutMs: 60_000 });
    client.start();
    const error = await client
      .request({ type: "memory", request: { type: "get_settings" } })
      .catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(ReinRequestError);
    expect(clientSource((error as ReinRequestError).proto)?.kind).toBe("memoryUnsupported");
    expect((transports[0]?.sent ?? []).map((frame) => frame.body.type)).not.toContain("memory");
    client.stop();

    const current = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type === "hello") {
            reply({
              type: "hello",
              protocol_version: 1,
              server_version: "test",
              device_id: "dev_test",
              daemon_machine_id: null,
              local_host: "host_test",
              hosts: [],
              daemon_timezone: "Europe/Berlin",
              memory: true,
            });
            return true;
          }
          if (frame.body.type !== "memory") return false;
          reply({ type: "memory_deleted", count: 0 });
          return true;
        }),
    );
    current.client.start();
    const answer = await current.client.request({
      type: "memory",
      request: { type: "delete_all", scope: { kind: "all" } },
    });
    expect(answer.type).toBe("memory_deleted");
    current.client.stop();
  });

  it("refuses merging models at once when the daemon predates it", async () => {
    const helloWith = (extra: Partial<Extract<ResponseBody, { type: "hello" }>>) =>
      harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type === "hello") {
              reply({
                type: "hello",
                protocol_version: 1,
                server_version: "test",
                device_id: "dev_test",
                daemon_machine_id: null,
                local_host: "host_test",
                hosts: [],
                daemon_timezone: "Europe/Berlin",
                usage_prices: true,
                usage_hidden_models: true,
                ...extra,
              });
              return true;
            }
            if (frame.body.type !== "set_usage_model_merges") return false;
            reply({
              type: "usage_model_merges",
              prices: { overrides: {}, models: [], editable: true, merged: {} },
              changed: {},
            });
            return true;
          }),
        { requestTimeoutMs: 60_000 },
      );
    const merge = { type: "set_usage_model_merges", changes: { a: "b" } } as const;

    // Hidden models but no merges: refused without asking the daemon.
    const older = helloWith({});
    older.client.start();
    const error = await older.client.request(merge).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(ReinRequestError);
    expect(clientSource((error as ReinRequestError).proto)?.kind).toBe(
      "usageModelMergesUnsupported",
    );
    const sent = older.transports[0]?.sent ?? [];
    expect(sent.map((frame) => frame.body.type)).not.toContain("set_usage_model_merges");
    older.client.stop();

    const current = helloWith({ usage_model_merges: true });
    current.client.start();
    expect((await current.client.request(merge)).type).toBe("usage_model_merges");
    current.client.stop();
  });

  it("refuses thread extras at once when the daemon predates them", async () => {
    const helloWith = (extra: Partial<Extract<ResponseBody, { type: "hello" }>>) =>
      harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type === "hello") {
              reply({
                type: "hello",
                protocol_version: 1,
                server_version: "test",
                device_id: "dev_test",
                daemon_machine_id: null,
                local_host: "host_test",
                hosts: [],
                daemon_timezone: "Europe/Berlin",
                ...extra,
              });
              return true;
            }
            if (frame.body.type !== "regenerate_thread_title") return false;
            reply({
              type: "thread_renamed",
              summary: { thread_id: "th_a", title: "Written again" } as Extract<
                ResponseBody,
                { type: "thread_renamed" }
              >["summary"],
            });
            return true;
          }),
        { requestTimeoutMs: 60_000 },
      );
    const requests = [
      { type: "regenerate_thread_title", thread_id: "th_a" },
      { type: "move_thread_to_project", thread_id: "th_a", project_path: "/work/api" },
      { type: "turn_chat_into_project", thread_id: "th_a" },
      { type: "start_side_chat", thread_id: "th_a", question: "why?" },
    ] as const;

    const older = helloWith({});
    older.client.start();
    for (const request of requests) {
      const error = await older.client.request(request).catch((caught: unknown) => caught);
      expect(error).toBeInstanceOf(ReinRequestError);
      expect(clientSource((error as ReinRequestError).proto)?.kind).toBe("threadExtrasUnsupported");
    }
    expect(older.client.threadExtras).toBe(false);
    const sent = (older.transports[0]?.sent ?? []).map((frame) => frame.body.type);
    for (const request of requests) expect(sent).not.toContain(request.type);
    older.client.stop();

    // A daemon that reports them gets the request and answers it itself.
    const current = helloWith({ thread_extras: true });
    current.client.start();
    const answer = await current.client.request(requests[0]);
    expect(current.client.threadExtras).toBe(true);
    expect(answer.type).toBe("thread_renamed");
    current.client.stop();
  });

  it("says to update a computer whose daemon cannot read rein.json", async () => {
    const helloWith = (extra: Partial<Extract<ResponseBody, { type: "hello" }>>) =>
      harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type === "hello") {
              reply({
                type: "hello",
                protocol_version: 1,
                server_version: "test",
                device_id: "dev_test",
                daemon_machine_id: null,
                local_host: "host_test",
                hosts: [],
                daemon_timezone: "Europe/Berlin",
                ...extra,
              });
              return true;
            }
            if (frame.body.type !== "get_project_config_defaults") return false;
            reply({ type: "project_config_defaults", defaults: {} });
            return true;
          }),
        { requestTimeoutMs: 60_000 },
      );
    const ask = { type: "get_project_config_defaults", host: "host_test" } as const;

    const older = helloWith({});
    older.client.start();
    const error = await older.client.request(ask).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(ReinRequestError);
    expect(clientSource((error as ReinRequestError).proto)?.kind).toBe("projectConfigUnsupported");
    expect(older.client.projectConfig).toBe(false);
    expect((older.transports[0]?.sent ?? []).map((frame) => frame.body.type)).not.toContain(
      ask.type,
    );
    older.client.stop();

    const current = helloWith({ project_config: true });
    current.client.start();
    expect((await current.client.request(ask)).type).toBe("project_config_defaults");
    expect(current.client.projectConfig).toBe(true);
    current.client.stop();
  });

  it("refuses device requests from a daemon without the device hub and follows its Devices switch (ADR-153)", async () => {
    const helloWith = (extra: Partial<Extract<ResponseBody, { type: "hello" }>>) =>
      harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "hello") return false;
            reply({
              type: "hello",
              protocol_version: 1,
              server_version: "test",
              device_id: "dev_test",
              daemon_machine_id: null,
              local_host: "host_test",
              hosts: [],
              daemon_timezone: "UTC",
              ...extra,
            });
            return true;
          }),
      );
    const older = helloWith({});
    older.client.start();
    const error = await older.client
      .request({ type: "devices", request: { type: "list" } })
      .catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(ReinRequestError);
    expect(clientSource((error as ReinRequestError).proto)?.kind).toBe("devicesUnsupported");
    expect(older.client.devices).toBeNull();
    expect((older.transports[0]?.sent ?? []).map((f) => f.body.type)).not.toContain("devices");
    older.client.stop();

    const current = helloWith({ devices: false });
    const heard: (boolean | null)[] = [];
    current.client.onDevicesChanged((enabled) => heard.push(enabled));
    current.client.start();
    await settle();
    expect(current.client.devices).toBe(false);
    current.transports[0]?.frame({
      kind: "devices_enabled",
      enabled: true,
      agent_tools: false,
      revision: 1,
    });
    expect(current.client.devices).toBe(true);
    expect(heard).toEqual([false, true]);
    const ended: number[] = [];
    current.client.onDeviceStreamEnded(({ streamId }) => ended.push(streamId));
    current.transports[0]?.frame({
      kind: "device_stream_ended",
      stream_id: 3,
      reason: { kind: "turned_off" },
    });
    expect(ended).toEqual([3]);
    current.client.stop();
  });

  it("never lets an older switch answer, push or listing undo a newer switch (ADR-153)", async () => {
    let answerList: ((body: ResponseBody) => void) | null = null;
    let settingsRevision = 0;
    const { client, transports } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type === "hello") {
            reply({
              type: "hello",
              protocol_version: 1,
              server_version: "test",
              device_id: "dev_test",
              daemon_machine_id: null,
              local_host: "host_test",
              hosts: [],
              daemon_timezone: "UTC",
              devices: true,
            });
            return true;
          }
          if (frame.body.type !== "devices") return false;
          if (frame.body.request.type === "list") {
            // Held, like a listing waiting on a stalled adb.
            answerList = reply;
            return true;
          }
          if (frame.body.request.type === "settings") {
            reply({
              type: "devices_settings",
              settings: {
                enabled: true,
                agent_tools: true,
                revision: settingsRevision,
                control: true,
                editable: true,
              },
            });
            return true;
          }
          return false;
        }),
    );
    client.start();
    await settle();
    resetDevicesStore(client);
    // The switches are read while a listing is still under way.
    const listing = refreshDevices(client);
    await loadDevicesSettings(client);
    expect(client.devicesSwitches).toMatchObject({ enabled: true, agent_tools: true });

    // Devices is turned off (here by another device) during the listing,
    // and the listing that started before it ends later, saying it was on.
    transports[0]?.frame({
      kind: "devices_enabled",
      enabled: false,
      agent_tools: true,
      revision: 2,
    });
    expect(client.devices).toBe(false);
    (answerList as unknown as (body: ResponseBody) => void)({
      type: "devices",
      view: {
        enabled: true,
        tools: [],
        devices: [],
        problems: [],
        control: true,
        hosts: [],
        open: [],
      },
    });
    await listing;
    expect(client.devices).toBe(false);

    // A read answered before that push, arriving after it, is older too.
    settingsRevision = 1;
    await loadDevicesSettings(client);
    expect(client.devicesSwitches).toMatchObject({ enabled: false, revision: 2 });

    // A new session starts the numbering again.
    transports[0]?.drop();
    await settle();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(client.devicesSwitches).toBeNull();
    await loadDevicesSettings(client);
    expect(client.devicesSwitches).toMatchObject({ enabled: true, revision: 1 });
    client.stop();
  });

  it("watches a device again on the next connection, also after a drop during setup, and holds an early still (ADR-153)", async () => {
    vi.useFakeTimers();
    const createUrl = URL.createObjectURL;
    const revokeUrl = URL.revokeObjectURL;
    URL.createObjectURL = vi.fn(() => "blob:still");
    URL.revokeObjectURL = vi.fn();
    try {
      let nextStream = 0;
      /** While false, watch requests get no answer, as if the link dropped first. */
      let answerWatch = true;
      /** A still sent on the stream about to be named, ahead of the answer. */
      let earlyStill = false;
      const { client, transports } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type === "hello") {
              reply({
                type: "hello",
                protocol_version: 1,
                server_version: "test",
                device_id: "dev_test",
                daemon_machine_id: null,
                local_host: "host_test",
                hosts: [],
                daemon_timezone: "UTC",
                devices: true,
              });
              return true;
            }
            if (frame.body.type !== "devices") return false;
            if (frame.body.request.type === "watch") {
              if (!answerWatch) return true;
              nextStream += 1;
              if (earlyStill) transports.at(-1)?.handlers?.onBinary?.(stillOn(nextStream, 1));
              reply({ type: "device_watch", stream_id: nextStream });
              return true;
            }
            reply({ type: "ack" });
            return true;
          }),
      );
      const stillOn = (streamId: number, seq: number) =>
        encodeBinaryFrame({
          kind: BinaryKind.DeviceFrame,
          streamId,
          seq,
          payload: new Uint8Array([0xff, 0xd8]),
        }).buffer as ArrayBuffer;
      const watches = (index: number) =>
        (transports[index]?.sent ?? []).filter(
          (frame) => frame.body.type === "devices" && frame.body.request.type === "watch",
        ).length;
      client.start();
      await vi.advanceTimersByTimeAsync(5);
      const states: DeviceStream[] = [];
      const watching = watchDevice(client, "emulator-5554", (state) => states.push(state));
      await vi.advanceTimersByTimeAsync(5);
      transports[0]?.handlers?.onBinary?.(stillOn(1, 1));
      expect(states.at(-1)).toMatchObject({ status: "live", seq: 1 });

      // The link drops with the watch live: the next connection watches
      // again, once, and its stills show.
      transports[0]?.drop();
      expect(states.at(-1)?.status).toBe("connecting");
      await vi.advanceTimersByTimeAsync(20);
      expect(watches(1)).toBe(1);
      transports[1]?.handlers?.onBinary?.(stillOn(2, 1));
      expect(states.at(-1)).toMatchObject({ status: "live", seq: 1 });

      // It drops again while the watch is still on its way.
      answerWatch = false;
      transports[1]?.drop();
      await vi.advanceTimersByTimeAsync(20);
      expect(watches(2)).toBe(1);
      transports[2]?.drop();
      answerWatch = true;
      earlyStill = true;
      await vi.advanceTimersByTimeAsync(20);
      expect(watches(3)).toBe(1);
      expect(states.some((state) => state.status === "error")).toBe(false);
      // The first still came before the answer that named its stream, and
      // is shown rather than dropped.
      expect(states.at(-1)).toMatchObject({ status: "live", seq: 1 });
      watching.stop();
      client.stop();
    } finally {
      URL.createObjectURL = createUrl;
      URL.revokeObjectURL = revokeUrl;
      vi.useRealTimers();
    }
  });

  it("holds an emulator's watch back after a drop until a listing begun on the new connection is in (ADR-153)", async () => {
    vi.useFakeTimers();
    const createUrl = URL.createObjectURL;
    URL.createObjectURL = vi.fn(() => "blob:still");
    try {
      /** While set, a listing waits for it. */
      let holdList: Promise<void> | null = null;
      const { client, transports } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type === "hello") {
              reply({
                type: "hello",
                protocol_version: 1,
                server_version: "test",
                device_id: "dev_test",
                daemon_machine_id: null,
                local_host: "host_test",
                hosts: [],
                daemon_timezone: "UTC",
                devices: true,
              });
              return true;
            }
            if (frame.body.type !== "devices") return false;
            const request = frame.body.request.type;
            if (request === "list") {
              const answer = () =>
                reply({
                  type: "devices",
                  view: {
                    enabled: true,
                    tools: [],
                    devices: [],
                    problems: [],
                    control: true,
                    hosts: [],
                    open: [],
                  },
                });
              if (holdList) void holdList.then(answer);
              else answer();
              return true;
            }
            reply(request === "watch" ? { type: "device_watch", stream_id: 1 } : { type: "ack" });
            return true;
          }),
      );
      const watches = (index: number) =>
        (transports[index]?.sent ?? []).filter(
          (frame) => frame.body.type === "devices" && frame.body.request.type === "watch",
        ).length;
      const emulator = { kind: "emulator" } as const;
      client.start();
      await vi.advanceTimersByTimeAsync(5);
      resetDevicesStore(client);
      // Only a listing with the Device tab open confirms.
      const closePanel = openDevicesPanel(client);
      expect(emulatorConfirmed(client, emulator)).toBe(false);
      await refreshDevices(client);
      expect(emulatorConfirmed(client, emulator)).toBe(true);
      const watching = watchDevice(
        client,
        "emulator-5554",
        () => undefined,
        () => emulatorConfirmed(client, emulator),
      );
      await vi.advanceTimersByTimeAsync(5);
      expect(watches(0)).toBe(1);

      // A listing is under way when the link drops: it began on the old
      // connection, so it confirms nothing.
      let release: () => void = () => undefined;
      holdList = new Promise<void>((resolve) => {
        release = resolve;
      });
      const before = refreshDevices(client);
      transports[0]?.drop();
      expect(emulatorConfirmed(client, emulator)).toBe(false);
      await before;
      expect(emulatorConfirmed(client, emulator)).toBe(false);
      // The next handshake does not watch the cached serial.
      await vi.advanceTimersByTimeAsync(20);
      expect(watches(1)).toBe(0);
      // A listing on the new connection confirms it, and the watch goes out.
      const after = refreshDevices(client);
      await vi.advanceTimersByTimeAsync(5);
      expect(emulatorConfirmed(client, emulator)).toBe(false);
      release();
      holdList = null;
      await after;
      expect(emulatorConfirmed(client, emulator)).toBe(true);
      watching.resume();
      await vi.advanceTimersByTimeAsync(5);
      expect(watches(1)).toBe(1);
      watching.stop();
      closePanel();
      client.stop();
    } finally {
      URL.createObjectURL = createUrl;
      vi.useRealTimers();
    }
  });

  it("keeps drafts on the client when the daemon predates prompt enhancement", async () => {
    const { client, transports } = harness();
    client.start();
    await expect(
      client.request({
        type: "enhance_prompt",
        prompt: "draft",
        instructions: "Use bullets.",
        harness: "claude_code",
        model: "sonnet",
        generator_id: null,
      }),
    ).rejects.toMatchObject({ proto: { code: "unsupported" } });
    expect(transports[0]?.sent.some((frame) => frame.body.type === "enhance_prompt")).toBe(false);
    client.stop();
  });

  it("never sends a computer sign-in to a daemon that does not offer it", async () => {
    // What a daemon from before ADR-096 answers an unknown request variant:
    // the frame does not parse, so the error goes out on id 0, which no
    // pending request has. Sent, the request would wait for its deadline.
    const oldDaemonAnswer =
      '{"kind":"response","id":0,"result":{"Err":{"code":"invalid_request",' +
      '"message":"frame is not valid client JSON: unknown variant `start_connect_sign_in`",' +
      '"hint":"Send a ClientFrame with an integer id and a tagged body"}}}';
    const helloWith = (extra: Partial<Extract<ResponseBody, { type: "hello" }>>) =>
      harness(
        () => {
          const transport: FakeTransport = new FakeTransport((frame, reply) => {
            if (frame.body.type === "hello") {
              reply({
                type: "hello",
                protocol_version: 1,
                server_version: "test",
                device_id: "dev_test",
                daemon_machine_id: null,
                local_host: "host_test",
                hosts: [],
                daemon_timezone: "Europe/Berlin",
                ...extra,
              });
              return true;
            }
            if (frame.body.type !== "cancel_connect_sign_in") return false;
            if (extra.connect_sign_in) reply({ type: "ack" });
            else transport.handlers?.onMessage(oldDaemonAnswer);
            return true;
          });
          return transport;
        },
        { requestTimeoutMs: 60_000 },
      );

    const older = helloWith({});
    older.client.start();
    expect(older.client.connectSignIn).toBe(false);
    const error = await older.client
      .request({ type: "cancel_connect_sign_in" })
      .catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(ReinRequestError);
    expect((error as ReinRequestError).proto.code).toBe("unsupported");
    expect(clientSource((error as ReinRequestError).proto)?.kind).toBe("connectSignInUnsupported");
    const sent = older.transports[0]?.sent ?? [];
    expect(sent.map((frame) => frame.body.type)).not.toContain("cancel_connect_sign_in");
    older.client.stop();

    const current = helloWith({ connect_sign_in: true });
    current.client.start();
    expect((await current.client.request({ type: "cancel_connect_sign_in" })).type).toBe("ack");
    expect(current.client.connectSignIn).toBe(true);
    current.client.stop();
  });

  it("correlates responses by frame id regardless of arrival order", async () => {
    const pending: Array<{ reply: Reply }> = [];
    const { client, transports } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type === "list_threads") {
            pending.push({ reply });
            return true;
          }
          return false;
        }),
    );

    client.start();
    await settle();
    expect(client.getSnapshot().status).toBe("online");

    const first = client.request({ type: "list_threads", filter: EMPTY_FILTER });
    const second = client.request({ type: "create_thread", ...createBody() });
    await settle();
    expect(pending).toHaveLength(1);

    const request = pending[0];
    if (!request) throw new Error("request was not captured");
    request.reply({ type: "threads", threads: [] });

    await expect(first).resolves.toMatchObject({ type: "threads" });
    await expect(second).resolves.toMatchObject({ type: "ack" });
    expect(transports[0]?.sent.length).toBeGreaterThanOrEqual(4);
  });

  it("fails a waiting request with the transport's own kind, worded again in Japanese", async () => {
    // The daemon never answers the send, so it is still waiting when the
    // transport closes.
    const transport = new FakeTransport((frame) => frame.body.type === "send_message");
    const { client } = harness(() => transport);
    try {
      client.start();
      await settle();

      const pending = client.request({
        type: "send_message",
        thread_id: "t1",
        text: "hi",
        attachments: [],
        steer: false,
      });
      const failure = pending.then(
        () => null,
        (error: unknown) => error,
      );
      await settle();
      transport.handlers?.onClose({
        code: 1011,
        reason: "Every secure path closed.",
        wasClean: false,
        error: { kind: "allPathsClosed" },
      });

      const error = await failure;
      if (!(error instanceof ReinRequestError)) throw new Error("expected a request error");
      expect(errorWords(error.proto).message).toBe("Every secure path to the daemon closed.");
      await setLocalePreference("ja");
      expect(errorWords(error.proto).message).toBe("デーモンへの安全な経路がすべて閉じました。");
    } finally {
      await setLocalePreference("system");
      client.stop();
    }
  });

  it("rejects a request that outlives its timeout", async () => {
    const transport = new FakeTransport();
    transport.answerAll = false;
    const { client } = harness(() => transport, { requestTimeoutMs: 20 });

    client.start();
    await settle();

    await expect(
      client.request({
        type: "send_message",
        thread_id: "t1",
        text: "hi",
        attachments: [],
        steer: false,
      }),
    ).rejects.toMatchObject({ proto: { code: "internal" } });
  });

  it("extends the default wait on a poor link but respects an explicit deadline", async () => {
    vi.useFakeTimers();
    const transport = Object.assign(new FakeTransport(), { slackMs: () => 15_000 });
    const { client } = harness(() => transport, { requestTimeoutMs: 1_000 });
    try {
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      transport.answerAll = false;
      const expired = vi.fn();
      const normal = client.request({ type: "list_hosts" }).catch(expired);
      const fixed = client.request({ type: "list_hosts" }, { timeoutMs: 1_000 }).catch(expired);
      await vi.advanceTimersByTimeAsync(1_001);
      expect(expired).toHaveBeenCalledTimes(1);
      await fixed;
      await vi.advanceTimersByTimeAsync(15_000);
      expect(expired).toHaveBeenCalledTimes(2);
      await normal;
    } finally {
      client.stop();
      vi.useRealTimers();
    }
  });

  it("keeps a slow thread page alive while fragments arrive, up to two minutes", async () => {
    vi.useFakeTimers();
    let lastBulk: number | undefined;
    const transport = Object.assign(new FakeTransport(), {
      slackMs: () => 15_000,
      lastBulkAt: () => lastBulk,
    });
    const { client } = harness(() => transport);
    try {
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const read = { type: "get_thread", thread_id: "t1", since_seq: 0 } as const;
      const expired = vi.fn();
      const page = client.request(read).catch(expired);
      const fixed = client.request(read, { timeoutMs: 10_000 }).catch(expired);
      const listing = client.request({ type: "list_threads", filter: EMPTY_FILTER });
      await settle();
      const id = transport.sentId("list_threads");
      for (let i = 0; i < 14; i++) {
        await vi.advanceTimersByTimeAsync(8_192);
        lastBulk = Date.now();
        if (i === 8) transport.reply(id, { type: "threads", threads: [] });
      }
      await fixed;
      expect(await listing).toMatchObject({ type: "threads" });
      expect(expired).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(120_001 - 14 * 8_192);
      await page;
      expect(expired).toHaveBeenCalledTimes(2);
    } finally {
      client.stop();
      vi.useRealTimers();
    }
  });

  it("allows a slow upload replay before a thread page, only for requests behind it", async () => {
    vi.useFakeTimers();
    let lastBulk: number | undefined;
    const transport = Object.assign(new FakeTransport(), { lastBulkAt: () => lastBulk });
    const { client } = harness(() => transport);
    try {
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const read = { type: "get_thread", thread_id: "t1", since_seq: 0 } as const;
      const expired = vi.fn();
      const older = client.request(read).catch(expired);
      await settle();
      const acknowledgements = Array.from({ length: 16 }, () => client.trackUploadChunk());
      const listing = client.request({ type: "list_threads", filter: EMPTY_FILTER });
      const fixed = client.request(read, { timeoutMs: 10_000 }).catch(expired);
      await settle();
      const id = transport.sentId("list_threads");
      for (const acknowledge of acknowledgements) {
        await vi.advanceTimersByTimeAsync(6_000);
        transport.handlers?.onBinary?.(new ArrayBuffer(16));
        acknowledge();
      }
      expect(expired).toHaveBeenCalledTimes(2);
      await Promise.all([older, fixed]);
      // The page itself takes the total past two minutes.
      for (let i = 0; i < 5; i++) {
        await vi.advanceTimersByTimeAsync(8_192);
        lastBulk = Date.now();
      }
      transport.reply(id, { type: "threads", threads: [] });
      expect(await listing).toMatchObject({ type: "threads" });
    } finally {
      client.stop();
      vi.useRealTimers();
    }
  });

  it("lets upload control replies follow a large thread page within the progress budget", async () => {
    vi.useFakeTimers();
    let lastBulk: number | undefined;
    const transport = Object.assign(new FakeTransport(), { lastBulkAt: () => lastBulk });
    const { client } = harness(() => transport);
    try {
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const begin = client.request({ type: "begin_upload", name: "a", size: 1, mime_hint: null });
      const query = client.request({ type: "query_upload", upload_id: "b" });
      const commit = { type: "commit_upload", upload_id: "c", blake3: "00" } as const;
      const committed = client.request(commit);
      const expired = vi.fn();
      const fixed = client.request(commit, { timeoutMs: 10_000 }).catch(expired);
      for (let i = 0; i < 5; i++) {
        await vi.advanceTimersByTimeAsync(8_192);
        lastBulk = Date.now();
      }
      expect(expired).toHaveBeenCalledTimes(1);
      await fixed;
      const id = (type: string) => transport.sentId(type);
      transport.reply(id("begin_upload"), {
        type: "upload_started",
        upload: { upload_id: "a", stream_id: 1, chunk_size: 32768 },
      });
      transport.reply(id("query_upload"), {
        type: "upload_status",
        upload: { upload_id: "b", stream_id: 2, received_bytes: 0, size: 1, committed: null },
      });
      transport.reply(id("commit_upload"), {
        type: "upload_committed",
        blob: {
          id: "00",
          name: "c",
          size: 1,
          mime: "text/plain",
          created_at: "",
          has_thumbnail: false,
        },
      });
      expect(await begin).toMatchObject({ type: "upload_started" });
      expect(await query).toMatchObject({ type: "upload_status" });
      expect(await committed).toMatchObject({ type: "upload_committed" });
    } finally {
      client.stop();
      vi.useRealTimers();
    }
  });

  it("allows file metadata to follow a large thread reply within its progress budget", async () => {
    vi.useFakeTimers();
    let lastBulk: number | undefined;
    const transport = Object.assign(new FakeTransport(), { lastBulkAt: () => lastBulk });
    const { client } = harness(() => transport);
    try {
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const file = {
        type: "fs_download",
        host: "host_test",
        workspace: "/work",
        path: "file",
      } as const;
      const download = client.request(file);
      const expired = vi.fn();
      const fixed = client.request(file, { timeoutMs: 10_000 }).catch(expired);
      await settle();
      const request = transport.sent.find((frame) => frame.body.type === "fs_download");
      if (!request) throw new Error("missing download request");
      for (let i = 0; i < 5; i++) {
        await vi.advanceTimersByTimeAsync(8_192);
        lastBulk = Date.now();
      }
      transport.reply(request.id, { type: "fs_download", name: "file", size: 2, stream_id: 1 });
      expect(await download).toMatchObject({ type: "fs_download", stream_id: 1 });
      await fixed;
      expect(expired).toHaveBeenCalledTimes(1);
    } finally {
      client.stop();
      vi.useRealTimers();
    }
  });

  it("fits two simultaneous thread downloads on a 64 kbit/s relay socket", async () => {
    vi.useFakeTimers();
    const bulk: Array<number | undefined> = [];
    const machines = [0, 1].map((index) => {
      const transport = Object.assign(new FakeTransport(), {
        slackMs: () => 15_000,
        lastBulkAt: () => bulk[index],
      });
      const { client } = harness(() => transport);
      client.start();
      return { client, transport };
    });
    try {
      await vi.advanceTimersByTimeAsync(1);
      const pages = machines.map(({ client }) =>
        client.request({ type: "list_threads", filter: EMPTY_FILTER }),
      );
      // One second round trip, then alternating 64 KiB records with
      // framing overhead. Each machine sees only its own progress.
      await vi.advanceTimersByTimeAsync(1_000);
      for (let round = 0; round < 3; round += 1) {
        for (const [index, { transport }] of machines.entries()) {
          await vi.advanceTimersByTimeAsync(8_300);
          bulk[index] = Date.now();
          if (round === 2) {
            const id = transport.sentId("list_threads");
            transport.reply(id, { type: "threads", threads: [] });
          }
        }
      }
      expect(await Promise.all(pages)).toHaveLength(2);
    } finally {
      for (const { client } of machines) client.stop();
      vi.useRealTimers();
    }
  });

  it("stops waiting for a partial thread response after 25 seconds without progress", async () => {
    vi.useFakeTimers();
    const transport = Object.assign(new FakeTransport(), { slackMs: () => 15_000 });
    const { client } = harness(() => transport);
    try {
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const expired = vi.fn();
      const page = client
        .request({ type: "get_thread", thread_id: "t1", since_seq: 0 })
        .catch(expired);
      await vi.advanceTimersByTimeAsync(18_000);
      transport.handlers?.onMessage(
        JSON.stringify({ kind: "chunk", index: 0, last: false, data: "{" }),
      );
      await vi.advanceTimersByTimeAsync(24_999);
      expect(expired).not.toHaveBeenCalled();
      await vi.advanceTimersByTimeAsync(2);
      await page;
      expect(expired).toHaveBeenCalledTimes(1);
    } finally {
      client.stop();
      vi.useRealTimers();
    }
  });

  it("rejects with the daemon's protocol error", async () => {
    const transport = new FakeTransport((frame) => {
      if (frame.body.type === "send_message") {
        transport.fail(frame.id, "unsupported");
        return true;
      }
      return false;
    });
    const { client } = harness(() => transport);

    client.start();
    await settle();

    await expect(
      client.request({
        type: "send_message",
        thread_id: "t1",
        text: "hi",
        attachments: [],
        steer: false,
      }),
    ).rejects.toMatchObject({ proto: { code: "unsupported" } });
  });

  it("names itself as the source of every feature frame, so a background one is dropped", async () => {
    const transport = new FakeTransport();
    const { client } = harness(() => transport);
    const seen: string[] = [];
    const stops = [
      onUsageFrame((event) => seen.push(`usage:${event.type}`)),
      onHarnessModelsFrame(() => seen.push("models")),
      onScheduleFrame(() => seen.push("schedule")),
      onAccountLimitsFrame(() => seen.push("limits")),
    ];
    const send = () => {
      transport.frame({
        kind: "usage_event",
        event: { type: "schedule_changed", schedule: null },
      } as ServerFrame);
      transport.frame({ kind: "harness_models_event", catalog: {} } as ServerFrame);
      transport.frame({
        kind: "schedule_event",
        event: { kind: "removed", task_id: "task_1" },
      } as ServerFrame);
      transport.frame({ kind: "account_limits_changed", report: {} } as ServerFrame);
    };
    client.start();
    await settle();
    try {
      // Another client is in front: this one is kept in the background.
      setFrameFront((source) => source !== client);
      send();
      // Only task frames come from a computer in the background: Settings
      // lists every computer's tasks (ADR-159).
      expect(seen).toEqual(["schedule"]);
      seen.length = 0;
      setFrameFront((source) => source === client);
      send();
      expect(seen).toEqual(["usage:schedule_changed", "models", "schedule", "limits"]);
    } finally {
      setFrameFront(null);
      for (const stop of stops) stop();
      client.stop();
    }
  });

  it("hears a release its daemon finds after the hello (ADR-138)", async () => {
    const transport = new FakeTransport();
    const { client } = harness(() => transport);
    const heard: Array<string | null> = [];
    const stop = client.onHostUpdateAvailable((version) => heard.push(version));
    client.start();
    await settle();
    try {
      transport.frame({ kind: "host_update_available", available_version: "2.6.0" });
      transport.frame({ kind: "host_update_available", available_version: null });
      expect(heard).toEqual(["2.6.0", null]);
    } finally {
      stop();
      client.stop();
    }
  });

  it("reads the computer's colour from its hello and folds an early push into the ready (ADR-150)", async () => {
    vi.useFakeTimers();
    try {
      let answerSubscribe: Reply | null = null;
      const colors: Array<string | null | undefined> = [];
      const supported: Array<boolean | undefined> = [];
      const { client, transports } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type === "hello") {
              reply({
                type: "hello",
                protocol_version: 1,
                server_version: "2.7.0",
                device_id: "dev_test",
                daemon_machine_id: null,
                local_host: "host_test",
                hosts: [],
                daemon_timezone: "UTC",
                machine_appearance: true,
                appearance: { color: "teal" },
              });
              return true;
            }
            if (frame.body.type !== "subscribe") return false;
            answerSubscribe = reply;
            return true;
          }),
      );
      const heard: Array<string | null> = [];
      const stopHeard = client.onMachineAppearance((appearance) => heard.push(appearance.color));
      const stopReady = client.onReady((info) => {
        colors.push(info.appearance?.color);
        supported.push(info.machineAppearance);
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      // Another device changed it while this one subscribed: the newer
      // colour wins over the hello's.
      transports[0]?.frame({ kind: "machine_appearance", appearance: { color: "rose" } });
      (answerSubscribe as Reply | null)?.({ type: "subscribed", replay_through: 0 });
      await settle();
      expect(colors).toEqual(["rose"]);
      expect(supported).toEqual([true]);
      expect(heard).toEqual([]);
      transports[0]?.frame({ kind: "machine_appearance", appearance: { color: null } });
      expect(heard).toEqual([null]);
      stopHeard();
      stopReady();
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("follows the phone widgets, and asks no older daemon for them (ADR-276)", async () => {
    const run = async (supported: boolean) => {
      const { client, transports } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type === "home_widgets") {
              reply({ type: "home_widgets", view: { revision: 1, widgets: [] } });
              return true;
            }
            if (frame.body.type !== "hello") return false;
            reply({
              type: "hello",
              protocol_version: 1,
              server_version: "2.10.0",
              device_id: "dev_test",
              daemon_machine_id: null,
              local_host: "host_test",
              hosts: [],
              daemon_timezone: "UTC",
              ...(supported ? { home_widgets: true } : {}),
            });
            return true;
          }),
      );
      const heard: number[] = [];
      client.onHomeWidgets((view) => heard.push(view.revision));
      client.start();
      await settle();
      const answer = await client
        .request({ type: "home_widgets", request: { type: "list" } })
        .catch((caught: unknown) => caught);
      transports[0]?.frame({ kind: "home_widgets_changed", view: { revision: 2, widgets: [] } });
      client.stop();
      return { answer, heard };
    };
    const current = await run(true);
    expect(current.answer).toEqual({ type: "home_widgets", view: { revision: 1, widgets: [] } });
    expect(current.heard).toEqual([2]);
    const older = await run(false);
    expect(clientSource((older.answer as ReinRequestError).proto)?.kind).toBe(
      "homeWidgetsUnsupported",
    );
  });

  it("offers the app's look only to a daemon whose agents may ask about it", async () => {
    for (const supported of [false, true]) {
      const { client, transports } = harness(() => {
        const transport = new FakeTransport((frame, reply) => {
          if (frame.body.type !== "app_appearance") return false;
          reply({ type: "ack" });
          return true;
        });
        if (supported) transport.hello = { app_appearance: true };
        return transport;
      });
      client.start();
      await settle();
      expect(client.appAppearance).toBe(supported);
      const answer = await client
        .request({ type: "app_appearance", request: { type: "host", active: true, version: 1 } })
        .catch((caught: unknown) => caught);
      const sent = (transports[0]?.sent ?? []).filter(
        (frame) => frame.body.type === "app_appearance",
      );
      expect(sent).toHaveLength(supported ? 1 : 0);
      if (supported) {
        expect(answer).toEqual({ type: "ack" });
      } else {
        expect(answer).toBeInstanceOf(ReinRequestError);
        expect(clientSource((answer as ReinRequestError).proto)?.kind).toBe(
          "appAppearanceUnsupported",
        );
      }
      client.stop();
    }
  });

  it("notes an account's removal, and that the same computer lists it again later", async () => {
    const accounts = [{ account_id: "acct_client" }];
    const { client } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type === "forge_remove_account") reply({ type: "ack" });
          else if (frame.body.type === "forge_list_accounts") {
            reply({
              type: "forge_accounts",
              accounts,
              capabilities: [],
            } as unknown as ResponseBody);
          } else return false;
          return true;
        }),
    );
    client.start();
    await settle();
    const clock = vi.spyOn(Date, "now");
    const at = Date.now();
    clock.mockReturnValue(at + 10);
    await client.request({ type: "forge_remove_account", account_id: "acct_client" });
    expect(removedAccounts()).toContain("acct_client");
    clock.mockReturnValue(at + 20);
    await client.request({ type: "forge_list_accounts" });
    expect(removedAccounts()).not.toContain("acct_client");
    clock.mockRestore();
    client.stop();
  });

  // Checked by the type checker: a request missing from the table reads as `ack`.
  it("types capacity, forge and issue tracker answers as the daemon sends them", () => {
    type Answer<T extends ClientRequest["type"]> = ResponseOf<T>["type"];
    expectTypeOf<Answer<"get_machine_capacity">>().toEqualTypeOf<"machine_capacity">();
    expectTypeOf<Answer<"forge_get_pr_stack">>().toEqualTypeOf<"forge_pr_stack">();
    expectTypeOf<Answer<"forge_merge_pr_stack">>().toEqualTypeOf<"forge_pr_stack_changed">();
    expectTypeOf<Answer<"forge_create_issue">>().toEqualTypeOf<"forge_issue">();
    expectTypeOf<Answer<"delete_issue_filter">>().toEqualTypeOf<"issue_filters">();
    expectTypeOf<Answer<"jira_connect">>().toEqualTypeOf<"jira_accounts">();
    expectTypeOf<Answer<"jira_transition_issue">>().toEqualTypeOf<"jira_issue">();
    expectTypeOf<Answer<"jira_remove_account">>().toEqualTypeOf<"ack">();
    expectTypeOf<Answer<"app_appearance">>().toEqualTypeOf<"ack">();
  });

  it("never sends a colour picked during a slow hello to a daemon that cannot keep one (ADR-150)", async () => {
    const hellos: Reply[] = [];
    const { client, transports } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type !== "hello") return false;
          // The hello waits, so the write below is queued behind it.
          hellos.push(reply);
          return true;
        }),
    );
    client.start();
    const queued = client
      .request({ type: "set_machine_appearance", appearance: { color: "teal" } })
      .catch((caught: unknown) => caught);
    await settle();
    expect(hellos).toHaveLength(1);
    // An older daemon: its hello says nothing about a computer colour.
    hellos[0]?.({
      type: "hello",
      protocol_version: 1,
      server_version: "2.5.0",
      device_id: "dev_test",
      daemon_machine_id: null,
      local_host: "host_test",
      hosts: [],
      daemon_timezone: "UTC",
    });
    const error = await queued;
    expect(error).toBeInstanceOf(ReinRequestError);
    expect(clientSource((error as ReinRequestError).proto)?.kind).toBe(
      "machineAppearanceUnsupported",
    );
    const sent = (transports[0]?.sent ?? []).map((frame) => frame.body.type);
    expect(sent).not.toContain("set_machine_appearance");
    client.stop();
  });

  it("never sends a secret answer to a daemon without secret cards (ADR-151)", async () => {
    const hellos: Reply[] = [];
    const { client, transports } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type !== "hello") return false;
          hellos.push(reply);
          return true;
        }),
    );
    client.start();
    const queued = client
      .request({
        type: "answer_secret_request",
        thread_id: "th_1",
        request_id: "sr_1",
        answer: { type: "decline" },
      })
      .catch((caught: unknown) => caught);
    await settle();
    // An older daemon: its hello says nothing about secrets.
    hellos[0]?.({
      type: "hello",
      protocol_version: 1,
      server_version: "2.6.0",
      device_id: "dev_test",
      daemon_machine_id: null,
      local_host: "host_test",
      hosts: [],
      daemon_timezone: "UTC",
    });
    const error = await queued;
    expect(error).toBeInstanceOf(ReinRequestError);
    expect(clientSource((error as ReinRequestError).proto)?.kind).toBe("secretsUnsupported");
    const sent = (transports[0]?.sent ?? []).map((frame) => frame.body.type);
    expect(sent).not.toContain("answer_secret_request");
    client.stop();
  });

  it("answers a search cancel itself for a daemon that cannot parse it (ADR-209)", async () => {
    const hellos: Reply[] = [];
    const { client, transports } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type !== "hello") return false;
          hellos.push(reply);
          return true;
        }),
    );
    client.start();
    const queued = client.request({ type: "fs_search_cancel", search_id: "search-1" });
    await settle();
    // An older daemon: its hello says nothing about cancelling searches.
    hellos[0]?.({
      type: "hello",
      protocol_version: 1,
      server_version: "2.7.0",
      device_id: "dev_test",
      daemon_machine_id: null,
      local_host: "host_test",
      hosts: [],
      daemon_timezone: "UTC",
    });
    await expect(queued).resolves.toEqual({ type: "ack" });
    const sent = (transports[0]?.sent ?? []).map((frame) => frame.body.type);
    expect(sent).not.toContain("fs_search_cancel");
    client.stop();
  });

  it("never sends a revert's guarded delete to a daemon that ignores the etag (ADR-222)", async () => {
    const { client, transports } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type !== "fs_delete") return false;
          reply({
            type: "fs_deleted",
            result: { path: frame.body.path, trash_id: "t1", trashed_to: "/trash" },
          });
          return true;
        }),
    );
    client.start();
    await settle();
    // The default hello is an older daemon's: no `guarded_delete`.
    const guarded = await client
      .request({
        type: "fs_delete",
        host: "host_test",
        workspace: "/w",
        path: "a.ts",
        base_etag: "e1",
      })
      .catch((caught: unknown) => caught);
    expect(guarded).toBeInstanceOf(ReinRequestError);
    expect(clientSource((guarded as ReinRequestError).proto)?.kind).toBe(
      "guardedDeleteUnsupported",
    );
    // A plain delete (the file tree's) still works with that daemon.
    const plain = await client.request({
      type: "fs_delete",
      host: "host_test",
      workspace: "/w",
      path: "b.ts",
    });
    expect(plain.type).toBe("fs_deleted");
    const deletes = (transports[0]?.sent ?? []).filter((frame) => frame.body.type === "fs_delete");
    expect(deletes.map((frame) => (frame.body as { path: string }).path)).toEqual(["b.ts"]);
    client.stop();
  });

  it("allows an older host to transcribe a plain recording but never one marked local", async () => {
    const transport = new FakeTransport((frame, reply) => {
      if (frame.body.type !== "transcribe_audio") return false;
      reply({ type: "transcription", text: "heard" });
      return true;
    });
    const { client } = harness(() => transport);
    client.start();
    await settle();
    await expect(
      client.request({ type: "transcribe_audio", blob: "audio" }),
    ).resolves.toMatchObject({
      text: "heard",
    });
    await expect(
      client.request({ type: "transcribe_audio", blob: "audio", local_only: true }),
    ).rejects.toBeInstanceOf(ReinRequestError);
    client.stop();
  });

  it("refuses recordings on a host that ignores the original destination", async () => {
    const transport = new FakeTransport((frame, reply) => {
      if (frame.body.type !== "transcribe_audio") return false;
      reply({ type: "transcription", text: "unsafe" });
      return true;
    });
    transport.hello = { local_speech: true, local_speech_guard: true, speech_epochs: true };
    const { client } = harness(() => transport);
    client.start();
    await settle();
    expect(client.keepsSpeechLocal).toBe(false);
    await expect(
      client.request({ type: "transcribe_audio", blob: "audio", speech_epoch: "before" }),
    ).rejects.toBeInstanceOf(ReinRequestError);
    expect(transport.sent.some((frame) => frame.body.type === "transcribe_audio")).toBe(false);
    client.stop();
  });

  it("never sends a delegation's limits to a daemon that would ignore them", async () => {
    const spawn = (launch?: SubagentLaunch) =>
      ({
        type: "subagent",
        request: {
          type: "spawn_subagent",
          request: {
            parent_thread: "th_a",
            task: "look into it",
            harness: null,
            host: null,
            model: null,
            isolation: "shared",
            context: { kind: "none" },
            budget: { max_turns: null, max_wall_time_secs: null, max_tokens: null },
            ...(launch ? { launch } : {}),
          },
        },
      }) as const;
    for (const supported of [false, true]) {
      const { client, transports } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type === "hello") {
              reply({
                type: "hello",
                protocol_version: 1,
                server_version: "test",
                device_id: "dev_test",
                daemon_machine_id: null,
                local_host: "host_test",
                hosts: [],
                daemon_timezone: "UTC",
                ...(supported ? { subagent_launch: true } : {}),
              });
              return true;
            }
            if (frame.body.type !== "subagent") return false;
            reply({ type: "ack" });
            return true;
          }),
      );
      client.start();
      await settle();
      expect(client.subagentLaunch).toBe(supported);
      const limited: SubagentLaunch[] = [
        { mode: "approval_required" },
        { plan: true },
        { title: "Audit" },
        { role: "reviewer" },
        { agent_id: "deepseek" },
      ];
      for (const launch of limited) {
        const answer = client.request(spawn(launch)).catch((caught: unknown) => caught);
        if (supported) {
          await expect(answer).resolves.toEqual({ type: "ack" });
        } else {
          const error = await answer;
          expect(error).toBeInstanceOf(ReinRequestError);
          expect(clientSource((error as ReinRequestError).proto)?.kind).toBe(
            "subagentLaunchUnsupported",
          );
        }
      }
      // A plain delegation, or one that only names itself, goes anywhere.
      await client.request(spawn());
      await client.request(spawn({ request_id: "req-1" }));
      const sent = (transports[0]?.sent ?? []).filter((frame) => frame.body.type === "subagent");
      expect(sent).toHaveLength(supported ? limited.length + 2 : 2);
      client.stop();
    }
  });

  it("never sends the MCP editor's create or update to a daemon that cannot parse them", async () => {
    const hello = (mcpEdits: boolean): ResponseBody => ({
      type: "hello",
      protocol_version: 1,
      server_version: "test",
      device_id: "dev_test",
      daemon_machine_id: null,
      local_host: "host_test",
      hosts: [],
      daemon_timezone: "UTC",
      ...(mcpEdits ? { mcp_edits: true } : {}),
    });
    const input = {
      name: "github",
      transport: { type: "stdio" as const, command: "npx", args: [], cwd: null, env: [] },
      tags: [],
      enabled: { by_harness: [], by_machine: [] },
    };
    for (const mcpEdits of [false, true]) {
      const { client, transports } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type === "hello") {
              reply(hello(mcpEdits));
              return true;
            }
            if (frame.body.type !== "mcp") return false;
            reply({ type: "ack" });
            return true;
          }),
      );
      client.start();
      await settle();
      expect(client.mcpEdits).toBe(mcpEdits);
      const created = client
        .request({ type: "mcp", request: { type: "create", input } })
        .catch((caught: unknown) => caught);
      if (mcpEdits) {
        await expect(created).resolves.toEqual({ type: "ack" });
      } else {
        const error = await created;
        expect(error).toBeInstanceOf(ReinRequestError);
        expect(clientSource((error as ReinRequestError).proto)?.kind).toBe("mcpEditsUnsupported");
        // The old request still goes.
        await client.request({ type: "mcp", request: { type: "upsert", input } });
      }
      const sent = (transports[0]?.sent ?? [])
        .filter((frame) => frame.body.type === "mcp")
        .map((frame) => (frame.body as { request: { type: string } }).request.type);
      expect(sent).toEqual(mcpEdits ? ["create"] : ["upsert"]);
      client.stop();
    }
  });

  it("sends a guarded delete to a daemon that checks the etag", async () => {
    const { client, transports } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type === "hello") {
            reply({
              type: "hello",
              protocol_version: 1,
              server_version: "test",
              device_id: "dev_test",
              daemon_machine_id: null,
              local_host: "host_test",
              hosts: [],
              daemon_timezone: "UTC",
              guarded_delete: true,
            });
            return true;
          }
          if (frame.body.type !== "fs_delete") return false;
          reply({
            type: "fs_deleted",
            result: { path: frame.body.path, trash_id: "t1", trashed_to: "/trash" },
          });
          return true;
        }),
    );
    client.start();
    await settle();
    // A daemon with only the first delete guard still follows linked writes
    // and cannot verify a checkpoint for either mutation.
    const review = {
      host: "host_test",
      workspace: "/w",
      path: "a.ts",
      base_etag: "e1",
      revert: { kind: "agent_turn", thread_id: "th", turn_id: "turn" },
    } as const;
    await expect(
      client.request({ type: "fs_write", ...review, content: "before" }),
    ).rejects.toMatchObject({ proto: { code: "unsupported" } });
    await expect(client.request({ type: "fs_delete", ...review })).rejects.toMatchObject({
      proto: { code: "unsupported" },
    });
    expect(
      transports[0]?.sent.some(
        (frame) => frame.body.type === "fs_write" || frame.body.type === "fs_delete",
      ),
    ).toBe(false);
    const deleted = await client.request({
      type: "fs_delete",
      host: "host_test",
      workspace: "/w",
      path: "a.ts",
      base_etag: "e1",
    });
    expect(deleted.type).toBe("fs_deleted");
    const sent = (transports[0]?.sent ?? []).find((frame) => frame.body.type === "fs_delete");
    expect((sent?.body as { base_etag?: string } | undefined)?.base_etag).toBe("e1");
    client.stop();
  });

  it("folds a release pushed while subscribing into that handshake's ready (ADR-138)", async () => {
    vi.useFakeTimers();
    try {
      let answerSubscribe: Reply | null = null;
      const offered: Array<string | undefined> = [];
      const { client, transports } = harness(
        (context) =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type === "hello") {
              reply({
                type: "hello",
                protocol_version: 1,
                server_version: "2.5.0",
                device_id: "dev_test",
                daemon_machine_id: null,
                local_host: "host_test",
                hosts: [],
                daemon_timezone: "UTC",
                self_update: {
                  method: "daemon",
                  blocked: null,
                  allowed: true,
                  busy: false,
                  not_applied_version: null,
                  // The reconnect's hello still names the release.
                  ...(context.attempt > 0 ? { available_version: "2.6.0" } : {}),
                },
              });
              return true;
            }
            if (frame.body.type !== "subscribe") return false;
            answerSubscribe = reply;
            return true;
          }),
      );
      const heard: Array<string | null> = [];
      const stopHeard = client.onHostUpdateAvailable((version) => heard.push(version));
      const stopReady = client.onReady((info) => offered.push(info.selfUpdate?.available_version));
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      expect(answerSubscribe).not.toBeNull();

      // First connect: the feed answered while the subscribe was in flight.
      transports[0]?.frame({ kind: "host_update_available", available_version: "2.6.0" });
      (answerSubscribe as Reply | null)?.({ type: "subscribed", replay_through: 0 });
      await settle();
      expect(offered).toEqual(["2.6.0"]);
      expect(heard).toEqual([]);

      // After the ready, a push is heard as it comes.
      transports[0]?.frame({ kind: "host_update_available", available_version: "2.6.1" });
      expect(heard).toEqual(["2.6.1"]);

      // Reconnect: the hello offers 2.6.0, then the release is withdrawn
      // while the gap replays.
      answerSubscribe = null;
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);
      expect(answerSubscribe).not.toBeNull();
      transports[1]?.frame({ kind: "host_update_available", available_version: null });
      (answerSubscribe as Reply | null)?.({ type: "subscribed", replay_through: 0 });
      await settle();
      expect(offered).toEqual(["2.6.0", undefined]);
      expect(heard).toEqual(["2.6.1"]);
      stopHeard();
      stopReady();
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("reads the load from the hello, and a newer push wins (ADR-140)", async () => {
    const load = (memory: "none" | "elevated" | "severe") => ({
      memory,
      disk: "none" as const,
      cpu: "none" as const,
      since: {},
      agents: [],
      agents_by: "memory" as const,
    });
    let answerSubscribe: Reply | null = null;
    const { client, transports } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type === "hello") {
            reply({
              type: "hello",
              protocol_version: 1,
              server_version: "2.7.0",
              device_id: "dev_test",
              daemon_machine_id: null,
              local_host: "host_test",
              hosts: [],
              daemon_timezone: "UTC",
              host_load: load("elevated"),
            });
            return true;
          }
          if (frame.body.type !== "subscribe") return false;
          answerSubscribe = reply;
          return true;
        }),
    );
    const ready: Array<string | undefined> = [];
    const heard: string[] = [];
    const stopReady = client.onReady((info) => ready.push(info.hostLoad?.memory));
    const stopHeard = client.onHostLoad((next) => heard.push(next.memory));
    client.start();
    await settle();
    // A change pushed before the ready is newer than the hello.
    transports[0]?.frame({ kind: "host_load_changed", load: load("severe") });
    (answerSubscribe as Reply | null)?.({ type: "subscribed", replay_through: 0 });
    await settle();
    expect(ready).toEqual(["severe"]);
    transports[0]?.frame({ kind: "host_load_changed", load: load("none") });
    expect(heard).toEqual(["severe", "none"]);
    stopReady();
    stopHeard();
    client.stop();
  });

  it("subscribes to every topic unless it is told which", async () => {
    const all = new FakeTransport();
    const everything = harness(() => all).client;
    everything.start();
    await settle();
    const hosts = new FakeTransport();
    const sideSession = harness(() => hosts, { topics: ["hosts"] }).client;
    sideSession.start();
    await settle();
    try {
      const topics = (transport: FakeTransport) =>
        transport.sent.flatMap((frame) =>
          frame.body.type === "subscribe" ? [frame.body.topics] : [],
        );
      expect(topics(all)).toEqual([["all"]]);
      expect(topics(hosts)).toEqual([["hosts"]]);
    } finally {
      everything.stop();
      sideSession.stop();
    }
  });

  it("drops duplicate and out-of-order events by sequence", async () => {
    const transport = new FakeTransport();
    const { client, events } = harness(() => transport);

    client.start();
    await settle();

    transport.emit(3, { type: "agent_state_changed", thread_id: "t1", state: "thinking" });
    transport.emit(2, { type: "agent_state_changed", thread_id: "t1", state: "idle" });
    transport.emit(3, { type: "agent_state_changed", thread_id: "t1", state: "thinking" });
    transport.emit(4, { type: "agent_state_changed", thread_id: "t1", state: "done" });

    expect(events.map((envelope) => envelope.seq)).toEqual([3, 4]);
  });

  it("delivers a host list change that reuses the current sequence", async () => {
    const transport = new FakeTransport();
    const { client, events } = harness(() => transport);

    client.start();
    await settle();

    transport.emit(5, { type: "agent_state_changed", thread_id: "t1", state: "thinking" });
    // A host switched off for the account (ADR-057): transient, so it carries
    // the daemon's watermark instead of a new sequence number.
    transport.emit(5, { type: "hosts_changed", hosts: [] });
    transport.emit(6, { type: "agent_state_changed", thread_id: "t1", state: "done" });

    expect(events.map((envelope) => envelope.event.type)).toEqual([
      "agent_state_changed",
      "hosts_changed",
      "agent_state_changed",
    ]);
  });

  it("delivers every workflow change that reuses the current sequence, including sequence 0", async () => {
    const transport = new FakeTransport();
    const { client, events } = harness(() => transport);

    client.start();
    await settle();

    const changed = (run: string) =>
      ({
        type: "workflow_changed",
        reason: "ask",
        workflow: "release",
        run_id: run,
        ask: null,
      }) as const;
    // A caught-up connection on a fresh daemon: the watermark is still 0.
    transport.emit(0, changed("wfr_a"));
    transport.emit(0, changed("wfr_b"));
    transport.emit(7, { type: "agent_state_changed", thread_id: "t1", state: "thinking" });
    // Two changes at the same watermark both arrive.
    transport.emit(7, changed("wfr_c"));
    transport.emit(7, changed("wfr_d"));

    expect(
      events.map((envelope) =>
        envelope.event.type === "workflow_changed" ? envelope.event.run_id : envelope.event.type,
      ),
    ).toEqual(["wfr_a", "wfr_b", "agent_state_changed", "wfr_c", "wfr_d"]);
  });

  it("joins a frame the daemon split for the transport", async () => {
    const transport = new FakeTransport();
    const { client, events } = harness(() => transport);

    client.start();
    await settle();

    const frame = JSON.stringify({
      kind: "event",
      seq: 4,
      event: { type: "agent_state_changed", thread_id: "t1", state: "thinking" },
    });
    const middle = Math.floor(frame.length / 2);
    const deliver = (index: number, last: boolean, data: string) =>
      transport.handlers?.onMessage(JSON.stringify({ kind: "chunk", index, last, data }));

    deliver(0, false, frame.slice(0, middle));
    expect(events).toHaveLength(0);
    deliver(1, true, frame.slice(middle));

    expect(events).toHaveLength(1);
    expect(events[0]?.seq).toBe(4);
  });

  it("splits an oversized request into frames the transport accepts", async () => {
    const transport = new FakeTransport();
    const { client } = harness(() => transport);
    client.start();
    await settle();
    transport.raw.length = 0;

    const text = "x".repeat(200 * 1024);
    const request = client.request(
      { type: "send_message", thread_id: "t1", text, attachments: [], steer: false },
      { timeoutMs: 20 },
    );
    await expect(request).rejects.toMatchObject({ proto: { code: "internal" } });

    const chunks = transport.raw.map(
      (frame) =>
        JSON.parse(frame) as {
          id?: number;
          chunk?: { index: number; last: boolean; data: string };
        },
    );
    expect(chunks.every((frame) => frame.chunk !== undefined)).toBe(true);
    expect(chunks.length).toBeGreaterThan(1);
    const joined = chunks.map((frame) => frame.chunk?.data ?? "").join("");
    const body = JSON.parse(joined) as ClientFrame;
    expect(body.body.type).toBe("send_message");
    expect(body.body.type === "send_message" && body.body.text).toBe(text);
    expect(chunks.at(-1)?.chunk?.last).toBe(true);
  });

  it("tags frames held for a slow resumed subscribe as replayed history", async () => {
    vi.useFakeTimers();
    try {
      let answerSubscribe: Reply | null = null;
      const { client, events, transports } = harness(
        (context) =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "subscribe") return false;
            if (context.attempt === 0) {
              reply({ type: "subscribed", replay_through: 0 });
              return true;
            }
            answerSubscribe = reply;
            return true;
          }),
      );

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const transport = transports[0];
      if (!transport) throw new Error("transport was not created");
      transport.emit(3, { type: "agent_state_changed", thread_id: "t1", state: "thinking" });
      await settle();
      expect(events).toHaveLength(1);
      transport.drop();
      await vi.advanceTimersByTimeAsync(20);
      // Hello alone is not a session: the subscribe is still open.
      expect(client.getSnapshot().status).toBe("degraded");
      expect(answerSubscribe).not.toBeNull();

      // The person's device was away while this approval happened. The resume
      // asks from the last seen sequence, so the frame belongs to the replay.
      const approval: Event = {
        type: "approval_requested",
        thread_id: "t1",
        turn_id: "turn_1",
        approval_id: "ap_1",
        subagent_id: null,
        kind: "command",
        prompt: "npm test",
        options: [],
      };
      const resumed = transports[1];
      if (!resumed) throw new Error("the reconnect transport was not created");
      resumed.emit(7, approval);

      // A slow replay is exactly the case the old wall-clock grace guessed at.
      await vi.advanceTimersByTimeAsync(3_000);
      expect(events).toHaveLength(1);
      (answerSubscribe as Reply | null)?.({
        type: "subscribed",
        replay_through: 7,
      });
      await settle();

      expect(events).toHaveLength(2);
      expect(events[1]).toMatchObject({ seq: 7, replayed: true });

      const notificationOptions = {
        threads: {},
        settings: NOTIFICATION_DEFAULTS,
        focus: { windowFocused: false, openThreadId: null, connection: "online" as const },
      };
      const replayed = events[1];
      if (!replayed) throw new Error("replay was not delivered");
      expect(draftForEnvelope(replayed, notificationOptions)).toBeNull();

      // One second later, the same kind of event is live news.
      await vi.advanceTimersByTimeAsync(1_000);
      resumed.emit(8, { ...approval, approval_id: "ap_2" } as Event);
      expect(events).toHaveLength(3);
      expect(events[2]?.replayed).toBeUndefined();
      const live = events[2];
      if (!live) throw new Error("live event was not delivered");
      expect(draftForEnvelope(live, notificationOptions)).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("treats every frame held on a first connect as news", async () => {
    vi.useFakeTimers();
    try {
      let answerSubscribe: Reply | null = null;
      const { client, events, transports } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "subscribe") return false;
            answerSubscribe = reply;
            return true;
          }),
      );

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const transport = transports[0];
      if (!transport) throw new Error("transport was not created");

      // `since_seq: null` means the daemon sent no history at all. Both frames
      // arrived on this socket after it opened, including the one whose
      // sequence the answer's journal head already covers, so both are news.
      transport.emit(2, approvalEvent("ap_before_subscribe"));
      transport.emit(4, approvalEvent("ap_live"));
      (answerSubscribe as Reply | null)?.({
        type: "subscribed",
        replay_through: 3,
      });
      await settle();

      expect(events[0]).toMatchObject({ seq: 2 });
      expect(events[0]?.replayed).toBeUndefined();
      expect(events[1]?.replayed).toBeUndefined();
      const first = events[0];
      if (!first) throw new Error("held event was not delivered");
      expect(draftForEnvelope(first, notificationOptions())).not.toBeNull();
      const live = events[1];
      if (!live) throw new Error("live event was not delivered");
      expect(draftForEnvelope(live, notificationOptions())).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("delivers a first-connect frame that arrives after the subscribe reply", async () => {
    vi.useFakeTimers();
    try {
      let answerSubscribe: Reply | null = null;
      const { client, events, transports } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "subscribe") return false;
            answerSubscribe = reply;
            return true;
          }),
      );

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const transport = transports[0];
      if (!transport) throw new Error("transport was not created");

      // The daemon serves the live edge at journal head 7 and queues an
      // approval behind its answer. The frame reaches this socket after the
      // reply, with a sequence the reply's head already covers; it is still
      // news, not history, and must not be deduplicated against that head.
      (answerSubscribe as Reply | null)?.({
        type: "subscribed",
        replay_through: 7,
      });
      await settle();
      transport.emit(7, approvalEvent("ap_after_reply"));
      await settle();

      expect(events.map((envelope) => envelope.seq)).toEqual([7]);
      expect(events[0]?.replayed).toBeUndefined();
      const live = events[0];
      if (!live) throw new Error("live event was not delivered");
      expect(draftForEnvelope(live, notificationOptions())).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("treats a live event after the reconnect replay boundary as news", async () => {
    vi.useFakeTimers();
    try {
      let answerReconnect: Reply | null = null;
      const { client, events, transports } = harness(
        (context) =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "subscribe") return false;
            if (context.attempt === 0) {
              reply({ type: "subscribed", replay_through: 0 });
              return true;
            }
            answerReconnect = reply;
            return true;
          }),
      );

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.emit(2, approvalEvent("ap_seen"));
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);
      expect(answerReconnect).not.toBeNull();

      // The daemon served the subscribe at head 3, then a fourth event landed
      // while the answer was in flight. The first is history; the second is
      // what the person actually missed.
      transports[1]?.emit(3, approvalEvent("ap_replayed"));
      transports[1]?.emit(4, approvalEvent("ap_live"));
      (answerReconnect as Reply | null)?.({
        type: "subscribed",
        replay_through: 3,
      });
      await settle();

      const replayed = events.find((envelope) => envelope.seq === 3);
      const live = events.find((envelope) => envelope.seq === 4);
      expect(replayed?.replayed).toBe(true);
      expect(live?.replayed).toBeUndefined();
      if (!live) throw new Error("live event was not delivered");
      expect(draftForEnvelope(live, notificationOptions())).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps holding frames when the subscribe outlives its own timeout", async () => {
    vi.useFakeTimers();
    try {
      let answerSubscribe: Reply | null = null;
      const { client, events, transports } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "subscribe") return false;
            answerSubscribe = reply;
            return true;
          }),
      );

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const transport = transports[0];
      if (!transport) throw new Error("transport was not created");

      // Held while the subscribe is open, and still held after its request
      // times out: without the answer nothing can be delivered yet.
      transport.emit(7, approvalEvent("ap_held"));
      await vi.advanceTimersByTimeAsync(6_000);
      expect(client.getSnapshot().status).toBe("online");
      expect(events).toHaveLength(0);

      transport.emit(8, approvalEvent("ap_live"));
      await vi.advanceTimersByTimeAsync(1_000);
      expect(events).toHaveLength(0);

      (answerSubscribe as Reply | null)?.({
        type: "subscribed",
        replay_through: 7,
      });
      await settle();

      // A first connect replayed nothing, so the frame at the served head is
      // as live as the one after it.
      expect(events).toHaveLength(2);
      expect(events[0]).toMatchObject({ seq: 7 });
      expect(events[0]?.replayed).toBeUndefined();
      expect(events[1]?.replayed).toBeUndefined();
      const live = events[1];
      if (!live) throw new Error("live event was not delivered");
      expect(draftForEnvelope(live, notificationOptions())).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("retires an unfinished subscribe on Retry without announcing the old socket", async () => {
    let first = true;
    const { client, transports } = harness(() => {
      const transport = new FakeTransport();
      transport.answerAll = !first;
      first = false;
      return transport;
    });
    const ready = vi.fn();
    client.onReady(ready);
    client.start();
    await settle();
    expect(ready).not.toHaveBeenCalled();
    client.reconnectNow();
    await settle();
    expect(transports[0]?.closed).toBe(true);
    expect(ready).toHaveBeenCalledOnce();
    expect(ready).toHaveBeenCalledWith(expect.objectContaining({ reconnected: false }));
    client.stop();
  });

  it("binds a download reply to the socket that delivered it, even before await resumes", async () => {
    const { client, transports } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type !== "fs_download") return false;
          reply({ type: "fs_download", name: "file", size: 5, stream_id: 1 });
          return true;
        }),
    );
    const request = {
      type: "fs_download",
      host: "host_test",
      workspace: "/work",
      path: "file",
    } as const;
    client.start();
    await settle();
    const old = client.request(request);
    await Promise.resolve();
    transports[0]?.drop();
    client.reconnectNow();
    await settle();
    const fresh = await client.request(request);
    expect(client.ownsDownload(await old)).toBe(false);
    expect(client.ownsDownload(fresh)).toBe(true);
    client.stop();
  });

  it("preserves path loss through a subscribe timeout and recovers on the same socket", async () => {
    vi.useFakeTimers();
    const { client, transports } = harness(() => {
      const transport = new FakeTransport();
      transport.answerAll = false;
      return transport;
    });
    try {
      client.start();
      await settle();
      const status = (state: "online" | "degraded") =>
        transports[0]?.handlers?.onTransportStatus?.({
          session_id: "00",
          state,
          active: null,
          candidates: [],
          switched: false,
          detail: null,
          updated_at: "",
        });
      status("degraded");
      await vi.advanceTimersByTimeAsync(6_000);
      expect(client.getSnapshot().status).toBe("degraded");
      status("online");
      expect(client.getSnapshot().status).toBe("online");
      expect(transports).toHaveLength(1);
    } finally {
      client.stop();
      vi.useRealTimers();
    }
  });

  it("drops frames held for a socket that closes before the subscribe answer", async () => {
    vi.useFakeTimers();
    try {
      let answerSubscribe: Reply | null = null;
      const { client, events, transports } = harness(
        (context) =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "subscribe") return false;
            if (context.attempt === 0) {
              answerSubscribe = reply;
              return true;
            }
            reply({ type: "subscribed", replay_through: 0 });
            return true;
          }),
      );

      const ready = vi.fn();
      client.onReady(ready);
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.emit(7, approvalEvent("ap_held"));
      transports[0]?.drop();
      await settle();
      expect(ready).not.toHaveBeenCalled();
      await vi.advanceTimersByTimeAsync(20);
      expect(ready).toHaveBeenCalledOnce();

      // The next socket re-subscribes from the same cursor, so the held copy
      // must not also be delivered live.
      expect(events).toHaveLength(0);
      expect(answerSubscribe).not.toBeNull();
      expect(
        transports[1]?.sent.find((frame) => frame.body.type === "subscribe")?.body,
      ).toMatchObject({ type: "subscribe", since_seq: null });
    } finally {
      vi.useRealTimers();
    }
  });

  it("delivers live-edge frames untagged when an older daemon names no boundary", async () => {
    vi.useFakeTimers();
    try {
      let answerSubscribe: Reply | null = null;
      const { client, events, transports } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "subscribe") return false;
            answerSubscribe = reply;
            return true;
          }),
      );

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const transport = transports[0];
      if (!transport) throw new Error("transport was not created");

      // A first connect asks from the live edge; an older daemon accepts it
      // without a boundary and sends nothing itself, so the frame is news.
      transport.emit(3, approvalEvent("ap_live"));
      (answerSubscribe as Reply | null)?.({ type: "subscribed" } as never);
      await settle();

      expect(events).toHaveLength(1);
      expect(events[0]?.replayed).toBeUndefined();
      const live = events[0];
      if (!live) throw new Error("live event was not delivered");
      expect(draftForEnvelope(live, notificationOptions())).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("delivers live-edge frames untagged when an older daemon answers only with an ack", async () => {
    vi.useFakeTimers();
    try {
      let answerSubscribe: Reply | null = null;
      const { client, events, transports } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "subscribe") return false;
            answerSubscribe = reply;
            return true;
          }),
      );

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const transport = transports[0];
      if (!transport) throw new Error("transport was not created");

      // A first connect asks from the live edge and this daemon accepts the
      // subscription with the protocol's plain `{type:"ack"}` reply. Nothing
      // was replayed, so the held frame is news.
      transport.emit(3, approvalEvent("ap_live"));
      (answerSubscribe as Reply | null)?.({ type: "ack" });
      await settle();

      expect(events).toHaveLength(1);
      expect(events[0]?.replayed).toBeUndefined();
      const live = events[0];
      if (!live) throw new Error("live event was not delivered");
      expect(draftForEnvelope(live, notificationOptions())).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps a resumed subscribe's held frames tagged when the daemon only acks", async () => {
    vi.useFakeTimers();
    try {
      let answerSubscribe: Reply | null = null;
      const { client, events, transports } = harness(
        (context) =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "subscribe") return false;
            if (context.attempt === 0) {
              reply({ type: "subscribed", replay_through: 0 });
              return true;
            }
            answerSubscribe = reply;
            return true;
          }),
      );

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.emit(2, approvalEvent("ap_seen"));
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);

      // The reconnect asked for a replay (`since_seq` is no longer null). An
      // ack names no boundary, so guessing those frames were live would
      // announce history the client just missed.
      transports[1]?.emit(3, approvalEvent("ap_replayed"));
      (answerSubscribe as Reply | null)?.({ type: "ack" });
      await settle();

      expect(events.find((envelope) => envelope.seq === 3)?.replayed).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it("reports degraded while reconnecting and returns online", async () => {
    vi.useFakeTimers();
    try {
      const contexts: number[] = [];
      const { client, transports } = harness((context) => {
        contexts.push(context.attempt);
        return new FakeTransport();
      });

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      expect(client.getSnapshot().status).toBe("online");

      transports[0]?.drop();
      expect(client.getSnapshot()).toMatchObject({ status: "degraded", attempt: 1 });

      await vi.advanceTimersByTimeAsync(10);
      expect(contexts).toEqual([0, 1]);
      expect(client.getSnapshot().status).toBe("online");
      expect(client.getSnapshot().attempt).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("holds requests until the hello handshake completes", async () => {
    let answerHello: Reply | null = null;
    const { client, transports } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type !== "hello") return false;
          answerHello = reply;
          return true;
        }),
    );

    client.start();
    await settle();
    const listing = client.request({ type: "list_threads", filter: EMPTY_FILTER });
    await settle();
    // `subscribe` is pipelined behind `hello`, while app RPCs like `list_threads`
    // wait until the handshake completes (ADR-178).
    expect(transports[0]?.sent.map((frame) => frame.body.type)).toEqual(["hello", "subscribe"]);

    (answerHello as Reply | null)?.({
      type: "hello",
      protocol_version: 1,
      server_version: "test",
      device_id: "dev_test",
      daemon_machine_id: null,
      local_host: "host_test",
      hosts: [],
      daemon_timezone: "Europe/Berlin",
    });
    await settle();
    const sent = transports[0]?.sent ?? [];
    expect(sent.map((frame) => frame.body.type)).toEqual(["hello", "subscribe", "list_threads"]);
    const frame = sent[2];
    if (!frame) throw new Error("list was not sent");
    transports[0]?.reply(frame.id, { type: "threads", threads: [] });
    await expect(listing).resolves.toMatchObject({ type: "threads" });
  });

  it("resends an idempotent read after a reconnect but never a write", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness((context) =>
        context.attempt === 0
          ? new FakeTransport(
              (frame) => frame.body.type === "list_threads" || frame.body.type === "send_message",
            )
          : new FakeTransport((frame, reply) => {
              if (frame.body.type !== "list_threads") return false;
              reply({ type: "threads", threads: [] });
              return true;
            }),
      );

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const read = client.request({ type: "list_threads", filter: EMPTY_FILTER });
      const write = client.request({
        type: "send_message",
        thread_id: "t1",
        steer: false,
        text: "hi",
        attachments: [],
      });
      const writeOutcome = write.then(
        () => "resolved",
        () => "rejected",
      );
      await vi.advanceTimersByTimeAsync(1);

      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);

      await expect(read).resolves.toMatchObject({ type: "threads" });
      await expect(writeOutcome).resolves.toBe("rejected");
      expect(transports[1]?.sent.map((frame) => frame.body.type)).not.toContain("send_message");
    } finally {
      vi.useRealTimers();
    }
  });

  it("resends a file read cut off by a drop, and no search or save", async () => {
    vi.useFakeTimers();
    try {
      const where = { host: "host_test", workspace: "/w" };
      const file = { path: "a.ts", content: "new\n", etag: "e2" };
      const { client, transports } = harness((context) =>
        context.attempt === 0
          ? new FakeTransport((frame) => frame.body.type.startsWith("fs_"))
          : new FakeTransport((frame, reply) => {
              if (frame.body.type !== "fs_read") return false;
              reply({ type: "fs_file", file } as ResponseBody);
              return true;
            }),
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const read = client.request({
        type: "fs_read",
        ...where,
        path: "a.ts",
        bytes_base64: false,
      });
      const others: Promise<unknown>[] = [
        client.request({
          type: "fs_write",
          ...where,
          path: "a.ts",
          content: "mine\n",
          base_etag: "e1",
        }),
        client.request({
          type: "fs_search",
          ...where,
          query: "x",
          regex: false,
          case_sensitive: false,
          glob: null,
          max_results: 10,
        }),
      ];
      const ends = others.map((request) => request.catch((error: unknown) => error));
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);

      await expect(read).resolves.toMatchObject({ type: "fs_file", file });
      for (const end of ends) expect(outcomeUnknown(await end)).toBe(true);
      const again = transports[1]?.sent.map((frame) => frame.body.type) ?? [];
      expect(again.filter((type) => type.startsWith("fs_"))).toEqual(["fs_read"]);
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not wait for a resent file read past the caller's own deadline", async () => {
    vi.useFakeTimers();
    try {
      // The file is never answered for, on either socket.
      const { client, transports } = harness(
        () => new FakeTransport((frame) => frame.body.type === "fs_read"),
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      let settled = false;
      const read = client
        .request(
          {
            type: "fs_read",
            host: "host_test",
            workspace: "/w",
            path: "a.ts",
            bytes_base64: false,
          },
          { timeoutMs: 1_000 },
        )
        .catch((error) => error)
        .finally(() => {
          settled = true;
        });
      await vi.advanceTimersByTimeAsync(600);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(300);
      expect(transports[1]?.sent.map((frame) => frame.body.type)).toContain("fs_read");
      expect(settled).toBe(false);
      // The resend got what was left of the second, not one of its own.
      await vi.advanceTimersByTimeAsync(110);
      expect(settled).toBe(true);
      const error = await read;
      expect(outcomeUnknown(error)).toBe(true);
      // It names the second the caller gave, not the part the resend had.
      expect(error).toMatchObject({
        proto: { client: { kind: "requestTimeout", params: { request: "fs_read", seconds: 1 } } },
      });
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("resends a thread start that carries a start id after a reconnect, and no other start", async () => {
    vi.useFakeTimers();
    try {
      const start = (startId?: string) => ({
        type: "create_thread" as const,
        host: "h1",
        harness: "claude_code" as const,
        agent_id: null,
        workspace_path: "/tmp/w",
        model: "m",
        prompt: "go",
        attachments: [],
        runtime_mode: "approval_required" as const,
        reasoning_effort: null,
        fast: false,
        worktree: null,
        ...(startId ? { start_id: startId } : {}),
      });
      /** A daemon that starts each id once (`thread_lifecycle` 5). */
      const startable = (transport: FakeTransport) => {
        transport.hello = { thread_lifecycle: 5, daemon_boot_id: "boot_1" };
        return transport;
      };
      const { client, transports } = harness((context) =>
        context.attempt === 0
          ? startable(new FakeTransport((frame) => frame.body.type === "create_thread"))
          : startable(
              new FakeTransport((frame, reply) => {
                if (frame.body.type !== "create_thread") return false;
                reply({ type: "threads", threads: [] } as never);
                return true;
              }),
            ),
      );

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const keyed = client.request(start("start-1")).then(
        () => "answered",
        () => "answered",
      );
      const unkeyed = client.request(start()).then(
        () => "resolved",
        () => "rejected",
      );
      await vi.advanceTimersByTimeAsync(1);

      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);

      await expect(keyed).resolves.toBe("answered");
      await expect(unkeyed).resolves.not.toBe("resolved");
      const resent = transports[1]?.sent.filter((frame) => frame.body.type === "create_thread");
      expect(resent?.map((frame) => (frame.body as { start_id?: string }).start_id)).toEqual([
        "start-1",
      ]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("sends no copy that its caller takes back (`isForDaemon`)", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(({ attempt }) => {
        const transport = new FakeTransport((frame) => frame.body.type === "create_thread");
        transport.hello = {
          daemon_boot_id: attempt === 0 ? "first" : "second",
          thread_lifecycle: 5,
        };
        return transport;
      });
      /** Whose hello came last, as the store notes it. */
      let answers: string | null = null;
      client.onReady(({ daemonBootId }) => {
        answers = daemonBootId;
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const start = {
        type: "create_thread",
        host: "h1",
        workspace_path: "/tmp/w",
        prompt: "go",
        start_id: "start-1",
      } as unknown as Extract<ClientRequest, { type: "create_thread" }>;
      const isForDaemon = () => answers === "first";
      const cut = client.request(start, { isForDaemon }).catch((error: unknown) => error);
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      // One that waits for the connection to come back was not sent at all.
      const queued = client.request(start, { isForDaemon }).catch((error: unknown) => error);
      await vi.advanceTimersByTimeAsync(20);

      expect(answers).toBe("second");
      expect(outcomeUnknown(await cut)).toBe(true);
      expect(neverDispatched(await cut)).toBe(false);
      expect(neverDispatched(await queued)).toBe(true);
      const starts = transports.map(({ sent }) =>
        sent.filter((frame) => frame.body.type === "create_thread"),
      );
      expect(starts.map((sent) => sent.length)).toEqual([1, 0]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("resends a message with a client id across repeated drops when the daemon deduplicates", async () => {
    vi.useFakeTimers();
    try {
      const helloDedup = (frame: ClientFrame, reply: Reply) => {
        if (frame.body.type !== "hello") return false;
        reply({
          type: "hello",
          protocol_version: 1,
          server_version: "test",
          device_id: "dev_test",
          daemon_machine_id: null,
          local_host: "host_test",
          hosts: [],
          daemon_timezone: "Europe/Berlin",
          client_message_ids: true,
          daemon_boot_id: "boot_1",
        });
        return true;
      };
      // A successful hello resets the attempt counter, so sockets are counted.
      let sockets = 0;
      const { client, transports } = harness(() =>
        sockets++ < 2
          ? // The first two sockets drop before the answer comes back.
            new FakeTransport(
              (frame, reply) => helloDedup(frame, reply) || frame.body.type === "send_message",
            )
          : new FakeTransport((frame, reply) => {
              if (helloDedup(frame, reply)) return true;
              if (frame.body.type !== "send_message") return false;
              reply({
                type: "message_accepted",
                thread_id: "t1",
                turn_id: "turn_1",
                seq: 9,
                unrecorded: false,
                steer_pending: false,
              });
              return true;
            }),
      );

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      expect(client.clientMessageIds).toBe(true);
      const send = client.request({
        type: "send_message",
        thread_id: "t1",
        steer: false,
        text: "hi",
        attachments: [],
        client_message_id: "cm-1",
      });
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);
      transports[1]?.drop();
      await vi.advanceTimersByTimeAsync(20);

      await expect(send).resolves.toMatchObject({ type: "message_accepted" });
      const ids = transports
        .flatMap((transport) => transport.sent)
        .filter((frame) => frame.body.type === "send_message")
        .map((frame) => (frame.body as { client_message_id?: string }).client_message_id);
      expect(ids).toEqual(["cm-1", "cm-1", "cm-1"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("checks the replacement socket's own hello before resending a keyed message", async () => {
    vi.useFakeTimers();
    try {
      let sockets = 0;
      const { client, transports } = harness(() => {
        const first = sockets++ === 0;
        return new FakeTransport((frame, reply) => {
          if (frame.body.type === "hello") {
            reply({
              type: "hello",
              protocol_version: 1,
              server_version: "test",
              device_id: "dev_test",
              daemon_machine_id: null,
              local_host: "host_test",
              hosts: [],
              daemon_timezone: "Europe/Berlin",
              // Only the first daemon deduplicates; the one reached after
              // the drop is an older build.
              ...(first ? { client_message_ids: true } : {}),
            });
            return true;
          }
          return first && frame.body.type === "send_message";
        });
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      expect(client.clientMessageIds).toBe(true);
      const outcome = client
        .request({
          type: "send_message",
          thread_id: "t1",
          steer: false,
          text: "hi",
          attachments: [],
          client_message_id: "cm-3",
        })
        .then(
          () => "resolved",
          () => "rejected",
        );
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);

      await expect(outcome).resolves.toBe("rejected");
      expect(client.clientMessageIds).toBe(false);
      expect(transports[1]?.sent.map((frame) => frame.body.type)).not.toContain("send_message");
    } finally {
      vi.useRealTimers();
    }
  });

  it("never resends a message with a client id to a daemon that does not deduplicate", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness((context) =>
        context.attempt === 0
          ? new FakeTransport((frame) => frame.body.type === "send_message")
          : new FakeTransport(),
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      expect(client.clientMessageIds).toBe(false);
      const outcome = client
        .request({
          type: "send_message",
          thread_id: "t1",
          steer: false,
          text: "hi",
          attachments: [],
          client_message_id: "cm-2",
        })
        .then(
          () => "resolved",
          () => "rejected",
        );
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);

      await expect(outcome).resolves.toBe("rejected");
      expect(transports[1]?.sent.map((frame) => frame.body.type)).not.toContain("send_message");
    } finally {
      vi.useRealTimers();
    }
  });

  it("resends thread actions, a named Stop and an answer only to a daemon that runs them once (ADR-210)", () => {
    const pin = { type: "pin_thread", thread_id: "t1" } as const;
    const rename = { type: "rename_thread", thread_id: "t1", title: "x" } as const;
    const stop = { type: "interrupt", thread_id: "t1", turn_id: "turn_1" } as const;
    const unnamedStop = { type: "interrupt", thread_id: "t1" } as const;
    const mode = {
      type: "set_thread_runtime_mode",
      thread_id: "t1",
      mode: "full_access",
    } as const;
    const answer = {
      type: "respond_approval",
      thread_id: "t1",
      approval_id: "ap_1",
      decision: "approve",
      option_id: null,
    } as const;
    for (const action of [pin, rename, stop, answer]) {
      // An older daemon would apply a second copy on top of a newer change.
      expect(isIdempotent(action, {})).toBe(false);
      expect(isIdempotent(action, { idempotent_actions: true })).toBe(true);
    }
    const question = { type: "start_side_chat", thread_id: "t1", question: "why?" } as const;
    expect(isIdempotent({ ...question, start_id: "q1" }, { idempotent_actions: true })).toBe(false);
    expect(isIdempotent({ ...question, start_id: "q1" }, { side_chat_start_ids: true })).toBe(true);
    expect(isIdempotent(question, { idempotent_actions: true, side_chat_start_ids: true })).toBe(
      false,
    );
    // A Stop that names no turn could stop the next one.
    expect(isIdempotent(unnamedStop, { idempotent_actions: true })).toBe(false);
    // A permission change is never resent: its outcome stays unknown.
    expect(isIdempotent(mode, { idempotent_actions: true })).toBe(false);
    // A relative or one-shot action is never resent.
    expect(
      isIdempotent({ type: "snooze", thread_id: "t1", until: null }, { idempotent_actions: true }),
    ).toBe(false);
  });

  /** The action a frame carries, unwrapping `once` (ADR-210). */
  const carried = (frame: ClientFrame): ClientRequest =>
    frame.body.type === "once" ? frame.body.request : frame.body;
  const once = (transport: FakeTransport) => {
    transport.hello = { idempotent_actions: true, daemon_boot_id: "boot_1" };
    return transport;
  };

  it("resends a pin cut off by a drop on the next socket, once, with the same action id", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness((context) =>
        context.attempt === 0
          ? once(new FakeTransport((frame) => carried(frame).type === "pin_thread"))
          : once(
              new FakeTransport((frame, reply) => {
                if (carried(frame).type !== "pin_thread") return false;
                reply({ type: "ack" });
                return true;
              }),
            ),
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const pin = client.request({ type: "pin_thread", thread_id: "t1" });
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);

      await expect(pin).resolves.toMatchObject({ type: "ack" });
      const first = transports[0]?.sent.filter((frame) => frame.body.type === "once") ?? [];
      const resent = transports[1]?.sent.filter((frame) => frame.body.type === "once") ?? [];
      expect(first).toHaveLength(1);
      expect(resent).toHaveLength(1);
      const [sent] = first;
      const [again] = resent;
      expect(sent?.body).toMatchObject({
        type: "once",
        request: { type: "pin_thread", thread_id: "t1" },
      });
      // The daemon knows the resend by the first copy's id.
      expect(again?.body).toEqual(sent?.body);
    } finally {
      vi.useRealTimers();
    }
  });

  it("sends a pin bare to an older daemon and leaves a dropped one unknown instead of resending", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(
        () => new FakeTransport((frame) => frame.body.type === "pin_thread"),
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const pin = client.request({ type: "pin_thread", thread_id: "t1" }).catch((error) => error);
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);
      const error = await pin;
      expect(outcomeUnknown(error)).toBe(true);
      expect(neverDispatched(error)).toBe(false);
      expect(transports[0]?.sent.some((frame) => frame.body.type === "pin_thread")).toBe(true);
      expect(
        transports[1]?.sent.some((frame) => carried(frame).type === "pin_thread") ?? false,
      ).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it("never resends a permission change, even to a daemon that runs actions once", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() =>
        once(new FakeTransport((frame) => carried(frame).type === "set_thread_runtime_mode")),
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const mode = client
        .request({ type: "set_thread_runtime_mode", thread_id: "t1", mode: "full_access" })
        .catch((error) => error);
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);
      const error = await mode;
      expect(outcomeUnknown(error)).toBe(true);
      expect(neverDispatched(error)).toBe(false);
      // Sent bare, and once.
      expect(transports[0]?.sent.map((frame) => frame.body.type)).toContain(
        "set_thread_runtime_mode",
      );
      expect(
        transports[1]?.sent.some((frame) => carried(frame).type === "set_thread_runtime_mode") ??
          false,
      ).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps a written pin unknown when the reconnect never finishes before its deadline", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(
        (context) => {
          if (context.attempt === 0) {
            return once(new FakeTransport((frame) => carried(frame).type === "pin_thread"));
          }
          // The next socket opens, but its hello is never answered.
          const stalled = once(new FakeTransport());
          stalled.replyHello = false;
          return stalled;
        },
        { requestTimeoutMs: 1_000 },
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const pin = client.request({ type: "pin_thread", thread_id: "t1" }).catch((error) => error);
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(2_000);
      const error = await pin;
      // The first copy may have landed: it is not "never sent".
      expect(outcomeUnknown(error)).toBe(true);
      expect(neverDispatched(error)).toBe(false);
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps a written Stop unknown when the client stops recovering after the drop", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(
        () => once(new FakeTransport((frame) => carried(frame).type === "interrupt")),
        { reconnect: { baseMs: 60_000, jitter: 0, maxAttempts: 1 } },
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const stop = client
        .request({ type: "interrupt", thread_id: "t1", turn_id: "turn_1" })
        .catch((error) => error);
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      client.stop();
      await vi.advanceTimersByTimeAsync(20);
      const error = await stop;
      expect(outcomeUnknown(error)).toBe(true);
      expect(neverDispatched(error)).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  for (const idempotentActions of [true, false]) {
    it(`${idempotentActions ? "resends" : "never resends"} a Stop naming its turn and an approval answer to a daemon that ${idempotentActions ? "reports" : "does not report"} idempotent_actions`, async () => {
      vi.useFakeTimers();
      try {
        const cut = new Set(["interrupt", "respond_approval"]);
        let sockets = 0;
        const { client, transports } = harness(() => {
          const first = sockets++ === 0;
          const transport = new FakeTransport((frame, reply) => {
            if (!cut.has(carried(frame).type)) return false;
            // The first socket drops before it answers; the next one answers.
            if (!first) reply({ type: "ack" });
            return true;
          });
          if (idempotentActions)
            transport.hello = { idempotent_actions: true, daemon_boot_id: "boot_1" };
          return transport;
        });
        client.start();
        await vi.advanceTimersByTimeAsync(1);
        expect(client.idempotentActions).toBe(idempotentActions);
        const outcome = (request: Promise<unknown>) =>
          request.then(
            () => "resolved",
            () => "rejected",
          );
        const stop = outcome(
          client.request({ type: "interrupt", thread_id: "t1", turn_id: "turn_1" }),
        );
        const unnamedStop = outcome(client.request({ type: "interrupt", thread_id: "t2" }));
        const answer = outcome(
          client.request({
            type: "respond_approval",
            thread_id: "t1",
            approval_id: "ap_1",
            decision: "approve",
            option_id: null,
          }),
        );
        await vi.advanceTimersByTimeAsync(1);
        transports[0]?.drop();
        await vi.advanceTimersByTimeAsync(20);

        const expected = idempotentActions ? "resolved" : "rejected";
        await expect(stop).resolves.toBe(expected);
        await expect(answer).resolves.toBe(expected);
        await expect(unnamedStop).resolves.toBe("rejected");
        const resent = (transports[1]?.sent ?? [])
          .map(carried)
          .filter((body) => cut.has(body.type))
          .sort((left, right) => left.type.localeCompare(right.type));
        expect(resent).toEqual(
          idempotentActions
            ? [
                { type: "interrupt", thread_id: "t1", turn_id: "turn_1" },
                {
                  type: "respond_approval",
                  thread_id: "t1",
                  approval_id: "ap_1",
                  decision: "approve",
                  option_id: null,
                },
              ]
            : [],
        );
      } finally {
        vi.useRealTimers();
      }
    });
  }

  it("never resends an action once to a daemon that restarted since the copy was written", async () => {
    vi.useFakeTimers();
    try {
      let sockets = 0;
      const { client, transports } = harness(() => {
        const first = sockets++ === 0;
        const transport = new FakeTransport((frame, reply) => {
          if (carried(frame).type !== "respond_approval") return false;
          if (!first) reply({ type: "ack" });
          return true;
        });
        // The daemon restarted between the two sockets: its once-ledger is new.
        transport.hello = {
          idempotent_actions: true,
          daemon_boot_id: first ? "boot_before" : "boot_after",
        };
        return transport;
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const answer = client
        .request({
          type: "respond_approval",
          thread_id: "t1",
          approval_id: "ap_1",
          decision: "approve",
          option_id: null,
        })
        .then(
          () => "resolved",
          () => "rejected",
        );
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);

      await expect(answer).resolves.toBe("rejected");
      const resent = (transports[1]?.sent ?? [])
        .map(carried)
        .filter((body) => body.type === "respond_approval");
      expect(resent).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("resumes the subscription from the last applied sequence", async () => {
    const { client, transports } = harness();

    client.start();
    await settle();

    transports[0]?.emit(5, { type: "agent_state_changed", thread_id: "t1", state: "thinking" });
    transports[0]?.drop();

    await new Promise((resolve) => setTimeout(resolve, 20));
    await settle();

    const subscribe = transports[1]?.sent.find((frame) => frame.body.type === "subscribe");
    expect(subscribe?.body).toMatchObject({ type: "subscribe", since_seq: 5 });
  });

  it("resumes past the detail the daemon left out, named by a watermark (ADR-114)", async () => {
    const { client, events, transports } = harness();

    client.start();
    await settle();

    transports[0]?.emit(5, { type: "agent_state_changed", thread_id: "t1", state: "thinking" });
    transports[0]?.frame({ kind: "watermark", seq: 9 });
    expect(events.map((envelope) => envelope.seq)).toEqual([5]);
    expect(client.cursor().seq).toBe(9);
    // An event at or below the watermark is one this client already passed.
    transports[0]?.emit(8, { type: "agent_state_changed", thread_id: "t1", state: "idle" });
    expect(events).toHaveLength(1);
    transports[0]?.drop();

    await new Promise((resolve) => setTimeout(resolve, 20));
    await settle();

    const subscribe = transports[1]?.sent.find((frame) => frame.body.type === "subscribe");
    expect(subscribe?.body).toMatchObject({ type: "subscribe", since_seq: 9 });
  });

  it("holds a watermark that arrives during a replay until the replay is delivered", async () => {
    vi.useFakeTimers();
    try {
      let answerSubscribe: Reply | null = null;
      const { client, events, transports } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "subscribe") return false;
            answerSubscribe = reply;
            return true;
          }),
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const transport = transports[0];
      if (!transport) throw new Error("transport was not created");
      transport.emit(4, { type: "agent_state_changed", thread_id: "t1", state: "thinking" });
      transport.frame({ kind: "watermark", seq: 6 });
      (answerSubscribe as Reply | null)?.({ type: "subscribed", replay_through: 4 });
      await settle();

      // The frame held for the replay is delivered, not dropped below the mark.
      expect(events.map((envelope) => envelope.seq)).toEqual([4]);
      expect(client.cursor().seq).toBe(6);
    } finally {
      vi.useRealTimers();
    }
  });

  it("reports whether the daemon filters other threads' detail", async () => {
    const transport = new FakeTransport((frame, reply) => {
      if (frame.body.type !== "hello") return false;
      reply({
        type: "hello",
        protocol_version: 1,
        server_version: "test",
        device_id: "dev_test",
        daemon_machine_id: null,
        local_host: "host_test",
        hosts: [],
        daemon_timezone: "",
        thread_watch: true,
      });
      return true;
    });
    const { client } = harness(() => transport);
    expect(client.threadWatch).toBe(false);
    client.start();
    await settle();
    expect(client.threadWatch).toBe(true);
  });

  it("names the followed threads with the subscribe itself, so the replay is filtered (ADR-114)", async () => {
    const hello = (threadWatch: boolean) =>
      new FakeTransport((frame, reply) => {
        if (frame.body.type !== "hello") return false;
        reply({
          type: "hello",
          protocol_version: 1,
          server_version: "test",
          device_id: "dev_test",
          daemon_machine_id: null,
          local_host: "host_test",
          hosts: [],
          daemon_timezone: "",
          thread_watch: threadWatch,
          daemon_boot_id: "boot_1",
        });
        return true;
      });
    const following = hello(true);
    const { client } = harness(() => following);
    let followed = ["t2", "t1"];
    client.followThreads(() => followed);
    const ready = new Promise<ReadyInfo>((resolve) => client.onReady(resolve));
    client.start();
    await settle();
    const info = await ready;

    const types = following.sent.map((frame) => frame.body.type);
    // Nothing is sent between the hello and the subscribe that could race it:
    // the set rides on the subscribe.
    expect(types.slice(0, 2)).toEqual(["hello", "subscribe"]);
    const subscribe = following.sent.find((frame) => frame.body.type === "subscribe");
    expect(subscribe?.body).toMatchObject({ type: "subscribe", thread_ids: ["t1", "t2"] });
    expect(info.followedThreads).toEqual(["t1", "t2"]);
    expect(info.daemonBootId).toBe("boot_1");
    followed = [];

    // A daemon that does not filter supersedes the optimistic subscribe with
    // one carrying no `thread_ids` field and reports `followedThreads: null`.
    const older = hello(false);
    const other = harness(() => older);
    other.client.followThreads(() => ["t1"]);
    const olderReady = new Promise<ReadyInfo>((resolve) => other.client.onReady(resolve));
    other.client.start();
    await settle();
    const olderSubscribes = older.sent.filter((frame) => frame.body.type === "subscribe");
    expect(olderSubscribes.at(-1)?.body).not.toHaveProperty("thread_ids");
    expect((await olderReady).followedThreads).toBeNull();
  });

  it("resumes a first connect from the head its reply acknowledged", async () => {
    vi.useFakeTimers();
    try {
      let answerSubscribe: Reply | null = null;
      const { client, transports } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type !== "subscribe") return false;
            answerSubscribe = reply;
            return true;
          }),
      );

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      // A live-edge subscribe replayed nothing but the daemon named head 9:
      // a reconnect must not ask to replay that skipped history.
      (answerSubscribe as Reply | null)?.({
        type: "subscribed",
        replay_through: 9,
      });
      await settle();
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(20);
      await settle();

      const subscribe = transports[1]?.sent.find((frame) => frame.body.type === "subscribe");
      expect(subscribe?.body).toMatchObject({ type: "subscribe", since_seq: 9 });
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps retrying at the capped interval instead of giving up", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new DeadTransport(), {
        reconnect: { baseMs: 1, maxMs: 4, jitter: 0, maxAttempts: 2 },
      });

      client.start();
      await vi.advanceTimersByTimeAsync(1);

      for (let index = 0; index < 10; index += 1) {
        await vi.advanceTimersByTimeAsync(10);
      }

      expect(client.getSnapshot().status).toBe("degraded");
      expect(client.getSnapshot().attempt).toBeGreaterThan(2);
      expect(transports.length).toBeGreaterThan(2);
    } finally {
      vi.useRealTimers();
    }
  });

  describe("while the app is put away (ADR-297)", () => {
    /** A client that connected once, on fake timers. */
    async function connected() {
      vi.useFakeTimers();
      const { client, transports } = harness(undefined, {
        reconnect: { baseMs: 100, maxMs: 1_000, jitter: 0, maxAttempts: 4 },
      });
      client.start();
      await vi.advanceTimersByTimeAsync(0);
      expect(client.getSnapshot().status).toBe("online");
      return { client, transports };
    }
    afterEach(() => vi.useRealTimers());

    it("does not dial again after a drop until the app is back, then at once", async () => {
      const { client, transports } = await connected();
      client.holdRetries(() => false);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(10 * 60_000);
      expect(transports).toHaveLength(1);
      expect(client.getSnapshot()).toMatchObject({ status: "degraded", nextRetryAt: null });

      client.holdRetries(null);
      await vi.advanceTimersByTimeAsync(0);
      expect(transports).toHaveLength(2);
      expect(client.getSnapshot().status).toBe("online");
      client.stop();
    });

    it("drops a retry already planned", async () => {
      const { client, transports } = await connected();
      transports[0]?.drop();
      expect(client.getSnapshot().nextRetryAt).not.toBeNull();
      client.holdRetries(() => false);
      await vi.advanceTimersByTimeAsync(60_000);
      expect(transports).toHaveLength(1);
      client.stop();
    });

    it("keeps dialing while a reply waits for the computer", async () => {
      const { client, transports } = await connected();
      client.holdRetries(() => true);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(5_000);
      expect(transports.length).toBeGreaterThan(1);
      client.stop();
    });

    it("keeps dialing while an upload runs, and dials when one starts", async () => {
      const { client, transports } = await connected();
      client.holdRetries(() => false);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(60_000);
      expect(transports).toHaveLength(1);
      const done = client.needLink();
      await vi.advanceTimersByTimeAsync(0);
      expect(transports).toHaveLength(2);
      transports[1]?.drop();
      await vi.advanceTimersByTimeAsync(5_000);
      expect(transports).toHaveLength(3);

      done();
      done();
      transports[2]?.drop();
      await vi.advanceTimersByTimeAsync(60_000);
      expect(transports).toHaveLength(3);
      client.stop();
    });
  });

  it("retries at once on online and focus without stacking sockets", async () => {
    vi.useFakeTimers();
    const windowStub = new EventTarget();
    Object.defineProperty(globalThis, "window", { value: windowStub, configurable: true });
    try {
      let opened = 0;
      const staying = new FakeTransport();
      const { client, transports } = harness(
        () => (opened++ === 0 ? new DeadTransport() : staying),
        { reconnect: { baseMs: 60_000, maxMs: 60_000, jitter: 0, maxAttempts: 4 } },
      );

      client.start();
      expect(transports.length).toBe(1);
      expect(client.getSnapshot().status).toBe("degraded");
      // The 60 s backoff must not hold the retry back.
      windowStub.dispatchEvent(new Event("online"));
      await settle();
      expect(transports.length).toBe(2);
      expect(client.getSnapshot().status).toBe("online");

      // An open socket is not replaced by another wake signal.
      windowStub.dispatchEvent(new Event("focus"));
      expect(transports.length).toBe(2);

      transports[1]?.drop();
      expect(client.getSnapshot()).toMatchObject({ status: "degraded", attempt: 1 });
      windowStub.dispatchEvent(new Event("focus"));
      await settle();
      expect(transports.length).toBe(3);
      expect(client.getSnapshot().attempt).toBe(0);
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  it("ignores wakes while a fresh connect attempt is still opening", async () => {
    vi.useFakeTimers();
    const windowStub = new EventTarget();
    Object.defineProperty(globalThis, "window", { value: windowStub, configurable: true });
    try {
      let opened = 0;
      const { client, transports } = harness(
        () => (opened++ === 0 ? new FakeTransport() : new PendingTransport()),
        { reconnect: { baseMs: 60_000, maxMs: 60_000, jitter: 0, maxAttempts: 4 } },
      );

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      expect(client.getSnapshot().status).toBe("online");

      // A wake skips the 60 s backoff; the new socket never finishes opening.
      transports[0]?.drop();
      windowStub.dispatchEvent(new Event("online"));
      expect(transports.length).toBe(2);
      expect(client.getSnapshot().status).toBe("degraded");

      // Wakes in the first second of that attempt must not restart it.
      windowStub.dispatchEvent(new Event("focus"));
      windowStub.dispatchEvent(new Event("online"));
      await settle();
      expect(transports.length).toBe(2);
      expect(transports[1]?.closed).toBe(false);

      // Once the attempt is a second old, a wake may retry again.
      await vi.advanceTimersByTimeAsync(1_100);
      windowStub.dispatchEvent(new Event("focus"));
      expect(transports.length).toBe(3);
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  it("does not turn the first connect into a reconnect on wake signals", async () => {
    const windowStub = new EventTarget();
    const documentStub = new EventTarget() as EventTarget & {
      visibilityState: DocumentVisibilityState;
    };
    documentStub.visibilityState = "visible";
    Object.defineProperty(globalThis, "window", { value: windowStub, configurable: true });
    Object.defineProperty(globalThis, "document", {
      value: documentStub,
      configurable: true,
    });
    try {
      // Hello never answers, so the first socket is still connecting.
      const { client, transports } = harness(() => new FakeTransport(() => true));
      client.start();
      expect(client.getSnapshot().status).toBe("connecting");

      windowStub.dispatchEvent(new Event("online"));
      windowStub.dispatchEvent(new Event("focus"));
      documentStub.dispatchEvent(new Event("visibilitychange"));
      await settle();

      expect(transports.length).toBe(1);
      expect(client.getSnapshot().status).toBe("connecting");
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      Reflect.deleteProperty(globalThis, "document");
    }
  });

  it("retries at once when the document becomes visible", async () => {
    vi.useFakeTimers();
    const documentStub = new EventTarget() as EventTarget & {
      visibilityState: DocumentVisibilityState;
    };
    documentStub.visibilityState = "hidden";
    Object.defineProperty(globalThis, "document", {
      value: documentStub,
      configurable: true,
    });
    try {
      const { client, transports } = harness(() => new DeadTransport(), {
        reconnect: { baseMs: 60_000, maxMs: 60_000, jitter: 0, maxAttempts: 4 },
      });

      client.start();
      expect(transports.length).toBe(1);

      documentStub.dispatchEvent(new Event("visibilitychange"));
      expect(transports.length).toBe(1);

      documentStub.visibilityState = "visible";
      documentStub.dispatchEvent(new Event("visibilitychange"));
      expect(transports.length).toBe(2);
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "document");
      vi.useRealTimers();
    }
  });

  it("reinstalls wake listeners when the user presses Reconnect", async () => {
    vi.useFakeTimers();
    const windowStub = new EventTarget();
    Object.defineProperty(globalThis, "window", { value: windowStub, configurable: true });
    try {
      const { client, transports } = harness(() => new FakeTransport(), {
        reconnect: { baseMs: 60_000, maxMs: 60_000, jitter: 0, maxAttempts: 4 },
      });

      client.start();
      await vi.advanceTimersByTimeAsync(1);
      expect(client.getSnapshot().status).toBe("online");

      // Stopping removes the listeners; Reconnect must bring them back.
      client.stop();
      client.reconnectNow();
      await vi.advanceTimersByTimeAsync(1);
      expect(client.getSnapshot().status).toBe("online");
      expect(transports.length).toBe(2);

      transports[1]?.drop();
      expect(client.getSnapshot()).toMatchObject({ status: "degraded", attempt: 1 });
      // The 60 s backoff must not hold this retry back.
      windowStub.dispatchEvent(new Event("online"));
      await settle();
      expect(transports.length).toBe(3);
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  it("ignores wake signals after a fatal close", async () => {
    const windowStub = new EventTarget();
    Object.defineProperty(globalThis, "window", { value: windowStub, configurable: true });
    try {
      const { client, transports } = harness();
      client.start();
      await settle();
      transports[0]?.drop(4401, "bad token");
      windowStub.dispatchEvent(new Event("online"));
      expect(transports.length).toBe(1);
      expect(client.getSnapshot().status).toBe("offline");
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
    }
  });

  it("treats auth close codes as fatal", async () => {
    const { client, transports } = harness();

    client.start();
    await settle();
    transports[0]?.drop(4401, "bad token");

    expect(client.getSnapshot()).toMatchObject({
      status: "offline",
      error: { code: "unauthorized" },
    });
  });
});

describe("isProtocolToken", () => {
  it("accepts RFC 6455 token characters", () => {
    expect(isProtocolToken("abc.DEF_123-~")).toBe(true);
  });

  it("rejects values that need the query fallback", () => {
    expect(isProtocolToken("")).toBe(false);
    expect(isProtocolToken("has space")).toBe(false);
    expect(isProtocolToken("café")).toBe(false);
    expect(isProtocolToken("a".repeat(124))).toBe(false);
  });
});

describe("chunkText", () => {
  it("never splits a surrogate pair across pieces", () => {
    // An emoji whose high half sits exactly on the last code unit of a piece.
    const size = 8;
    const text = `${"a".repeat(size - 1)}😀${"b".repeat(size)}`;
    const pieces = chunkText(text, size);
    for (const [, piece] of pieces) {
      // Each piece survives a JSON round trip with no lone surrogate.
      const parsed = JSON.parse(JSON.stringify(piece)) as string;
      expect(parsed).toBe(piece);
      expect(/[\uD800-\uDBFF]$/.test(piece)).toBe(false);
      expect(/^[\uDC00-\uDFFF]/.test(piece)).toBe(false);
    }
    expect(pieces.map(([, piece]) => piece).join("")).toBe(text);
    expect(pieces.at(-1)?.[2]).toBe(true);
    expect(pieces.slice(0, -1).every(([, , last]) => !last)).toBe(true);
  });

  it("keeps ASCII pieces at the full size", () => {
    const pieces = chunkText("x".repeat(20), 8);
    expect(pieces.map(([, piece]) => piece.length)).toEqual([8, 8, 4]);
  });
});

describe("recovery (ADR-092)", () => {
  /** A transport the secure transport stands in for: it can re-dial its paths. */
  class RedialTransport extends FakeTransport {
    readonly redialNow = vi.fn();
  }

  function stubWindow(): EventTarget {
    const windowStub = new EventTarget();
    Object.defineProperty(globalThis, "window", { value: windowStub, configurable: true });
    return windowStub;
  }

  function probes(transport: FakeTransport | undefined): number {
    return transport?.sent.filter((frame) => frame.body.type === "list_hosts").length ?? 0;
  }

  it("retries the first drop after about 25 ms, then backs off from baseMs", async () => {
    vi.useFakeTimers();
    try {
      let opened = 0;
      const { client, transports } = harness(
        () => (opened++ === 0 ? new FakeTransport() : new DeadTransport()),
        { reconnect: { baseMs: 4_000, maxMs: 8_000, jitter: 0, maxAttempts: 4 } },
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      expect(client.getSnapshot().status).toBe("online");
      // Stay up long enough for the backoff to reset.
      await vi.advanceTimersByTimeAsync(31_000);

      const droppedAt = Date.now();
      transports[0]?.drop();
      expect(client.getSnapshot()).toMatchObject({
        status: "degraded",
        downSince: droppedAt,
        nextRetryAt: droppedAt + 25,
        lastClose: { code: 1006, reason: "" },
      });
      await vi.advanceTimersByTimeAsync(24);
      expect(transports.length).toBe(1);
      await vi.advanceTimersByTimeAsync(1);
      expect(transports.length).toBe(2);
      // That attempt failed at once: the next waits baseMs.
      expect(client.getSnapshot().nextRetryAt).toBe(Date.now() + 4_000);
      // The link has been down since the first drop, not since the latest attempt.
      expect(client.getSnapshot().downSince).toBe(droppedAt);
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps backing off for a link that drops right after its hello", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport(), {
        reconnect: { baseMs: 4_000, maxMs: 16_000, jitter: 0, maxAttempts: 4 },
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(250);
      expect(client.getSnapshot()).toMatchObject({ status: "online", attempt: 0 });

      // Up for one second, then down again: not a fresh start.
      await vi.advanceTimersByTimeAsync(1_000);
      transports[1]?.drop();
      expect(client.getSnapshot().attempt).toBe(2);
      expect(client.getSnapshot().nextRetryAt).toBe(Date.now() + 4_000);
      await vi.advanceTimersByTimeAsync(4_000);
      expect(client.getSnapshot().status).toBe("online");

      // Up for 30 s: the next drop retries quickly again.
      await vi.advanceTimersByTimeAsync(31_000);
      transports[2]?.drop();
      expect(client.getSnapshot()).toMatchObject({ attempt: 1, nextRetryAt: Date.now() + 25 });
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps backing off for a link that drops before ready, until Retry", async () => {
    vi.useFakeTimers();
    try {
      // Hello is answered, the subscribe never is.
      const { client, transports } = harness(
        () => {
          const transport = new FakeTransport();
          transport.answerAll = false;
          return transport;
        },
        { reconnect: { baseMs: 4_000, maxMs: 16_000, jitter: 0, maxAttempts: 4 } },
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      expect(client.getSnapshot()).toMatchObject({ attempt: 1, nextRetryAt: Date.now() + 25 });
      await vi.advanceTimersByTimeAsync(25);
      transports[1]?.drop();
      expect(client.getSnapshot()).toMatchObject({ attempt: 2, nextRetryAt: Date.now() + 4_000 });
      await vi.advanceTimersByTimeAsync(4_000);
      expect(transports).toHaveLength(3);

      // Retry starts the count over, though it retires a short-lived socket.
      client.reconnectNow();
      await vi.advanceTimersByTimeAsync(1);
      expect(transports).toHaveLength(4);
      transports[3]?.drop();
      expect(client.getSnapshot()).toMatchObject({ attempt: 1, nextRetryAt: Date.now() + 25 });
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("dials a first connect again when the network changes under it", async () => {
    vi.useFakeTimers();
    const windowStub = stubWindow();
    try {
      let opened = 0;
      const { client, transports } = harness(() =>
        opened++ === 0 ? new PendingTransport() : new FakeTransport(),
      );
      client.start();

      // A fresh attempt is left alone, and focus alone says nothing about
      // the network.
      windowStub.dispatchEvent(new Event(NETWORK_CHANGED_EVENT));
      await vi.advanceTimersByTimeAsync(1_100);
      windowStub.dispatchEvent(new Event("focus"));
      expect(transports.length).toBe(1);

      const statuses: string[] = [];
      client.onStatus((snapshot) => statuses.push(snapshot.status));
      windowStub.dispatchEvent(new Event(NETWORK_CHANGED_EVENT));
      expect(transports[0]?.closed).toBe(true);
      expect(transports.length).toBe(2);
      await vi.advanceTimersByTimeAsync(1);
      expect(client.getSnapshot().status).toBe("online");
      expect(statuses).not.toContain("degraded");
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  it("replaces a socket whose hello went unanswered while the app was away", async () => {
    vi.useFakeTimers();
    const windowStub = stubWindow();
    try {
      let opened = 0;
      const { client, transports } = harness(() =>
        opened++ === 0 ? new FakeTransport(() => true) : new FakeTransport(),
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1_100);
      windowStub.dispatchEvent(new Event(APP_RESUMED_EVENT));
      expect(transports[0]?.closed).toBe(true);
      await vi.advanceTimersByTimeAsync(100);
      expect(transports.length).toBe(2);
      expect(client.getSnapshot().status).toBe("online");
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  it("does not finish a handshake whose socket was replaced during the subscribe", async () => {
    vi.useFakeTimers();
    const windowStub = stubWindow();
    try {
      let opened = 0;
      const { client, transports } = harness(() => {
        const transport = new FakeTransport();
        opened += 1;
        // The first hello is answered but not its subscribe; the second
        // socket's hello waits until the test answers it.
        if (opened === 1) transport.answerAll = false;
        else transport.replyHello = false;
        return transport;
      });
      const ready: ReadyInfo[] = [];
      client.onReady((info) => ready.push(info));
      const ended = vi.fn();
      client.onSessionEnd(ended);
      client.start();
      let answered = false;
      const hosts = client.request({ type: "list_hosts" }).then(() => {
        answered = true;
      });

      // An attempt under a second old is left alone.
      await vi.advanceTimersByTimeAsync(500);
      windowStub.dispatchEvent(new Event(NETWORK_CHANGED_EVENT));
      expect(transports[0]?.closed).toBe(false);

      await vi.advanceTimersByTimeAsync(600);
      windowStub.dispatchEvent(new Event(NETWORK_CHANGED_EVENT));
      expect(transports[0]?.closed).toBe(true);
      await vi.advanceTimersByTimeAsync(50);
      expect(transports.length).toBe(2);
      expect(ready).toHaveLength(0);
      expect(answered).toBe(false);
      expect(ended).not.toHaveBeenCalled();

      const second = transports[1];
      const hello = second?.sent.find((frame) => frame.body.type === "hello");
      if (!second || !hello) throw new Error("the second socket sent no hello");
      second.reply(hello.id, {
        type: "hello",
        protocol_version: 1,
        server_version: "test",
        device_id: "dev_test",
        daemon_machine_id: null,
        local_host: "host_test",
        hosts: [],
        daemon_timezone: "Europe/Berlin",
      });
      await hosts;
      expect(ready).toHaveLength(1);
      // No ready came before it, so nothing was reconnected.
      expect(ready[0]?.reconnected).toBe(false);
      expect(probes(transports[0])).toBe(0);
      expect(probes(second)).toBe(1);
      expect(client.getSnapshot().status).toBe("online");
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  it("keeps a saved cursor for the next socket when one drops while waiting for it", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => {
        const transport = new FakeTransport();
        transport.hello = { journal_id: "jrn_1" };
        return transport;
      });
      let resolveSeed: (seed: { journalId: string; seq: number }) => void = () => undefined;
      client.seedCursor(
        new Promise((resolve) => {
          resolveSeed = resolve;
        }),
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop();
      resolveSeed({ journalId: "jrn_1", seq: 42 });
      await vi.advanceTimersByTimeAsync(50);

      const subscribes = (transport: FakeTransport | undefined) =>
        transport?.sent.filter((frame) => frame.body.type === "subscribe") ?? [];
      expect(subscribes(transports[0])).toHaveLength(0);
      expect(subscribes(transports[1])[0]?.body).toMatchObject({ since_seq: 42 });
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("still reports a changed journal when the socket that found it drops before its ready", async () => {
    vi.useFakeTimers();
    try {
      let opened = 0;
      const { client, transports } = harness(() => {
        const transport = new FakeTransport();
        opened += 1;
        transport.hello = { journal_id: opened === 1 ? "jrn_old" : "jrn_new" };
        if (opened === 2) transport.answerAll = false;
        return transport;
      });
      const ready: ReadyInfo[] = [];
      client.onReady((info) => ready.push(info));
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      expect(ready).toHaveLength(1);

      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(50);
      expect(transports.length).toBe(2);
      transports[1]?.drop();
      await vi.advanceTimersByTimeAsync(50);
      expect(transports.length).toBe(3);
      expect(ready).toHaveLength(2);
      expect(ready[1]).toMatchObject({
        reconnected: true,
        journalId: "jrn_new",
        snapshotRequired: true,
        resumedFrom: null,
      });
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("still reports a skipped gap when the socket that skipped it drops before its ready", async () => {
    vi.useFakeTimers();
    try {
      let opened = 0;
      const replies: Reply[] = [];
      const { client, transports } = harness(() => {
        opened += 1;
        const nth = opened;
        const transport = new FakeTransport((frame, reply) => {
          if (nth === 1 || frame.body.type !== "subscribe") return false;
          if (nth === 2) replies.push(reply);
          else reply({ type: "subscribed", replay_through: 3000 });
          return true;
        });
        transport.hello = { journal_id: "jrn_1" };
        return transport;
      });
      const ready: ReadyInfo[] = [];
      client.onReady((info) => ready.push(info));
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.emit(42, approvalEvent("seen"));
      transports[0]?.drop();
      await vi.advanceTimersByTimeAsync(50);
      expect(replies).toHaveLength(1);

      replies[0]?.({ type: "subscribed", replay_through: 3000, snapshot_required: true });
      transports[1]?.drop();
      await vi.advanceTimersByTimeAsync(50);
      const resumed = transports[2]?.sent.find((frame) => frame.body.type === "subscribe");
      expect(resumed?.body).toMatchObject({ since_seq: 3000 });
      expect(ready).toHaveLength(2);
      expect(ready[1]).toMatchObject({ snapshotRequired: true, resumedFrom: null });

      // That ready consumed it: the next one resumes normally.
      transports[2]?.drop();
      await vi.advanceTimersByTimeAsync(50);
      expect(ready).toHaveLength(3);
      expect(ready[2]).toMatchObject({ snapshotRequired: false, resumedFrom: 3000 });
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("asks an open socket on wake, and replaces it when nothing answers in 3 s", async () => {
    vi.useFakeTimers();
    const windowStub = stubWindow();
    try {
      const { client, transports } = harness(() => new FakeTransport(), {
        reconnect: { baseMs: 60_000, maxMs: 60_000, jitter: 0, maxAttempts: 4 },
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      await vi.advanceTimersByTimeAsync(2_000);

      // A live socket answers: nothing is replaced.
      windowStub.dispatchEvent(new Event("focus"));
      await vi.advanceTimersByTimeAsync(1);
      expect(probes(transports[0])).toBe(1);
      expect(transports.length).toBe(1);

      // A socket that died while the device slept never answers.
      await vi.advanceTimersByTimeAsync(2_000);
      if (transports[0]) transports[0].answerAll = false;
      windowStub.dispatchEvent(new Event("focus"));
      await vi.advanceTimersByTimeAsync(2_999);
      expect(transports[0]?.closed).toBe(false);
      await vi.advanceTimersByTimeAsync(1);
      expect(transports[0]?.closed).toBe(true);
      expect(client.getSnapshot()).toMatchObject({
        status: "degraded",
        error: { client: { kind: "noAnswer" } },
      });
      // The first retry after a drop is quick, whatever the backoff.
      await vi.advanceTimersByTimeAsync(250);
      expect(transports.length).toBe(2);
      expect(client.getSnapshot().status).toBe("online");
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  it("re-dials through the transport before tearing it down", async () => {
    vi.useFakeTimers();
    const windowStub = stubWindow();
    try {
      const { client, transports } = harness(() => new RedialTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(2_000);
      const first = transports[0] as RedialTransport;
      first.answerAll = false;

      // Focus: probe first; silence → re-dial and probe again; silence → replace.
      windowStub.dispatchEvent(new Event("focus"));
      await vi.advanceTimersByTimeAsync(3_000);
      expect(first.redialNow).toHaveBeenCalledTimes(1);
      expect(first.closed).toBe(false);
      expect(probes(first)).toBe(2);

      // The re-dial worked: the second probe is answered and nothing closes.
      const pending = first.sent.at(-1);
      if (pending) first.reply(pending.id, { type: "hosts", hosts: [] });
      await vi.advanceTimersByTimeAsync(5_000);
      expect(first.closed).toBe(false);
      expect(transports.length).toBe(1);
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  /** A secure transport that can also race a replacement on resume (ADR-113). */
  class ResumeTransport extends RedialTransport {
    readonly resume = vi.fn();
  }

  it("asks the transport to race a replacement on a phone resume", async () => {
    vi.useFakeTimers();
    const windowStub = stubWindow();
    try {
      const { client, transports } = harness(() => new ResumeTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(2_000);
      const first = transports[0] as ResumeTransport;

      windowStub.dispatchEvent(new Event(APP_RESUMED_EVENT));
      expect(first.resume).toHaveBeenCalledTimes(1);
      expect(first.redialNow).not.toHaveBeenCalled();
      // A network change is not a resume: it only re-dials.
      windowStub.dispatchEvent(new Event("online"));
      expect(first.resume).toHaveBeenCalledTimes(1);
      expect(first.redialNow).toHaveBeenCalledTimes(1);
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  it("races a replacement when the transport says the device slept (ADR-297)", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new ResumeTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(2_000);
      const first = transports[0] as ResumeTransport;
      first.handlers?.onSlept?.();
      expect(first.resume).toHaveBeenCalledTimes(1);
      client.stop();
      // A socket that is no longer the client's says nothing.
      first.handlers?.onSlept?.();
      expect(first.resume).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("only probes after a short trip out of the Android app, and races a replacement after a long one", async () => {
    vi.useFakeTimers();
    const windowStub = stubWindow();
    const resumed = (pausedMs: number | null) =>
      windowStub.dispatchEvent(new CustomEvent(APP_RESUMED_EVENT, { detail: { pausedMs } }));
    try {
      const { client, transports } = harness(() => new ResumeTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(2_000);
      const first = transports[0] as ResumeTransport;

      // Two seconds in the photo picker: a probe at most, no replacement
      // socket and no re-dial of every path.
      resumed(2_000);
      expect(first.resume).not.toHaveBeenCalled();
      expect(first.redialNow).not.toHaveBeenCalled();
      expect(appPausedMs(new CustomEvent(APP_RESUMED_EVENT, { detail: { pausedMs: 2_000 } }))).toBe(
        2_000,
      );

      resumed(LONG_BACKGROUND_MS - 1);
      expect(first.resume).not.toHaveBeenCalled();

      // Away long enough for the socket to have died quietly.
      resumed(LONG_BACKGROUND_MS);
      expect(first.resume).toHaveBeenCalledTimes(1);
      // A shell that does not say (iOS, the launch) still resumes in full.
      resumed(null);
      expect(first.resume).toHaveBeenCalledTimes(2);
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  it("treats a page shown after 10 s hidden as a resume, and a short switch as a probe", async () => {
    vi.useFakeTimers();
    stubWindow();
    const documentStub = Object.assign(new EventTarget(), { visibilityState: "visible" });
    Object.defineProperty(globalThis, "document", { value: documentStub, configurable: true });
    const show = (state: "visible" | "hidden") => {
      documentStub.visibilityState = state;
      documentStub.dispatchEvent(new Event("visibilitychange"));
    };
    try {
      const { client, transports } = harness(() => new ResumeTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(2_000);
      const first = transports[0] as ResumeTransport;

      show("hidden");
      await vi.advanceTimersByTimeAsync(LONG_BACKGROUND_MS - 1);
      show("visible");
      expect(first.resume).not.toHaveBeenCalled();
      expect(first.redialNow).not.toHaveBeenCalled();

      await vi.advanceTimersByTimeAsync(2_000);
      show("hidden");
      await vi.advanceTimersByTimeAsync(LONG_BACKGROUND_MS);
      show("visible");
      expect(first.resume).toHaveBeenCalledTimes(1);
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      Reflect.deleteProperty(globalThis, "document");
      vi.useRealTimers();
    }
  });

  it("re-dials when the Android shell says a network block lifted (ADR-221)", async () => {
    vi.useFakeTimers();
    const windowStub = stubWindow();
    try {
      const { client, transports } = harness(() => new RedialTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(2_000);
      const first = transports[0] as RedialTransport;
      windowStub.dispatchEvent(new Event(NETWORK_CHANGED_EVENT));
      expect(first.redialNow).toHaveBeenCalledTimes(1);
      client.stop();
      windowStub.dispatchEvent(new Event(NETWORK_CHANGED_EVENT));
      expect(first.redialNow).toHaveBeenCalledTimes(1);
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  it("re-dials at once on a network change or an app resume", async () => {
    vi.useFakeTimers();
    const windowStub = stubWindow();
    try {
      const { client, transports } = harness(() => new RedialTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(2_000);
      const first = transports[0] as RedialTransport;

      windowStub.dispatchEvent(new Event("online"));
      expect(first.redialNow).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(2_000);

      first.answerAll = false;
      windowStub.dispatchEvent(new Event(APP_RESUMED_EVENT));
      expect(first.redialNow).toHaveBeenCalledTimes(2);
      // Already re-dialed: silence for 3 s replaces the socket.
      await vi.advanceTimersByTimeAsync(3_000);
      expect(first.closed).toBe(true);
      expect(first.redialNow).toHaveBeenCalledTimes(2);
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  it("probes after 10 s of silence and reconnects after 15 s without any frame", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport(), {
        reconnect: { baseMs: 4_000, jitter: 0, maxAttempts: 4 },
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const first = transports[0];

      // A quiet but healthy link: each probe's answer counts as traffic.
      await vi.advanceTimersByTimeAsync(10_000);
      expect(probes(first)).toBe(1);
      await vi.advanceTimersByTimeAsync(10_000);
      expect(probes(first)).toBe(2);
      expect(first?.closed).toBe(false);

      if (first) first.answerAll = false;
      await vi.advanceTimersByTimeAsync(10_000);
      expect(probes(first)).toBe(3);
      expect(first?.closed).toBe(false);
      await vi.advanceTimersByTimeAsync(5_000);
      expect(first?.closed).toBe(true);
      expect(client.getSnapshot().status).toBe("degraded");
      await vi.advanceTimersByTimeAsync(250);
      expect(transports.length).toBe(2);
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("probes instead of dropping when the silence was this device sleeping", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      // The device slept for a minute: the clock jumps, timers fire late.
      vi.setSystemTime(Date.now() + 60_000);
      await vi.advanceTimersByTimeAsync(10_000);
      expect(probes(transports[0])).toBeGreaterThan(0);
      expect(transports[0]?.closed).toBe(false);
      expect(client.getSnapshot().status).toBe("online");
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows a degraded transport as reconnecting and leaves its re-dial alone", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new RedialTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const first = transports[0] as RedialTransport;
      const status = (state: "online" | "degraded") =>
        first.handlers?.onTransportStatus?.({
          session_id: "00",
          state,
          active: null,
          candidates: [],
          switched: false,
          detail: null,
          updated_at: "",
        });

      status("degraded");
      expect(client.getSnapshot()).toMatchObject({ status: "degraded", downSince: Date.now() });
      // Liveness never tears down a transport that is re-dialing in its grace.
      first.answerAll = false;
      await vi.advanceTimersByTimeAsync(60_000);
      expect(first.closed).toBe(false);
      expect(transports.length).toBe(1);

      status("online");
      expect(client.getSnapshot()).toMatchObject({ status: "online", downSince: null });
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("stops retrying on an unsupported-version close", async () => {
    const { client, transports } = harness();
    client.start();
    await settle();
    transports[0]?.drop(4402, "unsupported protocol");
    expect(client.getSnapshot()).toMatchObject({
      status: "offline",
      error: { code: "unsupported", client: { kind: "unsupportedVersion" } },
      lastClose: { code: 4402 },
    });
    expect(transports.length).toBe(1);
  });
});

describe("probe evidence (ADR-092, council r1)", () => {
  function probes(transport: FakeTransport | undefined): number {
    return transport?.sent.filter((frame) => frame.body.type === "list_hosts").length ?? 0;
  }

  it("keeps a link that sent anything after the probe went out", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport(), {
        reconnect: { baseMs: 4_000, jitter: 0, maxAttempts: 4 },
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const first = transports[0];
      if (first) first.answerAll = false;
      await vi.advanceTimersByTimeAsync(10_000);
      expect(probes(first)).toBe(1);
      // The probe itself goes unanswered, but an event arrives meanwhile.
      await vi.advanceTimersByTimeAsync(2_000);
      first?.emit(1, approvalEvent("a1"));
      await vi.advanceTimersByTimeAsync(3_100);
      expect(first?.closed).toBe(false);
      expect(client.getSnapshot().status).toBe("online");
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("asks again when the probe's deadline passed while the device slept", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport(), {
        reconnect: { baseMs: 4_000, jitter: 0, maxAttempts: 4 },
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const first = transports[0];
      if (first) first.answerAll = false;
      await vi.advanceTimersByTimeAsync(10_000);
      expect(probes(first)).toBe(1);
      // The device sleeps for a minute with the probe in flight, then wakes
      // to a link that answers.
      if (first) first.answerAll = true;
      vi.setSystemTime(Date.now() + 60_000);
      await vi.advanceTimersByTimeAsync(5_000);
      // The late deadline asks again (the late liveness check may as well).
      expect(probes(first)).toBeGreaterThanOrEqual(2);
      expect(first?.closed).toBe(false);
      expect(client.getSnapshot().status).toBe("online");
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("ping probe (ADR-204)", () => {
  /** A daemon that answers `ping` ahead of its requests, when `ping` is set. */
  function pingTransport(ping: boolean): FakeTransport {
    return new FakeTransport((frame, reply) => {
      if (frame.body.type === "hello") {
        reply({
          type: "hello",
          protocol_version: 1,
          server_version: "test",
          device_id: "dev_test",
          daemon_machine_id: null,
          local_host: "host_test",
          hosts: [],
          daemon_timezone: "Europe/Berlin",
          ...(ping ? { ping: true } : {}),
        });
        return true;
      }
      if (frame.body.type === "ping") {
        reply({ type: "ack" });
        return true;
      }
      return false;
    });
  }

  function sentOf(transport: FakeTransport | undefined, type: ClientRequest["type"]): number {
    return transport?.sent.filter((frame) => frame.body.type === type).length ?? 0;
  }

  it("probes a quiet link with ping when the daemon offers it", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => pingTransport(true));
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      await vi.advanceTimersByTimeAsync(10_000);
      const first = transports[0];
      expect(sentOf(first, "ping")).toBe(1);
      expect(sentOf(first, "list_hosts")).toBe(0);
      await vi.advanceTimersByTimeAsync(5_000);
      expect(first?.closed).toBe(false);
      expect(client.getSnapshot().status).toBe("online");
      // The shown latency is measured the same way.
      await expect(client.measureLatency()).resolves.not.toBeNull();
      expect(sentOf(first, "list_hosts")).toBe(0);
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps probing an older daemon with list_hosts", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => pingTransport(false));
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      await vi.advanceTimersByTimeAsync(10_000);
      expect(sentOf(transports[0], "list_hosts")).toBe(1);
      expect(sentOf(transports[0], "ping")).toBe(0);
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("a failed hello (council r1)", () => {
  it("lets Retry open a new socket after an unsupported hello", async () => {
    let opened = 0;
    const { client, transports } = harness(() =>
      opened++ === 0
        ? new FakeTransport((frame) => {
            if (frame.body.type !== "hello") return false;
            transports[0]?.fail(frame.id, "unsupported");
            return true;
          })
        : new FakeTransport(),
    );
    client.start();
    await settle();
    expect(client.getSnapshot()).toMatchObject({
      status: "offline",
      error: { code: "unsupported" },
    });
    expect(transports[0]?.closed).toBe(true);
    expect(transports.length).toBe(1);

    client.reconnectNow();
    await settle();
    expect(transports.length).toBe(2);
    expect(client.getSnapshot().status).toBe("online");
    client.stop();
  });

  it("stays offline when the socket closes right behind a refused hello", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(
        () =>
          new FakeTransport((frame) => {
            if (frame.body.type !== "hello") return false;
            transports[0]?.fail(frame.id, "unsupported");
            transports[0]?.drop();
            return true;
          }),
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1_000);
      expect(transports.length).toBe(1);
      expect(client.getSnapshot()).toMatchObject({
        status: "offline",
        error: { code: "unsupported" },
        nextRetryAt: null,
      });
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("reconnects after a hello that never answers", async () => {
    vi.useFakeTimers();
    try {
      let opened = 0;
      const { client, transports } = harness(
        () => {
          const transport = new FakeTransport();
          if (opened++ === 0) transport.replyHello = false;
          return transport;
        },
        { reconnect: { baseMs: 4_000, jitter: 0, maxAttempts: 4 } },
      );
      client.start();
      await vi.advanceTimersByTimeAsync(6_000);
      expect(transports[0]?.closed).toBe(true);
      expect(client.getSnapshot().status).toBe("degraded");
      await vi.advanceTimersByTimeAsync(250);
      expect(transports.length).toBe(2);
      expect(client.getSnapshot().status).toBe("online");
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("a relay restart (ADR-089, council r1)", () => {
  it("comes back after 0–3 s without growing the backoff, on a 1012 or a relayRestarting close", async () => {
    vi.useFakeTimers();
    const random = vi.spyOn(Math, "random").mockReturnValue(0.5);
    try {
      const { client, transports } = harness(() => new FakeTransport(), {
        reconnect: { baseMs: 4_000, jitter: 0, maxAttempts: 4 },
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.drop(1012, "relay_restarting");
      expect(client.getSnapshot()).toMatchObject({
        status: "degraded",
        attempt: 0,
        nextRetryAt: Date.now() + 1_500,
      });
      await vi.advanceTimersByTimeAsync(1_500);
      expect(transports.length).toBe(2);
      expect(client.getSnapshot().status).toBe("online");

      // The secure transport's form of the same news (contract with ADR-091).
      transports[1]?.handlers?.onClose({
        code: 1012,
        reason: "relay_restarting",
        wasClean: false,
        error: { kind: "relayRestarting" },
      });
      expect(client.getSnapshot()).toMatchObject({
        attempt: 0,
        error: { client: { kind: "relayRestarting" } },
      });
      client.stop();
    } finally {
      random.mockRestore();
      vi.useRealTimers();
    }
  });

  it("keeps a degraded transport re-dialing through a relay restart, and says why", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const first = transports[0];
      const status = (state: "online" | "degraded", detail: string | null) =>
        first?.handlers?.onTransportStatus?.({
          session_id: "00",
          state,
          active: null,
          candidates: [],
          switched: false,
          detail,
          updated_at: "",
        });
      status("degraded", null);
      status("degraded", "relay_restarting");
      expect(client.getSnapshot()).toMatchObject({
        status: "degraded",
        transportDetail: "relay_restarting",
      });
      if (first) first.answerAll = false;
      await vi.advanceTimersByTimeAsync(30_000);
      expect(first?.closed).toBe(false);
      status("online", null);
      expect(client.getSnapshot()).toMatchObject({ status: "online", transportDetail: null });
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("a sign-out with no other path (council r1)", () => {
  it("stops dialing until this device signs in or the person retries", async () => {
    vi.useFakeTimers();
    const windowStub = new EventTarget();
    Object.defineProperty(globalThis, "window", { value: windowStub, configurable: true });
    try {
      const { client, transports } = harness(() => new FakeTransport(), {
        reconnect: { baseMs: 1_000, jitter: 0, maxAttempts: 4 },
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.handlers?.onClose({
        code: 1011,
        reason: "signed out",
        wasClean: false,
        error: { kind: "relaySignedOut", params: { reason: "signed_out" } },
      });
      expect(client.getSnapshot()).toMatchObject({
        status: "offline",
        nextRetryAt: null,
        error: { client: { kind: "relaySignedOut" } },
      });
      await vi.advanceTimersByTimeAsync(60_000);
      windowStub.dispatchEvent(new Event("online"));
      windowStub.dispatchEvent(new Event("focus"));
      await vi.advanceTimersByTimeAsync(1);
      expect(transports.length).toBe(1);

      // Signing in dials again at once.
      windowStub.dispatchEvent(new Event(CREDENTIALS_CHANGED_EVENT));
      await vi.advanceTimersByTimeAsync(1);
      expect(transports.length).toBe(2);
      expect(client.getSnapshot().status).toBe("online");
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });
});

describe("Retry now (council r1)", () => {
  it("keeps saying what is wrong while the manual attempt runs", async () => {
    vi.useFakeTimers();
    try {
      let opened = 0;
      const { client, transports } = harness(
        () => (opened++ === 0 ? new FakeTransport() : new PendingTransport()),
        { reconnect: { baseMs: 60_000, jitter: 0, maxAttempts: 4 } },
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const droppedAt = Date.now();
      transports[0]?.handlers?.onClose({
        code: 1011,
        reason: "",
        wasClean: false,
        error: { kind: "noAnswer" },
      });
      await vi.advanceTimersByTimeAsync(2_000);

      client.reconnectNow();
      const snapshot = client.getSnapshot();
      expect(snapshot).toMatchObject({
        status: "connecting",
        downSince: droppedAt,
        error: { client: { kind: "noAnswer" } },
      });
      const problem = diagnoseConnection({ snapshot, deviceOnline: true, remote: null });
      expect(problem).toMatchObject({ reason: "host_unreachable", retrying: true });
      // Down since the drop, so no fresh grace second either.
      expect(problem?.downSince).toBe(droppedAt);
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("a network handoff without an online event (council r1)", () => {
  it("shares a network generation across machines and related browser events", async () => {
    vi.useFakeTimers();
    const windowStub = new EventTarget();
    vi.stubGlobal("window", windowStub);
    const observed: number[] = [];
    class RedialTransport extends FakeTransport {
      readonly redialNow = () => observed.push(relayLink.network);
    }
    const clients = [harness(() => new RedialTransport()), harness(() => new RedialTransport())];
    try {
      for (const { client } of clients) client.start();
      await vi.advanceTimersByTimeAsync(2_000);
      const before = relayLink.network;
      windowStub.dispatchEvent(new Event("online"));
      expect(observed).toEqual([before + 1, before + 1]);
      await vi.advanceTimersByTimeAsync(50);
      windowStub.dispatchEvent(new Event(NETWORK_CHANGED_EVENT));
      expect(relayLink.network).toBe(before + 1);
      await vi.advanceTimersByTimeAsync(500);
      windowStub.dispatchEvent(new Event("online"));
      expect(relayLink.network).toBe(before + 2);
    } finally {
      for (const { client } of clients) client.stop();
      vi.unstubAllGlobals();
      vi.useRealTimers();
    }
  });

  it("re-dials and probes when navigator.connection changes", async () => {
    vi.useFakeTimers();
    const windowStub = new EventTarget();
    const connection = Object.assign(new EventTarget(), { type: "wifi" });
    Object.defineProperty(globalThis, "window", { value: windowStub, configurable: true });
    Object.defineProperty(globalThis.navigator, "connection", {
      value: connection,
      configurable: true,
    });
    try {
      class RedialTransport extends FakeTransport {
        readonly redialNow = vi.fn();
      }
      const { client, transports } = harness(() => new RedialTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(2_000);
      const first = transports[0] as RedialTransport;
      connection.type = "cellular";
      connection.dispatchEvent(new Event("change"));
      expect(first.redialNow).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(1);
      expect(first.sent.some((frame) => frame.body.type === "list_hosts")).toBe(true);

      // Stopping stops listening.
      client.stop();
      connection.type = "wifi";
      connection.dispatchEvent(new Event("change"));
      expect(first.redialNow).toHaveBeenCalledTimes(1);
    } finally {
      Reflect.deleteProperty(globalThis.navigator, "connection");
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  it.each(["wifi", undefined])(
    "leaves a slow first dial alone when only the speed estimate changes (type=%s)",
    async (type) => {
      vi.useFakeTimers();
      const windowStub = new EventTarget();
      const connection = Object.assign(new EventTarget(), { type });
      Object.defineProperty(globalThis, "window", { value: windowStub, configurable: true });
      Object.defineProperty(globalThis.navigator, "connection", {
        value: connection,
        configurable: true,
      });
      try {
        const { client, transports } = harness(() => new PendingTransport());
        client.start();
        await vi.advanceTimersByTimeAsync(2_000);
        connection.dispatchEvent(new Event("change"));
        expect(transports).toHaveLength(1);
        expect(transports[0]?.closed).toBe(false);

        // Another network still dials again.
        connection.type = "cellular";
        connection.dispatchEvent(new Event("change"));
        expect(transports).toHaveLength(2);
        expect(transports[0]?.closed).toBe(true);
        client.stop();
      } finally {
        Reflect.deleteProperty(globalThis.navigator, "connection");
        Reflect.deleteProperty(globalThis, "window");
        vi.useRealTimers();
      }
    },
  );
});

describe("the newest evidence wins (ADR-092, council r2)", () => {
  type Facts = Parameters<typeof diagnoseConnection>[0]["remote"];
  const relayFacts = (next: Partial<NonNullable<Facts>> = {}): Facts => ({
    viaRelay: true,
    signedIn: true,
    deviceRemoved: false,
    hostOnline: null,
    hostLastSeenAt: null,
    relayReachable: true,
    approvalPending: false,
    ...next,
  });
  const closeWith = (transport: FakeTransport | undefined, kind: string, code = 1011) =>
    transport?.handlers?.onClose({
      code,
      reason: kind,
      wasClean: false,
      error: { kind, params: {} },
    } as Parameters<TransportHandlers["onClose"]>[0]);

  it("lets each close's typed reason replace the one before, with no hello in between", async () => {
    vi.useFakeTimers();
    const random = vi.spyOn(Math, "random").mockReturnValue(0);
    try {
      // Only the first socket ever finishes a hello: every later attempt
      // fails before one, so nothing clears the recorded reason but newer
      // evidence.
      let opened = 0;
      const { client, transports } = harness(
        () => (opened++ === 0 ? new FakeTransport() : new PendingTransport()),
        { reconnect: { baseMs: 4_000, jitter: 0, maxAttempts: 4 } },
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const diagnose = () =>
        diagnoseConnection({
          snapshot: client.getSnapshot(),
          deviceOnline: true,
          remote: relayFacts(),
        });
      closeWith(transports[0], "relayRestarting", 1012);
      expect(diagnose()).toMatchObject({ reason: "relay_restarting" });
      await vi.advanceTimersByTimeAsync(800);
      expect(transports.length).toBe(2);
      closeWith(transports[1], "relayHostOffline");
      expect(diagnose()).toMatchObject({ reason: "host_offline" });

      // rein-connect unreachable, then back with the computer offline.
      await vi.advanceTimersByTimeAsync(10_000);
      closeWith(transports[2], "relayUnreachable");
      expect(diagnose()).toMatchObject({ reason: "relay_unavailable" });
      await vi.advanceTimersByTimeAsync(10_000);
      closeWith(transports[3], "relayHostOffline");
      expect(diagnose()).toMatchObject({ reason: "host_offline" });
      client.stop();
    } finally {
      random.mockRestore();
      vi.useRealTimers();
    }
  });

  it("keeps a specific reason from the same socket when its close only says it went", async () => {
    vi.useFakeTimers();
    try {
      let opened = 0;
      const { client, transports } = harness(
        () => (opened++ === 0 ? new FakeTransport() : new PendingTransport()),
        { reconnect: { baseMs: 4_000, jitter: 0, maxAttempts: 4 } },
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.handlers?.onError({ kind: "relayHostDisabled" });
      closeWith(transports[0], "allPathsClosed");
      expect(client.getSnapshot().error).toMatchObject({ client: { kind: "relayHostDisabled" } });

      // On the next socket (no hello), an older socket's reason is not
      // evidence any more: its generic close replaces it.
      await vi.advanceTimersByTimeAsync(250);
      expect(transports.length).toBe(2);
      closeWith(transports[1], "allPathsClosed");
      expect(client.getSnapshot().error).toMatchObject({ client: { kind: "allPathsClosed" } });
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("ignores events from a socket that was already replaced", async () => {
    vi.useFakeTimers();
    const windowStub = new EventTarget();
    Object.defineProperty(globalThis, "window", { value: windowStub, configurable: true });
    try {
      let opened = 0;
      const { client, transports } = harness(
        () => (opened++ === 0 ? new FakeTransport() : new PendingTransport()),
        { reconnect: { baseMs: 60_000, jitter: 0, maxAttempts: 4 } },
      );
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const old = transports[0];
      old?.drop();
      windowStub.dispatchEvent(new Event("online"));
      expect(transports.length).toBe(2);
      const before = client.getSnapshot();
      old?.handlers?.onError({ kind: "relayHostDisabled" });
      old?.handlers?.onClose({ code: 4401, reason: "late", wasClean: false });
      expect(client.getSnapshot().error).toBe(before.error);
      expect(client.getSnapshot().status).toBe("degraded");
      client.stop();
    } finally {
      Reflect.deleteProperty(globalThis, "window");
      vi.useRealTimers();
    }
  });

  it("drops a degraded transport's restart detail when it closes or recovers", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport(), {
        reconnect: { baseMs: 4_000, jitter: 0, maxAttempts: 4 },
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const status = (
        transport: FakeTransport | undefined,
        state: "online" | "degraded",
        detail: string | null,
      ) =>
        transport?.handlers?.onTransportStatus?.({
          session_id: "00",
          state,
          active: null,
          candidates: [],
          switched: false,
          detail,
          updated_at: "",
        });
      status(transports[0], "degraded", "relay_restarting");
      const diagnose = () =>
        diagnoseConnection({
          snapshot: client.getSnapshot(),
          deviceOnline: true,
          remote: relayFacts({ relayReachable: null }),
        });
      expect(diagnose()).toMatchObject({ reason: "relay_restarting" });
      // Recovers when the transport reports online again (P3's established
      // relay-only session staying open through a restart).
      status(transports[0], "online", null);
      expect(client.getSnapshot()).toMatchObject({ status: "online", transportDetail: null });

      status(transports[0], "degraded", "relay_restarting");
      closeWith(transports[0], "relayUnreachable");
      expect(client.getSnapshot().transportDetail).toBeNull();
      expect(diagnose()).toMatchObject({ reason: "relay_unavailable" });
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("schedules no liveness checks while degraded, and resumes them on online", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const status = (state: "online" | "degraded") =>
        transports[0]?.handlers?.onTransportStatus?.({
          session_id: "00",
          state,
          active: null,
          candidates: [],
          switched: false,
          detail: null,
          updated_at: "",
        });
      // Online: the liveness check and the latency refresh.
      expect(vi.getTimerCount()).toBe(2);
      status("degraded");
      await vi.advanceTimersByTimeAsync(30_000);
      expect(vi.getTimerCount()).toBe(0);
      status("online");
      expect(vi.getTimerCount()).toBe(2);
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("an expired session (ADR-091 contract, council r2)", () => {
  it("dials a fresh session at once, without backoff or a counted failure", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport(), {
        reconnect: { baseMs: 4_000, jitter: 0, maxAttempts: 4 },
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      transports[0]?.handlers?.onClose({
        code: 1011,
        reason: "session expired",
        wasClean: false,
        error: { kind: "sessionExpired" },
      });
      expect(client.getSnapshot()).toMatchObject({ attempt: 0, nextRetryAt: Date.now() });
      await vi.advanceTimersByTimeAsync(0);
      expect(transports.length).toBe(2);
      await vi.advanceTimersByTimeAsync(1);
      expect(client.getSnapshot().status).toBe("online");
      // Back within the grace second, so nothing was ever shown.
      expect(client.getSnapshot().downSince).toBeNull();
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("the shown latency (council r2)", () => {
  function probes(transport: FakeTransport | undefined): number {
    return transport?.sent.filter((frame) => frame.body.type === "list_hosts").length ?? 0;
  }

  it("refreshes every 15 s on a busy link when the transport reports none", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const first = transports[0];
      // A frame every 2 s: never idle, so the liveness probe never runs.
      for (let second = 2; second <= 16; second += 2) {
        await vi.advanceTimersByTimeAsync(2_000);
        first?.emit(second, approvalEvent(`a${second}`));
      }
      expect(probes(first)).toBe(1);
      expect(client.getSnapshot().latencyMs).not.toBeNull();
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("spends no request on it when the transport reports its own round trip", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const first = transports[0];
      first?.handlers?.onTransportStatus?.({
        session_id: "00",
        state: "online",
        active: {
          kind: "direct",
          endpoint: "ws://atlas",
          state: "active",
          rtt_ms: 12,
          encrypted: true,
        } as never,
        candidates: [],
        switched: false,
        detail: null,
        updated_at: "",
      });
      for (let second = 2; second <= 32; second += 2) {
        await vi.advanceTimersByTimeAsync(2_000);
        first?.emit(second, approvalEvent(`a${second}`));
      }
      expect(probes(first)).toBe(0);
      expect(client.getSnapshot().latencyMs).toBe(12);
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("expiries back to back (council r3)", () => {
  it("reconnects at once for the first expiry only, then backs off", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport(), {
        reconnect: { baseMs: 4_000, jitter: 0, maxAttempts: 4 },
      });
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const expire = (transport: FakeTransport | undefined) =>
        transport?.handlers?.onClose({
          code: 1011,
          reason: "session expired",
          wasClean: false,
          error: { kind: "sessionExpired" },
        });
      expire(transports[0]);
      expect(client.getSnapshot().nextRetryAt).toBe(Date.now());
      await vi.advanceTimersByTimeAsync(1);
      expect(transports.length).toBe(2);

      // Expired again a moment later: a loop, so the normal backoff.
      await vi.advanceTimersByTimeAsync(1_000);
      expire(transports[1]);
      expect(client.getSnapshot()).toMatchObject({ attempt: 1, nextRetryAt: Date.now() + 25 });

      // Well after that, a one-off expiry is immediate again.
      await vi.advanceTimersByTimeAsync(40_000);
      expire(transports[2]);
      expect(client.getSnapshot().nextRetryAt).toBe(Date.now());
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("a switched-off computer's refusal (council r3)", () => {
  it("keeps the typed reason of a 4403 close instead of reading it as a refused device", async () => {
    const { client, transports } = harness();
    client.start();
    await settle();
    transports[0]?.handlers?.onClose({
      code: 4403,
      reason: "host disabled",
      wasClean: false,
      error: { kind: "relayHostDisabled" },
    });
    const snapshot = client.getSnapshot();
    expect(snapshot).toMatchObject({
      status: "offline",
      error: { code: "forbidden", client: { kind: "relayHostDisabled" } },
    });
    expect(diagnoseConnection({ snapshot, deviceOnline: true, remote: null })).toMatchObject({
      reason: "host_disabled",
      severity: "blocked",
    });
    // A bare 4403 is still a refused device.
    const bare = harness();
    bare.client.start();
    await settle();
    bare.transports[0]?.drop(4403, "forbidden");
    expect(
      diagnoseConnection({ snapshot: bare.client.getSnapshot(), deviceOnline: true, remote: null }),
    ).toMatchObject({ reason: "auth_expired" });
  });
});

describe("a failed latency measurement (council r3)", () => {
  it("never blanks a reading that arrived while it was waiting", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const first = transports[0];
      if (first) first.answerAll = false;
      const measuring = client.measureLatency();
      // The transport reports its own round trip meanwhile.
      first?.handlers?.onTransportStatus?.({
        session_id: "00",
        state: "online",
        active: { kind: "direct", rtt_ms: 12 } as never,
        candidates: [],
        switched: false,
        detail: null,
        updated_at: "",
      });
      await vi.advanceTimersByTimeAsync(5_000);
      expect(await measuring).toBeNull();
      expect(client.getSnapshot().latencyMs).toBe(12);

      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it("clears its own stale reading when nothing newer arrived", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport());
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const first = transports[0];
      const measured = client.measureLatency();
      await vi.advanceTimersByTimeAsync(1);
      expect(await measured).not.toBeNull();
      expect(client.getSnapshot().latencyMs).not.toBeNull();
      if (first) first.answerAll = false;
      const failing = client.measureLatency();
      await vi.advanceTimersByTimeAsync(5_000);
      expect(await failing).toBeNull();
      expect(client.getSnapshot().latencyMs).toBeNull();
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("a connection kept in the background (ADR-115)", () => {
  /** Frames sent over `window` ms of a quiet, healthy link after the handshake. */
  async function idleFrames(background: boolean, window: number): Promise<number> {
    const { client, transports } = harness(() => new FakeTransport(), {
      reconnect: { baseMs: 4_000, jitter: 0, maxAttempts: 4 },
    });
    client.setBackground(background);
    client.start();
    await vi.advanceTimersByTimeAsync(1);
    const first = transports[0];
    const before = first?.sent.length ?? 0;
    await vi.advanceTimersByTimeAsync(window);
    const sent = (first?.sent.length ?? 0) - before;
    expect(first?.closed).toBe(false);
    client.stop();
    return sent;
  }

  it("costs a sixth of the idle traffic of the computer in front", async () => {
    vi.useFakeTimers();
    try {
      const hour = 60 * 60_000;
      const front = await idleFrames(false, hour);
      const kept = await idleFrames(true, hour);
      // The front probes a quiet link every 10 s; a computer in the
      // background every 60 s and never refreshes its latency. Three
      // computers kept behind the front cost half of one more front.
      expect(front).toBe(360);
      expect(kept).toBe(60);
      expect(3 * kept).toBeLessThanOrEqual(front / 2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("asks once when brought to the front after a long quiet, and keeps its session", async () => {
    vi.useFakeTimers();
    try {
      const { client, transports } = harness(() => new FakeTransport(), {
        reconnect: { baseMs: 4_000, jitter: 0, maxAttempts: 4 },
      });
      client.setBackground(true);
      client.start();
      await vi.advanceTimersByTimeAsync(1);
      const first = transports[0];
      // Quiet for longer than the front would call dead, shorter than a
      // background probe.
      await vi.advanceTimersByTimeAsync(40_000);
      const before = first?.sent.filter((frame) => frame.body.type === "list_hosts").length ?? 0;
      client.setBackground(false);
      await vi.advanceTimersByTimeAsync(1);
      const after = first?.sent.filter((frame) => frame.body.type === "list_hosts").length ?? 0;
      expect(after - before).toBe(1);
      await vi.advanceTimersByTimeAsync(5_000);
      // Answered: the same socket, no new handshake.
      expect(first?.closed).toBe(false);
      expect(transports.length).toBe(1);
      expect(client.isBackground()).toBe(false);
      client.stop();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("connect pipelining (ADR-178)", () => {
  it("pipelines hello, subscribe, and pipelineAfterHello reads in one flight", async () => {
    const replies: Array<() => void> = [];
    const { client, transports } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type === "hello") {
            replies.push(() =>
              reply({
                type: "hello",
                protocol_version: 1,
                server_version: "2.7.0",
                device_id: "dev_test",
                daemon_machine_id: null,
                local_host: "host_test",
                hosts: [],
                daemon_timezone: "UTC",
                journal_id: "jrn_1",
              }),
            );
            return true;
          }
          if (frame.body.type === "subscribe") {
            replies.push(() => reply({ type: "subscribed", replay_through: 0 }));
            return true;
          }
          if (frame.body.type === "list_threads") {
            replies.push(() => reply({ type: "threads", threads: [] }));
            return true;
          }
          return false;
        }),
    );

    client.start();
    const listPromise = client.request(
      { type: "list_threads", filter: EMPTY_FILTER },
      { pipelineAfterHello: true },
    );
    await settle();
    // All three frames were sent in order before a single response returned.
    expect(transports[0]?.sent.map((frame) => frame.body.type)).toEqual([
      "hello",
      "subscribe",
      "list_threads",
    ]);
    for (const answer of replies) answer();
    await expect(listPromise).resolves.toMatchObject({ type: "threads", threads: [] });
    client.stop();
  });

  async function switchFollowedThreads(since: number | null) {
    const replies: Reply[] = [];
    const { client, transports, events } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type !== "hello" && frame.body.type !== "subscribe") return false;
          replies.push(reply);
          return true;
        }),
    );
    let followed = ["thr_1"];
    client.followThreads(() => followed);
    if (since !== null) {
      client.seedCursor(Promise.resolve({ journalId: "jrn_new", seq: since }));
      await settle();
    }
    const ready = new Promise<ReadyInfo>((resolve) => client.onReady(resolve));
    client.start();
    followed = ["thr_2"];
    replies[0]?.({
      type: "hello",
      protocol_version: 1,
      server_version: "2.7.0",
      device_id: "dev_test",
      daemon_machine_id: null,
      local_host: "host_test",
      hosts: [],
      daemon_timezone: "UTC",
      journal_id: "jrn_new",
      thread_watch: true,
    });
    await settle();
    const transport = transports[0];
    expect(transport?.sent[1]?.body).toMatchObject({ since_seq: since, thread_ids: ["thr_1"] });
    return { client, transport, replies, events, ready };
  }

  it.each([
    { since: null, timing: "before" },
    { since: 42, timing: "before" },
    { since: 42, timing: "after" },
  ])(
    "keeps a live approval $timing the first answer when followed threads change during hello (since=$since)",
    async ({ since, timing }) => {
      const { client, transport, replies, events, ready } = await switchFollowedThreads(since);
      if (timing === "before") transport?.emit(44, approvalEvent("new"));
      replies[1]?.({ type: "subscribed", replay_through: since === null ? 44 : 43 });
      await settle();
      expect(transport?.sent[2]?.body).toMatchObject({ since_seq: since, thread_ids: ["thr_2"] });
      if (timing === "after") transport?.emit(44, approvalEvent("new"));
      // The replacement replays history and a second copy of the live approval.
      if (since !== null) {
        transport?.emit(43, approvalEvent("historical"));
        transport?.emit(44, approvalEvent("new"));
      }
      replies[2]?.({ type: "subscribed", replay_through: 44 });
      expect((await ready).followedThreads).toEqual(["thr_2"]);
      expect(events).toEqual([
        ...(since === null
          ? []
          : [{ seq: 43, event: approvalEvent("historical"), replayed: true }]),
        { seq: 44, event: approvalEvent("new") },
      ]);
      expect(client.cursor()).toEqual({ journalId: "jrn_new", seq: 44 });
      client.stop();
    },
  );

  it("keeps a live approval when the replacement subscription requires a snapshot", async () => {
    const { client, transport, replies, events, ready } = await switchFollowedThreads(42);
    transport?.emit(3000, approvalEvent("historical"));
    transport?.emit(3001, approvalEvent("new"));
    replies[1]?.({ type: "subscribed", replay_through: 3000 });
    await settle();
    expect(transport?.sent[2]?.body).toMatchObject({ since_seq: 42, thread_ids: ["thr_2"] });
    replies[2]?.({ type: "subscribed", replay_through: 3001, snapshot_required: true });
    expect(await ready).toMatchObject({
      followedThreads: ["thr_2"],
      snapshotRequired: true,
      resumedFrom: null,
    });
    transport?.emit(3001, approvalEvent("new"));
    expect(events).toEqual([{ seq: 3001, event: approvalEvent("new") }]);
    expect(client.cursor()).toEqual({ journalId: "jrn_new", seq: 3001 });
    client.stop();
  });

  it("skips partial transcript detail but preserves live notifications through a snapshot", async () => {
    const { client, transport, replies, events, ready } = await switchFollowedThreads(42);
    replies[1]?.({ type: "subscribed", replay_through: 3000 });
    await settle();
    transport?.emit(3001, approvalEvent("first"));
    transport?.emit(3001, approvalEvent("first"));
    transport?.emit(3002, {
      type: "message_delta",
      thread_id: "thr_1",
      turn_id: "turn_1",
      item_id: "item_1",
      text: "partial",
    });
    transport?.emit(3003, approvalEvent("second"));
    // Resolving the first approval must still cancel its queued notification.
    const resolved: Event = {
      type: "approval_resolved",
      thread_id: "t1",
      approval_id: "first",
      option_id: null,
      by_device: null,
    };
    transport?.emit(3004, resolved);
    transport?.emit(3005, approvalEvent("after snapshot"));
    replies[2]?.({ type: "subscribed", replay_through: 3004, snapshot_required: true });
    await ready;
    expect(events).toEqual([
      { seq: 3001, event: approvalEvent("first") },
      { seq: 3003, event: approvalEvent("second") },
      { seq: 3004, event: resolved },
      { seq: 3005, event: approvalEvent("after snapshot") },
    ]);
    expect(client.cursor()).toEqual({ journalId: "jrn_new", seq: 3005 });
    client.stop();
  });

  it("requests a snapshot when a resume times out before it can report a skipped gap", async () => {
    vi.useFakeTimers();
    let late: Reply | undefined;
    const ready: ReadyInfo[] = [];
    const { client, transports } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          if (frame.body.type !== "subscribe") return false;
          if (frame.body.since_seq === null) reply({ type: "subscribed", replay_through: 42 });
          else late = reply;
          return true;
        }),
    );
    client.onReady((info) => ready.push(info));
    try {
      client.start();
      await vi.advanceTimersByTimeAsync(0);
      transports[0]?.drop();
      client.reconnectNow();
      await vi.advanceTimersByTimeAsync(6_001);
      expect(ready[1]).toMatchObject({ snapshotRequired: true, resumedFrom: null });
      expect(late).toBeDefined();
      late?.({ type: "subscribed", replay_through: 85, snapshot_required: true });
      await vi.advanceTimersByTimeAsync(0);
      expect(ready).toHaveLength(2);
    } finally {
      client.stop();
      vi.useRealTimers();
    }
  });

  it.each(["journal change", "skipped gap"])(
    "reports a %s once even if the socket drops before ready",
    async (reason) => {
      vi.useFakeTimers();
      const ready: ReadyInfo[] = [];
      const held: Reply[] = [];
      let opened = 0;
      const { client, transports } = harness(() => {
        const socket = opened++;
        const changed = reason === "journal change" && socket > 0;
        const transport = new FakeTransport((frame, reply) => {
          if (frame.body.type !== "subscribe") return false;
          // On a journal change the first, pipelined subscribe uses the old
          // cursor. Hold the replacement sent after hello sees the mismatch.
          if (socket === 1 && (!changed || frame.body.since_seq === null)) {
            held.push(reply);
          } else {
            reply({ type: "subscribed", replay_through: 42 });
          }
          return true;
        });
        transport.hello = { journal_id: changed ? "new" : "original" };
        return transport;
      });
      client.onReady((info) => ready.push(info));
      try {
        client.start();
        await vi.advanceTimersByTimeAsync(0);
        transports[0]?.drop();
        client.reconnectNow();
        await vi.advanceTimersByTimeAsync(0);
        expect(held).toHaveLength(1);
        if (reason === "skipped gap") {
          held[0]?.({ type: "subscribed", replay_through: 42, snapshot_required: true });
        }
        transports[1]?.drop();
        client.reconnectNow();
        await vi.advanceTimersByTimeAsync(0);
        expect(ready).toHaveLength(2);
        expect(ready[1]).toMatchObject({
          reconnected: true,
          snapshotRequired: true,
          resumedFrom: null,
        });

        transports[2]?.drop();
        client.reconnectNow();
        await vi.advanceTimersByTimeAsync(0);
        expect(ready[2]).toMatchObject({ snapshotRequired: false, resumedFrom: 42 });
      } finally {
        client.stop();
        vi.useRealTimers();
      }
    },
  );

  it.each(["immediate", "delayed", "live before reply"])(
    "drains a superseded journal replay before switching to live events (%s)",
    async (timing) => {
      const delayed = timing !== "immediate";
      const replies: Reply[] = [];
      const { client, transports, events } = harness(
        () =>
          new FakeTransport((frame, reply) => {
            if (frame.body.type === "hello") {
              reply({
                type: "hello",
                protocol_version: 1,
                server_version: "2.7.0",
                device_id: "dev_test",
                daemon_machine_id: null,
                local_host: "host_test",
                hosts: [],
                daemon_timezone: "UTC",
                journal_id: "jrn_new",
              });
              return true;
            }
            if (delayed && frame.body.type === "subscribe") {
              replies.push(reply);
              return true;
            }
            return false;
          }),
      );

      client.seedCursor(Promise.resolve({ journalId: "jrn_old", seq: 42 }));
      await settle();
      const ready = new Promise<ReadyInfo>((resolve) => client.onReady(resolve));
      client.start();
      if (delayed) {
        await settle();
        expect(replies).toHaveLength(1);
        transports[0]?.emit(43, approvalEvent("historical"));
        if (timing === "live before reply") transports[0]?.emit(44, approvalEvent("new"));
        replies[0]?.({ type: "subscribed", replay_through: 43 });
        await settle();
        expect(replies).toHaveLength(2);
        expect(events).toEqual([]);
        replies[1]?.({
          type: "subscribed",
          replay_through: timing === "live before reply" ? 44 : 43,
        });
      }
      const info = await ready;
      const subscribes =
        transports[0]?.sent.filter((frame) => frame.body.type === "subscribe") ?? [];
      expect(subscribes.length).toBe(2);
      expect(subscribes[0]?.body).toMatchObject({ since_seq: 42 });
      expect(subscribes[1]?.body).toMatchObject({ since_seq: null });
      expect(info.journalId).toBe("jrn_new");
      expect(info.resumedFrom).toBeNull();
      if (timing === "live before reply") {
        expect(events).toEqual([{ seq: 44, event: approvalEvent("new") }]);
      } else {
        expect(events).toEqual([]);
      }
      transports[0]?.emit(44, approvalEvent("new"));
      expect(events).toEqual([{ seq: 44, event: approvalEvent("new") }]);
      expect(client.cursor()).toEqual({ journalId: "jrn_new", seq: 44 });
      client.stop();
    },
  );

  it("pipelines subscribe and onHelloSent list_threads even with followedThreads and non-zero cursor", async () => {
    const replies: Array<() => void> = [];
    const { client, transports } = harness(
      () =>
        new FakeTransport((frame, reply) => {
          replies.push(() => {
            if (frame.body.type === "hello") {
              reply({
                type: "hello",
                protocol_version: 1,
                server_version: "2.8.0",
                device_id: "dev_test",
                daemon_machine_id: null,
                local_host: "host_test",
                hosts: [],
                daemon_timezone: "UTC",
                journal_id: "jrn_live",
                thread_watch: true,
              });
            } else if (frame.body.type === "subscribe") {
              reply({ type: "subscribed", replay_through: 42, snapshot_required: false });
            } else if (frame.body.type === "list_threads") {
              reply({ type: "threads", threads: [] });
            }
          });
          return true;
        }),
    );

    client.followThreads(() => ["thr_1"]);
    client.seedCursor(Promise.resolve({ journalId: "jrn_live", seq: 42 }));
    await settle();
    let listPromise: Promise<unknown> | null = null;
    client.onHelloSent(() => {
      listPromise = client.request(
        {
          type: "list_threads",
          filter: {
            tabs: [],
            host: null,
            harness: null,
            search: null,
            include_snoozed: true,
            include_children: false,
            include_side_chats: true,
          },
        },
        { pipelineAfterHello: true },
      );
    });

    const ready = new Promise<ReadyInfo>((resolve) => client.onReady(resolve));
    client.start();
    await settle();

    // All three frames (`hello`, `subscribe` with `since_seq` + `thread_ids`,
    // and `list_threads`) were sent in one flight before any reply arrived.
    expect(transports[0]?.sent.map((frame) => frame.body.type)).toEqual([
      "hello",
      "subscribe",
      "list_threads",
    ]);
    expect(transports[0]?.sent[1]?.body).toMatchObject({
      since_seq: 42,
      thread_ids: ["thr_1"],
    });
    for (const answer of replies) answer();
    const info = await ready;
    expect(info.resumedFrom).toBe(42);
    expect(info.followedThreads).toEqual(["thr_1"]);
    await expect(listPromise).resolves.toMatchObject({ type: "threads", threads: [] });
    client.stop();
  });
});

describe("listener isolation", () => {
  it("keeps a healthy socket, delivers replay and live events, and retries despite listener errors", async () => {
    vi.useFakeTimers();
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    const { client, transports } = harness();
    const fail = () => {
      throw new Error("private data");
    };
    const ready = vi.fn();
    const event = vi.fn();
    const ended = vi.fn();
    const stopped = vi.fn();
    try {
      client.onReady(fail);
      client.onReady(ready);
      client.onEvent(fail);
      client.onEvent(event);
      client.onSessionEnd(fail);
      client.onSessionEnd(ended);
      client.onStop(fail);
      client.onStop(stopped);
      client.start();
      transports[0]?.emit(1, approvalEvent("a"));
      await settle();
      expect(ready).toHaveBeenCalledOnce();
      expect(transports[0]?.closed).toBe(false);
      transports[0]?.emit(2, approvalEvent("b"));
      expect(event).toHaveBeenCalledTimes(2);
      client.onStatus(fail);
      transports[0]?.drop();
      expect(ended).toHaveBeenCalledOnce();
      await vi.advanceTimersByTimeAsync(2);
      expect(ready).toHaveBeenCalledTimes(2);
      client.stop();
      expect(stopped).toHaveBeenCalledOnce();
      expect(transports[1]?.closed).toBe(true);
      expect(log).toHaveBeenCalled();
      expect(log.mock.calls.flat().join()).not.toContain("private data");
    } finally {
      log.mockRestore();
      vi.useRealTimers();
    }
  });
});

describe("connection publication budget", () => {
  it.each([false, true])(
    "publishes no status for 20 tokens and 100 PTY frames (background %s)",
    async (background) => {
      const { client, transports } = harness();
      client.setBackground(background);
      client.start();
      await settle();
      const socket = transports[0];
      const status = vi.fn();
      const binary = vi.fn();
      const text = vi.fn();
      client.onStatus(status);
      client.onBinary(binary);
      client.onEvent(text);
      for (let i = 1; i <= 20; i++) {
        socket?.emit(i, {
          type: "message_delta",
          thread_id: "t",
          item_id: "i",
          turn_id: "turn",
          text: "a",
        });
      }
      for (let i = 0; i < 100; i++) socket?.handlers?.onBinary?.(new ArrayBuffer(8));
      expect(text).toHaveBeenCalledTimes(20);
      expect(binary).toHaveBeenCalledTimes(100);
      expect(status).not.toHaveBeenCalled();
      const report = (rtt_ms: number) =>
        socket?.handlers?.onTransportStatus?.({
          session_id: "00",
          state: "online",
          active: {
            kind: "direct",
            endpoint: "ws://atlas",
            state: "active",
            rtt_ms,
            encrypted: true,
          },
          candidates: [],
          switched: false,
          detail: null,
          updated_at: "",
        });
      report(12.1);
      report(12.4);
      report(12.6);
      expect(status.mock.calls.map(([snapshot]) => snapshot.latencyMs)).toEqual([12, 13]);
      client.stop();
    },
  );
});

it("waits for a busy daemon while the active path still receives authenticated packets", async () => {
  vi.useFakeTimers();
  let fresh = true;
  const { client, transports } = harness(() =>
    Object.assign(new FakeTransport(), {
      redialNow: vi.fn(),
      hasFreshPacket: () => fresh,
    }),
  );
  try {
    client.start();
    await settle();
    const first = transports[0];
    if (first) first.answerAll = false;
    await vi.advanceTimersByTimeAsync(40_000);
    expect(first?.closed).toBe(false);
    expect(client.getSnapshot().status).toBe("online");
    fresh = false;
    await vi.advanceTimersByTimeAsync(20_000);
    expect(first?.closed).toBe(true);
  } finally {
    client.stop();
    vi.useRealTimers();
  }
});

it("replaces a wedged daemon despite fresh control packets without stacking probes", async () => {
  vi.useFakeTimers();
  const redialNow = vi.fn();
  const { client, transports } = harness(() =>
    Object.assign(new FakeTransport(), { redialNow, hasFreshPacket: () => true }),
  );
  try {
    client.start();
    await settle();
    const first = transports[0] as FakeTransport;
    first.answerAll = false;
    first.sent.length = 0;
    await vi.advanceTimersByTimeAsync(44_000);
    expect(first.closed).toBe(false);
    expect(first.sent.filter((frame) => frame.body.type === "list_hosts")).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(20_000);
    expect(redialNow).toHaveBeenCalledOnce();
    expect(first.closed).toBe(true);
    expect(transports).toHaveLength(2);
  } finally {
    client.stop();
    vi.useRealTimers();
  }
});

it("starts a session anew whose paths are only down, and leaves a dial alone (`renewSession`)", async () => {
  vi.useFakeTimers();
  const { client, transports } = harness();
  const ready = vi.fn();
  client.onReady(ready);
  try {
    client.start();
    // Its own hello is on the way already.
    client.renewSession();
    await settle();
    expect(transports).toHaveLength(1);
    const first = transports[0] as FakeTransport;
    first.handlers?.onTransportStatus?.({
      session_id: "00",
      state: "degraded",
      active: null,
      candidates: [],
      switched: false,
      detail: null,
      updated_at: "",
    });
    expect(client.getSnapshot().status).toBe("degraded");
    client.renewSession();
    expect(first.closed).toBe(true);
    await vi.advanceTimersByTimeAsync(100);
    expect(transports).toHaveLength(2);
    expect(ready).toHaveBeenCalledTimes(2);
    expect(client.getSnapshot().status).toBe("online");
  } finally {
    client.stop();
    vi.useRealTimers();
  }
});

describe("relay parking", () => {
  it.each([true, false])(
    "parks an established relay session with offline push first: %s",
    async (pushFirst) => {
      vi.useFakeTimers();
      const { client, transports } = harness(() =>
        Object.assign(new FakeTransport(), { relayOnly: true }),
      );
      try {
        client.start();
        await settle();
        const first = transports[0] as FakeTransport;
        if (pushFirst) client.noteRelayOffline();
        expect(first.closed).toBe(false);
        first.handlers?.onTransportStatus?.({
          session_id: "00",
          state: "degraded",
          active: null,
          candidates: [],
          switched: false,
          detail: null,
          updated_at: "",
        });
        if (!pushFirst) client.noteRelayOffline();
        expect(first.closed).toBe(true);
        expect(client.getSnapshot().nextRetryAt).toBe(Date.now() + 180_000);
        await vi.advanceTimersByTimeAsync(60_000);
        expect(transports).toHaveLength(1);
        client.wakeForPresence();
        await settle();
        expect(transports).toHaveLength(2);
        expect(client.getSnapshot().status).toBe("online");
      } finally {
        client.stop();
        vi.useRealTimers();
      }
    },
  );

  it("keeps relay restart jitter on an online push", () => {
    vi.useFakeTimers();
    const { client, transports } = harness(() =>
      Object.assign(new PendingTransport(), { relayOnly: true }),
    );
    try {
      client.start();
      transports[0]?.handlers?.onClose({ code: 1012, wasClean: false, reason: "relay_restarting" });
      client.wakeForPresence();
      expect(transports).toHaveLength(1);
      vi.advanceTimersByTime(3_000);
      expect(transports).toHaveLength(2);
    } finally {
      client.stop();
      vi.useRealTimers();
    }
  });

  it("keeps normal backoff when a fresh dial beats daemon registration after restart", () => {
    vi.useFakeTimers();
    const { client, transports } = harness(
      () => Object.assign(new PendingTransport(), { relayOnly: true }),
      { reconnect: { baseMs: 4_000, jitter: 0 } },
    );
    try {
      client.start();
      transports[0]?.handlers?.onClose({ code: 1012, wasClean: false, reason: "relay_restarting" });
      vi.advanceTimersByTime(2_200);
      const refused = {
        code: 1011,
        reason: "",
        wasClean: false,
        error: { kind: "relayHostOffline" },
      } as const;
      transports[1]?.handlers?.onClose(refused);
      client.wakeForPresence();
      expect(transports).toHaveLength(2);
      expect(client.getSnapshot().nextRetryAt).toBe(Date.now() + 25);
      vi.advanceTimersByTime(25);
      expect(transports).toHaveLength(3);
      transports[2]?.handlers?.onClose(refused);
      vi.advanceTimersByTime(4_000);
      transports[3]?.handlers?.onClose(refused);
      vi.advanceTimersByTime(8_000);
      transports[4]?.handlers?.onClose(refused);
      expect(client.getSnapshot().nextRetryAt).toBe(Date.now() + 180_000);
      client.wakeForPresence();
      client.wakeForPresence();
      expect(transports).toHaveLength(6);
    } finally {
      client.stop();
      vi.useRealTimers();
    }
  });

  it("extends a pending retry on an offline push without delaying a manual wake", () => {
    vi.useFakeTimers();
    const { client, transports } = harness(() =>
      Object.assign(new PendingTransport(), { relayOnly: true }),
    );
    try {
      client.start();
      transports[0]?.drop();
      client.noteRelayOffline();
      vi.advanceTimersByTime(60_000);
      expect(transports).toHaveLength(1);
      client.wake();
      expect(transports).toHaveLength(2);
    } finally {
      client.stop();
      vi.useRealTimers();
    }
  });

  it("wakes a computer with direct routes at once once presence says it is back", () => {
    vi.useFakeTimers();
    const { client, transports } = harness(() =>
      Object.assign(new PendingTransport(), { relayOnly: false }),
    );
    try {
      client.start();
      transports[0]?.handlers?.onClose({
        code: 1011,
        reason: "",
        wasClean: false,
        error: { kind: "relayHostOffline" },
      });
      expect(transports).toHaveLength(1);
      client.wakeForPresence();
      expect(transports).toHaveLength(2);
    } finally {
      client.stop();
      vi.useRealTimers();
    }
  });

  it.each([true, false])(
    "parks only a relay-only computer (%s) until presence wakes it",
    async (relayOnly) => {
      vi.useFakeTimers();
      const { client, transports } = harness(() =>
        Object.assign(new PendingTransport(), { relayOnly }),
      );
      try {
        client.start();
        client.noteRelayOffline();
        transports[0]?.handlers?.onClose({
          code: 1011,
          reason: "",
          wasClean: false,
          error: { kind: "relayHostOffline" },
        });
        await vi.advanceTimersByTimeAsync(60_000);
        expect(transports).toHaveLength(relayOnly ? 1 : 2);
        client.wakeForPresence();
        expect(transports).toHaveLength(2);
        client.wakeForPresence();
        expect(transports).toHaveLength(2);
        if (relayOnly) {
          client.noteRelayOffline();
          transports[1]?.handlers?.onClose({
            code: 1011,
            reason: "",
            wasClean: false,
            error: { kind: "relayHostOffline" },
          });
          await vi.advanceTimersByTimeAsync(180_000);
          expect(transports).toHaveLength(3);
        }
      } finally {
        client.stop();
        vi.useRealTimers();
      }
    },
  );
});
