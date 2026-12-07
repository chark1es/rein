/**
 * Sessions to the machines being probed or updated (ADR-089).
 *
 * Every probe and every update gets a short-lived client of its own, the
 * machine in use included, over the same encrypted transport and relay as
 * switching to it would use. An update follows its machine through the
 * restart on that client and closes it when it ends, so switching machines
 * meanwhile neither stops it nor feeds it another machine's handshake.
 */

import { pathsFor } from "@/features/remote/active";
import { remoteDescriptorFor, remoteUsesFixtures } from "@/features/remote/remoteStore";
import { mintRelayUrlFor } from "@/features/remote/session";
import { machineAdmitted } from "@/features/remote/switchGate";
import type { ClientRequest, HostUpdateEvent } from "@/gen";
import { ReinClient, type ResponseOf } from "@/lib/client/client";
import { remoteSessionKey, SecureTransport } from "@/lib/client/secure";
import type { ConnectionSnapshot, ReadyInfo } from "@/lib/client/types";

/** One machine's daemon, while this app asks it something. */
export interface HostSession {
  /** The first handshake; rejects when it does not come within `timeoutMs`. */
  ready(timeoutMs: number): Promise<ReadyInfo>;
  request<T extends ClientRequest["type"]>(
    body: Extract<ClientRequest, { type: T }>,
    options?: { timeoutMs?: number },
  ): Promise<ResponseOf<T>>;
  onHostUpdate(listener: (event: HostUpdateEvent) => void): () => void;
  /** Every later handshake, after the daemon restarted. */
  onReady(listener: (info: ReadyInfo) => void): () => void;
  onStatus(listener: (snapshot: ConnectionSnapshot) => void): () => void;
  close(): void;
}

/** What a session is for; each keeps its own resumable session. */
export type SessionPurpose = "probe" | "update";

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
    onReady: (listener) => client.onReady(listener),
    onStatus: (listener) => client.onStatus(listener),
    close() {
      stopReady();
      client.stop();
    },
  };
}

/**
 * Where a side session keeps its resume ticket: apart from the app's own
 * session to the same machine, which resuming it would take over.
 */
export function sideSessionKey(machineId: string, purpose: SessionPurpose): string {
  return `${remoteSessionKey(machineId)}.${purpose}`;
}

/** Real machines: a new encrypted client per session. */
export const liveSessions: HostSessionOpener = {
  open(machineId, purpose) {
    const remote = remoteDescriptorFor(machineId);
    if (!remote) return null;
    const client = new ReinClient({
      token: null,
      transportLabel: "encrypted",
      requestTimeoutMs: 15_000,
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
          },
          admit: () => machineAdmitted(remote.machineId),
          mintRelayUrl: async () => {
            try {
              return await mintRelayUrlFor(remote.machineId);
            } catch {
              return null;
            }
          },
        }),
    });
    client.start();
    return clientSession(client);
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
