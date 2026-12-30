import type { ProtoError } from "@/gen";

import { clientSource } from "./errors";
import type { ConnectionSnapshot } from "./types";

/**
 * Why the app cannot reach its computer, as T3 Code's connection model names
 * it (ADR-092): a reason, whether the app keeps trying on its own
 * (`transient`) or needs the person (`blocked`), and the hop where the link
 * broke.
 *
 * The model is pure: the shell reads the client's snapshot, this device's
 * network state and what rein-connect last said about the computer, and the
 * banner and the phone inbox word the result.
 */
export type ConnectionReason =
  /** This device has no network. */
  | "network"
  /** rein-connect does not answer. */
  | "relay_unavailable"
  /** rein-connect closed with 1012 for a restart; the app is back in seconds. */
  | "relay_restarting"
  /** rein-connect says the computer's daemon is not connected. */
  | "host_offline"
  /** Nothing answers on any path, and nothing narrows it down further. */
  | "host_unreachable"
  /** The computer is switched off for the account (ADR-057). */
  | "host_disabled"
  /** This device is signed out of rein-connect, or was removed from it. */
  | "signed_out"
  /** The daemon refused this device's credential. */
  | "auth_expired"
  /** The daemon has not admitted this device yet. */
  | "approval_pending"
  /** The daemon and this app do not speak a common protocol. */
  | "unsupported_version";

export type ConnectionSeverity = "transient" | "blocked";

/** The hops between this app and its daemon, in order. */
export type ConnectionHop = "device" | "relay" | "host";

export type ConnectionHopResult = "ok" | "failed" | "unchecked";

export type ConnectionProblem = {
  reason: ConnectionReason;
  severity: ConnectionSeverity;
  hop: ConnectionHop;
  /** Whether the way to the computer goes through rein-connect. */
  route: "relay" | "direct";
  /** Each hop on the route, with what is known about it. */
  hops: Array<{ hop: ConnectionHop; result: ConnectionHopResult }>;
  /** When rein-connect last saw the computer, for "offline since". */
  offlineSince: number | null;
  /** The last failure the client recorded, worded where it is shown. */
  error: ProtoError | null;
  attempt: number;
  /** The client is still trying on its own (not stopped, not given up). */
  retrying: boolean;
  nextRetryAt: number | null;
  /** When the link went down; null while the first connect is still under way. */
  downSince: number | null;
};

/** What rein-connect and this device's account say about the active computer. */
export type RemoteConnectionFacts = {
  /** Whether the transport may use the relay to reach it. */
  viaRelay: boolean;
  /** `false` once the account is known to be signed out; `null` while loading. */
  signedIn: boolean | null;
  /** This device was removed from the account elsewhere. */
  deviceRemoved: boolean;
  /** Relay presence: `null` when rein-connect has not said. */
  hostOnline: boolean | null;
  /** When rein-connect last saw the computer (ms), if it says. */
  hostLastSeenAt: number | null;
  /** Whether the last rein-connect request got an answer; `null` before one. */
  relayReachable: boolean | null;
  /** The person confirmed the code and the host has not admitted this device. */
  approvalPending: boolean;
};

export type ConnectionInput = {
  snapshot: ConnectionSnapshot;
  /** `navigator.onLine`: false only when this device knows it has no network. */
  deviceOnline: boolean;
  /** Facts about a rein-connect computer; null for a local or paired daemon. */
  remote: RemoteConnectionFacts | null;
};

/** The relay's "service restart" close (contract with rein-connect, ADR-089). */
export const RELAY_RESTART_CLOSE = 1012;
/** The daemon and this app share no protocol version (secure transport). */
export const UNSUPPORTED_CLOSE = 4402;

/**
 * Client error kinds that name the failing hop. The relay kinds are this
 * client's own; `relaySignedOut`, `relayHostOffline` and `relayUnreachable`
 * are the typed relay-URL failures the secure transport reports (ADR-091),
 * also readable from their `reason` param.
 */
const RELAY_KINDS = new Set(["relayError", "relayNotJson", "relayBadPayload", "relayBinary"]);
const SIGNED_OUT_KINDS = new Set(["relaySignedOut"]);
const RELAY_DOWN_KINDS = new Set(["relayUnreachable"]);
const HOST_OFFLINE_KINDS = new Set(["relayHostOffline"]);
const AUTH_KINDS = new Set(["unauthorized", "forbidden"]);

const BLOCKED: ReadonlySet<ConnectionReason> = new Set([
  "host_disabled",
  "signed_out",
  "auth_expired",
  "unsupported_version",
]);

function errorKind(error: ProtoError | null): string | null {
  return error ? (clientSource(error)?.kind ?? null) : null;
}

/**
 * Whether the computer refuses this device now, so nothing of it is shown. A
 * computer switched off for the account closes with the same code and says so
 * by its kind; nothing about this device changed then. This may still pass (a
 * daemon also answers "not paired" while its own list of devices is not
 * complete), so it deletes nothing: {@link deviceRevoked} does.
 */
export function deviceRefused(
  link: Pick<ConnectionSnapshot, "status" | "error"> | undefined,
): boolean {
  const code = link?.status === "offline" ? link.error?.code : undefined;
  return (
    (code === "unauthorized" || code === "forbidden") &&
    errorKind(link?.error ?? null) !== "relayHostDisabled"
  );
}

/**
 * Whether the computer said outright that this device was revoked: the only
 * refusal that deletes what is saved of it (ADR-297). The transport closes
 * with 4403 for that answer alone (`closeCodeFor` in `secure.ts`).
 */
export function deviceRevoked(
  link: Pick<ConnectionSnapshot, "status" | "error"> | undefined,
): boolean {
  return (
    link?.status === "offline" &&
    link.error?.code === "forbidden" &&
    errorKind(link.error) === "forbidden"
  );
}

/** The typed relay reason a transport error carries, if any. */
function errorReason(error: ProtoError | null): string | null {
  const reason = error ? clientSource(error)?.params?.reason : undefined;
  return typeof reason === "string" ? reason : null;
}

/**
 * Whether rein-connect's presence answer can be trusted now: not when the
 * last read of it got no answer (the presence is from before that).
 */
function presenceIsCurrent(remote: RemoteConnectionFacts | null): boolean {
  return remote !== null && remote.relayReachable !== false;
}

/**
 * Whether rein-connect is restarting (ADR-089): the relay closed with 1012 or
 * `relay_restarting`, the transport closed with kind `relayRestarting`, or a
 * transport that keeps its session reports `degraded` with that detail while
 * it re-dials (contract with ADR-091).
 */
function mentionsRestart(snapshot: ConnectionSnapshot): boolean {
  if (snapshot.lastClose?.code === RELAY_RESTART_CLOSE) return true;
  if (errorKind(snapshot.error) === "relayRestarting") return true;
  // A transport's detail counts only while it is actually degraded.
  if (snapshot.status === "degraded" && snapshot.transportDetail === "relay_restarting") {
    return true;
  }
  const texts = [snapshot.lastClose?.reason, snapshot.error?.message];
  return texts.some((text) => typeof text === "string" && text.includes("relay_restarting"));
}

function locate(input: ConnectionInput): { reason: ConnectionReason; hop: ConnectionHop } | null {
  const { snapshot, remote } = input;
  const kind = errorKind(snapshot.error);
  const reason = errorReason(snapshot.error);
  const code = snapshot.error?.code ?? null;

  if (!input.deviceOnline) return { reason: "network", hop: "device" };
  if (
    snapshot.lastClose?.code === UNSUPPORTED_CLOSE ||
    kind === "unsupportedVersion" ||
    (code === "unsupported" && kind === null)
  ) {
    return { reason: "unsupported_version", hop: "host" };
  }
  if (remote && (remote.deviceRemoved || remote.signedIn === false)) {
    return { reason: "signed_out", hop: "relay" };
  }
  if ((kind !== null && SIGNED_OUT_KINDS.has(kind)) || reason === "signed_out") {
    return { reason: "signed_out", hop: "relay" };
  }
  // A typed kind says more than the bare code it travels with: a switched-off
  // computer refuses with 4403 / `forbidden` but is not a refused credential.
  if (kind === "relayHostDisabled") return { reason: "host_disabled", hop: "host" };
  if ((kind !== null && AUTH_KINDS.has(kind)) || code === "unauthorized" || code === "forbidden") {
    return { reason: "auth_expired", hop: "host" };
  }
  if (remote?.approvalPending) return { reason: "approval_pending", hop: "host" };

  // The first handshake is shown by the skeleton screens until something
  // actually fails.
  // A connect after a drop (a manual Retry) is not one: the link has been
  // down since `downSince`, and the last reason stands while it retries.
  if (
    snapshot.status === "connecting" &&
    (snapshot.downSince ?? null) === null &&
    snapshot.error === null
  ) {
    return null;
  }

  if (mentionsRestart(snapshot)) return { reason: "relay_restarting", hop: "relay" };

  // Current evidence beats cached presence. A failure the transport reports
  // now, or a machine read that just got no answer from rein-connect, says
  // more than an online/offline answer from an earlier read.
  if ((kind !== null && HOST_OFFLINE_KINDS.has(kind)) || reason === "host_offline") {
    return { reason: "host_offline", hop: "host" };
  }
  if (remote?.viaRelay) {
    const relayFailsNow =
      reason === "network" ||
      (kind !== null && (RELAY_KINDS.has(kind) || RELAY_DOWN_KINDS.has(kind)));
    if (relayFailsNow || remote.relayReachable === false) {
      return { reason: "relay_unavailable", hop: "relay" };
    }
  }
  if (presenceIsCurrent(remote) && remote?.hostOnline === false) {
    return { reason: "host_offline", hop: "host" };
  }
  return { reason: "host_unreachable", hop: "host" };
}

/**
 * What is wrong with the connection, or null when nothing is.
 *
 * `online` is never a problem. A first connect that has not failed yet is
 * not one either: the skeleton screens stand for it. Everything else names a
 * reason, even while the client is still retrying.
 */
export function diagnoseConnection(input: ConnectionInput): ConnectionProblem | null {
  const { snapshot, remote } = input;
  if (snapshot.status === "online") return null;
  const located = locate(input);
  if (located === null) return null;

  const route: "relay" | "direct" = remote?.viaRelay ? "relay" : "direct";
  const order: ConnectionHop[] =
    route === "relay" ? ["device", "relay", "host"] : ["device", "host"];
  // A relay failure on a computer with no relay path still reads as the
  // computer's: there is no relay hop to blame.
  const hop = order.includes(located.hop) ? located.hop : "host";
  const failedAt = order.indexOf(hop);
  // A hop before the failure is marked reached only on current evidence:
  // rein-connect answered, or presence from a read that has not since failed.
  const relayAnswered =
    remote?.relayReachable === true || (presenceIsCurrent(remote) && remote?.hostOnline != null);
  const hops = order.map((each, index) => ({
    hop: each,
    result:
      index === failedAt
        ? ("failed" as const)
        : index < failedAt && (each === "device" || relayAnswered)
          ? ("ok" as const)
          : ("unchecked" as const),
  }));

  return {
    reason: located.reason,
    severity: BLOCKED.has(located.reason) ? "blocked" : "transient",
    hop,
    route,
    hops,
    offlineSince: located.reason === "host_offline" ? (remote?.hostLastSeenAt ?? null) : null,
    error: snapshot.error,
    attempt: snapshot.attempt,
    retrying: snapshot.status === "degraded" || snapshot.status === "connecting",
    nextRetryAt: snapshot.nextRetryAt ?? null,
    downSince: snapshot.downSince ?? null,
  };
}

/**
 * How long a problem waits before it is shown, so a blip that heals within a
 * second never flashes a banner. A relay restart is expected to heal within a
 * few seconds, so it waits longer; a problem the person must fix, a device
 * with no network, or a client that stopped retrying shows at once.
 */
export function problemDelayMs(problem: ConnectionProblem): number {
  if (problem.severity === "blocked" || problem.reason === "network") return 0;
  // A client that stopped retrying will not heal on its own.
  if (!problem.retrying) return 0;
  if (problem.reason === "approval_pending") return 0;
  if (problem.reason === "relay_restarting") return 4_000;
  return 1_000;
}

/**
 * Whether a problem waits on the person rather than on time: a blocked
 * reason, a device its computer has not let in yet, or a client that stopped
 * retrying (only a Retry brings it back).
 */
export function problemNeedsPerson(problem: ConnectionProblem): boolean {
  return (
    problem.severity === "blocked" || problem.reason === "approval_pending" || !problem.retrying
  );
}

/** The one action the shell offers for a problem, if there is one. */
export type ConnectionAction = "retry" | "signIn" | "settings" | null;

export function problemAction(problem: ConnectionProblem): ConnectionAction {
  switch (problem.reason) {
    // Nothing to retry until the network is back; the client retries then.
    case "network":
      return null;
    case "signed_out":
      return "signIn";
    case "auth_expired":
    case "host_disabled":
      return "settings";
    default:
      return "retry";
  }
}
