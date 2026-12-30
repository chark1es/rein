/**
 * Sessions to the machines being probed or updated (ADR-095).
 *
 * Every probe and every update gets a short-lived client of its own, the
 * machine in use included, over the same encrypted transport and relay as
 * switching to it would use. An update follows its machine through the
 * restart on that client and closes it when it ends, so switching machines
 * meanwhile neither stops it nor feeds it another machine's handshake.
 */

import { pathsFor } from "@/features/remote/active";
import {
  onAccountTeardown,
  remoteDescriptorFor,
  remoteUsesFixtures,
} from "@/features/remote/remoteStore";
import { mintRelayUrlFor, relaySockets } from "@/features/remote/session";
import { keepTicketFor } from "@/features/remote/sessionTickets";
import { machineAdmitted } from "@/features/remote/switchGate";
import type {
  ClientRequest,
  HarnessSetupEvent,
  HarnessUpdateEvent,
  HostUpdateEvent,
  MachineSummary,
  Topic,
} from "@/gen";
import { ReinClient, type ResponseOf } from "@/lib/client/client";
import { SecureTransport, type SideSessionPurpose, sideSessionKey } from "@/lib/client/secure";
import type { ConnectionSnapshot, ReadyInfo } from "@/lib/client/types";

/**
 * What a session to a machine depends on besides the machine: the daemon
 * behind it and the addresses it is reached on. A probe or a session over
 * another is stale.
 */
export function connectionKey(machine: MachineSummary): string {
  return [machine.daemon_device_id ?? "", ...machine.addresses].join("|");
}

/** One machine's daemon, while this app asks it something. */
export interface HostSession {
  /** The first handshake; rejects when it does not come within `timeoutMs`. */
  ready(timeoutMs: number): Promise<ReadyInfo>;
  request<T extends ClientRequest["type"]>(
    body: Extract<ClientRequest, { type: T }>,
    options?: { timeoutMs?: number },
  ): Promise<ResponseOf<T>>;
  onHostUpdate(listener: (event: HostUpdateEvent) => void): () => void;
  /** Harness update output on that machine (ADR-138). */
  onHarnessEvent(listener: (event: HarnessUpdateEvent) => void): () => void;
  /** Harness install progress on that machine (ADR-161). */
  onHarnessSetupEvent(listener: (event: HarnessSetupEvent) => void): () => void;
  /** Every later handshake, after the daemon restarted. */
  onReady(listener: (info: ReadyInfo) => void): () => void;
  onStatus(listener: (snapshot: ConnectionSnapshot) => void): () => void;
  close(): void;
}

/** What a session is for; each keeps its own resumable session. */
export type SessionPurpose = SideSessionPurpose;

/** Opens sessions; the mock account swaps in its own. */
export interface HostSessionOpener {
  open(machineId: string, purpose: SessionPurpose): HostSession | null;
}

/** A session on its own client, stopped when the session closes. */
export function clientSession(client: ReinClient): HostSession {
  let latest: ReadyInfo | null = null;
  const stopReady = client.onReady((info) => {
    latest = info;
  });
  return {
    ready(timeoutMs) {
      if (latest) return Promise.resolve(latest);
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          stop();
          reject(new Error("timeout"));
        }, timeoutMs);
        const stop = client.onReady((info) => {
          clearTimeout(timer);
          stop();
          resolve(info);
        });
      });
    },
    request: (body, options) => client.request(body, options),
    onHostUpdate: (listener) => client.onHostUpdateEvent(listener),
    onHarnessEvent: (listener) => client.onHarnessEvent(listener),
    onHarnessSetupEvent: (listener) => client.onHarnessSetupEvent(listener),
    onReady: (listener) => client.onReady(listener),
    onStatus: (listener) => client.onStatus(listener),
    close() {
      stopReady();
      client.stop();
    },
  };
}

/** What a side session subscribes to: its machine's updates and harnesses. */
export const SIDE_SESSION_TOPICS: Topic[] = ["hosts"];

/**
 * The app's own connection to the machine in front, borrowed for one
 * controller (ADR-138). Its requests and frames are that client's; closing
 * it drops only the listeners added through it, never the connection.
 */
export function borrowedSession(client: ReinClient): HostSession {
  const stops = new Set<() => void>();
  const keep = (stop: () => void) => {
    stops.add(stop);
    return () => {
      stop();
      stops.delete(stop);
    };
  };
  return {
    ready(timeoutMs) {
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          stop();
          reject(new Error("timeout"));
        }, timeoutMs);
        const stop = keep(
          client.onReady((info) => {
            clearTimeout(timer);
            stop();
            resolve(info);
          }),
        );
      });
    },
    request: (body, options) => client.request(body, options),
    onHostUpdate: (listener) => keep(client.onHostUpdateEvent(listener)),
    onHarnessEvent: (listener) => keep(client.onHarnessEvent(listener)),
    onHarnessSetupEvent: (listener) => keep(client.onHarnessSetupEvent(listener)),
    onReady: (listener) => keep(client.onReady(listener)),
    onStatus: (listener) => keep(client.onStatus(listener)),
    close() {
      for (const stop of [...stops]) stop();
      stops.clear();
    },
  };
}

/** Every side session open now, so leaving the account closes them all. */
const openSessions = new Set<HostSession>();

/** Closes every side session, whatever it was for (sign-out, ADR-138). */
export function closeSideSessions(): void {
  for (const session of [...openSessions]) session.close();
}

onAccountTeardown(closeSideSessions);

/** Real machines: a new encrypted client per session. */
export const liveSessions: HostSessionOpener = {
  open(machineId, purpose) {
    const remote = remoteDescriptorFor(machineId);
    if (!remote) return null;
    const client = new ReinClient({
      token: null,
      transportLabel: "encrypted",
      requestTimeoutMs: 15_000,
      // Probes, updates and harness lists read hellos, replies and the
      // `hosts` frames (update progress, harness output); none of that
      // machine's thread traffic needs to cross the relay (ADR-138).
      topics: SIDE_SESSION_TOPICS,
      // A restart can take a minute (a silent desktop install, a service's
      // restart delay); keep trying at a steady pace through it.
      reconnect: { baseMs: 1_000, maxMs: 4_000, jitter: 0.2, maxAttempts: 90 },
      transportFactory: (context) =>
        new SecureTransport(context, {
          remote: {
            daemonPublic: remote.daemonNoiseKey,
            machineId: remote.machineId,
            paths: pathsFor(remote),
            sessionKey: sideSessionKey(remote.machineId, purpose),
            keepTicket: () => keepTicketFor(remote.machineId),
          },
          admit: () => machineAdmitted(remote.machineId),
          relaySockets,
          // It may dial for other computers too, so its error says why.
          mintRelayUrl: () => mintRelayUrlFor(remote.machineId),
        }),
    });
    client.start();
    const inner = clientSession(client);
    const session: HostSession = {
      ...inner,
      close() {
        openSessions.delete(session);
        inner.close();
      },
    };
    openSessions.add(session);
    return session;
  },
};

let opener: HostSessionOpener | null = null;

/** The opener for this page: mock sessions on the mock account. */
export async function sessionOpener(): Promise<HostSessionOpener> {
  if (opener) return opener;
  if (remoteUsesFixtures()) {
    const { mockSessions } = await import("./mockSessions");
    opener = mockSessions;
  } else {
    opener = liveSessions;
  }
  return opener;
}

/** Test hook. */
export function setSessionOpenerForTests(next: HostSessionOpener | null): void {
  opener = next;
}
