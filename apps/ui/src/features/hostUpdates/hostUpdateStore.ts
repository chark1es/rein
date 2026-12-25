/**
 * Updating other machines from this rein (ADR-095).
 *
 * The store reads each machine's version and update capability from its
 * daemon's `hello` (the machine in use from the app's own handshake, the
 * others through a short probe), runs one machine's update or "Update all",
 * and follows each to its proof: the machine answering again on the version
 * it prepared. This app's own update stays last, because it restarts this
 * app, and this app's own machine is never updated from here.
 */

import { useSyncExternalStore } from "react";
import {
  type EverywhereResult,
  eligibleHarnessMachines,
  frontKey,
  THIS_MACHINE,
  updateHarnessesEverywhere,
} from "@/features/harnesses/fleetHarnessStore";
import type { HarnessResult } from "@/features/harnesses/harnessStore";
import { machineSkip, machineTrustedNow } from "@/features/remote/machineReach";
import {
  getRemoteState,
  onAccountTeardown,
  remoteUsesFixtures,
  shellKind,
} from "@/features/remote/remoteStore";
import { isRemovedHere } from "@/features/remote/removedMachines";
import { readyVersion } from "@/features/updates/appUpdateLogic";
import {
  getAppUpdateView,
  holdAppRestart,
  type RestartBlock,
  requestAppRestart,
  restartWhenFree,
} from "@/features/updates/appUpdateStore";
import { createWslPrimaryClient } from "@/features/wsl/wslClient";
import type { HarnessKind, MachineSummary, SelfUpdate } from "@/gen";
import { CLIENT_VERSION, ReinClient } from "@/lib/client/client";
import { DEFAULT_WS_URL, readBootConfig } from "@/lib/client/config";
import { createVerifiedLocalClient } from "@/lib/client/localClient";
import { machineEnabled } from "@/lib/host-switch";
import { localDaemonShell } from "@/lib/platform/localDaemonShell";
import { getState as getAppState } from "@/lib/store/appStore";
import { connectionKey, type HostSession, sessionOpener } from "./hostSessions";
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
/** How long a cancel of an abandoned preparation may take. */
const CANCEL_TIMEOUT_MS = 5_000;
/** A machine's probe newer than this, over the same connection, is reused. */
const PROBE_FRESH_MS = 60_000;
/** How long "Updated to …" stays before the row shows Update again. */
const DISMISS_MS = 6_000;
/** How long this app's loopback daemon has to say which machine it is. */
const LOOPBACK_TIMEOUT_MS = 8_000;

/** What a machine's daemon said, and when this app heard it. */
type Probe = { version: string; selfUpdate: SelfUpdate | null; at: number };

/** When a machine was probed, and over which connection. */
type Freshness = { at: number; key: string };

export type ConfirmRequest = {
  machines: Array<{
    machineId: string;
    name: string;
    running: number | null;
    /** Its open terminals, which its restart ends. Absent when it named none. */
    terminals?: number;
    /**
     * The machine continues its running turns after the restart (ADR-117),
     * so they pause rather than stop. Absent when they stop.
     */
    continues?: boolean;
  }>;
};

export type HostUpdatesState = {
  /** What each machine's daemon last said, by machine id; kept when it goes away. */
  probes: Readonly<Record<string, Probe>>;
  /** Machines the last probe could not reach. */
  unreachable: Readonly<Record<string, true>>;
  /** Each machine's last probe. */
  probed: Readonly<Record<string, Freshness>>;
  /** Machines a probe is asking now. */
  probing: Readonly<Record<string, true>>;
  /** Each machine's run, while it runs and shortly after it ended. */
  runs: Readonly<Record<string, HostRun>>;
  /** Running turns the person is asked to stop. */
  confirm: ConfirmRequest | null;
  /** "Update all" runs. */
  batch: boolean;
  /**
   * How the harness part of the last "Update all" went (ADR-161): the runs
   * that did not update, and the machines that had not answered, so the
   * machines table says so. `null` until one ran, and once dismissed.
   */
  harnessRun: HarnessRunSummary | null;
  /** This desktop app's own machine, as its loopback daemon said. */
  localMachine: string | null;
};

const initial: HostUpdatesState = {
  probes: {},
  unreachable: {},
  probed: {},
  probing: {},
  runs: {},
  confirm: null,
  batch: false,
  harnessRun: null,
  localMachine: null,
};

/** One harness that an "Update all" did not update. */
export type HarnessRunProblem = {
  /** The machine's id, or `THIS_MACHINE` for one on no account. */
  machineId: string;
  /** Its name, or `null` for this app's own machine off the account. */
  name: string | null;
  harness: HarnessKind;
  result: HarnessResult;
};

/** The harness part of an "Update all". */
export type HarnessRunSummary = {
  problems: HarnessRunProblem[];
  /** Names of machines that had not answered, so nothing was sent to them. */
  unresolved: Array<string | null>;
  /** Names of machines whose agent work still ran when Update all stopped waiting. */
  stillRunning: Array<string | null>;
  /**
   * Machines whose rein update failed in this run (their rows say why): this
   * app does not restart over them (ADR-161).
   */
  hostFailed: Array<string | null>;
  /**
   * This app's downloaded update was not installed: Update all left the
   * restart to the person, so the notice above stays readable (ADR-161).
   */
  restartWaiting: boolean;
  /**
   * What on this computer the restart would stop, when that is why it waits:
   * the notice says so, and its button checks again before restarting.
   */
  restartBlock?: RestartBlock;
};

/** The machine's name for a fleet key. */
function machineName(key: string): string | null {
  if (key === THIS_MACHINE) return null;
  return getRemoteState().machines.find((machine) => machine.id === key)?.name ?? key;
}

/** What the machines table says about an "Update all"'s harnesses. */
export function summarizeHarnessRun(
  result: EverywhereResult,
  hostFailed: ReadonlyArray<string> = [],
): HarnessRunSummary {
  const problems: HarnessRunProblem[] = [];
  for (const machine of result.machines) {
    for (const [harness, run] of Object.entries(machine.results) as Array<
      [HarnessKind, HarnessResult]
    >) {
      if (run.ok) continue;
      problems.push({
        machineId: machine.key,
        name: machineName(machine.key),
        harness,
        result: run,
      });
    }
  }
  return {
    problems,
    unresolved: result.unresolved.map(machineName),
    stillRunning: (result.stillRunning ?? []).map(machineName),
    hostFailed: hostFailed.map(machineName),
    restartWaiting: false,
  };
}

/**
 * Whether Update all may restart this app by itself once the rest is done:
 * nothing to read in its summary, and nothing known to run on this app's
 * own machine, which the restart would stop.
 */
function restartsQuietly(summary: HarnessRunSummary, localBusy: boolean | null | undefined) {
  return (
    summary.problems.length === 0 &&
    summary.unresolved.length === 0 &&
    summary.stillRunning.length === 0 &&
    summary.hostFailed.length === 0 &&
    localBusy === false
  );
}

/** A check that the account this was started on is still the one signed in. */
function onThisAccount(): () => boolean {
  const generation = accountGeneration;
  return () => generation === accountGeneration;
}

/** Batches of machine updates running now, which leaving the account cancels. */
const activeBatches = new Set<Batch>();

/**
 * Bumped when the account is left: an "Update all" that started on it stops
 * before its harness part and before restarting this app.
 */
let accountGeneration = 0;
/** The "Update all" running now, which a second click joins. */
let batchRun: Promise<BatchOutcome> | null = null;

let state = initial;
const listeners = new Set<() => void>();
let answerConfirm: ((agreed: boolean) => void) | null = null;
/** Questions wait their turn: one dialog at a time. */
let confirmQueue: Promise<unknown> = Promise.resolve();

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

/** What this app's loopback daemon said in its `hello`. */
export type LoopbackHello = { machineId: string | null; version: string };

/**
 * Asks the daemon this desktop app started, over the loopback socket and
 * token the shell gave this page, which machine it is. Independent of the
 * machine on screen: a saved remote does not change it.
 */
async function askLoopback(): Promise<LoopbackHello | null> {
  const config = readBootConfig();
  if (!config.token) return null;
  const url = config.daemonUrl ?? DEFAULT_WS_URL;
  const options = {
    requestTimeoutMs: LOOPBACK_TIMEOUT_MS,
    reconnect: { baseMs: 500, maxMs: 1_000, jitter: 0, maxAttempts: 3 },
  };
  const shell = localDaemonShell();
  // The WSL boot token identifies a distro. Only the shell can authorize a
  // dial, there and to this computer's own daemon (ADR-261).
  const client = config.wslPrimary
    ? createWslPrimaryClient(config.wslPrimary, url, config.token)
    : shell
      ? createVerifiedLocalClient(shell, url, options)
      : new ReinClient({ url, token: config.token, transportLabel: "direct", ...options });
  try {
    return await new Promise<LoopbackHello | null>((resolve) => {
      const timer = setTimeout(() => {
        stop();
        resolve(null);
      }, LOOPBACK_TIMEOUT_MS);
      const stop = client.onReady((info) => {
        clearTimeout(timer);
        stop();
        resolve({ machineId: info.daemonMachineId, version: info.serverVersion });
      });
      client.start();
    });
  } finally {
    client.stop();
  }
}

let loopback: () => Promise<LoopbackHello | null> = askLoopback;
let asking: Promise<string | null> | null = null;

/**
 * The machine whose daemon this desktop app started, as its loopback daemon
 * said in this page. `null` while it has not answered, and on the phone and
 * the web. Nothing else stands in for it: an id saved on an earlier launch
 * or a handshake over a saved remote may name another machine.
 */
export function thisAppsMachine(): string | null {
  if (shellKind() !== "desktop") return null;
  if (state.localMachine) return state.localMachine;
  // The mock's own handshake is the loopback one.
  if (remoteUsesFixtures()) return getAppState().daemonMachineId ?? null;
  return null;
}

/**
 * This desktop app has not yet learnt which machine is its own. Until it
 * does, any machine on the list may be it, so none is updated from here.
 */
export function thisAppUnknown(): boolean {
  return shellKind() === "desktop" && thisAppsMachine() === null;
}

/**
 * Asks this app's loopback daemon which machine it is, once per page, and
 * keeps its version as that machine's probe. Asks again on the next call
 * while it has not answered. Resolves with [`thisAppsMachine`] afterwards.
 */
export function resolveThisAppsMachine(): Promise<string | null> {
  if (shellKind() !== "desktop" || remoteUsesFixtures()) return Promise.resolve(thisAppsMachine());
  if (state.localMachine) return Promise.resolve(state.localMachine);
  asking ??= loopback()
    .catch(() => null)
    .then((hello) => {
      if (hello?.machineId) {
        patch({
          localMachine: hello.machineId,
          probes: {
            ...state.probes,
            [hello.machineId]: { version: hello.version, selfUpdate: null, at: Date.now() },
          },
        });
      } else {
        // Ask again next time; the daemon may be starting.
        asking = null;
      }
      return thisAppsMachine();
    });
  return asking;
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

/** `selfUpdate` offering `version`, or nothing newer when it is null. */
function withAvailable(selfUpdate: SelfUpdate, version: string | null): SelfUpdate {
  const { available_version: _before, ...rest } = selfUpdate;
  return version ? { ...rest, available_version: version } : rest;
}

/** Whether the app's own connection to `machineId` answers now: it is the machine in use. */
function heldByApp(machineId: string, active: string | null): boolean {
  return machineId === active && getAppState().connection.status === "online";
}

/**
 * What a machine said last. The machine in use answers through the app's own
 * connection, whose hello the daemon keeps current with each release it
 * finds later (ADR-138). A forced refresh probes it too: an older daemon that
 * pushes nothing is read again that way. Every answer carries when it was
 * heard, and the most recent one about the same running version wins, an
 * explicit "nothing to offer" included, not the highest version.
 */
function probeFor(machineId: string, active: string | null): Probe | null {
  const probed = state.probes[machineId] ?? null;
  if (machineId === active) {
    const app = getAppState();
    if (app.connection.status === "online" && app.serverVersion) {
      const at = app.selfUpdateAt ?? 0;
      const probeWins = probed !== null && probed.version === app.serverVersion && probed.at > at;
      const own = app.selfUpdate?.available_version ?? null;
      const available = probeWins ? (probed.selfUpdate?.available_version ?? null) : own;
      return {
        version: app.serverVersion,
        selfUpdate:
          app.selfUpdate && available !== own
            ? withAvailable(app.selfUpdate, available)
            : app.selfUpdate,
        at: probeWins ? probed.at : at,
      };
    }
  }
  return probed;
}

/** Every machine on the account, as `collectUpdateTargets` reads them. */
export function fleet(machines: ReadonlyArray<MachineSummary>): FleetMachine[] {
  const active = getRemoteState().activeMachineId;
  const local = thisAppsMachine();
  const unknown = thisAppUnknown();
  return machines.map((machine) => ({
    machineId: machine.id,
    name: machine.name,
    online: machine.id === active ? getAppState().connection.status === "online" : machine.online,
    turnedOff: !machineEnabled(machine),
    removed: isRemovedHere(machine.id),
    // The account's trust and link rules (`machineReach.ts`); the machine in
    // use is reached already.
    paired: machine.id === active || machineTrustedNow(machine),
    hostedByThisApp: local !== null && machine.id === local,
    thisAppUnknown: unknown,
    probe: probeFor(machine.id, active),
    // A side probe that failed says nothing while the app's own connection
    // to the machine answers.
    unreachable: state.unreachable[machine.id] === true && !heldByApp(machine.id, active),
    running: runActive(state.runs[machine.id]),
  }));
}

// ---------------------------------------------------------------------------
// Probing
// ---------------------------------------------------------------------------

export { connectionKey } from "./hostSessions";

/**
 * Whether a probe asks `machine`: one the eligibility rule of remote work
 * lets this device reach (`machineSkip`: not removed here, on, online,
 * trusted or compared),
 * and another machine than this app's own. The machine in use is asked only
 * by a forced refresh (`withActive`); otherwise its own connection says.
 */
function probeable(machine: MachineSummary, local: string | null, withActive = false): boolean {
  const remote = getRemoteState();
  return (
    machineSkip(machine) === null &&
    (withActive || machine.id !== remote.activeMachineId) &&
    machine.id !== local &&
    // A machine being updated is followed by its run.
    !runActive(state.runs[machine.id])
  );
}

/**
 * The machines a probe would ask now and their connections, as one string:
 * when it changes, a machine came online, went away or swapped connections.
 */
export function probeSignature(machines: ReadonlyArray<MachineSummary>): string {
  const local = thisAppsMachine();
  return machines
    .filter((machine) => probeable(machine, local))
    .map((machine) => `${machine.id}=${connectionKey(machine)}`)
    .join(";");
}

/**
 * Asks every other online machine for its version and capability. Each
 * machine's probe is kept for a minute while its connection stays the same;
 * `force` (a manual refresh) asks them all again, the machine in use
 * included.
 */
export async function probeMachines(force = false): Promise<void> {
  const local = await resolveThisAppsMachine();
  const machines = getRemoteState().machines;
  const now = Date.now();
  // A machine that went away is probed again when it comes back.
  const probed: Record<string, Freshness> = {};
  for (const machine of machines) {
    const last = state.probed[machine.id];
    if (!force && last && probeable(machine, local)) probed[machine.id] = last;
  }
  const candidates = machines.filter((machine) => {
    if (!probeable(machine, local, force) || state.probing[machine.id]) return false;
    const last = probed[machine.id];
    return !last || last.key !== connectionKey(machine) || now - last.at >= PROBE_FRESH_MS;
  });
  const probing = { ...state.probing };
  for (const machine of candidates) probing[machine.id] = true;
  patch({ probed, probing });
  if (candidates.length === 0) return;
  const opener = await sessionOpener();
  await Promise.all(
    candidates.map(async (machine) => {
      const key = connectionKey(machine);
      let probe: Probe | null = null;
      const session = opener.open(machine.id, "probe");
      if (session) {
        try {
          const info = await session.ready(PROBE_TIMEOUT_MS);
          probe = { version: info.serverVersion, selfUpdate: info.selfUpdate, at: Date.now() };
        } catch {
          probe = null;
        } finally {
          session.close();
        }
      }
      const probes = { ...state.probes };
      const unreachable = { ...state.unreachable };
      if (probe) {
        probes[machine.id] = probe;
        delete unreachable[machine.id];
      } else if (!heldByApp(machine.id, getRemoteState().activeMachineId)) {
        // The last version it said stays; "offline" says the rest. The
        // machine in use is reachable while the app's own connection answers.
        unreachable[machine.id] = true;
      }
      const stillProbing = { ...state.probing };
      delete stillProbing[machine.id];
      patch({
        probes,
        unreachable,
        probing: stillProbing,
        probed: { ...state.probed, [machine.id]: { at: Date.now(), key } },
      });
    }),
  );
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
          include_side_chats: true,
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

/**
 * Asks whether the running turns on `request`'s machines may stop. Questions
 * wait for the one before them; one for a cancelled batch is never shown.
 */
function askToStop(request: ConfirmRequest, batch?: Batch): Promise<boolean> {
  const current = onThisAccount();
  const asked = confirmQueue.then(() =>
    batch?.cancelled || !current()
      ? false
      : new Promise<boolean>((resolve) => {
          answerConfirm = resolve;
          patch({ confirm: request });
        }),
  );
  confirmQueue = asked.catch(() => false);
  return asked;
}

function newRequestId(): string {
  const random = globalThis.crypto?.randomUUID?.();
  return random ?? `upd-${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
}

function fail(failure: RunFailure): HostRun {
  return { kind: "failed", failure };
}

const CANCELLED: HostRun = { kind: "failed", failure: { kind: "cancelled" } };

/** What one machine's run may do on the person's behalf. */
export type RunOptions = {
  /** The person agreed to stop this machine's running turns. */
  consented: boolean;
  /**
   * Asked when the machine refuses the commit for `running` turns and installs
   * and `terminals` open terminals the person had not agreed to stop; true to
   * stop them.
   */
  confirmWork: (running: number, terminals: number) => Promise<boolean>;
};

/** A run that is under way. */
export type RunHandle = {
  /** The final run. */
  done: Promise<HostRun>;
  /**
   * Stops a run that was not committed: its preparation is cancelled on the
   * machine and the run ends cancelled. A committed install is followed on.
   */
  abandon(): void;
};

/**
 * One machine's update on its own session: prepare, commit as soon as it is
 * ready, then wait for the machine to come back on the prepared version.
 */
export function startRun(
  session: HostSession,
  options: RunOptions,
  report: (run: HostRun) => void,
): RunHandle {
  const requestId = newRequestId();
  let settled = false;
  /** The commit was asked for (once, whatever frames repeat). */
  let commitStarted = false;
  /** The commit went to the machine and was not refused for turns. */
  let committed = false;
  let target: string | null = null;
  let wentDown = false;
  let timer: ReturnType<typeof setTimeout> | null = null;
  const stops: Array<() => void> = [];
  let resolveDone: (run: HostRun) => void = () => {};
  const done = new Promise<HostRun>((resolve) => {
    resolveDone = resolve;
  });

  const finish = (run: HostRun) => {
    if (settled) return;
    settled = true;
    if (timer) clearTimeout(timer);
    for (const stop of stops) stop();
    report(run);
    resolveDone(run);
  };
  const arm = (ms: number, onTimeout: () => void) => {
    if (timer) clearTimeout(timer);
    timer = setTimeout(onTimeout, ms);
  };
  /** Cancels the preparation on the machine, then ends with `run`. */
  const withdraw = (run: HostRun) => {
    if (settled) return;
    settled = true;
    if (timer) clearTimeout(timer);
    for (const stop of stops) stop();
    void session
      .request(
        { type: "cancel_host_update", request_id: requestId },
        { timeoutMs: CANCEL_TIMEOUT_MS },
      )
      .catch(() => {})
      .finally(() => {
        report(run);
        resolveDone(run);
      });
  };

  const commit = async (stopRunningTurns: boolean, stopTerminals: boolean): Promise<void> => {
    if (settled) return;
    committed = true;
    try {
      const answer = await session.request({
        type: "commit_host_update",
        request_id: requestId,
        stop_running_turns: stopRunningTurns,
        stop_terminals: stopTerminals,
      });
      if (answer.type === "host_update" && answer.refused) {
        const refused = answer.refused;
        if (refused.kind === "active_turns" && !(stopRunningTurns && stopTerminals)) {
          // Turns started on a machine the person was not asked about, or its
          // terminals are open, which only the machine knows; the preparation
          // stays while they decide.
          committed = false;
          const terminals = refused.terminals ?? 0;
          const agreed = await options.confirmWork(refused.count - terminals, terminals);
          if (settled) return;
          if (!agreed) {
            withdraw(CANCELLED);
            return;
          }
          await commit(true, true);
          return;
        }
        finish(fail({ kind: "daemon", failure: refused, detail: null }));
        return;
      }
    } catch {
      // The daemon may stop before it answers; the reconnect decides.
      if (!wentDown && !settled) report({ kind: "restarting", version: target ?? "" });
    }
    if (!settled) arm(RETURN_TIMEOUT_MS, () => finish(fail({ kind: "didNotComeBack" })));
  };

  stops.push(
    session.onHostUpdate((event) => {
      if (event.request_id !== requestId || settled) return;
      const stage = event.state;
      if (stage.stage === "ready_to_install") {
        target = stage.target_version;
        report({ kind: "installing", version: target });
        if (!commitStarted) {
          commitStarted = true;
          void commit(options.consented, false);
        }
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
  arm(PREPARE_TIMEOUT_MS, () =>
    committed ? finish(fail({ kind: "unreachable" })) : withdraw(fail({ kind: "unreachable" })),
  );
  session
    .request({ type: "prepare_host_update", request_id: requestId })
    .then((answer) => {
      if (answer.type === "host_update" && answer.refused) {
        finish(fail({ kind: "daemon", failure: answer.refused, detail: null }));
      }
    })
    .catch(() => finish(fail({ kind: "unreachable" })));

  return {
    done,
    abandon() {
      if (!committed) withdraw(CANCELLED);
    },
  };
}

/** [`startRun`] for one machine, resolving with its final run. */
export function runOnSession(
  session: HostSession,
  options: RunOptions,
  report: (run: HostRun) => void,
): Promise<HostRun> {
  return startRun(session, options, report).done;
}

/** One "Update all" or one machine's update. */
type Batch = { cancelled: boolean; handles: RunHandle[] };

function cancelBatch(batch: Batch): void {
  batch.cancelled = true;
  for (const handle of batch.handles) handle.abandon();
}

/** Clears a run's row after a while, unless something replaced it. */
function settle(machineId: string, run: HostRun): void {
  const probe = state.probes[machineId];
  if (run.kind === "updated" && probe) {
    patch({ probes: { ...state.probes, [machineId]: { ...probe, version: run.version } } });
  }
  // The machine's own feed just said there is nothing newer: a release it
  // offered before (since pulled) is not offered again.
  if (run.kind === "upToDate" && probe?.selfUpdate) {
    patch({
      probes: {
        ...state.probes,
        [machineId]: {
          ...probe,
          selfUpdate: withAvailable(probe.selfUpdate, null),
          at: Date.now(),
        },
      },
    });
  }
  if (run.kind === "failed" && run.failure.kind === "cancelled") {
    dismissRun(machineId);
    return;
  }
  if (run.kind === "updated" || run.kind === "upToDate") {
    setTimeout(() => {
      if (state.runs[machineId] === run) dismissRun(machineId);
    }, DISMISS_MS);
  }
}

/** How a set of updates ended: `cancelled` when the person said no. */
export type BatchOutcome = "done" | "cancelled";

type Opened = {
  target: UpdateTarget;
  session: HostSession;
  running: number | null;
  /** Its daemon continues running turns after a restart (ADR-117). */
  continues: boolean;
};

/**
 * Updates `targets`: counts the turns each would stop, asks once about the
 * machines where any run, then updates every machine at the same time. Only
 * the machines the person agreed about stop their turns; one where turns
 * started meanwhile is asked about on its own. A "no" cancels them all.
 */
export async function updateMachines(
  targets: ReadonlyArray<UpdateTarget>,
  stillCurrent: () => boolean = onThisAccount(),
  failed?: Set<string>,
): Promise<BatchOutcome> {
  // A machine whose update failed in this batch, for Update all's restart
  // (ADR-161); a "no" is not a failure.
  const failRun = (machineId: string, run: HostRun) => {
    setRun(machineId, run);
    if (run.kind === "failed" && run.failure.kind !== "cancelled") failed?.add(machineId);
  };
  const local = await resolveThisAppsMachine();
  // Signed out (or into another account) meanwhile: nothing goes out.
  if (!stillCurrent()) return "cancelled";
  // Until this app knows its own machine, any target may be it.
  if (thisAppUnknown()) return "done";
  // This app's own machine updates with the app, never from here.
  const fresh = targets.filter(
    (target) => target.machineId !== local && !runActive(state.runs[target.machineId]),
  );
  if (fresh.length === 0) return "done";
  const opener = await sessionOpener();
  if (!stillCurrent()) return "cancelled";
  const opened: Opened[] = [];
  for (const target of fresh) {
    const session = opener.open(target.machineId, "update");
    if (!session) {
      failRun(target.machineId, fail({ kind: "unreachable" }));
      continue;
    }
    setRun(target.machineId, { kind: "checking" });
    opened.push({ target, session, running: null, continues: false });
  }
  await Promise.all(
    opened.map(async (entry) => {
      try {
        const info = await entry.session.ready(PROBE_TIMEOUT_MS);
        entry.continues = info.continueAfterRestart === true;
        entry.running = await runningTurns(entry.session);
      } catch {
        entry.running = -1;
      }
    }),
  );
  const dropAll = () => {
    const runs = { ...state.runs };
    for (const entry of opened) {
      delete runs[entry.target.machineId];
      entry.session.close();
    }
    patch({ runs });
    return "cancelled" as const;
  };
  if (!stillCurrent()) return dropAll();
  const reachable = opened.filter((entry) => {
    if (entry.running !== -1) return true;
    failRun(entry.target.machineId, fail({ kind: "unreachable" }));
    entry.session.close();
    return false;
  });
  const asking = machinesToConfirm(
    reachable.map((entry) => ({
      machineId: entry.target.machineId,
      name: entry.target.name,
      running: entry.running,
      // Only a machine that does is marked, so the question for one that
      // stops its turns reads as it always has.
      ...(entry.continues ? { continues: true } : {}),
    })),
  );
  if (asking.length > 0 && !(await askToStop({ machines: asking }))) {
    const runs = { ...state.runs };
    for (const entry of reachable) {
      delete runs[entry.target.machineId];
      entry.session.close();
    }
    patch({ runs });
    return "cancelled";
  }
  if (!stillCurrent()) return dropAll();
  const consented = new Set(asking.map((entry) => entry.machineId));
  const batch: Batch = { cancelled: false, handles: [] };
  activeBatches.add(batch);
  await Promise.all(
    reachable.map(async (entry) => {
      const { machineId, name } = entry.target;
      const handle = startRun(
        entry.session,
        {
          consented: consented.has(machineId),
          confirmWork: async (running, terminals) => {
            const machine = { machineId, name, running, ...(terminals > 0 ? { terminals } : {}) };
            const agreed = await askToStop({ machines: [machine] }, batch);
            if (!agreed) cancelBatch(batch);
            return agreed;
          },
        },
        (next) => setRun(machineId, next),
      );
      batch.handles.push(handle);
      const run = await handle.done;
      entry.session.close();
      if (run.kind === "failed" && run.failure.kind !== "cancelled") failed?.add(machineId);
      settle(machineId, run);
    }),
  ).finally(() => activeBatches.delete(batch));
  return batch.cancelled ? "cancelled" : "done";
}

/** Updates one machine; never this app's own. */
export async function updateMachine(machineId: string): Promise<BatchOutcome> {
  const machine = getRemoteState().machines.find((candidate) => candidate.id === machineId);
  // Removed on this device: nothing here updates it until Add back.
  if (!machine || isRemovedHere(machineId)) return "done";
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
 * then every machine's harness updates (ADR-161), and then this app's own
 * downloaded update, which restarts it. This app's restart is held
 * meanwhile, so no click restarts it first. A "no" to stopping running work
 * cancels all of it, this app's restart included.
 */
export function updateAll(): Promise<BatchOutcome> {
  // A second click, or "Update all" from another view, joins the one running.
  if (batchRun) return batchRun;
  const run = runUpdateAll().finally(() => {
    if (batchRun === run) batchRun = null;
  });
  batchRun = run;
  return run;
}

async function runUpdateAll(): Promise<BatchOutcome> {
  const current = onThisAccount();
  // The machines whose harnesses this run updates, fixed now, before
  // anything waits: a machine added, or another account signed in
  // meanwhile, gets nothing.
  const harnessMachines = new Set(eligibleHarnessMachines());
  patch({ batch: true, harnessRun: null });
  // The person's own "Restart to update" waits too, so this app is last
  // whoever clicks what.
  const release = holdAppRestart();
  let outcome: BatchOutcome;
  let summary: HarnessRunSummary | null = null;
  let localBusy: boolean | null | undefined;
  // Machines whose rein update failed in this run: their rows must stay
  // readable, so this app does not restart over them.
  const hostFailed = new Set<string>();
  try {
    // Known before the targets, so this app's machine is never one; the
    // account is checked again once it is.
    await resolveThisAppsMachine();
    outcome = current()
      ? await updateMachines(updateAllPlan().targets, current, hostFailed)
      : "cancelled";
    if (outcome !== "cancelled" && current()) {
      const harnesses = await updateHarnessesEverywhere(harnessMachines, current, localKey());
      localBusy = harnesses.localBusy;
      if (current()) {
        summary = summarizeHarnessRun(harnesses, [...hostFailed]);
        patch({ harnessRun: summary });
      }
    }
  } finally {
    if (current()) patch({ batch: false });
    release();
  }
  if (outcome === "cancelled" || !current()) return "cancelled";
  if (updateAllPlan().localReady && summary) {
    // A restart now would close the summary before it could be read, or
    // stop work still running here: the person restarts when ready. The
    // restart itself checks this computer once more and holds its installs
    // closed until it stops rein, so none starts in between (ADR-161).
    const check = restartsQuietly(summary, localBusy) ? await restartWhenFree(current) : null;
    if (check?.kind !== "restarting" && current()) {
      const block: RestartBlock | undefined =
        check?.kind === "blocked"
          ? check.reason
          : localBusy === true
            ? "installs"
            : localBusy === false
              ? undefined
              : "unknown";
      patch({
        harnessRun: { ...summary, restartWaiting: true, ...(block ? { restartBlock: block } : {}) },
      });
    }
  }
  return outcome;
}

/**
 * This desktop app's own machine as the harness controllers key it: its
 * machine on the account, or the front when that is this app's daemon off
 * the account. `null` when unknown.
 */
function localKey(): string | null {
  if (shellKind() !== "desktop") return null;
  const local = thisAppsMachine();
  if (local) return local;
  return frontKey() === THIS_MACHINE ? THIS_MACHINE : null;
}

/** "Restart to update" in the Update all notice: the restart it left to the person. */
export async function restartAfterUpdateAll(): Promise<void> {
  // Checks this computer again: a turn or an install there opens the
  // question, which says what the restart stops.
  const check = await requestAppRestart();
  if (check.kind === "restarting" && state.harnessRun?.restartWaiting) {
    patch({ harnessRun: { ...state.harnessRun, restartWaiting: false } });
  }
}

/** The machines table closed the harness summary. */
export function dismissHarnessRun(): void {
  if (state.harnessRun) patch({ harnessRun: null });
}

// Leaving the account: an "Update all" on it sends nothing more and does
// not restart this app.
onAccountTeardown(() => {
  accountGeneration += 1;
  batchRun = null;
  // What was not committed yet is withdrawn, and an open question is
  // answered no: nothing more goes to the old account's machines.
  for (const batch of [...activeBatches]) cancelBatch(batch);
  if (answerConfirm) answerConfirmation(false);
  if (state.batch || state.harnessRun) patch({ batch: false, harnessRun: null });
});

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

/** Test hook: how this app's loopback daemon answers. */
export function setLoopbackForTests(next: (() => Promise<LoopbackHello | null>) | null): void {
  loopback = next ?? askLoopback;
  asking = null;
}

export function resetHostUpdatesForTests(): void {
  state = initial;
  batchRun = null;
  answerConfirm = null;
  confirmQueue = Promise.resolve();
  asking = null;
  for (const listener of listeners) listener();
}
