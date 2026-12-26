/**
 * A computer's daemon as the agent browser (ADR-148) sees it, behind the real
 * `ReinClient`: each socket is one daemon connection. Like `browser_agent.rs`
 * it keeps the setting, pushes `browser_agent_changed` to the connections
 * that read it, and forgets a connection's watch and hosting when that
 * connection closes. Tests drop a socket to see what the client does on a
 * real connection loss, rather than forcing a status.
 */

import type {
  BrowserCallResult,
  BrowserOp,
  BrowserRequest,
  ClientFrame,
  ResponseBody,
  ServerFrame,
  TransportStatus,
} from "@/gen";
import { ReinClient } from "@/lib/client/client";
import type { Transport, TransportHandlers } from "@/lib/client/types";

export class DaemonSocket implements Transport {
  readonly kind = "mock" as const;
  handlers: TransportHandlers | null = null;
  closed = false;

  constructor(private readonly daemon: BrowserDaemon) {}

  connect(handlers: TransportHandlers): void {
    this.handlers = handlers;
    handlers.onOpen();
  }

  send(data: string | ArrayBuffer | Uint8Array): void {
    if (typeof data !== "string" || this.closed) return;
    const frame = JSON.parse(data) as ClientFrame & { chunk?: unknown };
    if (frame.chunk !== undefined) return;
    void this.daemon.handle(this, frame);
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    this.daemon.forget(this);
  }

  reply(id: number, body: ResponseBody): void {
    if (this.closed) return;
    this.frame({ kind: "response", id, result: { Ok: body } });
  }

  frame(frame: ServerFrame): void {
    if (this.closed) return;
    this.handlers?.onMessage(JSON.stringify(frame));
  }

  /** The link goes, as a socket loss does: the daemon forgets this connection. */
  drop(): void {
    if (this.closed) return;
    this.closed = true;
    this.daemon.forget(this);
    this.handlers?.onClose({ code: 1006, reason: "", wasClean: false });
  }

  /** Every path is down for a while, but the encrypted session stays (ADR-091). */
  status(state: "degraded" | "online"): void {
    this.handlers?.onTransportStatus?.({
      session_id: "s1",
      state,
      active: null,
      paths: [],
    } as unknown as TransportStatus);
  }
}

export class BrowserDaemon {
  agentAccess: boolean;
  scripts: boolean;
  readonly sockets: DaemonSocket[] = [];
  /** Every browser request, with the connection it came on. */
  readonly sent: { socket: DaemonSocket; request: BrowserRequest }[] = [];
  readonly replies: { callId: number; result: BrowserCallResult }[] = [];
  private readonly watchers = new Set<DaemonSocket>();
  private readonly hosts: DaemonSocket[] = [];
  private nextCall = 1;
  /** When set, offers to host are answered only once the test lets them. */
  holdHosts = false;
  private readonly heldHosts: (() => void)[] = [];

  constructor({
    agentAccess = false,
    scripts = false,
  }: { agentAccess?: boolean; scripts?: boolean } = {}) {
    this.agentAccess = agentAccess;
    this.scripts = agentAccess && scripts;
  }

  /** A real client of this daemon that reconnects at once after a drop. */
  client(): ReinClient {
    return new ReinClient({
      transportFactory: () => {
        const socket = new DaemonSocket(this);
        this.sockets.push(socket);
        return socket;
      },
      reconnect: { baseMs: 1, maxMs: 4, jitter: 0, maxAttempts: 50 },
      transportLabel: "encrypted",
    });
  }

  /** The connection open now. */
  live(): DaemonSocket | undefined {
    return [...this.sockets].reverse().find((socket) => !socket.closed);
  }

  /** The newest connection hosting agents' tabs. */
  host(): DaemonSocket | undefined {
    return this.hosts.at(-1);
  }

  /** The setting changes on another device. */
  setAccess(on: boolean): void {
    this.agentAccess = on;
    if (!on) this.hosts.length = 0;
    this.setScripts(on && this.scripts);
  }

  /** Whether agents may run scripts changes on another device. */
  setScripts(on: boolean): void {
    this.scripts = on && this.agentAccess;
    const settings = { agent_access: this.agentAccess, scripts: this.scripts };
    for (const socket of [...this.watchers]) {
      socket.frame({ kind: "browser_agent_changed", settings });
    }
  }

  /** An agent's call, sent to the newest host; false when nothing hosts. */
  call(threadId: string, op: BrowserOp): number | null {
    const host = this.host();
    if (!host) return null;
    const callId = this.nextCall++;
    host.frame({ kind: "browser_call", call_id: callId, thread_id: threadId, op });
    return callId;
  }

  /** Answers the offers held so far. */
  releaseHosts(): void {
    this.holdHosts = false;
    for (const answer of this.heldHosts.splice(0)) answer();
  }

  forget(socket: DaemonSocket): void {
    this.watchers.delete(socket);
    const index = this.hosts.indexOf(socket);
    if (index >= 0) this.hosts.splice(index, 1);
  }

  async handle(socket: DaemonSocket, frame: ClientFrame): Promise<void> {
    const body = frame.body;
    const reply = (answer: ResponseBody) => socket.reply(frame.id, answer);
    if (body.type === "hello") {
      reply({
        type: "hello",
        protocol_version: 1,
        server_version: "test",
        device_id: "dev_test",
        daemon_machine_id: null,
        local_host: "host_test",
        hosts: [],
        daemon_timezone: "Europe/Berlin",
        browser_agent: true,
      } as ResponseBody);
      return;
    }
    if (body.type === "subscribe") return reply({ type: "subscribed", replay_through: 0 });
    if (body.type === "list_hosts") return reply({ type: "hosts", hosts: [] });
    if (body.type !== "browser") return;
    const request = body.request;
    this.sent.push({ socket, request });
    const settings = (): ResponseBody =>
      ({
        type: "browser_settings",
        settings: { agent_access: this.agentAccess, scripts: this.scripts },
        editable: true,
      }) as ResponseBody;
    switch (request.type) {
      case "get_settings":
        this.watchers.add(socket);
        return reply(settings());
      case "set_agent_access":
        this.setAccess(request.enabled);
        return reply(settings());
      case "set_agent_scripts":
        this.setScripts(request.enabled);
        return reply(settings());
      case "host":
        if (request.enabled && this.holdHosts) {
          await new Promise<void>((resolve) => this.heldHosts.push(resolve));
          if (socket.closed) return;
        }
        this.forget(socket);
        if (request.enabled && this.agentAccess) {
          this.watchers.add(socket);
          this.hosts.push(socket);
        }
        return reply({ type: "ack" } as ResponseBody);
      case "reply":
        this.replies.push({ callId: Number(request.call_id), result: request.result });
        return reply({ type: "ack" } as ResponseBody);
      default:
        return reply({ type: "ack" } as ResponseBody);
    }
  }
}
