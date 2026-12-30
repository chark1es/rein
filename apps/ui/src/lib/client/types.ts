import type {
  DeviceInfo,
  Event,
  HostId,
  HostLoad,
  HostSummary,
  MachineAppearance,
  ManagedPolicySummary,
  ProtoError,
  SelfUpdate,
  ServerFrame,
  Topic,
  TransportStatus,
} from "@/gen";
import type { ClientErrorSource } from "./errors";

/**
 * Connection state shown by the status bar and the offline banner.
 *
 * `connecting` — first handshake, no projection yet.
 * `online`     — hello completed; events are flowing.
 * `degraded`   — the socket dropped and the client is reconnecting while it
 *                renders the cached projection. It keeps retrying at the
 *                capped interval until the socket returns.
 * `offline`    — the connection was stopped, retries were explicitly disabled,
 *                or auth failed.
 */
export type ConnectionStatus = "connecting" | "online" | "degraded" | "offline";

export type ConnectionSnapshot = {
  status: ConnectionStatus;
  /** Consecutive failed connection attempts; 0 while online. */
  attempt: number;
  /** Transport label for the status bar ("direct", "relay", "mock"). */
  transport: string;
  /** Wall-clock milliseconds of the last successful hello. */
  lastConnectedAt: number | null;
  /** Wall-clock milliseconds of the last frame of any kind. */
  lastEventAt: number | null;
  /** Round-trip time from the most recent liveness probe, if measured. */
  latencyMs: number | null;
  /** Last transport or protocol failure; cleared by a successful hello. */
  error: ProtoError | null;
  /**
   * When the link last went down (ms), kept until the next successful hello.
   * Null while online and during a first connect that has not failed yet.
   */
  downSince?: number | null;
  /** When the next reconnect attempt is due (ms), while one is scheduled. */
  nextRetryAt?: number | null;
  /** The last socket close, for the connection details (relay 1012 etc.). */
  lastClose?: { code: number; reason: string } | null;
  /**
   * Why the transport says it is degraded while it keeps its session
   * (`transport_status.detail`, e.g. `relay_restarting`); null otherwise.
   */
  transportDetail?: string | null;
};

export type ReadyInfo = {
  reconnected: boolean;
  hosts: HostSummary[];
  /** Host id of the daemon's own machine, for host-scoped requests. */
  localHostId: HostId;
  /**
   * The daemon machine's IANA time zone, from its `hello`.
   *
   * A scheduled task defaults to this zone so a floating time means the
   * daemon's wall clock, not this device's.
   */
  daemonTimezone: string;
  /**
   * The thread-lifecycle model the daemon speaks, from its `hello`: `1` for
   * the old three tabs (and an older daemon that omits it), `2` for stored
   * settlement, pins, order keys and visits (ADR-056).
   */
  threadLifecycle: number;
  /**
   * Whether turns running when this daemon restarts continue afterwards
   * (ADR-117), from its `hello`: its **Continue threads after restarts**
   * setting. `null` (or absent) from an older daemon, whose turns stop with
   * it and which cannot answer `continue_thread`.
   */
  continueAfterRestart?: boolean | null;
  /**
   * This machine's Thread groups switch (ADR-145), from its `hello`. `null`
   * (or absent) from an older daemon, whose threads cannot be in a group.
   */
  threadGroups?: boolean | null;
  /** Whether an ungroup can name the threads it is for (`hello.ungroup_members`). */
  ungroupMembers?: boolean;
  threadMoves?: boolean | null;
  /**
   * Saved threads the daemon could not read (ADR-302), from its `hello`. `null`
   * (or absent) when this connection may not see them, or from an older daemon.
   */
  damagedThreads?: number | null;
  /**
   * Whether the machine is usually on (ADR-115), from its `hello`: `false`
   * for one that is often offline (a laptop that sleeps), `null` while the
   * daemon has not measured two days yet or is older than the field.
   */
  alwaysOn?: boolean | null;
  /**
   * The name the computer goes by on every device (ADR-141), from its
   * `hello`: the one a person gave it, or else its host name. `null` from a
   * daemon older than the name, which can't be renamed through it.
   */
  computerName?: string | null;
  /** The administrator's policy the computer runs under; `null` when nobody manages it. */
  managedPolicy?: ManagedPolicySummary | null;
  /**
   * Whether the daemon stores a computer colour (ADR-150), from its
   * `hello`; `false` for an older daemon, which must be updated first.
   */
  machineAppearance?: boolean;
  /** The computer's colour, from its `hello` or a later push. */
  appearance?: MachineAppearance;
  serverVersion: string;
  /**
   * How another rein can update this daemon's machine, and whether this
   * connection may ask (ADR-095). `null` for an older daemon, which cannot
   * be updated from elsewhere.
   */
  selfUpdate: SelfUpdate | null;
  /**
   * The machine's load warnings (ADR-140): its `hello`'s, or a newer
   * `host_load_changed` that came before this ready. `null` from an older
   * daemon, which reports none and cannot force-stop an agent.
   */
  hostLoad?: HostLoad | null;
  deviceId: string;
  /**
   * The connect machine the daemon owns, when it is signed in.
   *
   * `hello` reports it from the daemon's own session, so a direct socket can
   * name the machine it reached without consulting this device's account row.
   * `null` for a signed-out daemon or an older daemon that omits the field.
   */
  daemonMachineId: string | null;
  /**
   * The daemon's journal id from its `hello` (ADR-094): saved threads are
   * keyed by it. `null` from an older daemon.
   */
  journalId: string | null;
  /**
   * The daemon skipped the gap instead of replaying it (too long, or a cursor
   * from another journal), or this client found the journal changed. Nothing
   * between the old cursor and now was delivered: the thread list and every
   * open thread must be reloaded rather than caught up from events.
   */
  snapshotRequired: boolean;
  /**
   * With `snapshotRequired`: the daemon's journal ends before this device's cursor, so
   * what was read after that end is not in it any more (a restored backup).
   */
  historyReplaced?: boolean;
  /**
   * The cursor this socket's subscribe resumed from, which the daemon
   * accepted on `journalId` and replayed after; null when it started at the
   * live edge, skipped the gap or did not answer. A transcript is only
   * extended from a cursor at or below this one (ADR-094).
   */
  resumedFrom: number | null;
  /**
   * The threads this socket's subscribe named as followed (ADR-114), sorted:
   * the daemon replayed and goes on streaming their transcript detail only.
   * `null` when none was named (an older daemon, or no provider), so the
   * connection follows every thread.
   */
  followedThreads: string[] | null;
  /**
   * A random id the daemon chose when it started (`hello.daemon_boot_id`,
   * ADR-114). A list read under another one may be stale, since a restart
   * re-reads thread fields without journaling them. `null` from an older
   * daemon.
   */
  daemonBootId: string | null;
};

/**
 * A cursor saved by an earlier run (ADR-094): the first subscribe resumes
 * from `seq` instead of the live edge, but only on the journal it came from.
 * `bootId` is the daemon run that issued it, where that was saved (ADR-325).
 */
export type CursorSeed = { journalId: string; seq: number; bootId?: string };

export type EventEnvelope = {
  seq: number;
  event: Event;
  /**
   * True when this envelope is at or below the replay boundary the daemon
   * named in its subscribe answer. Replayed events are history: the projection
   * still applies them, but anything that responds to "news" (OS
   * notifications) must stay quiet. A live event that arrived while the
   * subscribe was in flight is above the boundary and is not tagged.
   */
  replayed?: boolean;
};

export type TransportHandlers = {
  onOpen: () => void;
  onMessage: (data: string) => void;
  /** One binary WebSocket message; the header is decoded by the feature using it. */
  onBinary?: (data: ArrayBuffer) => void;
  /**
   * The transport closed. `error` is set when the transport knows why in
   * words the client owns (`shell:errors.*`), so requests that were waiting
   * on it fail with that kind rather than the raw `reason`.
   */
  onClose: (frame: {
    code: number;
    reason: string;
    wasClean: boolean;
    error?: ClientErrorSource;
  }) => void;
  /** A transport failure, as a kind the client words (`shell:errors.*`). */
  onError: (failure: ClientErrorSource) => void;
  /**
   * Multipath state from the secure transport. Optional so the plain
   * WebSocket and mock transports stay unchanged.
   */
  onTransportStatus?: (status: TransportStatus) => void;
  /**
   * This device slept: a timer of the transport ran far later than it was set
   * for, by the wall clock, on a page in view (ADR-297). The sockets may be
   * dead without a close, as after a trip to the background.
   */
  onSlept?: () => void;
};

/** One socket attempt. Reconnection is owned by `ReinClient`, not the transport. */
export interface Transport {
  readonly kind: "websocket" | "mock";
  connect: (handlers: TransportHandlers) => void;
  send: (data: string | ArrayBuffer | Uint8Array) => void;
  close: () => void;
  /**
   * Checks the connection now, without closing it: live paths are probed and
   * failed ones re-dialed at once. Call it on wake, foreground or a network
   * change. Only the secure transport has it; others reconnect instead.
   */
  redialNow?: () => void;
  /**
   * Like `redialNow`, for an app back from the background, where the socket
   * in use may have died without a close: when it has not answered within
   * 150 ms (40 ms on the local network) a replacement is dialed beside it on
   * the same route, and whichever answers first carries the session (ADR-113).
   * On a slow relay link the wait is longer (ADR-293).
   */
  resume?: () => void;
  /** Extra time an answer may take on the link in use; 0 on a good one (ADR-293). */
  slackMs?: () => number;
  /** Reserve time for the first large record until the reply or a stream handoff. */
  expectBulk?: () => (stream: boolean) => void;
  /** Wall-clock time of the last authenticated bulk record on this relay path. */
  lastBulkAt?: () => number | undefined;
}

export type TransportContext = {
  url: string;
  token: string | null;
  attempt: number;
};

export type TransportFactory = (context: TransportContext) => Transport;

export type ClientOptions = {
  url?: string;
  token?: string | null;
  device?: DeviceInfo;
  transportFactory?: TransportFactory;
  /** Human label for the status bar. */
  transportLabel?: string;
  /**
   * Whether `localhost` here reaches the daemon's own `localhost` (ADR-205).
   * Defaults to whether the daemon is on this computer; a WSL distro under
   * NAT networking is on this computer but has a loopback of its own.
   */
  sharesLoopback?: boolean;
  requestTimeoutMs?: number;
  /**
   * The event topics every subscribe asks for; every topic by default. A
   * session that only follows a machine's updates and harnesses asks for
   * `hosts`, so no thread traffic crosses the relay for it (ADR-138).
   */
  topics?: Topic[];
  reconnect?: {
    /**
     * The wait before the first retry after a drop. Defaults to 25 ms, or
     * `baseMs` when that is shorter.
     */
    firstMs?: number;
    /** Second retry delay; doubles on each consecutive failure after it. */
    baseMs?: number;
    /** Capped retry interval, kept for as long as the socket stays down. */
    maxMs?: number;
    /** Fraction of the delay added or removed at random. */
    jitter?: number;
    /**
     * Fast exponential attempts before settling at `maxMs`; `0` disables
     * retries entirely for deterministic offline scenarios.
     */
    maxAttempts?: number;
  };
};

export type RequestBody<_T> = ServerFrame extends never ? never : never;

export type { DeviceInfo, Event, HostSummary, ProtoError, ServerFrame };
