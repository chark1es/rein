/**
 * Updating other machines from this rein (ADR-085).
 *
 * The store reads each machine's version and update capability from its
 * daemon's `hello` (the machine in use from the app's own handshake, the
 * others through a short probe), runs one machine's update or "Update all",
 * and follows each to its proof: the machine answering again on the new
 * version. This app's own update stays last, because it restarts this app.
 */

import { useSyncExternalStore } from "react";
import { readActiveRemote } from "@/features/remote/active";
import { getRemoteState, machineVerified, shellKind } from "@/features/remote/remoteStore";
import { readyVersion } from "@/features/updates/appUpdateLogic";
import { getAppUpdateView, requestAppRestart } from "@/features/updates/appUpdateStore";
import type { MachineSummary, SelfUpdate } from "@/gen";
import { CLIENT_VERSION } from "@/lib/client/client";
import { machineEnabled } from "@/lib/host-switch";
import { getState as getAppState } from "@/lib/store/appStore";
import { type HostSession, sessionOpener } from "./hostSessions";
import {
  collectUpdateTargets,
  type FleetMachine,
  fleetTargetVersion,
  type HostRun,
  machinesToConfirm,
  proveRestart,
  type RunFailure,
  runActive,
  runFromStage,
  type UpdateTarget,
} from "./hostUpdateLogic";

/** How long a probe waits for a machine's handshake. */
const PROBE_TIMEOUT_MS = 12_000;
/** How long a preparation may take before this app stops waiting. */
const PREPARE_TIMEOUT_MS = 20 * 60_000;
/** How long a restarted machine has to answer again. */
const RETURN_TIMEOUT_MS = 4 * 60_000;
/** How long the running-turn count may take per machine. */
const COUNT_TIMEOUT_MS = 4_000;
/** A probe newer than this is reused. */
const PROBE_FRESH_MS = 60_000;

const LOCAL_MACHINE_KEY = "rein.update.thisMachine";

type Probe = { version: string; selfUpdate: SelfUpdate | null };

export type ConfirmRequest = {
  machines: Array<{ machineId: string; name: string; running: number | null }>;
};

export type HostUpdatesState = {
  /** What each machine's daemon said, by machine id. */
  probes: Readonly<Record<string, Probe>>;
  /** Machines a probe could not reach. */
  unreachable: Readonly<Record<string, true>>;
  /** When the last probe of all machines finished. */
  probedAt: number | null;
  probing: boolean;
  /** Each machine's run, while it runs and after it ended. */
  runs: Readonly<Record<string, HostRun>>;
  /** Running turns the person is asked to stop. */
  confirm: ConfirmRequest | null;
  /** "Update all" runs. */
  batch: boolean;
};

const initial: HostUpdatesState = {
  probes: {},
  unreachable: {},
  probedAt: null,
  probing: false,
  runs: {},
  confirm: null,
  batch: false,
};

let state = initial;
const listeners = new Set<() => void>();
let answerConfirm: ((agreed: boolean) => void) | null = null;

function patch(next: Partial<HostUpdatesState>): void {
  state = { ...state, ...next };
  for (const listener of listeners) listener();
}

function setRun(machineId: string, run: HostRun): void {
  patch({ runs: { ...state.runs, [machineId]: run } });
}

export function getHostUpdates(): HostUpdatesState {
  return state;
}

export function useHostUpdates<T>(selector: (value: HostUpdatesState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(state),
  );
}

// ---------------------------------------------------------------------------
// Which machine is this app's own
// ---------------------------------------------------------------------------

function storedLocalMachine(): string | null {
  try {
    return window.localStorage.getItem(LOCAL_MACHINE_KEY);
  } catch {
    return null;
  }
}

/**
 * The machine whose daemon this desktop app started: the one it reached over
 * the plain loopback socket. Remembered, so it is known while another machine
 * is on screen. `null` on the phone and the web.
 */
export function thisAppsMachine(): string | null {
  if (shellKind() !== "desktop") return null;
  const app = getAppState();
  if (!readActiveRemote() && app.daemonMachineId) {
    try {
      window.localStorage.setItem(LOCAL_MACHINE_KEY, app.daemonMachineId);
    } catch {
      // Only a convenience; without it the machine shows as any other.
    }
    return app.daemonMachineId;
  }
  return storedLocalMachine();
}

// ---------------------------------------------------------------------------
// The version machines should reach, and the fleet as the logic sees it
// ---------------------------------------------------------------------------

/** This app's version and the newest release it knows of. */
export function targetVersion(): string {
  const update = getAppUpdateView().update;
  if (!update) return CLIENT_VERSION;
  return fleetTargetVersion(update.currentVersion, [
    update.availableVersion,
    update.downloadedVersion,
  ]);
}

function probeFor(machineId: string, active: string | null): Probe | null {
  if (machineId === active) {
    const app = getAppState();
    if (app.connection.status === "online" && app.serverVersion) {
      return { version: app.serverVersion, selfUpdate: app.selfUpdate };
    }
  }
  return state.probes[machineId] ?? null;
}

/** Every machine on the account, as `collectUpdateTargets` reads them. */
export function fleet(machines: ReadonlyArray<MachineSummary>): FleetMachine[] {
  const active = getRemoteState().activeMachineId;
  const local = thisAppsMachine();
  return machines.map((machine) => ({
    machineId: machine.id,
    name: machine.name,
    online: machine.id === active ? getAppState().connection.status === "online" : machine.online,
    turnedOff: !machineEnabled(machine),
    paired: machine.id === active || machineVerified(getRemoteState(), machine.id) !== "no",
    hostedByThisApp: local !== null && machine.id === local,
    probe: probeFor(machine.id, active),
    unreachable: state.unreachable[machine.id] === true,
    running: runActive(state.runs[machine.id]),
  }));
}

// ---------------------------------------------------------------------------
// Probing
// ---------------------------------------------------------------------------

/**
 * Asks every other online machine for its version and capability. A recent
 * probe is kept unless `force`.
 */
export async function probeMachines(force = false): Promise<void> {
  if (state.probing) return;
  if (!force && state.probedAt !== null && Date.now() - state.probedAt < PROBE_FRESH_MS) return;
  const remote = getRemoteState();
  const candidates = remote.machines.filter(
    (machine) =>
      machine.online &&
      machineEnabled(machine) &&
      machine.id !== remote.activeMachineId &&
      // A machine this device never paired with refuses the session anyway.
      machineVerified(remote, machine.id) !== "no",
  );
  patch({ probing: true });
  const opener = await sessionOpener();
  const results = await Promise.all(
    candidates.map(async (machine) => {
      const session = opener.open(machine.id);
      if (!session) return { id: machine.id, probe: null };
      try {
        const info = await session.ready(PROBE_TIMEOUT_MS);
        return {
          id: machine.id,
          probe: { version: info.serverVersion, selfUpdate: info.selfUpdate },
        };
      } catch {
        return { id: machine.id, probe: null };
      } finally {
        session.close();
      }
    }),
  );
  const probes = { ...state.probes };
  const unreachable = { ...state.unreachable };
  for (const { id, probe } of results) {
    if (probe) {
      probes[id] = probe;
      delete unreachable[id];
    } else {
      delete probes[id];
      unreachable[id] = true;
    }
  }
  patch({ probes, unreachable, probing: false, probedAt: Date.now() });
}

// ---------------------------------------------------------------------------
// Running an update
// ---------------------------------------------------------------------------

/** Turns running on a machine now; `null` when it could not say. */
async function runningTurns(session: HostSession): Promise<number | null> {
  try {
    const response = await session.request(
      {
        type: "list_threads",
        filter: {
          tabs: [],
          host: null,
          harness: null,
          search: null,
          include_snoozed: true,
          include_children: true,
        },
      },
      { timeoutMs: COUNT_TIMEOUT_MS },
    );
    if (response.type !== "threads") return null;
    return response.threads.filter((thread) => thread.active_turn_id).length;
  } catch {
    return null;
  }
}

/** The person's answer to the running-turns question. */
export function answerConfirmation(agreed: boolean): void {
  const answer = answerConfirm;
  answerConfirm = null;
  patch({ confirm: null });
  answer?.(agreed);
}

function askToStop(request: ConfirmRequest): Promise<boolean> {
  answerConfirm?.(false);
  return new Promise((resolve) => {
    answerConfirm = resolve;
    patch({ confirm: request });
  });
}

function newRequestId(): string {
  const random = globalThis.crypto?.randomUUID?.();
  return random ?? `upd-${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
}

function fail(failure: RunFailure): HostRun {
  return { kind: "failed", failure };
}

/**
 * One machine's update on an open session: prepare, commit as soon as it is
 * ready, then wait for the machine to come back. Resolves with the final run.
 */
export function runOnSession(
  session: HostSession,
  stopRunningTurns: boolean,
  report: (run: HostRun) => void,
): Promise<HostRun> {
  const requestId = newRequestId();
  return new Promise<HostRun>((resolve) => {
    let settled = false;
    let committed = false;
    let target: string | null = null;
    let wentDown = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const stops: Array<() => void> = [];
    const finish = (run: HostRun) => {
      if (settled) return;
      settled = true;
      if (timer) clearTimeout(timer);
      for (const stop of stops) stop();
      report(run);
      resolve(run);
    };
    const arm = (ms: number, run: HostRun) => {
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => finish(run), ms);
    };

    const commit = async () => {
      if (committed) return;
      committed = true;
      try {
        const answer = await session.request({
          type: "commit_host_update",
          request_id: requestId,
          stop_running_turns: stopRunningTurns,
        });
        if (answer.type === "host_update" && answer.refused) {
          finish(fail({ kind: "daemon", failure: answer.refused, detail: null }));
          return;
        }
      } catch {
        // The daemon may stop before it answers; the reconnect decides.
        if (!wentDown) report({ kind: "restarting", version: target ?? "" });
      }
      arm(RETURN_TIMEOUT_MS, fail({ kind: "didNotComeBack" }));
    };

    stops.push(
      session.onHostUpdate((event) => {
        if (event.request_id !== requestId) return;
        const stage = event.state;
        if (stage.stage === "ready_to_install") {
          target = stage.target_version;
          report({ kind: "installing", version: target });
          void commit();
          return;
        }
        const run = runFromStage(stage);
        if (!run) return;
        if (run.kind === "installing" || run.kind === "restarting") target = run.version;
        if (run.kind === "failed" || run.kind === "upToDate") {
          finish(run);
          return;
        }
        report(run);
      }),
    );
    stops.push(
      session.onStatus((snapshot) => {
        if (committed && snapshot.status !== "online") {
          wentDown = true;
          if (!settled) report({ kind: "restarting", version: target ?? "" });
        }
      }),
    );
    stops.push(
      session.onReady((info) => {
        if (!committed || !wentDown || !target) return;
        finish(proveRestart(info.serverVersion, target));
      }),
    );

    report({ kind: "checking" });
    arm(PREPARE_TIMEOUT_MS, fail({ kind: "unreachable" }));
    session
      .request({ type: "prepare_host_update", request_id: requestId })
      .then((answer) => {
        if (answer.type === "host_update" && answer.refused) {
          finish(fail({ kind: "daemon", failure: answer.refused, detail: null }));
        }
      })
      .catch(() => finish(fail({ kind: "unreachable" })));
  });
}

type Opened = { target: UpdateTarget; session: HostSession; running: number | null };

/**
 * Updates `targets`: counts the turns each would stop, asks once when any
 * run, then updates every machine at the same time. Resolves when all ended.
 */
export async function updateMachines(targets: ReadonlyArray<UpdateTarget>): Promise<void> {
  const fresh = targets.filter((target) => !runActive(state.runs[target.machineId]));
  if (fresh.length === 0) return;
  const opener = await sessionOpener();
  const opened: Opened[] = [];
  for (const target of fresh) {
    const session = opener.open(target.machineId);
    if (!session) {
      setRun(target.machineId, fail({ kind: "unreachable" }));
      continue;
    }
    setRun(target.machineId, { kind: "checking" });
    opened.push({ target, session, running: null });
  }
  await Promise.all(
    opened.map(async (entry) => {
      try {
        await entry.session.ready(PROBE_TIMEOUT_MS);
        entry.running = await runningTurns(entry.session);
      } catch {
        entry.running = -1;
      }
    }),
  );
  const reachable = opened.filter((entry) => {
    if (entry.running !== -1) return true;
    setRun(entry.target.machineId, fail({ kind: "unreachable" }));
    entry.session.close();
    return false;
  });
  const asking = machinesToConfirm(
    reachable.map((entry) => ({
      machineId: entry.target.machineId,
      name: entry.target.name,
      running: entry.running,
    })),
  );
  let agreed = asking.length === 0;
  if (!agreed) agreed = await askToStop({ machines: asking });
  if (!agreed) {
    const runs = { ...state.runs };
    for (const entry of reachable) {
      delete runs[entry.target.machineId];
      entry.session.close();
    }
    patch({ runs });
    return;
  }
  await Promise.all(
    reachable.map(async (entry) => {
      const run = await runOnSession(entry.session, asking.length > 0, (next) =>
        setRun(entry.target.machineId, next),
      );
      entry.session.close();
      if (run.kind === "updated" || run.kind === "upToDate") {
        const probe = state.probes[entry.target.machineId];
        if (probe && run.kind === "updated") {
          patch({
            probes: {
              ...state.probes,
              [entry.target.machineId]: { ...probe, version: run.version },
            },
          });
        }
      }
    }),
  );
}

/** Updates one machine. */
export function updateMachine(machineId: string): Promise<void> {
  const machine = getRemoteState().machines.find((candidate) => candidate.id === machineId);
  if (!machine) return Promise.resolve();
  const version = probeFor(machineId, getRemoteState().activeMachineId)?.version ?? "";
  return updateMachines([{ machineId, name: machine.name, fromVersion: version }]);
}

/** What "Update all" would do now. */
export function updateAllPlan(): {
  targets: UpdateTarget[];
  localReady: string | null;
} {
  const { targets } = collectUpdateTargets(fleet(getRemoteState().machines), targetVersion());
  const update = getAppUpdateView().update;
  return { targets, localReady: update ? readyVersion(update) : null };
}

/**
 * "Update all": every other machine that can be updated from here, together,
 * and then this app's own downloaded update, which restarts it.
 */
export async function updateAll(): Promise<void> {
  if (state.batch) return;
  const { targets } = updateAllPlan();
  patch({ batch: true });
  try {
    await updateMachines(targets);
  } finally {
    patch({ batch: false });
  }
  if (updateAllPlan().localReady) await requestAppRestart();
}

/** Clears a finished run's row so the machine shows its version again. */
export function dismissRun(machineId: string): void {
  if (runActive(state.runs[machineId])) return;
  const runs = { ...state.runs };
  delete runs[machineId];
  patch({ runs });
}

/** Test hook: set part of the state. */
export function patchHostUpdatesForTests(next: Partial<HostUpdatesState>): void {
  patch(next);
}

export function resetHostUpdatesForTests(): void {
  state = initial;
  answerConfirm = null;
  for (const listener of listeners) listener();
}
