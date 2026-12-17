/**
 * The mock account's machines for updates (`?mock=1` and demo mode only;
 * loaded on demand by `sessionOpener`). The machine in use starts on the
 * version the mock client reported; the others run an older rein that can
 * update itself and has a turn running, so every step of the flow can be
 * seen. With `?turnsLater=1` the turn starts only while the machine
 * downloads, so its commit is refused and it is asked about on its own.
 * Each machine also lists the mock's providers, a little behind, and updates
 * them with a few lines of output (Settings → Providers, ADR-138).
 * Nothing here reaches a daemon.
 */

import { getRemoteState } from "@/features/remote/remoteStore";
import type {
  ClientRequest,
  HarnessKind,
  HarnessSetupEvent,
  HarnessUpdateEvent,
  HarnessVersionInfo,
  HostUpdateEvent,
  HostUpdateStage,
  ThreadSummary,
} from "@/gen";
import { CLIENT_VERSION } from "@/lib/client/client";
import { mockHarnessVersions } from "@/lib/client/mock";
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
/** Each machine's providers, kept across sessions so an update sticks. */
const providers = new Map<string, HarnessVersionInfo[]>();

function providersOf(machineId: string): HarnessVersionInfo[] {
  const known = providers.get(machineId);
  if (known) return known;
  const rows = mockHarnessVersions();
  providers.set(machineId, rows);
  return rows;
}

function mockSession(machineId: string): HostSession {
  const inUse = getRemoteState().activeMachineId === machineId ? getAppState().serverVersion : null;
  const version = versions.get(machineId) ?? inUse ?? olderVersion(CLIENT_VERSION);
  versions.set(machineId, version);
  const updates = new Set<(event: HostUpdateEvent) => void>();
  const harnessEvents = new Set<(event: HarnessUpdateEvent) => void>();
  const setupEvents = new Set<(event: HarnessSetupEvent) => void>();
  const updatingHarness = new Set<HarnessKind>();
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
  const harnessEvent = (event: HarnessUpdateEvent, at: number) => {
    timers.push(
      setTimeout(() => {
        for (const listener of harnessEvents) listener(event);
      }, at),
    );
  };
  const setupEvent = (event: HarnessSetupEvent, at: number) => {
    timers.push(
      setTimeout(() => {
        for (const listener of setupEvents) listener(event);
      }, at),
    );
  };
  /** A vendor install of a missing harness (ADR-161). */
  const installHarness = (harness: HarnessKind) => {
    const row = providersOf(machineId).find((candidate) => candidate.harness === harness);
    if (!row || row.installed !== null || row.install?.kind !== "available") {
      throw new Error("rein doesn't know how to install it here.");
    }
    setupEvent({ type: "started", harness, step: "install", command: row.install.command }, 0);
    const lines = ["Downloading installer…", "Installing…", "Done."];
    lines.forEach((line, index) => {
      setupEvent(
        { type: "output", harness, step: "install", stream: "stdout", line },
        step * (index + 1),
      );
    });
    timers.push(
      setTimeout(
        () => {
          const version = row.latest ?? "1.0.0";
          providers.set(
            machineId,
            providersOf(machineId).map((candidate) =>
              candidate.harness === harness
                ? (({ install: _offer, ...rest }) => ({ ...rest, installed: version }))(candidate)
                : candidate,
            ),
          );
          for (const listener of setupEvents) {
            listener({
              type: "finished",
              harness,
              step: "install",
              outcome: "done",
              message: `Installed ${version}.`,
            });
          }
        },
        step * (lines.length + 1),
      ),
    );
  };
  const updateHarness = (harness: HarnessKind) => {
    const row = providersOf(machineId).find((candidate) => candidate.harness === harness);
    if (!row || row.method.kind === "manual" || row.method.kind === "unavailable") {
      throw new Error("rein cannot update this harness automatically on this host.");
    }
    // Like the daemon (ADR-138): a second ask joins the running update.
    if (updatingHarness.has(harness)) return;
    updatingHarness.add(harness);
    const lines = ["Checking for updates…", `Downloading ${row.latest}…`, "Installed."];
    lines.forEach((line, index) => {
      harnessEvent({ type: "output", harness, stream: "stdout", line }, step * (index + 1));
    });
    timers.push(
      setTimeout(
        () => {
          providers.set(
            machineId,
            providersOf(machineId).map((candidate) =>
              candidate.harness === harness
                ? { ...candidate, installed: candidate.latest, update_available: false }
                : candidate,
            ),
          );
          updatingHarness.delete(harness);
          for (const listener of harnessEvents) {
            listener({
              type: "finished",
              harness,
              ok: true,
              message: `Updated from ${row.installed} to ${row.latest}.`,
              from_version: row.installed,
              to_version: row.latest,
            });
          }
        },
        step * (lines.length + 1),
      ),
    );
  };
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
        case "list_harness_versions":
          return { type: "harness_versions", harnesses: providersOf(machineId) };
        case "update_harness":
          updateHarness(body.harness);
          return { type: "ack" };
        case "install_harness":
          installHarness(body.harness);
          return { type: "ack" };
        default:
          throw new Error(body.type);
      }
    },
    onHostUpdate(listener) {
      updates.add(listener);
      return () => updates.delete(listener);
    },
    onHarnessEvent(listener) {
      harnessEvents.add(listener);
      return () => harnessEvents.delete(listener);
    },
    onHarnessSetupEvent(listener) {
      setupEvents.add(listener);
      return () => setupEvents.delete(listener);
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
      harnessEvents.clear();
      setupEvents.clear();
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
