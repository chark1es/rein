/**
 * The mock account's machines for updates (`?mock=1` and demo mode only;
 * loaded on demand by `sessionOpener`). The machine in use starts on the
 * version the mock client reported; the others run an older rein that can
 * update itself and has a turn running, so every step of the flow can be
 * seen. With `?turnsLater=1` the turn starts only while the machine
 * downloads, so its commit is refused and it is asked about on its own.
 * Nothing here reaches a daemon.
 */

import { getRemoteState } from "@/features/remote/remoteStore";
import type { ClientRequest, HostUpdateEvent, HostUpdateStage, ThreadSummary } from "@/gen";
import { CLIENT_VERSION } from "@/lib/client/client";
import type { ConnectionSnapshot, ReadyInfo } from "@/lib/client/types";
import { getState as getAppState } from "@/lib/store/appStore";

import type { HostSession, HostSessionOpener } from "./hostSessions";
import { targetVersion } from "./hostUpdateStore";

/** One release before this app's, so the mock machine is behind. */
function olderVersion(version: string): string {
  const [major = 0, minor = 0] = version.split(/[.-]/).map(Number);
  return minor > 0 ? `${major}.${minor - 1}.0` : `${Math.max(major - 1, 0)}.9.0`;
}

/** Milliseconds per step; `?updateStep=` slows it down for screenshots. */
function stepMs(): number {
  if (typeof window === "undefined") return 900;
  const value = Number(new URLSearchParams(window.location.search).get("updateStep"));
  return Number.isFinite(value) && value > 0 ? value : 900;
}

/** `?turnsLater=1`: work starts on the machine after the first question. */
function turnsLater(): boolean {
  if (typeof window === "undefined") return false;
  return new URLSearchParams(window.location.search).get("turnsLater") === "1";
}

const versions = new Map<string, string>();

function mockSession(machineId: string): HostSession {
  const inUse = getRemoteState().activeMachineId === machineId ? getAppState().serverVersion : null;
  const version = versions.get(machineId) ?? inUse ?? olderVersion(CLIENT_VERSION);
  versions.set(machineId, version);
  const updates = new Set<(event: HostUpdateEvent) => void>();
  const readies = new Set<(info: ReadyInfo) => void>();
  const statuses = new Set<(snapshot: ConnectionSnapshot) => void>();
  const timers: Array<ReturnType<typeof setTimeout>> = [];
  let prepared: string | null = null;
  let turnStarted = false;
  const info = (serverVersion: string): ReadyInfo => ({
    reconnected: false,
    hosts: [],
    localHostId: `mock-host-${machineId}`,
    daemonTimezone: "Europe/Berlin",
    threadLifecycle: 5,
    serverVersion,
    selfUpdate: {
      method: "daemon",
      blocked: null,
      allowed: true,
      busy: false,
      not_applied_version: null,
    },
    deviceId: "mock-device",
    daemonMachineId: machineId,
    // A demo session has no journal to resume from (ADR-094).
    journalId: null,
    snapshotRequired: false,
    resumedFrom: null,
    followedThreads: null,
    daemonBootId: null,
  });
  const emit = (requestId: string, state: HostUpdateStage, at: number) => {
    timers.push(
      setTimeout(() => {
        for (const listener of updates) {
          listener({ request_id: requestId, from_version: version, state });
        }
      }, at),
    );
  };
  const status = (value: ConnectionSnapshot["status"], at: number) => {
    timers.push(
      setTimeout(() => {
        for (const listener of statuses) {
          listener({
            status: value,
            attempt: 0,
            transport: "mock",
            lastConnectedAt: null,
            lastEventAt: null,
            latencyMs: null,
            error: null,
          });
        }
      }, at),
    );
  };
  const step = stepMs();
  return {
    ready: () => Promise.resolve(info(versions.get(machineId) ?? version)),
    // biome-ignore lint/suspicious/noExplicitAny: the mock answers a few request types loosely.
    async request(request): Promise<any> {
      const body = request as ClientRequest;
      switch (body.type) {
        case "list_threads":
          return {
            type: "threads",
            threads: turnsLater()
              ? []
              : [{ active_turn_id: "mock-turn" } as unknown as ThreadSummary],
          };
        case "prepare_host_update": {
          const target = targetVersion();
          prepared = body.request_id;
          emit(body.request_id, { stage: "checking" }, step);
          emit(body.request_id, { stage: "downloading", percent: 35 }, step * 2);
          emit(body.request_id, { stage: "downloading", percent: 80 }, step * 3);
          emit(body.request_id, { stage: "ready_to_install", target_version: target }, step * 4);
          return { type: "host_update", refused: null };
        }
        case "commit_host_update": {
          if (prepared !== body.request_id) {
            return { type: "host_update", refused: { kind: "not_prepared" } };
          }
          if (turnsLater() && !turnStarted && !body.stop_running_turns) {
            turnStarted = true;
            return { type: "host_update", refused: { kind: "active_turns", count: 1 } };
          }
          const target = targetVersion();
          emit(body.request_id, { stage: "installing", target_version: target }, step / 2);
          emit(body.request_id, { stage: "restarting", target_version: target }, step * 2);
          status("degraded", step * 3);
          timers.push(
            setTimeout(() => {
              versions.set(machineId, target);
              for (const listener of readies) listener(info(target));
            }, step * 5),
          );
          return { type: "host_update", refused: null };
        }
        case "cancel_host_update":
          prepared = null;
          return { type: "host_update", refused: null };
        default:
          throw new Error(body.type);
      }
    },
    onHostUpdate(listener) {
      updates.add(listener);
      return () => updates.delete(listener);
    },
    onReady(listener) {
      readies.add(listener);
      return () => readies.delete(listener);
    },
    onStatus(listener) {
      statuses.add(listener);
      return () => statuses.delete(listener);
    },
    close() {
      // Timers keep running so a restart still lands after the dialog closes.
      updates.clear();
      statuses.clear();
      readies.clear();
    },
  };
}

export const mockSessions: HostSessionOpener = {
  open(machineId) {
    const machine = getRemoteState().machines.find((candidate) => candidate.id === machineId);
    if (!machine?.online) return null;
    return mockSession(machineId);
  },
};
