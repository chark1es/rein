import type { TransportStatus } from "@/gen";
import type { SecureTransport as WasmSecureTransport } from "@/gen/transport-wasm/rein_transport_wasm";
import {
  connect as connectTransport,
  generate_identity,
  parse_pairing,
} from "@/gen/transport-wasm/rein_transport_wasm";
import { hostedRefusesPairing, isHostedWeb } from "@/lib/platform/hosted";
import {
  deleteSecret,
  forgetSecret,
  getSecret,
  getSecretStrict,
  peekSecret,
  setSecret,
} from "@/lib/platform/secrets";
import { leaveReplacedPairing } from "@/lib/store/cache/instance";
import { markColdStart, markFrame, markResume } from "./connectTiming";
import { directEndpointUrl, normalizeSecureUrl } from "./endpoint";
import { type ClientErrorSource, clientProto, clientSource, ReinRequestError } from "./errors";
import { LATE_MS, RelayPace, relayLink } from "./linkPace";
import { decodeBinaryRelayData, encodeBinaryRelayData, withBinaryRelayFrames } from "./relayFrames";
import { emitRelayMachineRenamed, emitRelayPresence, onRelayPresence } from "./relayPresence";
import type { PathSocket, RelayChannel, RelaySocketPool } from "./relaySockets";
import type { Transport, TransportContext, TransportFactory, TransportHandlers } from "./types";
import { loadTransportWasm } from "./wasm";

export { directEndpointUrl, normalizeSecureUrl };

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

const textEncoder = new TextEncoder();

/**
 * How often the wasm core runs probes, retransmits, delayed acks and path
 * selection while frames move (or the session is still being set up), when
 * running against a core that does not expose `next_deadline`.
 */
const TICK_MS = 50;

/**
 * Shortest gap between two engine ticks when sleeping until
 * `wasm.next_deadline` (matches `rein_transport::client::ClientConfig`).
 */
const MIN_TICK_GAP_MS = 25;

/** The tick when the engine has nothing scheduled (matches the native client). */
const NO_DEADLINE_TICK_MS = 60_000;

/**
 * The tick with no frames moving: the engine's probe interval, so a path is
 * still checked as often as the engine asks, but a connection left open all
 * day wakes the page 4 times a second instead of 20.
 */
export const IDLE_TICK_MS = 250;

/**
 * The idle tick while the page is hidden. Still well inside every path's
 * liveness timeout (1.5 s), so a quiet session is never failed for it.
 */
export const HIDDEN_TICK_MS = 500;

/**
 * A tick this much later than it was set for, by the wall clock, means the
 * device slept in between: well past any delay of a busy page.
 */
export const SLEEP_GAP_MS = 5_000;

/**
 * How long after the last frame in or out the fast tick is kept: enough for
 * the delayed ack (40 ms) and several retransmits (250 ms each).
 */
export const ACTIVE_TICK_WINDOW_MS = 5_000;

/** The delay before the core's next tick. */
export function nextTickDelay(input: {
  established: boolean;
  sinceTrafficMs: number;
  hidden: boolean;
}): number {
  if (!input.established || input.sinceTrafficMs < ACTIVE_TICK_WINDOW_MS) return TICK_MS;
  return input.hidden ? HIDDEN_TICK_MS : IDLE_TICK_MS;
}

function pageHidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

/**
 * How long a socket may stay `CONNECTING` before its path is failed.
 *
 * Chromium can leave a WebSocket to an unroutable address connecting for
 * minutes. Without this bound the engine keeps a path in `Probing` and the
 * session never reports offline, so `ReinClient` never reconnects.
 */
const OPEN_TIMEOUT_MS = 8_000;
/** Match the direct handshake limit even while a relay slows engine time. */
const STANDBY_HANDSHAKE_MS = 10_000;

/**
 * The same for a relay socket on a poor link (ADR-293), where TCP, TLS and
 * the upgrade take several slow round trips. Giving up sooner starts them
 * all again.
 */
const SLOW_OPEN_TIMEOUT_MS = 20_000;

/** Extra time an application request gets on a poor relay link. */
const SLOW_LINK_SLACK_MS = 15_000;

/**
 * The engine's close reason when the daemon refused the resume ticket because
 * the session is gone (`rein_transport::engine::SESSION_EXPIRED_REASON`). The
 * transport then starts a fresh session at once instead of backing off.
 */
const SESSION_EXPIRED_REASON = "session expired";

/**
 * Engine close reasons that refuse the presented ticket for good
 * (`RejectReason::Revoked`, `RejectReason::Unsupported`).
 */
const TICKET_REFUSED_REASONS = new Set(["device was revoked", "unsupported transport version"]);

/**
 * Relay error codes that mean the machine's daemon is not connected. They end
 * the relay path at once (with or without a `conn_id`: an older relay omits
 * it) instead of letting it wait out the handshake deadline.
 */
const HOST_OFFLINE_CODES = new Set(["peer_offline", "daemon_offline", "daemon_missing"]);

/**
 * WebSocket close code with which a restarting relay closes its sockets
 * ("service restart", reason `relay_restarting`, ADR-089): reconnect soon
 * with 0–3 s of jitter, and do not count it as a failure.
 */
export const RELAY_RESTART_CODE = 1012;

/** Close reason and status detail for a restarting relay. */
export const RELAY_RESTARTING = "relay_restarting";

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
 * URL is minted fresh for every new socket because its access token and DPoP proof
 * are short-lived.
 */
export type RemoteTransportConfig = {
  /** Daemon X25519 static public key, hex. */
  daemonPublic: string;
  /** Candidate paths. A `relay` path's endpoint is only a label. */
  paths: PathConfig[];
  /** Machine id sent in the relay's `open` frame. */
  machineId: string;
  /** Storage key for the resume ticket, so machines do not share tickets. */
  sessionKey?: string;
  /** Asked right before a ticket is kept under `sessionKey`; false keeps none. */
  keepTicket?: (() => boolean) | null;
  /**
   * The machine's latest candidate paths. Read on every re-dial, so an
   * address the daemon republished (a new DHCP lease, Wi-Fi to Ethernet)
   * replaces a stale one without tearing the session down.
   */
  latestPaths?: (() => PathConfig[] | null) | null;
  /**
   * Calls the listener whenever the machine's advertised candidates may have
   * changed (a machine-list refresh). Returns the unsubscribe. The running
   * session then adds new paths and withdraws stale ones.
   */
  watchPaths?: ((listener: () => void) => () => void) | null;
  /**
   * A one-time pairing secret still waiting for its first handshake: a
   * computer the desktop added over SSH (ADR-142) pairs this way, through
   * its forward, the first time. Read on every attempt; `null` once paired.
   */
  pendingPsk?: (() => Promise<string | null>) | null;
  /** Called once a handshake that used `pendingPsk` succeeded. */
  onPaired?: (() => void) | null;
  /**
   * The device identity this machine knows this device by, when it is not
   * the device's own: each computer added over SSH (ADR-142) has one of its
   * own, so removing one revokes only that key, and a removed computer can be
   * added again with a fresh one. Read on every attempt.
   */
  identity?: (() => Promise<string>) | null;
};

export type SecureTransportOptions = {
  /** Raw `rein://pair?...` URI from the URL or a QR scan. */
  pairing?: string | null;
  /** Optional relay standby endpoint (`host:port` or `wss://...`). */
  relay?: string | null;
  /** Explicit remote machine, bypassing the local pairing pin. */
  remote?: RemoteTransportConfig | null;
  /**
   * Mints an authenticated `wss://.../relay` URL for a new socket.
   * Throws {@link RelayMintError} to say why it could not.
   */
  mintRelayUrl?: (() => Promise<string | null>) | null;
  /**
   * The account's shared relay sockets (ADR-292), read on every relay dial.
   * `mintRelayUrl` then runs only when a new socket is needed. Without it
   * each relay path opens a socket of its own.
   */
  relaySockets?: (() => RelaySocketPool) | null;
  /**
   * Says whether the remote machine may be dialed at all, before any path is
   * tried. A refusal closes this attempt with `relayHostDisabled` and opens
   * nothing (ADR-057).
   */
  admit?: (() => Promise<boolean>) | null;
  /**
   * Says, once rein-connect's first machine read is in, whether the machine
   * may still be dialed. Runs beside the first dial rather than before it,
   * so a cold start never waits on Connect (ADR-113); a refusal closes the
   * attempt with `relayHostDisabled`, as `admit` would have.
   */
  confirmAdmission?: (() => Promise<boolean>) | null;
};

/**
 * After a resume, how long the path carrying the session has to answer
 * before a replacement is dialed beside it (ADR-113). A healthy LAN or
 * tailnet socket answers sooner; one that died while the app was in the
 * background never does, and gives no close event.
 */
export const RESUME_REPLACEMENT_AFTER_MS = 150;

/**
 * The same wait for a path on the local network, which answers in a few
 * milliseconds: a dead socket there costs about 40 ms plus one connect. A
 * phone whose radio is slow to wake dials one spare socket, which is
 * withdrawn when the old one answers first.
 */
export const RESUME_REPLACEMENT_AFTER_DIRECT_MS = 40;

/**
 * The factories whose `pairing` the decoder refused. A factory is made once
 * per page load and keeps its options for every reconnect, so this is how a
 * refused pairing stays refused until the page reloads, when the forgotten
 * URI is gone too.
 */
const refusedPairings = new WeakSet<SecureTransportOptions>();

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
  if (previous !== null && previous !== next) void leaveReplacedPairing(`paired:${previous}`);
}

/** A direct computer as this device knows it: where it is, its key and its name. */
export type DirectComputer = Pick<PairingPin, "endpoint" | "daemonPublic" | "label">;

function directComputerFrom(raw: string | null): DirectComputer | null {
  if (!raw) return null;
  try {
    const pin = JSON.parse(raw) as Partial<PairingPin>;
    if (typeof pin.daemonPublic !== "string" || !pin.daemonPublic) return null;
    return {
      endpoint: typeof pin.endpoint === "string" ? pin.endpoint : "",
      daemonPublic: pin.daemonPublic,
      label: typeof pin.label === "string" ? pin.label : null,
    };
  } catch {
    return null;
  }
}

/**
 * The direct computer this device uses now, for ADR-230 to name before a link
 * may replace it: a pairing stored but not yet dialed, else one waiting for
 * its first handshake, else the pinned one. Null when there is none. A stored
 * pairing the decoder refuses is never dialed, so it does not count.
 */
export async function directComputerInUse(): Promise<DirectComputer | null> {
  const uri = peekSecret(PAIRING_URI_KEY);
  if (uri) {
    try {
      const pairing = await decodeDirectPairing(uri);
      return {
        endpoint: pairing.endpoint,
        daemonPublic: pairing.daemonPublic,
        label: pairing.label,
      };
    } catch {
      // Refused at dial time too; what was paired before stays in use.
    }
  }
  return directComputerFrom(peekSecret(PENDING_KEY)) ?? directComputerFrom(peekSecret(PIN_KEY));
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
  // What was saved from that daemon goes with it (ADR-094). Another way in takes
  // its place, so the person's words for it stay (ADR-323).
  const pinned = storedPinKey();
  if (pinned !== null) await leaveReplacedPairing(`paired:${pinned}`);
  for (const key of [PIN_KEY, PENDING_KEY, SESSION_KEY, PAIRING_URI_KEY]) {
    await deleteSecret(key);
  }
}

export class SecureTransport implements Transport {
  readonly kind = "websocket" as const;

  private handlers: TransportHandlers | null = null;
  private wasm: WasmSecureTransport | null = null;
  private sockets: Array<PathSocket | null> = [];
  /**
   * The identity of each path's current socket (0: none). Identities come
   * from one counter for the life of this transport, so an event from a
   * socket a re-dial or fresh restart replaced is always recognised as stale.
   */
  private socketIds: number[] = [];
  private socketSerial = 0;
  /** Open timeouts, by socket identity. */
  private openTimers = new Map<number, ReturnType<typeof setTimeout>>();
  private outbound: Array<Uint8Array[]> = [];
  // WASM flushes packets before status changes, including handoff replays.
  // Account for them after the new active path is known.
  private readonly relayWrites = new Map<number, number>();
  private paths: PathConfig[] = [];
  /** Paths the machine stopped advertising; their indexes stay retired. */
  private retired = new Set<number>();
  /** Paths whose socket is gone and that the engine has not re-dialed. */
  private closedPaths = new Set<number>();
  /** Real-time bounds on re-dial of failed LAN and Tailscale standbys. */
  private readonly standbyRetries = new Map<number, { at: number; delay: number }>();
  private timer: ReturnType<typeof setTimeout> | null = null;
  /** The delay the pending tick was set with. */
  private timerDelay = 0;
  /** The `nowMs()` target of the pending engine-deadline timer. */
  private timerDeadline = 0;
  /**
   * The wall-clock time the pending tick is due, or null when the page was
   * hidden as it was set: a browser holds back a hidden page's timers itself.
   */
  private timerDueAt: number | null = null;
  /** When `wasm.tick` last ran, used to enforce `MIN_TICK_GAP_MS`. */
  private lastTickAt = 0;
  /**
   * The engine refused a packet and may have failed its path: the next tick
   * comes within `MIN_TICK_GAP_MS` until one runs, whatever the deadline says
   * in between, so the path is re-dialed promptly.
   */
  private tickSoon = false;
  /** When a frame last went out or came in. */
  private lastTrafficAt = 0;
  private sessionId: string | null = null;
  private established = false;
  private resumeAttempted = false;
  private notifiedClose = false;
  private closedByUs = false;
  private openedOnce = false;
  /** Set synchronously when the engine ends the session; see `onStatus`. */
  private engineClosed = false;
  /**
   * The daemon refused the presented ticket for good (revoked, unsupported
   * version). Only then is the ticket forgotten when the attempt ends; a
   * dropped socket or a transport error leaves it for the next attempt.
   */
  private ticketRefused = false;
  /** The next start ignores the stored ticket and begins a new session. */
  private freshSession = false;
  /** A refused resume restarted this transport once already. */
  private restartedFresh = false;
  /**
   * Why each path could not be used, when it says more than "closed": the
   * host is not on the relay, this device is signed out, rein-connect is
   * unreachable. Cleared when that path's relay socket opens or a session is
   * established; see `closeFailure` for which one is reported.
   */
  private pathFailures: Array<ClientErrorSource | null> = [];
  /** The path carrying the session now, from the engine's status. */
  private activeIndex: number | null = null;
  /** The path that carried the session most recently. */
  private lastActiveIndex: number | null = null;
  private lastStatus: TransportStatus | null = null;
  private stopWatching: (() => void) | null = null;
  /** Relay connection id per path; a new one for every relay socket. */
  private relayConnIds: Array<string | null> = [];
  /**
   * Per path: its relay socket has sent a binary data frame, so it takes
   * ours in binary too (ADR-211). Every new socket starts in JSON.
   */
  private relayBinary: boolean[] = [];
  /** Per-machine resume-ticket key; the local pairing uses the default. */
  private sessionKey: string = SESSION_KEY;
  /** Packets received per path, so a resume can tell whether a path answered. */
  private inbound: number[] = [];
  private readonly authenticatedAt = new Map<number, number>();
  /** The engine's clock, slowed on a relay path over a poor link (ADR-293). */
  private readonly pace = new RelayPace(
    relayLink,
    () => this.activeIndex !== null && !!this.sockets[this.activeIndex]?.siblingBulk,
  );

  /** The time every call into the engine is given. */
  private engineNow(): number {
    return this.pace.now(nowMs());
  }

  /** Path deadlines from rein-transport's EngineConfig, and the longer one a
   * poor relay link gets. Raw socket traffic, including relay presence and
   * failed Noise records, is not proof of life. */
  hasFreshPacket(): boolean {
    const index = this.activeIndex;
    if (index === null || !this.established) return false;
    const at = this.authenticatedAt.get(index);
    if (at === undefined) return false;
    const kind = this.paths[index]?.kind;
    const timeout = kind === "relay" ? this.pace.freshMs : kind === "tailscale" ? 3_000 : 1_500;
    const age = Date.now() - at;
    return age >= 0 && age < timeout;
  }

  /**
   * How much longer than usual an answer may take. A request that ran out of
   * time over a poor relay link would only be asked again behind its own late
   * answer.
   */
  slackMs(): number {
    const relay = this.activeIndex === null ? this.relayOnly : this.isRelay(this.activeIndex);
    return relay && this.pace.needsSlack ? SLOW_LINK_SLACK_MS : 0;
  }

  expectBulk(): (stream: boolean) => void {
    return this.pace.expectBulk();
  }

  lastBulkAt(): number | undefined {
    return this.pace.lastBulkAt;
  }

  /** The replacement timer a resume armed (ADR-113). */
  private resumeTimer: ReturnType<typeof setTimeout> | null = null;
  /**
   * A replacement dialed beside path `of` after a resume. The race ends when
   * the engine settles it: the replacement carries the session (the old path
   * is withdrawn) or it is ready while the old one still does (it answered
   * first; the replacement is withdrawn), or the replacement fails.
   */
  private replacement: { index: number; of: number } | null = null;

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
    this.noteTraffic();
    const bytes =
      typeof data === "string"
        ? textEncoder.encode(data)
        : data instanceof Uint8Array
          ? data
          : new Uint8Array(data);
    const now = this.engineNow();
    this.pace.sent();
    this.wasm.send(bytes, typeof data !== "string", now);
    this.syncEngineTick();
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
    // The probes it sends must be answered within a second or two: tick fast.
    this.noteTraffic();
    this.pace.woke(nowMs());
    try {
      this.wasm.redial_now(this.engineNow());
    } catch (error) {
      this.reportFailure(error);
      return;
    }
    this.syncEngineTick();
  }

  /**
   * The app came back from the background (ADR-113). Like `redialNow`, and
   * if the path carrying the session has not answered within
   * {@link RESUME_REPLACEMENT_AFTER_MS} (sooner on the local network,
   * {@link RESUME_REPLACEMENT_AFTER_DIRECT_MS}; later on a slow relay link,
   * where a live path needs longer to answer), a replacement socket is dialed on
   * the same route beside it. Both belong to the one session: the engine
   * moves it to whichever answers first, unacknowledged frames go with it
   * and the daemon drops any copy delivered twice, and the loser is
   * withdrawn. Nothing reaches `ReinClient`, so its outbox is never replayed.
   */
  resume(): void {
    if (!this.wasm || this.notifiedClose || this.closedByUs) return;
    markResume();
    const active = this.activeIndex;
    const seen = active === null ? 0 : (this.inbound[active] ?? 0);
    this.redialNow();
    // Before a session exists there is nothing to keep: `ReinClient` owns
    // the first connection's retries. A race already running carries on.
    if (active === null || !this.established || this.replacement || this.resumeTimer) return;
    const wait =
      this.paths[active]?.kind === "direct"
        ? RESUME_REPLACEMENT_AFTER_DIRECT_MS
        : this.isRelay(active)
          ? relayLink.wait(1.5, RESUME_REPLACEMENT_AFTER_MS, 2_500, 1_000)
          : RESUME_REPLACEMENT_AFTER_MS;
    this.resumeTimer = setTimeout(() => {
      this.resumeTimer = null;
      this.replaceAfterResume(active, seen);
    }, wait);
  }

  /** Dials a replacement beside path `of`, unless it answered meanwhile. */
  private replaceAfterResume(of: number, seen: number): void {
    if (!this.wasm || this.notifiedClose || this.closedByUs || this.replacement) return;
    // Another path took over, or this one answered: nothing to replace.
    if (this.activeIndex !== of || (this.inbound[of] ?? 0) > seen) return;
    const path = this.paths[of];
    if (!path || this.retired.has(of)) return;
    let index: number;
    try {
      index = this.wasm.add_path(path.kind, path.endpoint);
    } catch {
      return;
    }
    this.registerPath(index, path);
    this.replacement = { index, of };
    // Not on the socket that has just failed to answer.
    this.dial(index, this.sockets[of]);
    this.syncEngineTick();
  }

  /**
   * Settles a resume race from the engine's status, by position: the
   * replacement shares its route's kind and endpoint, so the candidates are
   * matched to live paths in order. Deferred: this runs inside a wasm
   * callback, and withdrawing a path calls back into wasm.
   */
  private settleReplacement(states: ReadonlyArray<string>): void {
    const race = this.replacement;
    if (!race) return;
    // A machine-list refresh withdrew the route: there is no race left.
    if (this.retired.has(race.index) || this.retired.has(race.of)) {
      this.replacement = null;
      return;
    }
    const live = this.livePaths();
    // Positions only name paths when the status lists one candidate per
    // live path; anything else is mid-change, and the next status settles it.
    if (states.length !== live.length) return;
    const stateOf = (index: number) => states[live.indexOf(index)];
    const replacement = stateOf(race.index);
    const old = stateOf(race.of);
    let loser: number | null = null;
    const gone = (state: string | undefined) => state === "failed" || state === "disabled";
    const elsewhere = live.some(
      (index, position) =>
        index !== race.index && index !== race.of && states[position] === "active",
    );
    // The replacement carries the session, or the old path died beside a
    // ready replacement: the old path goes.
    if (replacement === "active" || (replacement === "ready" && gone(old))) loser = race.of;
    // The old path answered first (the engine would have moved a session
    // still waiting on it), the replacement could not connect, or another
    // path took the session: the replacement was only needed beside `of`.
    else if ((replacement === "ready" && old === "active") || gone(replacement) || elsewhere) {
      loser = race.index;
    }
    if (loser === null) return;
    this.replacement = null;
    const withdraw = loser;
    queueMicrotask(() => this.withdrawPath(withdraw));
  }

  /** Stops using path `index` for good: its socket closes, the engine forgets it. */
  private withdrawPath(index: number): void {
    if (!this.wasm || this.notifiedClose || this.closedByUs || this.retired.has(index)) return;
    this.retired.add(index);
    this.standbyRetries.delete(index);
    this.retireSocket(index);
    this.closedPaths.delete(index);
    this.pathFailures[index] = null;
    if (this.lastActiveIndex === index) this.lastActiveIndex = this.activeIndex;
    try {
      this.wasm.remove_path(index, this.engineNow());
    } catch {
      // The engine may already be closed.
    }
    this.syncEngineTick();
  }

  private clearResumeRace(): void {
    if (this.resumeTimer !== null) clearTimeout(this.resumeTimer);
    this.resumeTimer = null;
    this.replacement = null;
  }

  close(): void {
    this.closedByUs = true;
    this.clearResumeRace();
    this.stopTimer();
    this.dropPrefetchedRelay();
    try {
      this.wasm?.close(this.engineNow());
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

  private prefetchedRelayMint: Promise<string | null> | null = null;
  /** The first relay dial's place on a shared socket (ADR-292). */
  private prefetchedRelay: Promise<RelayChannel> | null = null;

  /**
   * Reserve a shared socket or start minting a new URL as soon as the
   * switch allows it. A new proof still needs the wasm core (ADR-178).
   */
  private prefetchRelay(): void {
    const remote = this.options.remote;
    const mint = this.options.mintRelayUrl;
    if (!remote || !mint) return;
    const latest = remote.latestPaths?.() ?? null;
    const candidates = latest && latest.length > 0 ? latest : remote.paths;
    if (!candidates.some((path) => path.kind === "relay")) return;
    // The noop catches keep a failure before `dialRelay` reads it from
    // surfacing as an unhandled rejection.
    if (this.options.relaySockets) {
      this.prefetchedRelay = this.options.relaySockets().join(randomHex(16), mint);
      void this.prefetchedRelay.catch(() => undefined);
    } else {
      this.prefetchedRelayMint = mint();
      void this.prefetchedRelayMint.catch(() => undefined);
    }
  }

  /** Gives back a place on a shared socket that no path took. */
  private dropPrefetchedRelay(): void {
    const prefetched = this.prefetchedRelay;
    this.prefetchedRelay = null;
    void prefetched?.then(
      (channel) => channel.close(),
      () => undefined,
    );
  }

  private async run(): Promise<void> {
    const handlers = this.handlers;
    if (!handlers) return;

    try {
      markColdStart();
      const wasmPromise = loadTransportWasm();
      const admitPromise =
        this.options.remote && this.options.admit && !this.restartedFresh
          ? this.options.admit()
          : Promise.resolve(true);
      const relayPromise = admitPromise.then((admitted) => {
        if (admitted && !this.closedByUs && !this.notifiedClose) this.prefetchRelay();
        return admitted;
      });
      const [, admitted] = await Promise.all([wasmPromise, relayPromise]);
      if (this.closedByUs) return;

      if (this.options.remote && this.options.admit && !this.restartedFresh) {
        if (!admitted) {
          this.finishClose(4403, "This machine is switched off.", true, {
            kind: "relayHostDisabled",
          });
          return;
        }
        // Connect's first answer arrives while the paths are dialed.
        this.confirmInBackground();
      }

      const resolved = await this.resolveConfig();
      // A wake may have replaced this transport while its config was being
      // resolved, or Connect's answer closed it (`confirmInBackground`). A
      // cancelled attempt must not create wasm state, sockets or timers
      // behind the replacement's back.
      if (this.closedByUs || this.notifiedClose) return;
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
      // Keep the ticket this attempt presents: an attempt that ends before
      // its Welcome (a relay restart, a dropped socket) must leave it for the
      // next one. A refusal forgets it explicitly.
      this.persistSession({
        sessionId: this.sessionId ?? resolved.sessionId,
        resumeToken: resolved.resumeToken ?? null,
      });
      this.pinned = resolved.pin;

      wasm.on_packet((index: number, bytes: Uint8Array) => this.onPacket(index, bytes));
      wasm.on_frame((value: string | Uint8Array) => this.onFrame(value));
      wasm.on_status((json: string) => this.onStatus(json));
      wasm.on_ticket((token: string) => this.onTicket(token));
      wasm.on_redial((index: number) => this.onRedial(index));
      wasm.on_closed((reason: string) => this.onEngineClosed(reason));

      this.openSockets();
      // Taken by the relay path just dialed, unless the relay was withdrawn.
      this.dropPrefetchedRelay();
      this.noteTraffic();
      this.syncEngineTick();
      const stopPaths = this.options.remote?.watchPaths?.(() => this.reconcilePaths());
      const stopPresence = onRelayPresence((presence) => {
        if (presence.online) this.hostCameBack(presence.machineId);
      });
      this.stopWatching = () => {
        stopPaths?.();
        stopPresence();
      };
    } catch (error) {
      this.reportFailure(error);
    }
  }

  /**
   * This machine's daemon is on the relay again: a session waiting to re-dial
   * its relay path does so now rather than after its backoff.
   */
  private hostCameBack(machineId: string): void {
    if (machineId !== this.options.remote?.machineId || !this.established) return;
    const waiting = this.livePaths().some(
      (index) => this.isRelay(index) && this.closedPaths.has(index),
    );
    if (waiting) this.redialNow();
  }

  private pinned: PairingPin | null = null;

  /** Whether this attempt presents a remote machine's one-time secret. */
  private pairingWithPsk = false;

  /**
   * Waits for Connect's verdict beside the dial: a machine switched off on
   * another device while this one was closed is left as soon as that is
   * known, the same clean close a refused `admit` gives (ADR-057, ADR-113).
   */
  private confirmInBackground(): void {
    const confirm = this.options.confirmAdmission;
    if (!confirm) return;
    void confirm().then(
      (admitted) => {
        if (admitted || this.closedByUs || this.notifiedClose) return;
        this.finishClose(4403, "This machine is switched off.", true, {
          kind: "relayHostDisabled",
        });
      },
      () => undefined,
    );
  }

  private async resolveConfig(): Promise<ResolvedConfig | null> {
    if (this.options.remote) {
      return this.resolveRemote(this.options.remote);
    }

    const [storedPin, pending] = await Promise.all([
      readJson<PairingPin>(PIN_KEY),
      readJson<PendingPairing>(PENDING_KEY),
    ]);
    let pin = storedPin;
    let psk = pending?.psk;

    // The hosted web app never saves or dials a pairing whose only path is a
    // plain `ws://` socket (ADR-098): what was paired before stays in use.
    const offered =
      this.options.pairing &&
      !hostedRefusesPairing(this.options.pairing) &&
      !refusedPairings.has(this.options)
        ? this.options.pairing
        : null;
    let parsed: DirectPairing | null = null;
    if (offered) {
      try {
        parsed = readDirectPairing(offered);
      } catch (error) {
        // A pairing the decoder refuses can never be used, here or after a
        // reload: forget it and keep what was paired before (a pending
        // pairing, the pin, or nothing). Only the copy this page was given
        // goes; a newer one saved since stays. The hosted web app decoded a
        // link it was opened with already, so one it meets here is what an
        // earlier build saved: it says nothing. Every other build says why,
        // once, and its next attempt dials the previous computer.
        refusedPairings.add(this.options);
        if (peekSecret(PAIRING_URI_KEY) === offered) forgetSecret(PAIRING_URI_KEY);
        if (!isHostedWeb()) {
          throw new ReinRequestError(
            error instanceof Error
              ? clientProto("internal", "invalidPairingCode", { params: { detail: error.message } })
              : clientProto("internal", "invalidPairingCodeBare"),
          );
        }
      }
    }
    if (parsed) {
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

    const [session, identity] = await Promise.all([
      this.freshSession ? Promise.resolve(null) : readJson<StoredSession>(SESSION_KEY),
      ensureDeviceIdentity(),
    ]);
    return {
      identity,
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
   * Nothing here waits on the network: a relay path keeps its label endpoint
   * (what the status bar shows) and its authenticated URL is minted when the
   * socket is dialed, so a reachable LAN path is never held up by a token
   * refresh, and a failed mint only fails the relay path.
   */
  private async resolveRemote(remote: RemoteTransportConfig): Promise<ResolvedConfig | null> {
    // The machine's current candidates, not the ones captured when this
    // transport was built: a fresh restart may come long after.
    const latest = remote.latestPaths?.() ?? null;
    const paths = dedupePaths(latest && latest.length > 0 ? latest : remote.paths);
    if (paths.length === 0) return null;

    this.sessionKey = remote.sessionKey ?? SESSION_KEY;
    const [session, rawPsk, identity] = await Promise.all([
      this.freshSession ? Promise.resolve(null) : readJson<StoredSession>(this.sessionKey),
      remote.pendingPsk ? remote.pendingPsk() : Promise.resolve(null),
      remote.identity ? remote.identity() : ensureDeviceIdentity(),
    ]);
    const psk = rawPsk ?? undefined;
    this.pairingWithPsk = psk !== undefined;
    return {
      identity,
      daemonPublic: remote.daemonPublic,
      psk,
      sessionId: session?.sessionId ?? "00".repeat(16),
      resumeToken: session?.resumeToken ?? undefined,
      paths,
      pin: null,
    };
  }

  // ---------------------------------------------------------------------
  // Socket plumbing
  // ---------------------------------------------------------------------

  /**
   * Opens every path at once. A relay path waits for its URL to be minted
   * (which may refresh a token over the network); a direct or tailnet path
   * never waits for that.
   */
  private openSockets(): void {
    this.closedPaths.clear();
    this.standbyRetries.clear();
    this.sockets = this.paths.map(() => null);
    this.socketIds = this.paths.map(() => 0);
    this.outbound = this.paths.map(() => []);
    this.relayConnIds = this.paths.map(() => null);
    this.relayBinary = this.paths.map(() => false);
    this.pathFailures = this.paths.map(() => null);
    this.inbound = this.paths.map(() => 0);
    for (let index = 0; index < this.paths.length; index += 1) this.dial(index);
  }

  /** An offline relay host may still answer directly or over Tailscale. */
  get relayOnly(): boolean {
    const live = this.livePaths();
    return live.length > 0 && live.every((index) => this.isRelay(index));
  }

  /** The indexes of paths still in use (not withdrawn). */
  private livePaths(): number[] {
    return this.paths.map((_, index) => index).filter((index) => !this.retired.has(index));
  }

  /**
   * Reserves a new socket identity for path `index`, retiring whatever socket
   * it had. Identities are unique for the life of this transport, across
   * re-dials and fresh restarts, so an event from any earlier socket can never
   * be mistaken for one from the current socket.
   */
  private claimSocket(index: number): number {
    this.retireSocket(index);
    this.socketSerial += 1;
    this.socketIds[index] = this.socketSerial;
    this.closedPaths.delete(index);
    this.outbound[index] = [];
    return this.socketSerial;
  }

  /** Closes path `index`'s socket, if any, and forgets its identity. */
  private retireSocket(index: number): void {
    this.authenticatedAt.delete(index);
    const id = this.socketIds[index] ?? 0;
    if (id !== 0) this.clearOpenTimer(id);
    this.socketIds[index] = 0;
    closeSocket(this.sockets[index] ?? null);
    this.sockets[index] = null;
  }

  /**
   * Dials path `index` afresh: mints a relay URL first, if it is a relay that
   * needs one. `avoid` is a socket that stopped answering.
   */
  private dial(index: number, avoid?: PathSocket | null): void {
    const path = this.paths[index];
    if (!path || this.retired.has(index)) return;
    const id = this.claimSocket(index);
    if (path.kind === "relay" && this.options.mintRelayUrl) {
      if (this.options.relaySockets) void this.dialSharedRelay(index, id, avoid);
      else void this.dialRelay(index, id);
      return;
    }
    this.openPath(index, id, path.endpoint);
  }

  /** Takes a place on one of the account's relay sockets (ADR-292). */
  private async dialSharedRelay(
    index: number,
    id: number,
    avoid?: PathSocket | null,
  ): Promise<void> {
    const prefetched = this.prefetchedRelay;
    this.prefetchedRelay = null;
    const mint = this.options.mintRelayUrl;
    const pool = this.options.relaySockets?.();
    if (!mint || !pool) return;
    let channel: RelayChannel | null = null;
    let failure: unknown = null;
    try {
      channel = await (prefetched ?? pool.join(randomHex(16), mint, avoid));
    } catch (error) {
      failure = error;
    }
    if (this.closedByUs || this.notifiedClose || this.socketIds[index] !== id) {
      channel?.close();
      return;
    }
    if (!channel) {
      this.noteMintFailure(index, failure);
      this.pathLost(index, id, "relay URL could not be minted");
      return;
    }
    this.openPath(index, id, this.paths[index]?.endpoint ?? "relay", channel);
  }

  private async dialRelay(index: number, id: number): Promise<void> {
    const url = await this.mintRelay(index);
    if (this.closedByUs || this.notifiedClose || this.socketIds[index] !== id) return;
    if (!url) {
      // Still a path: the engine re-dials it (and mints again) later.
      this.pathLost(index, id, "relay URL could not be minted");
      return;
    }
    this.openPath(index, id, url);
  }

  /** Mints a relay URL, recording why it failed. `null` means no relay now. */
  private async mintRelay(index: number): Promise<string | null> {
    const prefetched = this.prefetchedRelayMint;
    this.prefetchedRelayMint = null;
    const mint = this.options.mintRelayUrl;
    if (!prefetched && !mint) return null;
    try {
      return await (prefetched ?? (mint ? mint() : Promise.resolve(null)));
    } catch (error) {
      this.noteMintFailure(index, error);
      return null;
    }
  }

  private noteMintFailure(index: number, error: unknown): void {
    if (!(error instanceof RelayMintError)) return;
    this.pathFailures[index] =
      error.reason === "signed_out"
        ? { kind: "relaySignedOut", params: { reason: "signed_out" } }
        : { kind: "relayUnreachable", params: { reason: "network" } };
  }

  /** Opens `url`, or uses `shared` in its place, as socket `id` of path `index`. */
  private openPath(index: number, id: number, url: string, shared?: RelayChannel): void {
    const current = () => !this.closedByUs && this.socketIds[index] === id;
    const relay = this.isRelay(index);
    if (relay) {
      this.relayConnIds[index] = shared?.connId ?? randomHex(16);
      this.relayBinary[index] = false;
    }

    // On direct WebSocket paths, piggyback plain `Noise_IK` message 1 in
    // `/secure?hs=<hex>` so the daemon processes it during the HTTP upgrade
    // and emits message 2 in the same flight as `101 Switching Protocols`
    // (−1 full RTT across desktop, phone, and web, ADR-178). On `onopen` we
    // still send the exact same binary frame as a 2.7.0 fallback; newer
    // daemons drop the single byte-identical duplicate.
    // A relay socket asks for binary data frames; an older relay ignores
    // the parameter and keeps JSON (ADR-211).
    let dialUrl = relay ? withBinaryRelayFrames(url) : url;
    let upgradeHandshake: Uint8Array | null = null;
    if (!relay && this.wasm && typeof this.wasm.prepare_upgrade_handshake === "function") {
      try {
        const packet = this.wasm.prepare_upgrade_handshake(index, this.engineNow());
        if (packet.length > 0 && packet.length * 2 <= 4096) {
          upgradeHandshake = packet;
          const sep = url.includes("?") ? "&" : "?";
          dialUrl = `${url}${sep}hs=${bytesToHex(packet)}`;
        }
      } catch {
        // Fall back to starting the handshake in `onopen`.
        upgradeHandshake = null;
      }
    }

    const dialStarted = nowMs();
    const openTimeout = relay && relayLink.weak ? SLOW_OPEN_TIMEOUT_MS : OPEN_TIMEOUT_MS;
    let socket: PathSocket;
    try {
      socket = shared ?? new WebSocket(dialUrl);
    } catch (error) {
      this.handlers?.onError(
        error instanceof Error
          ? { kind: "unreachable", params: { endpoint: url } }
          : { kind: "secureUrlRejected" },
      );
      this.pathLost(index, id, "socket could not be created");
      return;
    }
    socket.binaryType = "arraybuffer";
    this.sockets[index] = socket;
    if (shared) {
      shared.expectingBulk = () =>
        current() && this.activeIndex === index && this.pace.expectingBulk(nowMs());
    }
    this.openTimers.set(
      id,
      setTimeout(() => {
        this.openTimers.delete(id);
        if (!current()) return;
        if (relay) relayLink.noteTrouble();
        // Failing the path wakes the engine, which either selects another
        // path, re-dials it later, or reports the session offline.
        this.pathLost(index, id, "socket did not open in time");
      }, openTimeout),
    );

    socket.onopen = () => {
      if (!current()) return;
      this.clearOpenTimer(id);
      if (relay) {
        // A relay that accepted this socket is reachable and this device is
        // signed in: an older mint or presence failure no longer applies.
        this.pathFailures[index] = null;
        if (nowMs() - dialStarted > LATE_MS) relayLink.noteTrouble();
        // The relay routes by conn_id, so the open frame must precede the
        // first Noise packet on the same socket.
        this.sendRelayOpen(index, socket);
      } else if (this.paths.some((path) => path.kind === "relay")) {
        // An intermediary can accept a WebSocket but never return the
        // handshake. The engine's own timeout can pause behind an upload.
        this.openTimers.set(
          id,
          setTimeout(() => {
            this.openTimers.delete(id);
            if (!current() || this.activeIndex === null || !this.isRelay(this.activeIndex)) return;
            this.pathLost(index, id, "standby handshake timed out");
          }, STANDBY_HANDSHAKE_MS),
        );
      }
      if (upgradeHandshake) {
        // Message 2 can arrive in the same flight as the upgrade, so
        // timing from onopen would give a near-zero sample. Browsers hide
        // TCP/TLS timings. Estimate one RTT from TCP + upgrade (+ TLS 1.3)
        // until the engine has authenticated ping samples.
        const flights = dialUrl.startsWith("wss:") ? 3 : 2;
        const estimate = Math.max(1, Math.round((nowMs() - dialStarted) / flights));
        this.wasm?.seed_path_rtt(index, estimate);
        // Harmless 2.7.0 fallback: an older daemon ignores `?hs=` and expects
        // message 1 as the first binary frame; a newer daemon drops this one
        // duplicate after already sending message 2 behind `101`.
        this.sendPathPacket(index, socket, upgradeHandshake);
      } else {
        try {
          this.wasm?.path_open(index, this.engineNow());
        } catch (error) {
          this.reportFailure(error);
          return;
        }
      }
      // A new path probes and handshakes on the core's tick: tick fast.
      this.noteTraffic();
      this.syncEngineTick();
      const queued = this.outbound[index]?.splice(0) ?? [];
      for (const packet of queued) this.sendPathPacket(index, socket, packet);
    };
    socket.onmessage = (message) => {
      if (!current()) return;
      if (this.isRelay(index)) {
        if (typeof message.data === "string") {
          this.handleRelayEvent(index, id, socket, message.data);
        } else if (message.data instanceof ArrayBuffer) {
          this.handleRelayBinary(index, new Uint8Array(message.data));
        } else if (message.data instanceof Blob) {
          void message.data.arrayBuffer().then((data) => {
            if (current()) this.handleRelayBinary(index, new Uint8Array(data));
          });
        } else {
          this.reportPathError(index, { kind: "relayBinary" });
        }
        return;
      }
      if (typeof message.data === "string") {
        this.reportPathError(index, { kind: "plaintext" });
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
      this.clearOpenTimer(id);
      if (this.isRelay(index) && event.code === RELAY_RESTART_CODE) {
        this.relayRestarting(index, id);
        return;
      }
      this.pathLost(index, id, event.reason || "socket closed");
    };
    // A shared socket may be open already: it reports that from here on.
    shared?.start(() => {
      if (current() && !this.notifiedClose) this.dial(index);
    });
  }

  /**
   * One path's socket is gone. The engine decides what happens next: fail
   * over, re-dial later, or (before a session exists) report offline.
   */
  private pathLost(index: number, id: number, reason: string): void {
    if (this.closedByUs || this.socketIds[index] !== id) return;
    this.retireSocket(index);
    this.closedPaths.add(index);
    if (!this.isRelay(index)) {
      const delay = Math.min(30_000, (this.standbyRetries.get(index)?.delay ?? 1_000) * 2);
      this.standbyRetries.set(index, { at: nowMs() + delay, delay });
    }
    try {
      this.wasm?.path_closed(index, reason, this.engineNow());
    } catch {
      // The engine may already be closed.
    }
    this.syncEngineTick();
    // A saved ticket can get one more dial inside path_closed. Once all
    // paths are gone and no retry was requested, ReinClient takes over.
    const live = this.livePaths();
    if (
      !this.established &&
      !this.notifiedClose &&
      // The engine may have ended the session inside `path_closed` (a
      // silent refusal); its close callback decides how this attempt ends.
      !this.engineClosed &&
      live.length > 0 &&
      live.every((other) => this.closedPaths.has(other))
    ) {
      this.finishClose(
        1011,
        "Every secure path closed.",
        false,
        this.closeFailure() ?? { kind: "allPathsClosed" },
      );
    }
  }

  /**
   * The relay closed this path with 1012: it is restarting and asks to be
   * reconnected to soon (ADR-089). If another path carries the session,
   * nothing shows; the relay is re-dialed after 0–3 s. If no path is usable
   * and other paths are still being dialed, the status says
   * `relay_restarting`. If nothing else is left, the transport closes with
   * 1012 / `relayRestarting`, which the client treats as "reconnect soon,
   * not a failure".
   */
  private relayRestarting(index: number, id: number): void {
    if (this.closedByUs || this.socketIds[index] !== id) return;
    this.retireSocket(index);
    this.closedPaths.add(index);
    try {
      // Fails the path and schedules its re-dial after 0–3 s; the status it
      // emits arrives through `onStatus` before this returns.
      this.wasm?.path_restarting(index, this.engineNow());
    } catch {
      // The engine may already be closed.
    }
    this.syncEngineTick();
    if (this.notifiedClose || this.lastStatus?.active) return;
    // With a session, the engine re-dials the relay in 0–3 s and resumes it:
    // stay open (and keep `ReinClient`'s session) and say why it is degraded.
    // Before a session exists there is nothing to resume; if no other path is
    // still being dialed, hand the attempt back with 1012 so the client
    // reconnects soon without counting a failure.
    if (!this.established) {
      const others = this.livePaths().filter(
        (other) => other !== index && !this.closedPaths.has(other),
      );
      if (others.length === 0) {
        this.finishClose(RELAY_RESTART_CODE, RELAY_RESTARTING, false, {
          kind: "relayRestarting",
        });
        return;
      }
    }
    const base = this.lastStatus;
    const handlers = this.handlers;
    if (!base) return;
    const status: TransportStatus = { ...base, state: "degraded", detail: RELAY_RESTARTING };
    queueMicrotask(() => {
      if (!this.notifiedClose && !this.closedByUs) handlers?.onTransportStatus?.(status);
    });
  }

  /**
   * The engine asked for a fresh socket on path `index`. Deferred: this runs
   * inside a wasm callback, and reporting a synchronous failure back into
   * wasm from here would re-enter it.
   */
  private onRedial(index: number): void {
    if (!this.established) this.closedPaths.delete(index); // Reserve the retry before pathLost returns.
    // The engine and the real-time bound may request the same path on
    // the same tick. Only one socket should be opened for that attempt.
    const retry = this.standbyRetries.get(index);
    if (retry) retry.at = Infinity;
    // Whatever the old socket still had queued belongs to a dead channel.
    this.outbound[index] = [];
    // The re-dialed path's handshake runs on the core's tick: tick fast.
    this.noteTraffic();
    queueMicrotask(() => {
      if (this.closedByUs || this.notifiedClose || !this.wasm) return;
      // A re-dial is a good moment to pick up addresses the machine has
      // started or stopped advertising.
      this.reconcilePaths();
      // A real-time retry can beat the engine to a closed standby. The
      // pending socket will call path_open or fail on its own open timer.
      if (
        retry &&
        this.sockets[index]?.readyState === WebSocket.CONNECTING &&
        this.openTimers.has(this.socketIds[index] ?? 0)
      ) {
        return;
      }
      // If the engine timed out before the browser closed the old
      // WebSocket, the replacement cannot safely reuse that socket.
      this.dial(index, this.sockets[index]);
    });
  }

  /**
   * Makes the running session's paths match the machine's advertised
   * candidates: a withdrawn address leaves the engine, a new one (of any
   * kind, relay included) joins it and is dialed. Relay paths match by kind,
   * the others by endpoint.
   */
  private reconcilePaths(): void {
    const latest = this.options.remote?.latestPaths?.() ?? null;
    // An empty list is a gap in what the machine reported, not an order to
    // drop every route.
    if (!latest || latest.length === 0 || !this.wasm || this.notifiedClose) return;
    const same = (a: PathConfig, b: PathConfig) =>
      a.kind === b.kind && (a.kind === "relay" || a.endpoint === b.endpoint);
    let mutated = false;
    for (const index of this.livePaths()) {
      const path = this.paths[index];
      if (!path || latest.some((candidate) => same(candidate, path))) continue;
      this.retired.add(index);
      this.standbyRetries.delete(index);
      this.retireSocket(index);
      this.closedPaths.delete(index);
      this.pathFailures[index] = null;
      mutated = true;
      try {
        this.wasm.remove_path(index, this.engineNow());
      } catch {
        // The engine may already be closed.
      }
    }
    for (const candidate of latest) {
      const known = this.livePaths().some((index) => {
        const path = this.paths[index];
        return path !== undefined && same(candidate, path);
      });
      if (known || !this.wasm) continue;
      let index: number;
      try {
        index = this.wasm.add_path(candidate.kind, candidate.endpoint);
      } catch {
        continue;
      }
      mutated = true;
      this.registerPath(index, candidate);
      this.dial(index);
    }
    if (mutated) this.syncEngineTick();
  }

  /** Sets up the per-path state of a path the engine just added. */
  private registerPath(index: number, path: PathConfig): void {
    this.paths[index] = { ...path };
    this.sockets[index] = null;
    this.socketIds[index] = 0;
    this.outbound[index] = [];
    this.relayConnIds[index] = null;
    this.relayBinary[index] = false;
    this.pathFailures[index] = null;
    this.inbound[index] = 0;
  }

  private clearOpenTimer(id: number): void {
    const timer = this.openTimers.get(id);
    if (timer) clearTimeout(timer);
    this.openTimers.delete(id);
  }

  private dropSockets(): void {
    this.stopWatching?.();
    this.stopWatching = null;
    for (let index = 0; index < this.paths.length; index += 1) this.retireSocket(index);
    for (const timer of this.openTimers.values()) clearTimeout(timer);
    this.openTimers.clear();
    this.sockets = [];
    this.relayWrites.clear();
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
  private sendPathPacket(index: number, socket: PathSocket, bytes: Uint8Array): void {
    if (!this.isRelay(index)) {
      sendSocket(socket, bytes);
      return;
    }
    const connId = this.relayConnIds[index] ?? "";
    // Binary once the relay has sent us binary, which says it reads it
    // (ADR-211); JSON with a base64 payload otherwise.
    const binary = this.relayBinary[index] ? encodeBinaryRelayData(connId, bytes) : null;
    try {
      const packet =
        binary ??
        JSON.stringify({
          conn_id: connId,
          kind: "data",
          payload: encodeBase64Url(bytes),
        });
      socket.send(packet);
      this.relayWrites.set(index, (this.relayWrites.get(index) ?? 0) + packet.length);
    } catch {
      // A racing close is handled by `onclose`.
    }
  }

  /**
   * One binary message from a relay socket: a `data` frame in binary form
   * (ADR-211). Anything else is reported like any frame the relay garbled.
   */
  private handleRelayBinary(index: number, bytes: Uint8Array): void {
    const frame = decodeBinaryRelayData(bytes);
    if (!frame) {
      this.reportPathError(index, { kind: "relayBinary" });
      return;
    }
    if (frame.connId !== this.relayConnIds[index]) return;
    this.relayBinary[index] = true;
    this.receive(index, frame.payload);
  }

  private sendRelayOpen(index: number, socket: PathSocket): void {
    const machineId = this.options.remote?.machineId ?? "";
    const payload = encodeBase64Url(textEncoder.encode(JSON.stringify({ machine_id: machineId })));
    try {
      socket.send(
        JSON.stringify({ conn_id: this.relayConnIds[index] ?? "", kind: "open", payload }),
      );
    } catch {
      // The socket may have closed immediately; `onclose` will report it.
    }
  }

  /**
   * Reports a path's error to the client, unless another path is carrying
   * the session: a standby's trouble is not the connection's.
   */
  private reportPathError(index: number, error: ClientErrorSource): void {
    if (this.activeIndex !== null && this.activeIndex !== index) return;
    this.handlers?.onError(error);
  }

  private handleRelayEvent(index: number, id: number, socket: PathSocket, text: string): void {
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
      this.reportPathError(index, { kind: "relayNotJson" });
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
        const failure: ClientErrorSource = {
          kind: "relayHostOffline",
          params: { reason: "host_offline" },
        };
        this.pathFailures[index] = failure;
        this.reportPathError(index, failure);
        this.pathLost(index, id, "host offline");
        return;
      }
      this.reportPathError(index, {
        kind: "relayError",
        message: event.error?.hint ?? event.error?.message ?? undefined,
      });
      // An error naming this path's `conn_id` means the relay refused its
      // `open` (busy, conn_id in use, not allowed) or a frame on it (session
      // gone or not this device's, ADR-089); either way the path can't carry
      // the session, so fail it now and let the engine re-dial it. One
      // exception: an older relay (2.1.x) also names the `conn_id` on
      // `relay_backpressure` for a dropped DATA frame on a live session.
      // Treat the advisory alone like an unscoped rate limit. If a sealed
      // record was lost, authentication of the next packet fails and the
      // session resumes on a replacement path.
      const informational = this.established && code === "relay_backpressure";
      if (event.conn_id && event.conn_id === connId && !informational) {
        this.pathLost(index, id, "relay refused the open");
      }
      return;
    }
    if (event.type === "presence") {
      // A daemon of this account came or went; the machine list wants it.
      emitRelayPresence((event as { presence?: unknown }).presence);
      return;
    }
    if (event.type === "machine_renamed") {
      // A computer of this account was renamed (ADR-141).
      emitRelayMachineRenamed((event as { renamed?: unknown }).renamed);
      return;
    }
    if (event.type !== "frame" || !event.frame) return;
    if (event.frame.conn_id && event.frame.conn_id !== connId) return;
    switch (event.frame.kind) {
      case "data": {
        const bytes = decodeBase64Url(event.frame.payload ?? "");
        if (!bytes) {
          this.reportPathError(index, { kind: "relayBadPayload" });
          return;
        }
        this.receive(index, bytes);
        break;
      }
      case "close":
        try {
          socket.close(1000, "relay closed");
        } catch {
          // Already gone.
        }
        this.pathLost(index, id, "relay closed");
        break;
      default:
        // `ping` is a relay keepalive, not a transport event.
        break;
    }
  }

  /**
   * The failure worth naming when the transport gives up: the one recorded
   * for the path that last carried the session, or, when only relay paths
   * exist, the relay's (a failed mint, the host not on the relay). A
   * standby's trouble never explains an outage of another path.
   */
  private closeFailure(): ClientErrorSource | null {
    if (this.lastActiveIndex !== null) return this.pathFailures[this.lastActiveIndex] ?? null;
    const live = this.livePaths();
    if (live.length > 0 && live.every((index) => this.isRelay(index))) {
      for (const index of live) {
        const failure = this.pathFailures[index];
        if (failure) return failure;
      }
    }
    return null;
  }

  private receive(index: number, data: ArrayBuffer | Uint8Array): void {
    this.inbound[index] = (this.inbound[index] ?? 0) + 1;
    const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
    let failed = false;
    try {
      if (!this.wasm) return;
      this.wasm.receive(index, bytes, this.engineNow());
      if (!this.isRelay(index)) this.standbyRetries.delete(index);
      if (this.established && this.activeIndex === index) {
        this.authenticatedAt.set(index, Date.now());
        this.pace.heard(nowMs(), bytes.length);
      }
    } catch (error) {
      // A malformed or unauthenticated packet fails only its own path inside
      // the engine; the session goes on over the others (or a re-dial).
      if (!this.established) this.reportFailure(error);
      failed = true;
    }
    // A path the engine just failed is re-dialed on its next tick, which its
    // deadline may not show yet: tick soon (still at most every 25 ms).
    if (failed && this.established) this.tickSoon = true;
    this.syncEngineTick();
  }

  /** Relay pacing can stop the engine clock during an upload. Keep the
   * engine's ordinary retries, but bound the wait for a closed, faster
   * route in real time without putting a wake deadline on the relay. */
  private nextStandbyRetry(): { index: number; at: number } | undefined {
    if (!this.established || this.activeIndex === null || !this.isRelay(this.activeIndex)) {
      return;
    }
    let first: { index: number; at: number } | undefined;
    for (const [index, { at }] of this.standbyRetries) {
      if (this.closedPaths.has(index) && at < (first?.at ?? Infinity)) first = { index, at };
    }
    return first;
  }

  private tick(): void {
    this.timer = null;
    this.timerDeadline = 0;
    if (!this.wasm) return;
    const slept =
      this.timerDueAt !== null && !pageHidden() && Date.now() - this.timerDueAt > SLEEP_GAP_MS;
    this.timerDueAt = null;
    // Before the engine judges its paths by a silence that was this device's.
    if (slept) this.handlers?.onSlept?.();
    if (!this.wasm || this.notifiedClose || this.closedByUs) return;
    this.dropSilentRelay();
    // Dropping the last path can end the session, and may have set a timer.
    if (!this.wasm || this.notifiedClose || this.closedByUs) return;
    this.lastTickAt = nowMs();
    this.tickSoon = false;
    try {
      this.wasm.tick(this.engineNow());
    } catch (error) {
      this.reportFailure(error);
      return;
    }
    // Closed from inside the tick: the close stopped the timer for good.
    if (!this.wasm || this.notifiedClose || this.closedByUs) return;
    const retry = this.nextStandbyRetry();
    if (retry && retry.at <= this.lastTickAt) this.onRedial(retry.index);
    this.scheduleTick();
  }

  /**
   * Fails the active relay path once it has owed an answer for too long. The
   * engine's own limit runs on its slowed clock, so on a relay path this one
   * decides, in real time.
   */
  private dropSilentRelay(): void {
    const active = this.activeIndex;
    // A core that cannot say what it waits for runs on real time throughout.
    if (active === null || typeof this.wasm?.next_deadline !== "function") return;
    if (!this.pace.gaveUp(nowMs(), this.sockets[active]?.heardAgo)) return;
    this.sockets[active]?.distrust?.();
    this.pathLost(active, this.socketIds[active] ?? 0, "path stopped answering probes");
  }

  /**
   * Sets the next tick: driven by `wasm.next_deadline` when available
   * (ADR-127), otherwise falling back to fast/idle/hidden polling.
   */
  private scheduleTick(): void {
    if (this.wasm && typeof this.wasm.next_deadline === "function") {
      this.syncEngineTick();
      return;
    }
    if (this.timer !== null) return;
    this.timerDelay = nextTickDelay({
      established: this.established,
      sinceTrafficMs: nowMs() - this.lastTrafficAt,
      hidden: pageHidden(),
    });
    this.startTimer(this.timerDelay);
  }

  /**
   * Aligns the browser timer with `wasm.next_deadline(now)` so a quiet tab
   * sleeps until the engine actually has work instead of waking every 250 ms
   * (ADR-127, ADR-132); while anything moves it still ticks every `TICK_MS`. Must only be called outside wasm callbacks so `wasm` is never
   * re-entered recursively.
   */
  private syncEngineTick(): void {
    if (!this.wasm || this.notifiedClose || this.closedByUs) return;
    if (typeof this.wasm.next_deadline !== "function") return;
    const now = nowMs();
    let deadline: number | undefined;
    try {
      deadline = this.wasm.next_deadline(this.engineNow());
    } catch {
      return;
    }
    const active = this.activeIndex;
    const written = active === null ? 0 : (this.relayWrites.get(active) ?? 0);
    this.relayWrites.clear();
    const socket = active === null ? null : this.sockets[active];
    this.pace.settle(now, {
      written,
      deadline,
      aheadMs: socket?.aheadMs ?? 0,
      buffered: socket?.bufferedAmount ?? 0,
      dialing:
        active === null &&
        this.livePaths().some((index) => this.isRelay(index) && !this.closedPaths.has(index)),
    });
    // From here on in real time.
    if (deadline !== undefined) deadline = this.pace.tickAt(deadline, now);
    // Nothing due: still tick now and then, as the native client does
    // (`rein_transport::client`), so a state the engine forgot to schedule
    // cannot leave the session stuck forever.
    if (deadline === undefined) deadline = now + NO_DEADLINE_TICK_MS;
    // While the session is being set up, or frames, wakes and re-dials are
    // moving, it ticks at least as often as it always did: the engine runs
    // races (which wake probe answers first, path switches) on its tick that
    // its deadline does not announce. Only a quiet session sleeps on the
    // deadline alone, which is where the idle wakeups were.
    if (!this.established || now - this.lastTrafficAt < ACTIVE_TICK_WINDOW_MS) {
      deadline = Math.min(deadline, now + TICK_MS);
    }
    const retry = this.nextStandbyRetry();
    if (retry) deadline = Math.min(deadline, retry.at);
    if (this.tickSoon) deadline = Math.min(deadline, now);
    const floor = this.lastTickAt > 0 ? this.lastTickAt + MIN_TICK_GAP_MS : now;
    const target = Math.max(deadline, floor);
    const delay = Math.max(0, Math.ceil(target - now));
    // A tick already due sooner stays: the timer is only ever pulled earlier
    // here, so a stream of packets cannot keep pushing the next tick back.
    // A later deadline just means that tick finds nothing to do.
    if (this.timer !== null && this.timerDeadline <= target + 5) return;
    this.stopTimer();
    this.timerDeadline = target;
    this.timerDelay = delay;
    this.startTimer(delay);
  }

  /** A frame went out or came in: ticks come fast again, from now. */
  private noteTraffic(): void {
    this.lastTrafficAt = nowMs();
    if (!this.wasm || this.notifiedClose || this.closedByUs) return;
    // When deadline-driven, the outer call into wasm invokes `syncEngineTick()`
    // as soon as wasm returns (never re-enter wasm from inside a callback).
    if (typeof this.wasm.next_deadline === "function") return;
    if (this.timer !== null && this.timerDelay <= TICK_MS) return;
    this.stopTimer();
    this.scheduleTick();
  }

  /** The delay of the pending tick, or null with none; for tests. */
  tickDelayForTests(): number | null {
    return this.timer === null ? null : this.timerDelay;
  }

  // ---------------------------------------------------------------------
  // Core callbacks
  // ---------------------------------------------------------------------

  private onFrame(value: string | Uint8Array): void {
    const handlers = this.handlers;
    if (!handlers) return;
    markFrame();
    this.noteTraffic();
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
    const previous = this.activeIndex;
    this.activeIndex = status.active ? this.activeFrom(status) : null;
    if (this.activeIndex !== previous) {
      const relay = this.activeIndex !== null && this.isRelay(this.activeIndex);
      this.pace.activate(relay, nowMs());
    }
    status = this.inRealTime(status);
    this.lastStatus = status;
    if (this.activeIndex !== null) this.lastActiveIndex = this.activeIndex;
    const states = (status.candidates ?? []).map((candidate) => candidate.state);
    // Match by position, as in settleReplacement. A socket opening or
    // receiving the first handshake packet alone cannot prove readiness.
    if (this.openTimers.size) {
      const live = this.livePaths();
      if (states.length === live.length) {
        live.forEach((index, position) => {
          if (states[position] !== "ready" && states[position] !== "active") return;
          if (!this.isRelay(index) && this.sockets[index]?.readyState === WebSocket.OPEN) {
            this.clearOpenTimer(this.socketIds[index] ?? 0);
          }
        });
      }
    }
    this.settleReplacement(states);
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
      this.finishClose(1011, reason, false, this.closeFailure() ?? error);
    });
  }

  /** `status` with the active relay path's round trip in real milliseconds. */
  private inRealTime(status: TransportStatus): TransportStatus {
    const active = status.active;
    if (this.activeIndex === null || !this.isRelay(this.activeIndex)) return status;
    if (active?.rtt_ms == null) return status;
    const rtt_ms = this.pace.realRtt(active.rtt_ms, nowMs());
    return {
      ...status,
      active: { ...active, rtt_ms },
      candidates: (status.candidates ?? []).map((candidate) =>
        candidate.state === "active" ? { ...candidate, rtt_ms } : candidate,
      ),
    };
  }

  /**
   * The live path carrying the session. The engine lists one candidate per
   * live path, in the order they were added, so position names it even when
   * a resume's replacement shares its route; a status that does not line up
   * falls back to matching kind and endpoint.
   */
  private activeFrom(status: TransportStatus): number | null {
    const live = this.livePaths();
    const candidates = status.candidates ?? [];
    if (candidates.length === live.length) {
      const position = candidates.findIndex((candidate) => candidate.state === "active");
      if (position >= 0) return live[position] ?? null;
    }
    return status.active ? this.indexOf(status.active) : null;
  }

  /** The live path a status entry names. */
  private indexOf(path: { kind: string; endpoint: string }): number | null {
    const index = this.livePaths().find((candidate) => {
      const config = this.paths[candidate];
      return config?.kind === path.kind && config.endpoint === path.endpoint;
    });
    return index ?? null;
  }

  private onTicket(token: string): void {
    if (this.notifiedClose) return;
    this.established = true;
    // A session exists: earlier mint or presence trouble is history.
    this.pathFailures = this.pathFailures.map(() => null);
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
    if (this.pairingWithPsk) {
      this.pairingWithPsk = false;
      this.options.remote?.onPaired?.();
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
    if (TICKET_REFUSED_REASONS.has(reason)) this.ticketRefused = true;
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
    queueMicrotask(() =>
      this.finishClose(
        code,
        reason,
        false,
        // Trouble on a path does not explain a revocation away.
        code === 4403 ? undefined : (this.closeFailure() ?? undefined),
      ),
    );
  }

  /** Tears down this attempt quietly and starts a new logical session. */
  private restartFresh(): void {
    if (this.closedByUs || this.notifiedClose) return;
    this.restartedFresh = true;
    this.freshSession = true;
    this.clearResumeRace();
    this.stopTimer();
    this.dropPrefetchedRelay();
    this.dropSockets();
    try {
      this.wasm?.free();
    } catch {
      // Already freed.
    }
    this.wasm = null;
    this.lastTickAt = 0;
    this.tickSoon = false;
    this.engineClosed = false;
    this.established = false;
    this.resumeAttempted = false;
    this.retired.clear();
    this.activeIndex = null;
    this.lastActiveIndex = null;
    this.lastStatus = null;
    this.pace.activate(false, nowMs());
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
    this.clearResumeRace();
    this.stopTimer();
    this.dropPrefetchedRelay();

    // A failed resume must not poison every later attempt: drop the ticket so
    // the next transport starts a fresh logical session. A first handshake
    // that never authenticated keeps the pending PSK for a retry or re-pair.
    // Forget the ticket only when the daemon refused it. A dropped socket,
    // a relay restart or a transport error is not a refusal: the daemon may
    // still hold the session for its resume grace, so the next attempt should
    // present it again. (An expired session forgets it in `onEngineClosed`.)
    if (!this.established && this.resumeAttempted && this.ticketRefused) {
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

  private startTimer(delay: number): void {
    this.timerDueAt = pageHidden() ? null : Date.now() + delay;
    this.timer = setTimeout(() => this.tick(), delay);
  }

  private stopTimer(): void {
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    this.timerDeadline = 0;
  }

  private persistSession(session: StoredSession): void {
    if (this.options.remote?.keepTicket?.() === false) return;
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
  pin: PairingPin | null;
};

/** Copies `paths`, keeping the first of each endpoint (and one relay). */
function dedupePaths(paths: readonly PathConfig[]): PathConfig[] {
  const seen = new Set<string>();
  const unique: PathConfig[] = [];
  for (const path of paths) {
    const key = path.kind === "relay" ? "relay" : `${path.kind} ${path.endpoint}`;
    if (seen.has(key)) continue;
    seen.add(key);
    unique.push({ ...path });
  }
  return unique;
}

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

/**
 * Maps an engine close reason to a WebSocket close code.
 *
 * `ReinClient` treats 4401 and 4403 as fatal, so a stale resume token or a
 * stale one-time PSK must not immediately become fatal while a fresh session
 * can still be attempted. Neither deletes anything: a refusal comes before
 * the encryption, so it proves nothing (`keptDataAccess`).
 *
 * "handshake failed" is a failed connection, tried again: the daemon also
 * answers it when several opens of one device are pending at once. So is every
 * reason this engine does not know, such as a newer daemon's `Busy`.
 */
function closeCodeFor(
  reason: string,
  established: boolean,
  resumeAttempted: boolean,
  pendingPairing: boolean,
): number {
  const text = reason.toLowerCase();
  if (text.includes("revoked")) return 4403;
  if (text.includes("unsupported")) return 4402;
  if (text.includes("not paired")) {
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

function sendSocket(socket: PathSocket, bytes: Uint8Array): void {
  try {
    socket.send(bytes);
  } catch {
    // A racing close is handled by `onclose`; the session retransmits if a
    // standby path is still alive.
  }
}

function closeSocket(socket: PathSocket | null): void {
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
    // Strict: a key the keystore could not read right now is not a missing
    // key. Making a new one would make this a new device on rein-connect
    // and sign it out (ADR-100); the caller fails and tries again instead.
    const existing = await getSecretStrict(IDENTITY_KEY);
    if (existing) return existing;
    const identity = generate_identity();
    await setSecret(IDENTITY_KEY, identity);
    return identity;
  });
}

/**
 * An identity kept under `key`, apart from the device's own: a computer added
 * over SSH knows this device by one of its own (ADR-142). Made on first use.
 *
 * A kept identity that cannot be read throws, never reads as none. A new one
 * goes to `beforeFirstUse` before it is kept or returned, so a caller can
 * write it down durably first (the SSH key ledger); when that throws, the new
 * identity is dropped unused and the error goes to the caller.
 */
export function ensureNamedIdentity(
  key: string,
  beforeFirstUse?: (identity: string) => Promise<void>,
): Promise<string> {
  if (key === IDENTITY_KEY) return ensureDeviceIdentity();
  return withIdentityLock(async () => {
    const existing = await getSecretStrict(key);
    if (existing) return existing;
    await loadTransportWasm();
    const identity = generate_identity();
    await beforeFirstUse?.(identity);
    await setSecret(key, identity);
    return identity;
  });
}

/**
 * The identity kept under `key` now, or null when none was ever kept; never
 * makes one. Throws when the store cannot answer, so "unreadable" is never
 * taken for "none".
 */
export function keptNamedIdentity(key: string): Promise<string | null> {
  return withIdentityLock(() => getSecretStrict(key));
}

/** Forgets an identity {@link ensureNamedIdentity} made; the next use makes a new one. */
export function forgetNamedIdentity(key: string): Promise<void> {
  if (key === IDENTITY_KEY) return Promise.resolve();
  return withIdentityLock(async () => {
    await deleteSecret(key);
  });
}

/** Where a connect-selected machine keeps its resume ticket. */
export function remoteSessionKey(machineId: string): string {
  return `${SESSION_KEY}.${machineId}`;
}

/**
 * The short-lived sessions this device opens to a machine beside the app's
 * own (ADR-095): a probe of its version, an update it follows, and its
 * providers while Settings → Providers is open (ADR-138).
 */
export const SIDE_SESSION_PURPOSES = ["probe", "update", "providers"] as const;
export type SideSessionPurpose = (typeof SIDE_SESSION_PURPOSES)[number];

/**
 * Where a side session keeps its resume ticket: apart from the app's own
 * session to the same machine, which resuming it would take over.
 */
export function sideSessionKey(machineId: string, purpose: SideSessionPurpose): string {
  return `${remoteSessionKey(machineId)}.${purpose}`;
}

/** Every resume ticket this device keeps for a connect machine. */
export function machineSessionKeys(machineId: string): string[] {
  return [
    remoteSessionKey(machineId),
    ...SIDE_SESSION_PURPOSES.map((purpose) => sideSessionKey(machineId, purpose)),
  ];
}

/**
 * Forgets every resume ticket of `machineIds`, side sessions included, when
 * the identity they were issued to or the account that reached them goes.
 */
export function forgetMachineSessions(machineIds: readonly string[]): void {
  for (const machineId of machineIds) {
    for (const key of machineSessionKeys(machineId)) forgetSecret(key);
  }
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
 * connect machines whose tickets to drop, the side sessions' included; a
 * ticket missed here still clears itself after one failed resume.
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
    forgetMachineSessions(machineIds);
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

function bytesToHex(bytes: Uint8Array): string {
  let out = "";
  for (const byte of bytes) {
    out += byte.toString(16).padStart(2, "0");
  }
  return out;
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
