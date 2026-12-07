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

/**
 * The engine's close reason when the daemon refused the resume ticket because
 * the session is gone (`rein_transport::engine::SESSION_EXPIRED_REASON`). The
 * transport then starts a fresh session at once instead of backing off.
 */
const SESSION_EXPIRED_REASON = "session expired";

/**
 * Relay error codes that mean the machine's daemon is not connected. They end
 * the relay path at once (with or without a `conn_id`: an older relay omits
 * it) instead of letting it wait out the handshake deadline.
 */
const HOST_OFFLINE_CODES = new Set(["peer_offline", "daemon_offline", "daemon_missing"]);

/**
 * Why minting a relay URL failed, so a transport with no other path can say
 * so instead of "no route".
 *
 * - `signed_out`: this device has no rein-connect session, or it was revoked
 *   or expired beyond refresh. Only signing in again helps.
 * - `network`: rein-connect could not be reached to refresh the token.
 */
export type RelayMintFailure = "signed_out" | "network";

/** A relay URL could not be minted; `reason` says why. */
export class RelayMintError extends Error {
  constructor(
    readonly reason: RelayMintFailure,
    message?: string,
  ) {
    super(message ?? reason);
    this.name = "RelayMintError";
  }
}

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
  /**
   * The machine's latest candidate paths. Read on every re-dial, so an
   * address the daemon republished (a new DHCP lease, Wi-Fi to Ethernet)
   * replaces a stale one without tearing the session down.
   */
  latestPaths?: (() => PathConfig[] | null) | null;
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
   * and every relay re-dial, so an expired access token never becomes a dead
   * transport. Throws {@link RelayMintError} to say why it could not.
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
 * Forgets the direct daemon this device paired with: its pinned key, a
 * pairing still waiting for its first handshake, the resume token and the
 * pairing URI. Boot then stops choosing Noise for it. The device's own
 * identity key stays, so a later pairing reuses it.
 */
export async function forgetDirectPairing(): Promise<void> {
  for (const key of [PIN_KEY, PENDING_KEY, SESSION_KEY, PAIRING_URI_KEY]) {
    await deleteSecret(key);
  }
}

export class SecureTransport implements Transport {
  readonly kind = "websocket" as const;

  private handlers: TransportHandlers | null = null;
  private wasm: WasmSecureTransport | null = null;
  private sockets: Array<WebSocket | null> = [];
  /**
   * Bumped whenever a path's socket is replaced, so events from a socket a
   * re-dial already abandoned are ignored.
   */
  private generations: number[] = [];
  private openTimers: Array<ReturnType<typeof setTimeout> | null> = [];
  private outbound: Array<Uint8Array[]> = [];
  private paths: PathConfig[] = [];
  /** Paths whose socket is gone and that the engine has not re-dialed. */
  private closedPaths = new Set<number>();
  private timer: ReturnType<typeof setInterval> | null = null;
  private sessionId: string | null = null;
  private established = false;
  private resumeAttempted = false;
  private notifiedClose = false;
  private closedByUs = false;
  private openedOnce = false;
  /** Set synchronously when the engine ends the session; see `onStatus`. */
  private engineClosed = false;
  /** The next start ignores the stored ticket and begins a new session. */
  private freshSession = false;
  /** A refused resume restarted this transport once already. */
  private restartedFresh = false;
  /**
   * The most telling reason a path could not be used (the host is offline,
   * this device is signed out, rein-connect is unreachable), reported when
   * the transport gives up instead of a generic "no secure path".
   */
  private failure: ClientErrorSource | null = null;
  /** Relay connection id per path; a new one for every relay socket. */
  private relayConnIds: Array<string | null> = [];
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

  /**
   * Checks the session now: every live path is probed and must answer
   * quickly, and every failed path is re-dialed without waiting for its
   * backoff. For wake from sleep, an app returning to the foreground or the
   * network coming back. The session (and `ReinClient`'s state) is kept; a
   * fresh transport is only needed when this one closes.
   */
  redialNow(): void {
    if (!this.wasm || this.notifiedClose || this.closedByUs) return;
    try {
      this.wasm.redial_now(nowMs());
    } catch (error) {
      this.reportFailure(error);
    }
  }

  close(): void {
    this.closedByUs = true;
    this.stopTimer();
    try {
      this.wasm?.close(nowMs());
    } catch {
      // The core may already be closed; the sockets below still need closing.
    }
    this.dropSockets();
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

      if (this.options.remote && this.options.admit && !this.restartedFresh) {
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
          const error = this.failure ?? { kind: "noRoute" as const };
          this.finishClose(1011, "No route to this machine is available.", false, error);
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
      wasm.on_redial((index: number) => this.onRedial(index));
      wasm.on_closed((reason: string) => this.onEngineClosed(reason));

      this.openSockets(resolved.relayUrl);
      this.timer = setInterval(() => this.tick(), TICK_MS);
    } catch (error) {
      this.reportFailure(error);
    }
  }

  private pinned: PairingPin | null = null;

  private async resolveConfig(): Promise<ResolvedConfig | null> {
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

    const session = this.freshSession ? null : await readJson<StoredSession>(SESSION_KEY);
    return {
      identity: await ensureDeviceIdentity(),
      daemonPublic: pin.daemonPublic,
      psk,
      sessionId: session?.sessionId ?? "00".repeat(16),
      resumeToken: session?.resumeToken ?? undefined,
      paths,
      relayUrl: null,
      pin,
    };
  }

  /**
   * Resolves a connect-selected machine.
   *
   * Relay endpoints are minted per attempt; a failed mint drops that path
   * rather than poisoning the whole transport, so a reachable direct address
   * still works when the relay is down. The relay path keeps its label
   * endpoint (what the status bar shows); the minted URL is only dialed.
   */
  private async resolveRemote(remote: RemoteTransportConfig): Promise<ResolvedConfig | null> {
    const paths: PathConfig[] = [];
    let relayUrl: string | null = null;
    for (const path of remote.paths) {
      if (path.kind !== "relay" || !this.options.mintRelayUrl) {
        paths.push(path);
        continue;
      }
      const minted = await this.mintRelay();
      if (minted) {
        relayUrl = minted;
        // The minted URL carries a short-lived token: dial it, but keep the
        // label as the path's endpoint so status never shows the token.
        paths.push(path);
      }
    }
    if (paths.length === 0) return null;

    this.sessionKey = remote.sessionKey ?? SESSION_KEY;
    const session = this.freshSession ? null : await readJson<StoredSession>(this.sessionKey);
    return {
      identity: await ensureDeviceIdentity(),
      daemonPublic: remote.daemonPublic,
      psk: undefined,
      sessionId: session?.sessionId ?? "00".repeat(16),
      resumeToken: session?.resumeToken ?? undefined,
      paths,
      relayUrl,
      pin: null,
    };
  }

  /** Mints a relay URL, recording why it failed. `null` means no relay now. */
  private async mintRelay(): Promise<string | null> {
    const mint = this.options.mintRelayUrl;
    if (!mint) return null;
    try {
      return await mint();
    } catch (error) {
      if (error instanceof RelayMintError) {
        this.failure =
          error.reason === "signed_out"
            ? { kind: "relaySignedOut", params: { reason: "signed_out" } }
            : { kind: "relayUnreachable", params: { reason: "network" } };
      }
      return null;
    }
  }

  // ---------------------------------------------------------------------
  // Socket plumbing
  // ---------------------------------------------------------------------

  private openSockets(relayUrl: string | null): void {
    this.closedPaths.clear();
    this.sockets = this.paths.map(() => null);
    this.generations = this.paths.map(() => 0);
    this.openTimers = this.paths.map(() => null);
    this.outbound = this.paths.map(() => []);
    this.relayConnIds = this.paths.map(() => null);
    this.paths.forEach((path, index) => {
      this.openPath(index, path.kind === "relay" ? (relayUrl ?? path.endpoint) : path.endpoint);
    });
  }

  /** Opens `url` as the socket of path `index`, replacing any earlier one. */
  private openPath(index: number, url: string): void {
    const generation = (this.generations[index] ?? 0) + 1;
    this.generations[index] = generation;
    const current = () => !this.closedByUs && this.generations[index] === generation;
    this.closedPaths.delete(index);
    this.outbound[index] = [];
    if (this.isRelay(index)) this.relayConnIds[index] = randomHex(16);

    let socket: WebSocket;
    try {
      socket = new WebSocket(url);
    } catch (error) {
      this.handlers?.onError(
        error instanceof Error
          ? { kind: "unreachable", params: { endpoint: url } }
          : { kind: "secureUrlRejected" },
      );
      this.pathLost(index, generation, "socket could not be created");
      return;
    }
    socket.binaryType = "arraybuffer";
    this.sockets[index] = socket;
    this.openTimers[index] = setTimeout(() => {
      if (!current()) return;
      // Failing the path wakes the engine, which either selects another path,
      // re-dials it later, or reports the session offline.
      this.pathLost(index, generation, "socket did not open in time");
    }, OPEN_TIMEOUT_MS);

    socket.onopen = () => {
      this.clearOpenTimer(index);
      if (!current()) return;
      // The relay routes by conn_id, so the open frame must precede the
      // first Noise packet on the same socket.
      if (this.isRelay(index)) this.sendRelayOpen(index, socket);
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
      if (!current()) return;
      if (this.isRelay(index)) {
        if (typeof message.data !== "string") {
          this.handlers?.onError({ kind: "relayBinary" });
          return;
        }
        this.handleRelayEvent(index, generation, socket, message.data);
        return;
      }
      if (typeof message.data === "string") {
        this.handlers?.onError({ kind: "plaintext" });
        return;
      }
      if (message.data instanceof ArrayBuffer) {
        this.receive(index, message.data);
      } else if (message.data instanceof Blob) {
        void message.data.arrayBuffer().then((data) => {
          if (current()) this.receive(index, data);
        });
      }
    };
    socket.onerror = () => {
      // `onclose` follows and carries the useful frame.
    };
    socket.onclose = (event) => {
      if (!current()) return;
      this.clearOpenTimer(index);
      this.pathLost(index, generation, event.reason || "socket closed");
    };
  }

  /**
   * One path's socket is gone. The engine decides what happens next: fail
   * over, re-dial later, or (before a session exists) report offline.
   */
  private pathLost(index: number, generation: number, reason: string): void {
    if (this.closedByUs || this.generations[index] !== generation) return;
    // Retire this socket so a late close or message cannot report twice.
    this.generations[index] = generation + 1;
    this.clearOpenTimer(index);
    closeSocket(this.sockets[index] ?? null);
    this.sockets[index] = null;
    this.closedPaths.add(index);
    try {
      this.wasm?.path_closed(index, reason, nowMs());
    } catch {
      // The engine may already be closed.
    }
    // Before a session exists nothing re-dials: when every socket is gone
    // the attempt is over and `ReinClient` retries it.
    if (
      !this.established &&
      !this.notifiedClose &&
      this.paths.length > 0 &&
      this.closedPaths.size >= this.paths.length
    ) {
      this.finishClose(
        1011,
        "Every secure path closed.",
        false,
        this.failure ?? { kind: "allPathsClosed" },
      );
    }
  }

  /**
   * The engine asked for a fresh socket on path `index`. Deferred: this runs
   * inside a wasm callback, and reporting a synchronous failure back into
   * wasm from here would re-enter it.
   */
  private onRedial(index: number): void {
    // Whatever the old socket still had queued belongs to a dead channel.
    this.outbound[index] = [];
    queueMicrotask(() => void this.redial(index));
  }

  private async redial(index: number): Promise<void> {
    if (this.closedByUs || this.notifiedClose || !this.wasm) return;
    const path = this.paths[index];
    if (!path) return;
    // Retire the old socket first; its close must not fail the new attempt.
    const retired = (this.generations[index] ?? 0) + 1;
    this.generations[index] = retired;
    this.clearOpenTimer(index);
    closeSocket(this.sockets[index] ?? null);
    this.sockets[index] = null;

    let url = path.endpoint;
    if (path.kind === "relay" && this.options.mintRelayUrl) {
      const minted = await this.mintRelay();
      if (this.closedByUs || this.notifiedClose || this.generations[index] !== retired) return;
      if (!minted) {
        this.pathLost(index, retired, "relay URL could not be minted");
        return;
      }
      url = minted;
    } else if (path.kind !== "relay") {
      url = this.latestEndpoint(index, path);
    }
    if (this.generations[index] !== retired) return;
    this.openPath(index, url);
  }

  /**
   * The address to re-dial for a direct or tailnet path: its own, while the
   * machine still advertises it, else a newly advertised one of the same kind
   * that no other path already dials.
   */
  private latestEndpoint(index: number, path: PathConfig): string {
    const latest = this.options.remote?.latestPaths?.() ?? null;
    if (!latest || latest.some((candidate) => candidate.endpoint === path.endpoint)) {
      return path.endpoint;
    }
    const taken = new Set(this.paths.map((other) => other.endpoint));
    const replacement = latest.find(
      (candidate) => candidate.kind === path.kind && !taken.has(candidate.endpoint),
    );
    if (!replacement) return path.endpoint;
    this.paths[index] = { ...path, endpoint: replacement.endpoint };
    return replacement.endpoint;
  }

  private clearOpenTimer(index: number): void {
    const timer = this.openTimers[index];
    if (timer) clearTimeout(timer);
    this.openTimers[index] = null;
  }

  private dropSockets(): void {
    this.paths.forEach((_, index) => {
      this.generations[index] = (this.generations[index] ?? 0) + 1;
      this.clearOpenTimer(index);
    });
    for (const socket of this.sockets) closeSocket(socket);
    this.sockets = [];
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
          conn_id: this.relayConnIds[index] ?? "",
          kind: "data",
          payload: encodeBase64Url(bytes),
        }),
      );
    } catch {
      // A racing close is handled by `onclose`.
    }
  }

  private sendRelayOpen(index: number, socket: WebSocket): void {
    const machineId = this.options.remote?.machineId ?? "";
    const payload = encodeBase64Url(
      new TextEncoder().encode(JSON.stringify({ machine_id: machineId })),
    );
    try {
      socket.send(
        JSON.stringify({ conn_id: this.relayConnIds[index] ?? "", kind: "open", payload }),
      );
    } catch {
      // The socket may have closed immediately; `onclose` will report it.
    }
  }

  private handleRelayEvent(
    index: number,
    generation: number,
    socket: WebSocket,
    text: string,
  ): void {
    type RelayEvent = {
      type?: string;
      conn_id?: string | null;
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
    const connId = this.relayConnIds[index];
    if (event.type === "error") {
      // An error naming another connection is not about this path.
      if (event.conn_id && event.conn_id !== connId) return;
      const code = event.error?.code ?? "";
      if (code === "host_disabled") {
        // The machine's main host is switched off (ADR-057): name that and
        // the way back, in the reader's language, rather than relay text.
        this.handlers?.onError({ kind: "relayHostDisabled" });
        return;
      }
      if (HOST_OFFLINE_CODES.has(code)) {
        // The daemon is not on the relay: fail this path now rather than
        // waiting out the handshake deadline. The engine re-dials it later
        // (or, before a session exists, the attempt ends and says why).
        this.failure = { kind: "relayHostOffline", params: { reason: "host_offline" } };
        this.handlers?.onError(this.failure);
        this.pathLost(index, generation, "host offline");
        return;
      }
      // Anything else (backpressure, a rate limit) is informational: the
      // session layer retransmits whatever the relay dropped.
      this.handlers?.onError({
        kind: "relayError",
        message: event.error?.hint ?? event.error?.message ?? undefined,
      });
      return;
    }
    if (event.type !== "frame" || !event.frame) return;
    if (event.frame.conn_id && event.frame.conn_id !== connId) return;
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
        this.pathLost(index, generation, "relay closed");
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
      // A malformed or unauthenticated packet fails only its own path inside
      // the engine; the session goes on over the others (or a re-dial).
      if (!this.established) this.reportFailure(error);
    }
  }

  private tick(): void {
    try {
      this.wasm?.tick(nowMs());
    } catch (error) {
      this.reportFailure(error);
    }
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
    queueMicrotask(() => {
      if (!this.notifiedClose) handlers?.onTransportStatus?.(status);
    });
    // `degraded` means the session was established and every path is down
    // for now. The engine keeps re-dialing for the daemon's resume grace, so
    // the transport stays open: `ReinClient` keeps its session and nothing is
    // replayed when a path comes back. Only `offline` ends it.
    if (status.state !== "offline" || this.notifiedClose) return;
    queueMicrotask(() => {
      // When the engine ended the session itself, its close callback (sent in
      // the same flush, after this status) knows the precise reason.
      if (this.engineClosed) return;
      const { reason, error } = noSecurePathClose(status.detail);
      this.finishClose(1011, reason, false, this.failure ?? error);
    });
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
    this.engineClosed = true;
    if (reason === SESSION_EXPIRED_REASON) {
      // The daemon no longer holds this session (its grace ran out or it
      // restarted). The ticket is useless; never offer it again.
      forgetSecret(this.sessionKey);
      if (!this.openedOnce && !this.restartedFresh) {
        // Nobody saw this transport open, so start a fresh session in place,
        // at once and without `ReinClient`'s backoff.
        queueMicrotask(() => this.restartFresh());
        return;
      }
      // The app already said hello on this session, so it must say it again
      // on a new one. `sessionExpired` tells `ReinClient` to reconnect at
      // once rather than after its usual backoff (contract with ADR-092).
      queueMicrotask(() => this.finishClose(1011, reason, false, { kind: "sessionExpired" }));
      return;
    }
    const code = closeCodeFor(reason, this.established, this.resumeAttempted, hasPendingPairing());
    // `finishClose` frees the wasm object; defer so the current wasm callback
    // has returned its borrow.
    queueMicrotask(() => this.finishClose(code, reason, false, this.failure ?? undefined));
  }

  /** Tears down this attempt quietly and starts a new logical session. */
  private restartFresh(): void {
    if (this.closedByUs || this.notifiedClose) return;
    this.restartedFresh = true;
    this.freshSession = true;
    this.stopTimer();
    this.dropSockets();
    try {
      this.wasm?.free();
    } catch {
      // Already freed.
    }
    this.wasm = null;
    this.engineClosed = false;
    this.established = false;
    this.resumeAttempted = false;
    void this.run();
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

    this.dropSockets();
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

type ResolvedConfig = {
  identity: string;
  daemonPublic: string;
  psk: string | undefined;
  sessionId: string;
  resumeToken: string | undefined;
  paths: PathConfig[];
  /** The minted URL to dial for the relay path, if any. */
  relayUrl: string | null;
  pin: PairingPin | null;
};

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
