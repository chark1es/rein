import type { TransportStatus } from "@/gen";
import type { SecureTransport as WasmSecureTransport } from "@/gen/transport-wasm/rein_transport_wasm";
import {
  connect as connectTransport,
  generate_identity,
  parse_pairing,
} from "@/gen/transport-wasm/rein_transport_wasm";
import {
  deleteSecret,
  forgetSecret,
  getSecret,
  peekSecret,
  setSecret,
} from "@/lib/platform/secrets";

import { forgetSavedTarget } from "@/lib/store/cache/instance";
import { type ClientErrorSource, clientProto, clientSource, ReinRequestError } from "./errors";
import type { Transport, TransportContext, TransportFactory, TransportHandlers } from "./types";
import { loadTransportWasm } from "./wasm";

/**
 * Browser adapter for the Rust Noise/multipath transport.
 *
 * Every cryptographic operation, the Noise handshake, the session layer and
 * path selection live in `rein-transport-wasm`. This file only owns the two
 * things a browser must own: WebSockets and timers. No key material is ever
 * read or produced by TypeScript beyond moving opaque strings between the
 * platform secret store and wasm (ADR-001, ADR-009, ADR-010, ADR-038).
 *
 * The daemon issues a resume token once per logical session. `ReinClient`
 * throws away and recreates a `Transport` on every reconnect, so the token and
 * the session id are persisted here, outside the transport instance.
 */

const IDENTITY_KEY = "rein.secure.identity";
const PIN_KEY = "rein.secure.pin";
const PENDING_KEY = "rein.secure.pending";
const SESSION_KEY = "rein.secure.session";
const PAIRING_URI_KEY = "rein.secure.pairing-uri";

/** How often the wasm core runs probes, retransmits and path selection. */
const TICK_MS = 50;

/**
 * How long a socket may stay `CONNECTING` before its path is failed.
 *
 * Chromium can leave a WebSocket to an unroutable address connecting for
 * minutes. Without this bound the engine keeps a path in `Probing` and the
 * session never reports offline, so `ReinClient` never reconnects.
 */
const OPEN_TIMEOUT_MS = 8_000;

type PairingPin = {
  endpoint: string;
  daemonPublic: string;
  label: string | null;
  relay: string | null;
};

type PendingPairing = PairingPin & {
  psk: string;
};

type StoredSession = {
  sessionId: string;
  resumeToken?: string | null;
};

export type PathConfig = {
  kind: "direct" | "tailscale" | "relay";
  endpoint: string;
};

/**
 * A machine selected from rein-connect.
 *
 * Unlike a QR pairing this carries no one-time PSK: the device's Noise key was
 * already allowlisted by the daemon when the pairing was claimed. The relay
 * URL is minted fresh for every attempt because its access token and DPoP proof
 * are short-lived.
 */
export type RemoteTransportConfig = {
  /** Daemon X25519 static public key, hex. */
  daemonPublic: string;
  /** Candidate paths; a `relay` path's endpoint is replaced per attempt. */
  paths: PathConfig[];
  /** Machine id sent in the relay's `open` frame. */
  machineId: string;
  /** Storage key for the resume ticket, so machines do not share tickets. */
  sessionKey?: string;
};

export type SecureTransportOptions = {
  /** Raw `rein://pair?...` URI from the URL or a QR scan. */
  pairing?: string | null;
  /** Optional relay standby endpoint (`host:port` or `wss://...`). */
  relay?: string | null;
  /** Explicit remote machine, bypassing the local pairing pin. */
  remote?: RemoteTransportConfig | null;
  /**
   * Mints an authenticated `wss://.../relay` URL. Called before every attempt
   * so an expired access token never becomes a dead transport.
   */
  mintRelayUrl?: (() => Promise<string | null>) | null;
  /**
   * Says whether the remote machine may be dialed at all, before any path is
   * tried. A refusal closes this attempt with `relayHostDisabled` and opens
   * nothing (ADR-057).
   */
  admit?: (() => Promise<boolean>) | null;
};

/**
 * Creates a factory that `ReinClient` calls once per reconnect attempt.
 *
 * The returned transport keeps its own socket set; session continuity comes
 * from the persisted identity and resume token, not from object identity.
 */
export function createSecureTransportFactory(
  options: SecureTransportOptions = {},
): TransportFactory {
  return (context: TransportContext) => new SecureTransport(context, options);
}

/** What a direct `rein://pair?e=&d=&p=` link holds, as the transport reads it. */
export type DirectPairing = {
  endpoint: string;
  daemonPublic: string;
  psk: string;
  label: string | null;
  /** The `/secure` WebSocket URL the transport dials for `endpoint`. */
  url: string;
};

/**
 * The `/secure` WebSocket URL for a pairing's endpoint, normalised exactly as
 * the transport dials it (`normalizeSecureUrl`). Throws for an endpoint it
 * could never dial: one that is not a URL, names another scheme, has no host,
 * carries credentials, or has a fragment (a WebSocket URL cannot have one,
 * not even an empty `#`). The Rust decoder only checks that the endpoint is
 * not empty.
 */
export function directEndpointUrl(endpoint: string): string {
  const trimmed = endpoint.trim();
  const scheme = /^([a-z][a-z0-9+.-]*):\/\//i.exec(trimmed)?.[1]?.toLowerCase();
  // i18n-ignore-next-line: the decoder's own error, which the app never shows
  const refuse = () => new Error("the pairing endpoint is not a reachable address");
  if (scheme !== undefined && !["ws", "wss", "http", "https"].includes(scheme)) throw refuse();
  let url: URL;
  try {
    url = new URL(normalizeSecureUrl(trimmed));
  } catch {
    throw refuse();
  }
  if (url.protocol !== "ws:" && url.protocol !== "wss:") throw refuse();
  if (url.hostname === "" || url.username !== "" || url.password !== "") throw refuse();
  // `hash` is empty for a bare `#`, which still names a fragment.
  if (url.href.includes("#")) throw refuse();
  return url.toString();
}

function readDirectPairing(uri: string): DirectPairing {
  const parsed = JSON.parse(parse_pairing(uri)) as Omit<DirectPairing, "url" | "label"> & {
    label?: string | null;
  };
  return { ...parsed, label: parsed.label ?? null, url: directEndpointUrl(parsed.endpoint) };
}

/**
 * Decodes a direct pairing link as the transport does on its first
 * handshake: the keys with `rein-transport-wasm`'s `parse_pairing`, and the
 * endpoint with {@link directEndpointUrl}. A link that would fail there (a
 * truncated key, a missing secret, an address that cannot be dialed) is
 * refused before anything is stored or replaced. Throws the decoder's error.
 */
export async function decodeDirectPairing(uri: string): Promise<DirectPairing> {
  await loadTransportWasm();
  return readDirectPairing(uri);
}

/** Whether this browser has ever pinned a daemon, so boot can choose Noise. */
export function hasStoredSecurity(): boolean {
  return Boolean(peekSecret(PIN_KEY) ?? peekSecret(PENDING_KEY));
}

/**
 * The public key of the direct daemon this device pinned, when no new pairing
 * is waiting to replace it: the identity saved threads for a direct pairing
 * are kept under (ADR-094). Null while a pairing is pending or there is none.
 */
export function pinnedDaemonKey(): string | null {
  if (peekSecret(PENDING_KEY) !== null || peekSecret(PAIRING_URI_KEY) !== null) return null;
  return storedPinKey();
}

/**
 * Forgets the saved threads of the pinned daemon when `next` replaces it: a
 * new pairing starting, or its handshake writing a new pin (ADR-094).
 */
export function notePinReplaced(next: string): void {
  const previous = storedPinKey();
  if (previous !== null && previous !== next) void forgetSavedTarget(`paired:${previous}`);
}

/** The pinned daemon key as stored, pending pairing or not. */
function storedPinKey(): string | null {
  const raw = peekSecret(PIN_KEY);
  if (!raw) return null;
  try {
    const pin = JSON.parse(raw) as Partial<PairingPin>;
    return typeof pin.daemonPublic === "string" && pin.daemonPublic ? pin.daemonPublic : null;
  } catch {
    return null;
  }
}

/**
 * Forgets the direct daemon this device paired with: its pinned key, a
 * pairing still waiting for its first handshake, the resume token and the
 * pairing URI. Boot then stops choosing Noise for it. The device's own
 * identity key stays, so a later pairing reuses it.
 */
export async function forgetDirectPairing(): Promise<void> {
  // What was saved from that daemon goes with it (ADR-094).
  const pinned = storedPinKey();
  if (pinned !== null) await forgetSavedTarget(`paired:${pinned}`);
  for (const key of [PIN_KEY, PENDING_KEY, SESSION_KEY, PAIRING_URI_KEY]) {
    await deleteSecret(key);
  }
}

export class SecureTransport implements Transport {
  readonly kind = "websocket" as const;

  private handlers: TransportHandlers | null = null;
  private wasm: WasmSecureTransport | null = null;
  private sockets: Array<WebSocket | null> = [];
  private outbound: Array<Uint8Array[]> = [];
  private paths: PathConfig[] = [];
  private timer: ReturnType<typeof setInterval> | null = null;
  private sessionId: string | null = null;
  private established = false;
  private resumeAttempted = false;
  private notifiedClose = false;
  private closedByUs = false;
  private closedSockets = 0;
  private openedOnce = false;
  /** Relay session id for the single relay path, chosen once per transport. */
  private relayConnId: string | null = null;
  /** Per-machine resume-ticket key; the local pairing uses the default. */
  private sessionKey: string = SESSION_KEY;

  constructor(
    private readonly context: TransportContext,
    private readonly options: SecureTransportOptions = {},
  ) {}

  connect(handlers: TransportHandlers): void {
    this.handlers = handlers;
    this.closedByUs = false;
    this.notifiedClose = false;
    void this.run();
  }

  send(data: string | ArrayBuffer | Uint8Array): void {
    if (!this.wasm) throw new ReinRequestError(clientProto("internal", "transportStarting"));
    if (typeof data === "string") {
      this.wasm.send(new TextEncoder().encode(data), false, nowMs());
      return;
    }
    const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
    this.wasm.send(bytes, true, nowMs());
  }

  close(): void {
    this.closedByUs = true;
    this.stopTimer();
    try {
      this.wasm?.close(nowMs());
    } catch {
      // The core may already be closed; the sockets below still need closing.
    }
    for (const socket of this.sockets) {
      closeSocket(socket);
    }
    this.sockets = [];
    this.wasm?.free();
    this.wasm = null;
  }

  // ---------------------------------------------------------------------
  // Boot
  // ---------------------------------------------------------------------

  private async run(): Promise<void> {
    const handlers = this.handlers;
    if (!handlers) return;

    try {
      await loadTransportWasm();
      if (this.closedByUs) return;

      if (this.options.remote && this.options.admit) {
        const admitted = await this.options.admit();
        if (this.closedByUs) return;
        if (!admitted) {
          this.finishClose(4403, "This machine is switched off.", true, {
            kind: "relayHostDisabled",
          });
          return;
        }
      }

      const resolved = await this.resolveConfig();
      // A wake may have replaced this transport while its config was being
      // resolved. A cancelled attempt must not create wasm state, sockets or
      // timers behind the replacement's back.
      if (this.closedByUs) return;
      if (!resolved) {
        if (this.options.remote) {
          this.finishClose(1011, "No route to this machine is available.", false, {
            kind: "noRoute",
          });
        } else {
          this.finishClose(4401, "This browser is not paired with a daemon.", true, {
            kind: "notPaired",
          });
        }
        return;
      }
      this.paths = resolved.paths;
      this.resumeAttempted = Boolean(resolved.resumeToken);
      this.sessionId = resolved.sessionId;

      const wasm = connectTransport(
        JSON.stringify({
          sessionId: resolved.sessionId,
          identity: resolved.identity,
          daemonPublic: resolved.daemonPublic,
          psk: resolved.psk,
          resumeToken: resolved.resumeToken,
          paths: resolved.paths,
        }),
      );
      this.wasm = wasm;

      // `Core::new` generates a random session id when the config passes all
      // zeroes. Read it back so a reconnect can resume the same session.
      try {
        const status = JSON.parse(wasm.status_json()) as { session_id?: string };
        if (status.session_id) this.sessionId = status.session_id;
      } catch {
        // Keep the id we asked for; status reporting is best-effort.
      }
      this.persistSession({ sessionId: this.sessionId ?? resolved.sessionId });
      this.pinned = resolved.pin;

      wasm.on_packet((index: number, bytes: Uint8Array) => this.onPacket(index, bytes));
      wasm.on_frame((value: string | Uint8Array) => this.onFrame(value));
      wasm.on_status((json: string) => this.onStatus(json));
      wasm.on_ticket((token: string) => this.onTicket(token));
      wasm.on_closed((reason: string) => this.onEngineClosed(reason));

      this.openSockets();
      this.timer = setInterval(() => this.tick(), TICK_MS);
    } catch (error) {
      this.reportFailure(error);
    }
  }

  private pinned: PairingPin | null = null;

  private async resolveConfig(): Promise<{
    identity: string;
    daemonPublic: string;
    psk: string | undefined;
    sessionId: string;
    resumeToken: string | undefined;
    paths: PathConfig[];
    pin: PairingPin | null;
  } | null> {
    if (this.options.remote) {
      return this.resolveRemote(this.options.remote);
    }

    const storedPin = await readJson<PairingPin>(PIN_KEY);
    const pending = await readJson<PendingPairing>(PENDING_KEY);
    let pin = storedPin;
    let psk = pending?.psk;

    if (this.options.pairing) {
      try {
        const parsed = readDirectPairing(this.options.pairing);
        const fresh: PendingPairing = {
          endpoint: parsed.endpoint,
          daemonPublic: parsed.daemonPublic,
          psk: parsed.psk,
          label: parsed.label ?? null,
          relay: this.options.relay ?? pin?.relay ?? null,
        };
        notePinReplaced(fresh.daemonPublic);
        await writeJson(PENDING_KEY, fresh);
        // The pairing URI carries the one-time PSK; consume it so a reload
        // does not replay a secret that the daemon has already burned.
        forgetSecret(PAIRING_URI_KEY);
        // The pin that survives pairing carries no one-time secret.
        pin = {
          endpoint: fresh.endpoint,
          daemonPublic: fresh.daemonPublic,
          label: fresh.label,
          relay: fresh.relay,
        };
        psk = fresh.psk;
      } catch (error) {
        throw new ReinRequestError(
          error instanceof Error
            ? clientProto("internal", "invalidPairingCode", { params: { detail: error.message } })
            : clientProto("internal", "invalidPairingCodeBare"),
        );
      }
    } else if (pending) {
      pin = pending;
      psk = pending.psk;
    }

    if (!pin && !this.context.url) return null;
    if (!pin) return null;

    const direct = normalizeSecureUrl(pin.endpoint || this.context.url);
    const relay = pin.relay ?? this.options.relay ?? null;
    const paths: PathConfig[] = [{ kind: kindForEndpoint(direct), endpoint: direct }];
    if (relay) {
      paths.push({ kind: "relay", endpoint: normalizeSecureUrl(relay) });
    }

    const session = await readJson<StoredSession>(SESSION_KEY);
    return {
      identity: await ensureDeviceIdentity(),
      daemonPublic: pin.daemonPublic,
      psk,
      sessionId: session?.sessionId ?? "00".repeat(16),
      resumeToken: session?.resumeToken ?? undefined,
      paths,
      pin,
    };
  }

  /**
   * Resolves a connect-selected machine.
   *
   * Relay endpoints are minted per attempt; a failed mint drops that path
   * rather than poisoning the whole transport, so a reachable direct address
   * still works when the relay is down.
   */
  private async resolveRemote(remote: RemoteTransportConfig): Promise<{
    identity: string;
    daemonPublic: string;
    psk: string | undefined;
    sessionId: string;
    resumeToken: string | undefined;
    paths: PathConfig[];
    pin: PairingPin | null;
  } | null> {
    const paths: PathConfig[] = [];
    for (const path of remote.paths) {
      if (path.kind !== "relay" || !this.options.mintRelayUrl) {
        paths.push(path);
        continue;
      }
      try {
        const endpoint = await this.options.mintRelayUrl();
        if (endpoint) paths.push({ kind: "relay", endpoint });
      } catch {
        // No relay this attempt; a direct or tailnet path may still connect.
      }
    }
    if (paths.length === 0) return null;

    this.sessionKey = remote.sessionKey ?? SESSION_KEY;
    const session = await readJson<StoredSession>(this.sessionKey);
    if (paths.some((path) => path.kind === "relay")) {
      this.relayConnId = randomHex(16);
    }
    return {
      identity: await ensureDeviceIdentity(),
      daemonPublic: remote.daemonPublic,
      psk: undefined,
      sessionId: session?.sessionId ?? "00".repeat(16),
      resumeToken: session?.resumeToken ?? undefined,
      paths,
      pin: null,
    };
  }

  // ---------------------------------------------------------------------
  // Socket plumbing
  // ---------------------------------------------------------------------

  private openSockets(): void {
    this.closedSockets = 0;
    this.sockets = this.paths.map(() => null);
    this.outbound = this.paths.map(() => []);

    this.paths.forEach((path, index) => {
      let socket: WebSocket;
      try {
        socket = new WebSocket(path.endpoint);
      } catch (error) {
        this.handlers?.onError(
          error instanceof Error
            ? { kind: "unreachable", params: { endpoint: path.endpoint } }
            : { kind: "secureUrlRejected" },
        );
        this.socketClosed();
        return;
      }
      socket.binaryType = "arraybuffer";
      this.sockets[index] = socket;
      const openTimer = setTimeout(() => {
        if (this.closedByUs) return;
        // Failing the path wakes the engine, which either selects another path
        // or reports the session offline so the client can reconnect.
        closeSocket(socket);
      }, OPEN_TIMEOUT_MS);

      socket.onopen = () => {
        clearTimeout(openTimer);
        if (this.closedByUs) return;
        // The relay routes by conn_id, so the open frame must precede the
        // first Noise packet on the same socket.
        if (this.isRelay(index)) this.sendRelayOpen(socket);
        try {
          this.wasm?.path_open(index, nowMs());
        } catch (error) {
          this.reportFailure(error);
          return;
        }
        const queued = this.outbound[index]?.splice(0) ?? [];
        for (const packet of queued) this.sendPathPacket(index, socket, packet);
      };
      socket.onmessage = (message) => {
        if (this.closedByUs) return;
        if (this.isRelay(index)) {
          if (typeof message.data !== "string") {
            this.handlers?.onError({ kind: "relayBinary" });
            return;
          }
          this.handleRelayEvent(index, socket, message.data);
          return;
        }
        if (typeof message.data === "string") {
          this.handlers?.onError({ kind: "plaintext" });
          return;
        }
        const buffer =
          message.data instanceof ArrayBuffer
            ? message.data
            : message.data instanceof Blob
              ? null
              : null;
        if (buffer) {
          this.receive(index, buffer);
        } else if (message.data instanceof Blob) {
          void message.data.arrayBuffer().then((data) => this.receive(index, data));
        }
      };
      socket.onerror = () => {
        // `onclose` follows and carries the useful frame.
      };
      socket.onclose = (event) => {
        clearTimeout(openTimer);
        if (this.closedByUs) return;
        this.socketClosed();
        try {
          this.wasm?.path_closed(index, event.reason || "socket closed", nowMs());
        } catch {
          // The engine may already be closed.
        }
        if (this.closedSockets >= this.paths.length && !this.notifiedClose) {
          this.finishClose(1011, "Every secure path closed.", false, {
            kind: "allPathsClosed",
          });
        }
      };
    });
  }

  private onPacket(index: number, bytes: Uint8Array): void {
    const socket = this.sockets[index];
    if (!socket || socket.readyState === WebSocket.CLOSED) return;
    if (socket.readyState === WebSocket.OPEN) {
      this.sendPathPacket(index, socket, bytes);
    } else {
      this.outbound[index]?.push(bytes);
    }
  }

  private isRelay(index: number): boolean {
    return this.paths[index]?.kind === "relay";
  }

  /** Writes one Noise packet directly or inside a relay `data` frame. */
  private sendPathPacket(index: number, socket: WebSocket, bytes: Uint8Array): void {
    if (!this.isRelay(index)) {
      sendSocket(socket, bytes);
      return;
    }
    try {
      socket.send(
        JSON.stringify({
          conn_id: this.relayConnId ?? "",
          kind: "data",
          payload: encodeBase64Url(bytes),
        }),
      );
    } catch {
      // A racing close is handled by `onclose`.
    }
  }

  private sendRelayOpen(socket: WebSocket): void {
    const machineId = this.options.remote?.machineId ?? "";
    const payload = encodeBase64Url(
      new TextEncoder().encode(JSON.stringify({ machine_id: machineId })),
    );
    try {
      socket.send(JSON.stringify({ conn_id: this.relayConnId ?? "", kind: "open", payload }));
    } catch {
      // The socket may have closed immediately; `onclose` will report it.
    }
  }

  private handleRelayEvent(index: number, socket: WebSocket, text: string): void {
    type RelayEvent = {
      type?: string;
      frame?: { conn_id?: string; kind?: string; payload?: string };
      error?: { code?: string; message?: string; hint?: string | null };
    };
    let event: RelayEvent;
    try {
      event = JSON.parse(text) as RelayEvent;
    } catch {
      this.handlers?.onError({ kind: "relayNotJson" });
      return;
    }
    if (event.type === "error") {
      if (event.error?.code === "host_disabled") {
        // The machine's main host is switched off (ADR-057): name that and
        // the way back, in the reader's language, rather than relay text.
        this.handlers?.onError({ kind: "relayHostDisabled" });
        return;
      }
      this.handlers?.onError({
        kind: "relayError",
        message: event.error?.hint ?? event.error?.message ?? undefined,
      });
      return;
    }
    if (event.type !== "frame" || !event.frame) return;
    if (event.frame.conn_id && event.frame.conn_id !== this.relayConnId) return;
    switch (event.frame.kind) {
      case "data": {
        const bytes = decodeBase64Url(event.frame.payload ?? "");
        if (!bytes) {
          this.handlers?.onError({ kind: "relayBadPayload" });
          return;
        }
        const buffer = bytes.buffer.slice(
          bytes.byteOffset,
          bytes.byteOffset + bytes.byteLength,
        ) as ArrayBuffer;
        this.receive(index, buffer);
        break;
      }
      case "close":
        try {
          socket.close(1000, "relay closed");
        } catch {
          // Already gone.
        }
        break;
      default:
        // `ping` is a relay keepalive, not a transport event.
        break;
    }
  }

  private receive(index: number, data: ArrayBuffer): void {
    try {
      this.wasm?.receive(index, new Uint8Array(data), nowMs());
    } catch (error) {
      this.reportFailure(error);
    }
  }

  private tick(): void {
    try {
      this.wasm?.tick(nowMs());
    } catch (error) {
      this.reportFailure(error);
    }
  }

  private socketClosed(): void {
    this.closedSockets += 1;
  }

  // ---------------------------------------------------------------------
  // Core callbacks
  // ---------------------------------------------------------------------

  private onFrame(value: string | Uint8Array): void {
    const handlers = this.handlers;
    if (!handlers) return;
    if (typeof value === "string") {
      // Never re-enter wasm from inside a wasm callback: `performHello` sends
      // synchronously, and a recursive borrow of the wasm object panics.
      queueMicrotask(() => {
        if (!this.closedByUs) handlers.onMessage(value);
      });
      return;
    }
    const bytes = value instanceof Uint8Array ? value : new Uint8Array(value);
    const buffer = bytes.buffer.slice(
      bytes.byteOffset,
      bytes.byteOffset + bytes.byteLength,
    ) as ArrayBuffer;
    queueMicrotask(() => {
      if (!this.closedByUs) handlers.onBinary?.(buffer);
    });
  }

  private onStatus(json: string): void {
    let status: TransportStatus;
    try {
      status = JSON.parse(json) as TransportStatus;
    } catch {
      return;
    }
    const handlers = this.handlers;
    // `degraded` means the session was established but no path is usable any
    // more. Nothing in this adapter reopens a socket, so hand the session back
    // to `ReinClient` to reconnect with fresh paths instead of hanging.
    const lost = status.state === "offline" || status.state === "degraded";
    queueMicrotask(() => {
      if (!this.notifiedClose) handlers?.onTransportStatus?.(status);
    });
    if (lost && !this.notifiedClose) {
      queueMicrotask(() => {
        const { reason, error } = noSecurePathClose(status.detail);
        this.finishClose(1011, reason, false, error);
      });
    }
  }

  private onTicket(token: string): void {
    if (this.notifiedClose) return;
    this.established = true;
    if (this.sessionId) {
      this.persistSession({ sessionId: this.sessionId, resumeToken: token });
    }
    // The PSK is single-use. Once the handshake succeeded the daemon has
    // allowlisted this device, so drop the one-time secret and keep the pin.
    if (this.pinned) {
      notePinReplaced(this.pinned.daemonPublic);
      void writeJson(PIN_KEY, this.pinned);
      forgetSecret(PENDING_KEY);
    }
    if (!this.openedOnce) {
      this.openedOnce = true;
      const handlers = this.handlers;
      queueMicrotask(() => {
        if (!this.notifiedClose && !this.closedByUs) handlers?.onOpen();
      });
    }
  }

  private onEngineClosed(reason: string): void {
    if (this.notifiedClose) return;
    const code = closeCodeFor(reason, this.established, this.resumeAttempted, hasPendingPairing());
    // `finishClose` frees the wasm object; defer so the current wasm callback
    // has returned its borrow.
    queueMicrotask(() => this.finishClose(code, reason, false));
  }

  // ---------------------------------------------------------------------
  // Teardown
  // ---------------------------------------------------------------------

  private finishClose(
    code: number,
    reason: string,
    wasClean: boolean,
    error?: ClientErrorSource,
  ): void {
    if (this.notifiedClose || this.closedByUs) return;
    this.notifiedClose = true;
    this.stopTimer();

    // A failed resume must not poison every later attempt: drop the ticket so
    // the next transport starts a fresh logical session. A first handshake
    // that never authenticated keeps the pending PSK for a retry or re-pair.
    if (!this.established && this.resumeAttempted) {
      forgetSecret(this.sessionKey);
    }

    for (const socket of this.sockets) closeSocket(socket);
    this.sockets = [];
    try {
      this.wasm?.free();
    } catch {
      // Already freed.
    }
    this.wasm = null;

    if (error) this.handlers?.onError(error);
    this.handlers?.onClose(error ? { code, reason, wasClean, error } : { code, reason, wasClean });
  }

  private reportFailure(error: unknown): void {
    const message = error instanceof Error ? error.message : String(error);
    const client = error instanceof ReinRequestError ? clientSource(error.proto) : null;
    this.handlers?.onError(client ?? { kind: "transportFailed", message });
    this.finishClose(1011, message, false);
  }

  private stopTimer(): void {
    if (this.timer !== null) {
      clearInterval(this.timer);
      this.timer = null;
    }
  }

  private persistSession(session: StoredSession): void {
    void writeJson(this.sessionKey, session);
  }
}

/**
 * Maps an engine close reason to a WebSocket close code.
 *
 * `ReinClient` treats 4401 and 4403 as fatal, so a stale resume token or a
 * stale one-time PSK must not immediately become fatal while a fresh session
 * can still be attempted.
 */
/**
 * The close for a session whose every path was lost. `detail` is the engine's
 * own text, shown as sent; without one the client words the failure itself
 * from the kind, so it follows the language.
 */
export function noSecurePathClose(detail: string | null | undefined): {
  reason: string;
  error: { kind: "noSecurePath"; message: string | undefined };
} {
  return {
    reason: detail ?? "No secure path is available.",
    error: { kind: "noSecurePath", message: detail ?? undefined },
  };
}

function closeCodeFor(
  reason: string,
  established: boolean,
  resumeAttempted: boolean,
  pendingPairing: boolean,
): number {
  const text = reason.toLowerCase();
  if (text.includes("revoked")) return 4403;
  if (text.includes("unsupported")) return 4402;
  if (text.includes("not paired") || text.includes("handshake failed")) {
    return established || (!resumeAttempted && !pendingPairing) ? 4401 : 1011;
  }
  if (text.includes("already in use")) return 1011;
  return 1011;
}

function hasPendingPairing(): boolean {
  const raw = peekSecret(PENDING_KEY);
  if (!raw) return false;
  try {
    return Boolean(JSON.parse(raw));
  } catch {
    return false;
  }
}

function sendSocket(socket: WebSocket, bytes: Uint8Array): void {
  try {
    socket.send(bytes);
  } catch {
    // A racing close is handled by `onclose`; the session retransmits if a
    // standby path is still alive.
  }
}

function closeSocket(socket: WebSocket | null): void {
  if (!socket) return;
  if (socket.readyState === WebSocket.OPEN || socket.readyState === WebSocket.CONNECTING) {
    try {
      socket.close(1000, "client closed");
    } catch {
      // Already gone.
    }
  }
}

/**
 * Every read, first creation and replacement of the identity runs in order.
 *
 * Without this two first callers could each generate and store a different
 * identity, and a proof signed while a rotation is storing the new key could
 * still use the old one.
 */
let identityQueue: Promise<unknown> = Promise.resolve();

function withIdentityLock<T>(task: () => Promise<T>): Promise<T> {
  const result = identityQueue.then(task);
  identityQueue = result.catch(() => undefined);
  return result;
}

/**
 * The device identity used for Noise and DPoP.
 *
 * It is generated once and kept in the platform secret store, until
 * {@link rotateDeviceIdentity} replaces it. Only the wasm module ever sees the
 * secret halves.
 */
export function ensureDeviceIdentity(): Promise<string> {
  return withIdentityLock(async () => {
    const existing = await getSecret(IDENTITY_KEY);
    if (existing) return existing;
    const identity = generate_identity();
    await setSecret(IDENTITY_KEY, identity);
    return identity;
  });
}

/** Where a connect-selected machine keeps its resume ticket. */
export function remoteSessionKey(machineId: string): string {
  return `${SESSION_KEY}.${machineId}`;
}

/**
 * Replaces this device's identity after rein-connect revoked it.
 *
 * Connect refuses a revoked proof key for good, and every daemon that knew
 * this device through connect has revoked its Noise key too, so the only way
 * back is a new key pair.
 *
 * Resume tickets are cleared: each was issued to a session bound to the old
 * Noise key and cannot resume under the new one. `machineIds` names the
 * connect machines whose tickets to drop; a ticket missed here still clears
 * itself after one failed resume.
 *
 * The direct pairing pin and a pending pairing are kept. The pin names the
 * daemon (address, key, relay), not this device, so it still tells boot which
 * daemon to reach; that daemon answers "not paired" to the new key and the app
 * asks for a fresh pairing, which overwrites the pin. A pending pairing's
 * one-time secret was never bound to the old key, so it still pairs the new
 * one.
 */
export function rotateDeviceIdentity(machineIds: readonly string[] = []): Promise<string> {
  return withIdentityLock(async () => {
    await loadTransportWasm();
    const identity = generate_identity();
    await setSecret(IDENTITY_KEY, identity);
    forgetSecret(SESSION_KEY);
    for (const machineId of machineIds) forgetSecret(remoteSessionKey(machineId));
    return identity;
  });
}

/** URL-safe base64 without padding, matching the relay's wire format. */
export function encodeBase64Url(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

/** Decodes URL-safe base64 without padding; `null` means malformed. */
export function decodeBase64Url(value: string): Uint8Array | null {
  try {
    const padded = value.replace(/-/g, "+").replace(/_/g, "/");
    const binary = atob(padded.padEnd(Math.ceil(padded.length / 4) * 4, "="));
    const bytes = new Uint8Array(binary.length);
    for (let index = 0; index < binary.length; index += 1) {
      bytes[index] = binary.charCodeAt(index);
    }
    return bytes;
  } catch {
    return null;
  }
}

function randomHex(bytes: number): string {
  const buffer = new Uint8Array(bytes);
  if (typeof crypto !== "undefined" && crypto.getRandomValues) {
    crypto.getRandomValues(buffer);
  } else {
    for (let index = 0; index < bytes; index += 1) {
      buffer[index] = Math.floor(Math.random() * 256);
    }
  }
  return [...buffer].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}

async function readJson<T>(key: string): Promise<T | null> {
  const value = await getSecret(key);
  if (!value) return null;
  try {
    return JSON.parse(value) as T;
  } catch {
    return null;
  }
}

async function writeJson(key: string, value: unknown): Promise<void> {
  try {
    await setSecret(key, JSON.stringify(value));
  } catch {
    // A rejecting store leaves the in-memory cache serving this page load.
  }
}

/**
 * Accepts the pairing payload's `host:port`, a `ws(s)://` URL or an
 * `http(s)://` URL and returns the `/secure` WebSocket endpoint.
 */
export function normalizeSecureUrl(endpoint: string): string {
  const trimmed = endpoint.trim();
  const withScheme = /^(wss?|https?):\/\//i.test(trimmed) ? trimmed : `ws://${trimmed}`;
  const url = new URL(withScheme);
  if (url.protocol === "http:") url.protocol = "ws:";
  if (url.protocol === "https:") url.protocol = "wss:";
  if (url.pathname === "/" || url.pathname === "") {
    url.pathname = "/secure";
  }
  return url.toString();
}

/** Tailnet addresses and MagicDNS names get the tailscale preference rank. */
export function kindForEndpoint(endpoint: string): "direct" | "tailscale" {
  try {
    const host = new URL(endpoint).hostname;
    if (host.endsWith(".ts.net")) return "tailscale";
    const octets = host.split(".").map(Number);
    const [first, second] = octets;
    if (
      octets.length === 4 &&
      first === 100 &&
      second !== undefined &&
      second >= 64 &&
      second <= 127
    ) {
      return "tailscale";
    }
  } catch {
    // Fall through to direct.
  }
  return "direct";
}

function nowMs(): number {
  return typeof performance === "undefined" ? Date.now() : performance.now();
}
