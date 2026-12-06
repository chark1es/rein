/**
 * Sessions to the machines being updated (ADR-089).
 *
 * The machine in use is reached through the app's own client. Any other
 * machine gets a short-lived client of its own, over the same encrypted
 * transport and relay as switching to it would use, so its daemon can be
 * asked and followed through its restart without leaving the machine on
 * screen.
 */

import { pathsFor } from "@/features/remote/active";
import {
  getRemoteState,
  remoteDescriptorFor,
  remoteUsesFixtures,
} from "@/features/remote/remoteStore";
import { mintRelayUrlFor } from "@/features/remote/session";
import { machineAdmitted } from "@/features/remote/switchGate";
import type { ClientRequest, HostUpdateEvent } from "@/gen";
import { ReinClient, type ResponseOf } from "@/lib/client/client";
import { remoteSessionKey, SecureTransport } from "@/lib/client/secure";
import type { ConnectionSnapshot, ReadyInfo } from "@/lib/client/types";
import { getState as getAppState, getClient } from "@/lib/store/appStore";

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

/** Opens sessions; the mock account swaps in its own. */
export interface HostSessionOpener {
  open(machineId: string): HostSession | null;
}

/** A session on a client: the app's own (never stopped) or a new one. */
export function clientSession(
  client: ReinClient,
  owned: boolean,
  known: ReadyInfo | null,
): HostSession {
  let latest = known;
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
      if (owned) client.stop();
    },
  };
}

/** What the app's own client knows from its last handshake. */
function currentReady(): ReadyInfo | null {
  const state = getAppState();
  if (state.connection.status !== "online" || !state.serverVersion || !state.localHostId) {
    return null;
  }
  return {
    reconnected: true,
    hosts: [],
    localHostId: state.localHostId,
    daemonTimezone: state.daemonTimezone ?? "",
    threadLifecycle: state.threadLifecycle,
    serverVersion: state.serverVersion,
    selfUpdate: state.selfUpdate,
    deviceId: "",
    daemonMachineId: state.daemonMachineId,
  };
}

/** Real machines: the app's client, or a new encrypted client per machine. */
export const liveSessions: HostSessionOpener = {
  open(machineId) {
    if (getRemoteState().activeMachineId === machineId) {
      return clientSession(getClient(), false, currentReady());
    }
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
            sessionKey: remoteSessionKey(remote.machineId),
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
    return clientSession(client, true, null);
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
