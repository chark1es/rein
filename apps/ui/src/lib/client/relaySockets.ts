import { relayDrainMs, relayLink } from "./linkPace";
import { decodeBinaryRelayData, withBinaryRelayFrames } from "./relayFrames";
import { emitRelayMachineRenamed, emitRelayPresence } from "./relayPresence";

/**
 * Relay sockets shared by every computer of one account (ADR-292).
 *
 * A relay socket is authenticated as this device, not for one computer: the
 * relay authorises each `open` by itself and routes by `conn_id`. So a path
 * that finds a live socket here sends its `open` and first Noise packet at
 * once, without a token refresh, TCP, TLS or a WebSocket upgrade. Every
 * session keeps its own `conn_id`, Noise channel and resume ticket.
 *
 * Quiet sockets are probed before reuse. See {@link SharedSocket.fresh}.
 */

/** The parts of a `WebSocket` a transport path uses. */
export type PathSocket = Pick<
  WebSocket,
  | "binaryType"
  | "bufferedAmount"
  | "readyState"
  | "onopen"
  | "onmessage"
  | "onerror"
  | "onclose"
  | "send"
  | "close"
> & {
  /** How long ago a shared socket last brought anything, for any session. */
  readonly heardAgo?: number;
  /** Estimated delay already ahead of this channel's latest write. */
  readonly aheadMs?: number;
  /** Another channel on this same socket is expecting a large reply. */
  readonly siblingBulk?: boolean;
  distrust?: () => void;
};

type Mint = () => Promise<string | null>;
type Payload = Parameters<WebSocket["send"]>[0];

/**
 * At most one sibling can queue a window ahead of a Pong. Its initial
 * 64 KiB and our own first record take about 16 s total at 64 kbit/s
 * (22 s over legacy base64). Only prompt delivery opens more room.
 */
export const MAX_SESSIONS_PER_SOCKET = 2;
/** Avoid putting a new handshake behind an ongoing bulk transfer. */
const BUSY_BYTES = 16 * 1024;

/**
 * A socket heard from this recently is taken as alive without asking. Longer
 * on a poor link, where one 64 KiB packet can take seconds to arrive.
 */
const freshMs = () => (relayLink.weak ? 5_000 : 2_000);

/**
 * How long a quieter socket has to answer a ping before a new one is dialed:
 * 250 ms, or two round trips on a slower link (ADR-293). A new socket costs
 * at least four.
 */
const probeWaitMs = () => relayLink.wait(2, 250, 3_000, 1_500);

/**
 * How long a dial may be under way and still be joined. One that takes longer
 * than the link explains may be going through a network that is gone.
 */
const joinDialMs = () => (relayLink.weak ? 4_000 : 1_000);

/**
 * How long a socket nobody uses stays open: a computer that restarts, or a
 * path the engine re-dials, finds it ready.
 */
export const IDLE_SOCKET_MS = 30_000;

const PING = JSON.stringify({ conn_id: "", kind: "ping", payload: "" });

/** One session's place on a shared socket; to its path, a socket of its own. */
export class RelayChannel implements PathSocket {
  binaryType: BinaryType = "arraybuffer";
  readyState: number = WebSocket.CONNECTING;
  onopen: WebSocket["onopen"] = null;
  onmessage: WebSocket["onmessage"] = null;
  onerror: WebSocket["onerror"] = null;
  onclose: WebSocket["onclose"] = null;

  /** The daemon's side has sent data, so the relay accepted the `open`. */
  carrying = false;
  /** The relay may hold a session for this `conn_id` that a close must end. */
  opened = false;
  private started = false;
  private ended: CloseEvent | null = null;
  private sentThrough = 0;
  private aheadUntil = 0;

  constructor(
    readonly connId: string,
    readonly shared: SharedSocket,
  ) {}

  get bufferedAmount(): number {
    // WebSocket drains FIFO. Subtract anything queued by siblings after
    // our last send, so their traffic cannot keep our retry timer paused.
    return Math.max(0, this.shared.bufferedAmount - (this.shared.written - this.sentThrough));
  }

  get aheadMs(): number {
    return Math.max(0, this.aheadUntil - Date.now());
  }

  expectingBulk?: () => boolean;

  get siblingBulk(): boolean {
    return this.shared.siblingBulk(this);
  }

  get heardAgo(): number {
    return this.shared.heardAgo;
  }

  distrust(): void {
    // A sleeping computer says nothing about other machines. Ask the
    // relay itself, without delaying this path's replacement.
    this.shared.distrust();
    if (this.shared.isOpen) void this.shared.probe();
  }

  /** Starts events, once the handlers are set. Never calls them at once. */
  start(reacquire: () => void): void {
    queueMicrotask(() => {
      if (this.readyState !== WebSocket.CONNECTING) return;
      this.started = true;
      if (this.ended) this.end(this.ended);
      else if (!this.shared.canStart) {
        // The reservation can predate asynchronous identity/session reads.
        this.close();
        reacquire();
      } else if (this.shared.isOpen) this.open();
    });
  }

  open(): void {
    if (!this.started || this.readyState !== WebSocket.CONNECTING) return;
    this.readyState = WebSocket.OPEN;
    this.onopen?.call(this as unknown as WebSocket, new Event("open"));
  }

  deliver(event: MessageEvent): void {
    if (this.readyState !== WebSocket.OPEN) return;
    this.onmessage?.call(this as unknown as WebSocket, event);
  }

  end(event: CloseEvent): void {
    if (this.readyState === WebSocket.CLOSED) return;
    if (!this.started) {
      this.ended = event;
      return;
    }
    this.readyState = WebSocket.CLOSED;
    this.onclose?.call(this as unknown as WebSocket, event);
  }

  send(data: Payload): void {
    if (this.readyState !== WebSocket.OPEN) return;
    this.opened = true;
    this.aheadUntil = this.shared.drainUntil;
    this.shared.send(data);
    this.sentThrough = this.shared.written;
  }

  /** Ends this session only; the socket stays for the others. */
  close(): void {
    if (this.readyState === WebSocket.CLOSED) return;
    this.readyState = WebSocket.CLOSED;
    this.shared.leave(this);
  }
}

/** One real relay WebSocket and the sessions on it. */
class SharedSocket {
  /** Settles once the URL is minted and the socket is being dialed. */
  readonly dialed: Promise<void>;
  private readonly channels = new Map<string, RelayChannel>();
  private socket: WebSocket | null = null;
  private dialedAt: number | null = null;
  private lastInboundAt = 0;
  private bulkAt = Number.NEGATIVE_INFINITY;
  written = 0;
  /** Include writes already accepted by the OS, invisible to bufferedAmount. */
  drainUntil = 0;
  private network = relayLink.network;
  /** A cancelled open can still receive an unscoped refusal on older relays. */
  private ambiguous = false;
  /** A path waited on this socket in vain; cleared by the next message. */
  private suspect = false;
  private gone = false;
  private idleTimer: ReturnType<typeof setTimeout> | null = null;
  private probing: Promise<boolean> | null = null;
  private settleProbe: ((alive: boolean) => void) | null = null;

  constructor(
    private readonly pool: RelaySocketPool,
    mint: Mint,
  ) {
    pool.add(this);
    this.dialed = this.dial(mint);
    // Each path awaits it too; one that left early must not leave it unhandled.
    void this.dialed.catch(() => undefined);
  }

  private async dial(mint: Mint): Promise<void> {
    try {
      const url = await mint();
      // i18n-ignore-next-line: only decides that this path retries; never shown
      if (url === null) throw new Error("no relay URL could be minted");
      // i18n-ignore-next-line: ends a dial nobody waits for any more; never shown
      if (this.gone || this.pool.retired) throw new Error("the relay socket is no longer needed");
      const socket = new WebSocket(withBinaryRelayFrames(url));
      socket.binaryType = "arraybuffer";
      this.socket = socket;
      this.dialedAt = Date.now();
      socket.onopen = () => {
        this.heard();
        for (const channel of [...this.channels.values()]) channel.open();
      };
      socket.onmessage = (event) => {
        this.heard();
        const data: unknown = event.data;
        if (
          (data instanceof ArrayBuffer && data.byteLength >= BUSY_BYTES) ||
          (typeof data === "string" && data.length >= BUSY_BYTES)
        ) {
          this.bulkAt = Date.now();
        }
        this.route(event);
      };
      socket.onclose = (event) => {
        this.forget();
        const channels = [...this.channels.values()];
        this.channels.clear();
        for (const channel of channels) channel.end(event);
      };
    } catch (error) {
      this.forget();
      throw error;
    }
  }

  get isOpen(): boolean {
    return !this.gone && this.socket?.readyState === WebSocket.OPEN;
  }

  get bufferedAmount(): number {
    return this.socket?.bufferedAmount ?? 0;
  }

  get heardAgo(): number {
    return Math.max(0, Date.now() - this.lastInboundAt);
  }

  siblingBulk(except: RelayChannel): boolean {
    for (const channel of this.channels.values()) {
      if (channel !== except && channel.expectingBulk?.()) return true;
    }
    return false;
  }

  private get available(): boolean {
    return (
      !this.gone &&
      !this.suspect &&
      this.bufferedAmount < BUSY_BYTES &&
      !(relayLink.weak && Date.now() - this.bulkAt < freshMs()) &&
      (!this.socket || this.socket.readyState <= WebSocket.OPEN)
    );
  }

  /** A reserved place already counts toward the limit. */
  get canStart(): boolean {
    if (!this.available || this.network !== relayLink.network) return false;
    // Still minting: every caller would wait for the same token.
    if (this.dialedAt === null) return true;
    const age = Date.now() - (this.isOpen ? this.lastInboundAt : this.dialedAt);
    return age >= 0 && age < (this.isOpen ? freshMs() : joinDialMs());
  }

  /** Whether a new session may use this socket without asking it first. */
  get fresh(): boolean {
    return this.channels.size < MAX_SESSIONS_PER_SOCKET && this.canStart;
  }

  /** Open but quiet: worth a ping before dialing another. */
  get quiet(): boolean {
    return (
      this.available && this.channels.size < MAX_SESSIONS_PER_SOCKET && this.isOpen && !this.fresh
    );
  }

  /** Asks the relay for any answer at all. */
  probe(): Promise<boolean> {
    this.probing ??= new Promise<boolean>((resolve) => {
      const network = relayLink.network;
      const timer = setTimeout(() => {
        // A path timed out and even the relay failed to answer. A routine
        // pre-reuse ping or closing the socket is not evidence of trouble.
        if (this.suspect && this.isOpen && relayLink.network === network) relayLink.noteTrouble();
        this.settleProbe?.(false);
      }, probeWaitMs());
      this.settleProbe = (alive) => {
        clearTimeout(timer);
        this.probing = null;
        this.settleProbe = null;
        if (!alive) this.distrust();
        else if (this.channels.size === 0) this.idle();
        resolve(alive);
      };
      this.send(PING);
    });
    return this.probing;
  }

  /** Gives no new session this socket until it is heard from again. */
  distrust(): void {
    this.suspect = true;
    if (this.channels.size === 0) this.shut();
  }

  join(connId: string): RelayChannel {
    this.clearIdle();
    const channel = new RelayChannel(connId, this);
    this.channels.set(connId, channel);
    return channel;
  }

  leave(channel: RelayChannel): void {
    if (!this.channels.delete(channel.connId)) return;
    if (this.isOpen) {
      // Tell the relay, as closing a socket of its own would have.
      if (channel.opened) {
        if (!channel.carrying) this.ambiguous = true;
        this.send(JSON.stringify({ conn_id: channel.connId, kind: "close", payload: "" }));
      }
    } else {
      // Given up on while still connecting: the next dial starts anew.
      this.suspect = true;
    }
    if (this.channels.size === 0) this.idle();
  }

  /** Nobody uses this socket now: keep it for a while, if it is any good. */
  private idle(): void {
    if (this.channels.size > 0) return;
    this.clearIdle();
    if (this.probing && this.suspect && this.isOpen && !this.pool.retired) return;
    if (!this.isOpen || this.suspect || this.pool.retired) {
      this.shut();
      return;
    }
    this.idleTimer = setTimeout(() => this.shut(), IDLE_SOCKET_MS);
  }

  send(data: Payload): void {
    if (!this.isOpen) return;
    try {
      this.socket?.send(data);
      // All text on the relay wire is ASCII JSON with base64url payloads.
      const bytes =
        typeof data === "string" ? data.length : data instanceof Blob ? data.size : data.byteLength;
      this.written += bytes;
      const duration = relayDrainMs(bytes);
      if (duration) {
        const now = Date.now();
        this.drainUntil = Math.min(now + 25_000, Math.max(now, this.drainUntil) + duration);
      }
    } catch {
      // A racing close is reported by `onclose`.
    }
  }

  private heard(): void {
    this.network = relayLink.network;
    this.lastInboundAt = Date.now();
    this.suspect = false;
    this.settleProbe?.(true);
  }

  private clearIdle(): void {
    if (this.idleTimer !== null) clearTimeout(this.idleTimer);
    this.idleTimer = null;
  }

  /** No longer a socket anyone can join. */
  private forget(): void {
    this.gone = true;
    this.clearIdle();
    this.pool.remove(this);
    this.settleProbe?.(false);
  }

  shut(): void {
    if (this.gone) return;
    this.forget();
    const socket = this.socket;
    if (!socket) return;
    socket.onopen = null;
    socket.onmessage = null;
    // At sign-out, let the native close end any paths still attached. No
    // account events may reach the next session while the socket drains.
    if (this.channels.size === 0) socket.onclose = null;
    try {
      socket.close(1000, "client closed");
    } catch {
      // Already gone.
    }
  }

  /** Hands one message to the session it names. */
  private route(event: MessageEvent): void {
    const data: unknown = event.data;
    if (typeof data !== "string") {
      const frame =
        data instanceof ArrayBuffer ? decodeBinaryRelayData(new Uint8Array(data)) : null;
      if (!frame) {
        this.broadcast(event);
        return;
      }
      const channel = this.channels.get(frame.connId);
      if (!channel) return;
      channel.carrying = true;
      channel.deliver(event);
      return;
    }
    type Named = {
      type?: string;
      conn_id?: string | null;
      frame?: { conn_id?: string; kind?: string };
      presence?: unknown;
      renamed?: unknown;
    };
    let message: Named | null;
    try {
      message = JSON.parse(data) as Named | null;
    } catch {
      this.broadcast(event);
      return;
    }
    switch (message?.type) {
      case "presence":
        // Presence is account-wide, including machines with no open path.
        emitRelayPresence(message.presence);
        return;
      case "machine_renamed":
        emitRelayMachineRenamed(message.renamed);
        return;
      case "frame": {
        const channel = this.channels.get(message.frame?.conn_id ?? "");
        if (!channel) return;
        if (message.frame?.kind === "data") channel.carrying = true;
        // The relay has already ended this session: nothing to close.
        if (message.frame?.kind === "close") channel.opened = false;
        channel.deliver(event);
        return;
      }
      case "error": {
        if (message.conn_id) {
          this.channels.get(message.conn_id)?.deliver(event);
          return;
        }
        // Older relays can refuse an open without naming it. When several
        // opens are pending, let their handshake deadlines decide rather
        // than reporting an unrelated computer offline.
        const pending = [...this.channels.values()].filter((c) => c.opened && !c.carrying);
        if (!this.ambiguous && pending.length === 1) pending[0]?.deliver(event);
        return;
      }
      default:
        return;
    }
  }

  private broadcast(event: MessageEvent): void {
    for (const channel of [...this.channels.values()]) channel.deliver(event);
  }
}

/** The relay sockets of one signed-in session. */
export class RelaySocketPool {
  /** The session ended: no new sockets, and none kept for later. */
  retired = false;
  /** Newest first. */
  private sockets: SharedSocket[] = [];

  /**
   * A place on a relay socket for `connId`, once that socket is open or being
   * dialed. `mint` runs only when a new one is needed, and its error is
   * thrown. `avoid` is a path's old socket that has stopped answering: it is
   * not used again until it is heard from.
   */
  async join(connId: string, mint: Mint, avoid?: PathSocket | null): Promise<RelayChannel> {
    const old = avoid instanceof RelayChannel ? avoid.shared : null;
    old?.distrust();
    const fresh = () => this.sockets.find((socket) => socket !== old && socket.fresh);
    const quiet = !fresh() && this.sockets.find((socket) => socket !== old && socket.quiet);
    if (quiet) await quiet.probe();
    // i18n-ignore-next-line: ends a join nobody waits for any more; never shown
    if (this.retired) throw new Error("the relay session ended");
    // Recheck capacity after the probe. Even if the old socket answered
    // meanwhile, the replacement must use a different connection.
    const shared = fresh() ?? new SharedSocket(this, mint);
    const channel = shared.join(connId);
    try {
      await shared.dialed;
    } catch (error) {
      channel.close();
      throw error;
    }
    return channel;
  }

  /** Sign-out or another account ends every socket, including pending dials. */
  retire(): void {
    this.retired = true;
    for (const socket of [...this.sockets]) socket.shut();
  }

  add(socket: SharedSocket): void {
    this.sockets = [socket, ...this.sockets];
  }

  remove(socket: SharedSocket): void {
    this.sockets = this.sockets.filter((other) => other !== socket);
  }
}
