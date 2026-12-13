/**
 * Providers on every machine (ADR-138).
 *
 * Settings → Harnesses lists the machine the app is connected to through
 * `harnessStore` (its own client, with setup and ACP agents), and every other
 * machine on the account here: while the page is open, each reachable one
 * gets a session of its own (the same opener as remote rein updates,
 * ADR-095), which reads its versions, runs its updates and follows their
 * output. Switching machines is not needed and does not happen.
 *
 * A machine that is turned off, offline or not paired with this device is
 * not asked; the page says why. A session that cannot update (no admin
 * scope) still lists versions, and the page says so instead of offering
 * buttons that would fail.
 */

import { useSyncExternalStore } from "react";

import { getRemoteState, machineVerified } from "@/features/remote/remoteStore";
import type { HarnessKind, HarnessUpdateEvent, HarnessVersionInfo, MachineSummary } from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { machineEnabled } from "@/lib/host-switch";
import { getState as getAppState } from "@/lib/store/appStore";
import { type HostSession, sessionOpener } from "../hostUpdates/hostSessions";
import { connectionKey } from "../hostUpdates/hostUpdateStore";
import {
  getHarnessState,
  type HarnessResult,
  harnessUpdatable,
  updateAllHarnesses,
} from "./harnessStore";

/** How long a machine's handshake may take before it counts as unreachable. */
const READY_TIMEOUT_MS = 12_000;
/** Longest an Update all waits for one harness before moving on. */
const UPDATE_STEP_MS = 10 * 60_000;
/** Output kept per harness. */
const MAX_OUTPUT_LINES = 200;

/** Why a machine on the account is not asked for its providers. */
export type ProvidersSkip = "turnedOff" | "offline" | "notPaired";

/** One other machine's providers, as its session read them. */
export type MachineProviders = {
  /**
   * `connecting` until the first list arrives; `unreachable` when the
   * session could not open; `failed` when the machine answered with an error.
   */
  phase: "connecting" | "ready" | "unreachable" | "failed";
  rows: HarnessVersionInfo[];
  /** The machine's own error text, when `phase` is `failed`. */
  error: string | null;
  /**
   * Whether this session may update (updating needs the admin scope), as the
   * machine said in its handshake; `null` when an older daemon did not say.
   */
  canUpdate: boolean | null;
  /** A reload runs. */
  loading: boolean;
  updating: Partial<Record<HarnessKind, boolean>>;
  output: Partial<Record<HarnessKind, string[]>>;
  results: Partial<Record<HarnessKind, HarnessResult>>;
  /** That machine's Update all works through its list. */
  updatingAll: boolean;
};

export type FleetProvidersState = {
  machines: Readonly<Record<string, MachineProviders>>;
  /** "Update all providers" runs across machines. */
  everywhere: boolean;
};

const initial: FleetProvidersState = { machines: {}, everywhere: false };

let state = initial;
const listeners = new Set<() => void>();

function patch(next: Partial<FleetProvidersState>): void {
  state = { ...state, ...next };
  for (const listener of listeners) listener();
}

function patchMachine(machineId: string, next: Partial<MachineProviders>): void {
  const current = state.machines[machineId];
  if (!current) return;
  patch({ machines: { ...state.machines, [machineId]: { ...current, ...next } } });
}

export function getFleetProviders(): FleetProvidersState {
  return state;
}

export function useFleetProviders<T>(selector: (value: FleetProvidersState) => T): T {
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
// Which machines are asked
// ---------------------------------------------------------------------------

/**
 * Why `machine` is not asked for its providers, or `null` when it is. The
 * machine the app is connected to is never asked here: `harnessStore` shows it.
 */
export function providersSkip(machine: MachineSummary): ProvidersSkip | null {
  if (!machineEnabled(machine)) return "turnedOff";
  if (!machine.online) return "offline";
  // A machine this device never paired with refuses the session anyway.
  if (machineVerified(getRemoteState(), machine.id) === "no") return "notPaired";
  return null;
}

/** The other machines on the account, in the relay's order. */
export function otherMachines(machines: ReadonlyArray<MachineSummary>): MachineSummary[] {
  const active = getRemoteState().activeMachineId;
  return machines.filter((machine) => machine.id !== active);
}

/**
 * The machines a session is open to and their connections, as one string:
 * when it changes, sessions are opened or closed.
 */
export function providersSignature(machines: ReadonlyArray<MachineSummary>): string {
  return otherMachines(machines)
    .filter((machine) => providersSkip(machine) === null)
    .map((machine) => `${machine.id}=${connectionKey(machine)}`)
    .join(";");
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

type Open = { session: HostSession; key: string; stops: Array<() => void> };

const sessions = new Map<string, Open>();
/** Pages watching; sessions stay open while at least one does. */
let watchers = 0;
/** Bumped on every sync, so an opener that resolves late does not reopen. */
let generation = 0;

function blank(): MachineProviders {
  return {
    phase: "connecting",
    rows: [],
    error: null,
    canUpdate: null,
    loading: false,
    updating: {},
    output: {},
    results: {},
    updatingAll: false,
  };
}

function busy(machineId: string): boolean {
  const entry = state.machines[machineId];
  if (!entry) return false;
  return entry.updatingAll || Object.values(entry.updating).some(Boolean);
}

function closeSession(machineId: string): void {
  const open = sessions.get(machineId);
  if (!open) return;
  sessions.delete(machineId);
  for (const stop of open.stops) stop();
  open.session.close();
}

function forget(machineId: string): void {
  closeSession(machineId);
  if (!state.machines[machineId]) return;
  const machines = { ...state.machines };
  delete machines[machineId];
  patch({ machines });
}

/** Applies one streamed update event from `machineId`. */
function applyEvent(machineId: string, event: HarnessUpdateEvent): void {
  const entry = state.machines[machineId];
  if (!entry) return;
  if (event.type === "output") {
    const lines = [...(entry.output[event.harness] ?? []), event.line].slice(-MAX_OUTPUT_LINES);
    patchMachine(machineId, { output: { ...entry.output, [event.harness]: lines } });
    return;
  }
  patchMachine(machineId, {
    updating: { ...entry.updating, [event.harness]: false },
    results: { ...entry.results, [event.harness]: { ok: event.ok, message: event.message } },
  });
  // The daemon re-detected the version; read it back.
  void loadMachine(machineId);
  // The page closed while this update ran; nothing else is followed now.
  if (watchers === 0 && !busy(machineId)) forget(machineId);
}

async function connect(machine: MachineSummary, ticket: number): Promise<void> {
  const machineId = machine.id;
  const opener = await sessionOpener();
  // Another sync (or the page closing) came first.
  if (ticket !== generation || watchers === 0 || sessions.has(machineId)) return;
  const session = opener.open(machineId, "providers");
  patch({
    machines: {
      ...state.machines,
      [machineId]: { ...blank(), ...pickRun(state.machines[machineId]) },
    },
  });
  if (!session) {
    patchMachine(machineId, { phase: "unreachable" });
    return;
  }
  const open: Open = { session, key: connectionKey(machine), stops: [] };
  sessions.set(machineId, open);
  open.stops.push(session.onHarnessEvent((event) => applyEvent(machineId, event)));
  try {
    const info = await session.ready(READY_TIMEOUT_MS);
    if (sessions.get(machineId) !== open) return;
    patchMachine(machineId, { canUpdate: info.selfUpdate ? info.selfUpdate.allowed : null });
  } catch {
    if (sessions.get(machineId) !== open) return;
    patchMachine(machineId, { phase: "unreachable" });
    closeSession(machineId);
    return;
  }
  // A daemon that restarted lost its running updates; read again.
  let first = true;
  open.stops.push(
    session.onReady((info) => {
      if (first) {
        first = false;
        return;
      }
      patchMachine(machineId, {
        canUpdate: info.selfUpdate ? info.selfUpdate.allowed : null,
        updating: {},
        updatingAll: false,
      });
      void loadMachine(machineId);
    }),
  );
  await loadMachine(machineId);
}

/** A run that outlives a reconnect of the page (output and results). */
function pickRun(entry: MachineProviders | undefined): Partial<MachineProviders> {
  if (!entry) return {};
  return { output: entry.output, results: entry.results };
}

/** Reads one machine's versions again. Resolves whether the list was read. */
export async function loadMachine(machineId: string): Promise<boolean> {
  const open = sessions.get(machineId);
  if (!open || !state.machines[machineId]) return false;
  patchMachine(machineId, { loading: true });
  try {
    const response = await open.session.request({ type: "list_harness_versions" });
    if (sessions.get(machineId) !== open) return false;
    if (response.type !== "harness_versions") {
      patchMachine(machineId, { loading: false });
      return false;
    }
    patchMachine(machineId, {
      phase: "ready",
      rows: response.harnesses,
      error: null,
      loading: false,
    });
    return true;
  } catch (error) {
    if (sessions.get(machineId) !== open) return false;
    const proto = toProtoError(error);
    const entry = state.machines[machineId];
    patchMachine(machineId, {
      loading: false,
      // A list read before stays; the error says it is not fresh.
      phase: entry && entry.rows.length > 0 ? "ready" : "failed",
      error: proto.hint ? `${proto.message} ${proto.hint}` : proto.message,
    });
    return false;
  }
}

/**
 * Opens a session to every reachable other machine, and closes the ones
 * that went away, were turned off or changed connection. Does nothing while
 * no page watches.
 */
export function syncProviderSessions(): void {
  if (watchers === 0) return;
  generation += 1;
  const ticket = generation;
  const machines = getRemoteState().machines;
  const others = otherMachines(machines);
  const wanted = new Set<string>();
  for (const machine of others) {
    if (providersSkip(machine) !== null) continue;
    wanted.add(machine.id);
    const open = sessions.get(machine.id);
    if (open && open.key === connectionKey(machine)) continue;
    if (open) closeSession(machine.id);
    void connect(machine, ticket);
  }
  for (const machineId of Object.keys(state.machines)) {
    if (!wanted.has(machineId)) forget(machineId);
  }
  for (const machineId of [...sessions.keys()]) {
    if (!wanted.has(machineId)) forget(machineId);
  }
}

/**
 * The page opened: sessions follow the account's machines until the
 * returned release. Updates still running then are followed to their end.
 */
export function watchProviders(): () => void {
  watchers += 1;
  syncProviderSessions();
  let released = false;
  return () => {
    if (released) return;
    released = true;
    watchers -= 1;
    if (watchers > 0) return;
    generation += 1;
    for (const machineId of Object.keys(state.machines)) {
      if (!busy(machineId)) forget(machineId);
    }
  };
}

/** Tries a machine again after it could not be reached. */
export function retryMachine(machineId: string): void {
  forget(machineId);
  syncProviderSessions();
}

// ---------------------------------------------------------------------------
// Updating
// ---------------------------------------------------------------------------

/** Updates one provider on another machine. */
export async function updateMachineHarness(machineId: string, harness: HarnessKind): Promise<void> {
  const open = sessions.get(machineId);
  const entry = state.machines[machineId];
  if (!open || !entry || entry.canUpdate === false) return;
  const { [harness]: _result, ...results } = entry.results;
  patchMachine(machineId, {
    updating: { ...entry.updating, [harness]: true },
    output: { ...entry.output, [harness]: [] },
    results,
  });
  try {
    await open.session.request({ type: "update_harness", harness });
  } catch (error) {
    const proto = toProtoError(error);
    const now = state.machines[machineId];
    if (!now) return;
    patchMachine(machineId, {
      updating: { ...now.updating, [harness]: false },
      results: {
        ...now.results,
        [harness]: {
          ok: false,
          message: proto.hint ? `${proto.message} ${proto.hint}` : proto.message,
        },
      },
    });
  }
}

/** Resolves once `harness` on `machineId` has no update running (or after the step limit). */
function whenIdle(machineId: string, harness: HarnessKind): Promise<void> {
  return new Promise((resolve) => {
    const done = () => {
      listeners.delete(check);
      clearTimeout(timer);
      resolve();
    };
    const check = () => {
      if (state.machines[machineId]?.updating[harness] !== true) done();
    };
    const timer = setTimeout(done, UPDATE_STEP_MS);
    listeners.add(check);
    check();
  });
}

/** The providers on `entry` that rein can update now. */
export function updatableOn(entry: MachineProviders | undefined): HarnessKind[] {
  if (entry?.phase !== "ready" || entry.canUpdate === false) return [];
  return entry.rows.filter(harnessUpdatable).map((row) => row.harness);
}

/**
 * Updates each provider on one machine in turn, as the connected machine's
 * Update all does: two package-manager installs never write the same
 * global prefix at once.
 */
export async function updateAllOnMachine(machineId: string): Promise<void> {
  const entry = state.machines[machineId];
  if (!entry || entry.updatingAll) return;
  const harnesses = updatableOn(entry);
  if (harnesses.length === 0) return;
  patchMachine(machineId, { updatingAll: true });
  try {
    for (const harness of harnesses) {
      if (!sessions.has(machineId)) break;
      if (state.machines[machineId]?.updating[harness] !== true) {
        await updateMachineHarness(machineId, harness);
      }
      await whenIdle(machineId, harness);
    }
  } finally {
    patchMachine(machineId, { updatingAll: false });
  }
}

/** The connected machine's providers rein can update now. */
export function updatableHere(): HarnessKind[] {
  if (getAppState().connection.status !== "online") return [];
  return getHarnessState()
    .rows.filter(harnessUpdatable)
    .map((row) => row.harness);
}

/** How many updates "Update all providers" would run, and on which machines. */
export function everywherePlan(): { count: number; machineIds: string[] } {
  const machineIds: string[] = [];
  let count = 0;
  const here = updatableHere();
  const active = getRemoteState().activeMachineId;
  if (here.length > 0) {
    count += here.length;
    if (active) machineIds.push(active);
  }
  for (const [machineId, entry] of Object.entries(state.machines)) {
    const updatable = updatableOn(entry);
    if (updatable.length === 0) continue;
    count += updatable.length;
    machineIds.push(machineId);
  }
  return { count, machineIds };
}

/**
 * "Update all providers": every machine reachable from here at the same
 * time, each working through its own list one provider at a time.
 */
export async function updateEverywhere(): Promise<void> {
  if (state.everywhere) return;
  patch({ everywhere: true });
  try {
    const here = updatableHere();
    await Promise.all([
      here.length > 0 ? updateAllHarnesses(here) : Promise.resolve(),
      ...Object.keys(state.machines).map((machineId) => updateAllOnMachine(machineId)),
    ]);
  } finally {
    patch({ everywhere: false });
  }
}

/** Test hook. */
export function resetFleetProvidersForTests(): void {
  for (const machineId of [...sessions.keys()]) closeSession(machineId);
  watchers = 0;
  generation = 0;
  state = initial;
  for (const listener of listeners) listener();
}
