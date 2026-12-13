/**
 * Harnesses on every machine (ADR-138).
 *
 * Settings → Harnesses lists every machine on the account. Each machine has
 * one controller here, keyed by its machine id, and the controller owns all
 * of that machine's harness work: its connection, the listener for its
 * update output, its list of versions and its install queue.
 *
 * - **The machine in front** borrows the app's own client, bound when its
 *   controller starts (`borrowedSession`). Nothing in a run looks up "the
 *   current client" later, so a run started there keeps talking to that
 *   machine. Switching machines keeps that client connected in the
 *   background (ADR-115), and the run goes on over it to its end. If the
 *   client stops being that machine's connection (a restart of the
 *   connection, sign-out, the machine removed), the controller ends with
 *   its running rows marked interrupted.
 * - **Every other reachable machine** gets a session of its own while the
 *   page is open (the opener of remote rein updates, ADR-095), subscribed to
 *   its `hosts` topic only.
 *
 * Every way a run ends (finished, refused, failed, the end of an Update all,
 * an interruption) goes through `releaseIfIdle`, which closes a controller
 * nobody needs any more: idle, and either no page watches or its machine
 * now wants the other kind of connection. Leaving the account tears every
 * controller down whether or not a page watches.
 *
 * A reconnect re-reads the permissions and the versions; output streamed
 * while the connection was down is lost, so the rows that were updating are
 * settled as interrupted instead of spinning forever, and an Update all
 * stops there.
 */

import { useSyncExternalStore } from "react";

import { getRemoteState, machineVerified, onAccountTeardown } from "@/features/remote/remoteStore";
import type {
  HarnessKind,
  HarnessUpdateEvent,
  HarnessVersionInfo,
  MachineSummary,
  SelfUpdate,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import type { ReadyInfo } from "@/lib/client/types";
import { machineEnabled } from "@/lib/host-switch";
import { i18n } from "@/lib/i18n";
import {
  type AppState,
  clientFor,
  getState as getAppState,
  machineRef,
  onClientChange,
} from "@/lib/store/appStore";
import { LOCAL_MACHINE, machineIdOf } from "@/lib/store/machines";
import {
  borrowedSession,
  connectionKey,
  type HostSession,
  sessionOpener,
} from "../hostUpdates/hostSessions";
import {
  getHarnessState,
  type HarnessResult,
  harnessUpdatable,
  loadHarnessVersions,
} from "./harnessStore";

/** How long a machine's handshake may take before it counts as unreachable. */
const READY_TIMEOUT_MS = 12_000;
/**
 * The longest a machine may stay "checking" before the page stops waiting
 * for it: the handshake, then the list request.
 */
export const CHECK_LIMIT_MS = 30_000;
/** Longest an Update all waits for one harness before moving on. */
const UPDATE_STEP_MS = 10 * 60_000;
/** Output kept per harness. */
const MAX_OUTPUT_LINES = 200;

/**
 * The key of the machine in front when it is on no account (a direct
 * pairing, or a desktop not signed in): it has no machine id.
 */
export const THIS_MACHINE = "@this";

/** Why a machine on the account is not asked for its harnesses. */
export type ProvidersSkip = "turnedOff" | "offline" | "notPaired";

/** One machine's harnesses, as its controller read them. */
export type MachineProviders = {
  /**
   * `connecting` until the first list arrives; `unreachable` when the
   * session could not open in time; `failed` when the machine answered with
   * an error.
   */
  phase: "connecting" | "ready" | "unreachable" | "failed";
  rows: HarnessVersionInfo[];
  /** The machine's own error text, when the last read failed. */
  error: string | null;
  /**
   * Whether this connection may update (updating needs the admin scope), as
   * the machine said in its handshake; `null` when an older daemon did not
   * say.
   */
  canUpdate: boolean | null;
  /** The connection answers now; Update now waits while it reconnects. */
  online: boolean;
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
  /** "Update all harnesses" runs across machines. */
  everywhere: boolean;
};

const initial: FleetProvidersState = { machines: {}, everywhere: false };

let state = initial;
const listeners = new Set<() => void>();

function patch(next: Partial<FleetProvidersState>): void {
  state = { ...state, ...next };
  for (const listener of [...listeners]) listener();
}

function setEntry(key: string, entry: MachineProviders): void {
  patch({ machines: { ...state.machines, [key]: entry } });
}

function dropEntry(key: string): void {
  if (!state.machines[key]) return;
  const machines = { ...state.machines };
  delete machines[key];
  patch({ machines });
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
// Which machine is which
// ---------------------------------------------------------------------------

/**
 * The account machine the app's front connection reaches, or null when it
 * reaches one that is on no account (or has not said yet). On a desktop the
 * front is often its own daemon over loopback (`local`): its hello names its
 * machine, so that machine is not listed a second time as another one.
 */
export function frontMachineId(app: AppState = getAppState()): string | null {
  const focused = machineIdOf(app.focus);
  if (focused) return focused;
  if (app.focus === LOCAL_MACHINE) return app.daemonMachineId ?? null;
  return getRemoteState().activeMachineId;
}

/** The controller key of the machine in front. */
export function frontKey(app: AppState = getAppState()): string {
  return frontMachineId(app) ?? THIS_MACHINE;
}

/**
 * Why `machine` is not asked for its harnesses, or `null` when it is. The
 * machine in front is always asked, through the app's own connection.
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
  const front = frontMachineId();
  return machines.filter((machine) => machine.id !== front);
}

/**
 * The machines a session is open to and their connections, plus the machine
 * in front, as one string: when it changes, controllers start or end.
 */
export function providersSignature(machines: ReadonlyArray<MachineSummary>): string {
  const others = otherMachines(machines)
    .filter((machine) => providersSkip(machine) === null)
    .map((machine) => `${machine.id}=${connectionKey(machine)}`);
  return [`front=${frontKey()}`, ...others].join(";");
}

/** What kind of connection a machine's controller should have now, if any. */
function wantedKind(key: string): "borrowed" | "side" | null {
  if (key === frontKey()) return "borrowed";
  const machine = getRemoteState().machines.find((candidate) => candidate.id === key);
  if (!machine || providersSkip(machine) !== null) return null;
  return "side";
}

// ---------------------------------------------------------------------------
// Controllers
// ---------------------------------------------------------------------------

/** Every machine's controller, by machine id (`THIS_MACHINE` for the front off-account). */
const controllers = new Map<string, Controller>();
/** Machines whose side session is being opened. */
const starting = new Set<string>();
/** Pages watching; controllers start for them and stay while at least one does. */
let watchers = 0;

function blank(online: boolean): MachineProviders {
  return {
    phase: "connecting",
    rows: [],
    error: null,
    canUpdate: null,
    online,
    loading: false,
    updating: {},
    output: {},
    results: {},
    updatingAll: false,
  };
}

/** A run that outlives its controller (a reconnect or a switch): output and results. */
function pickRun(entry: MachineProviders | undefined): Partial<MachineProviders> {
  if (!entry) return {};
  return { output: entry.output, results: entry.results };
}

function canUpdateOf(selfUpdate: SelfUpdate | null | undefined): boolean | null {
  return selfUpdate ? selfUpdate.allowed : null;
}

function errorText(error: unknown): string {
  const proto = toProtoError(error);
  return proto.hint ? `${proto.message} ${proto.hint}` : proto.message;
}

/** A result for a row whose update this app lost track of. */
function interrupted(): HarnessResult {
  return {
    ok: false,
    interrupted: true,
    message: i18n.t("settings:harnesses.interrupted"),
  };
}

class Controller {
  private readonly stops: Array<() => void> = [];
  private closed = false;
  /** Bumped by each Update all and by each interruption, so a stale queue stops. */
  private run = 0;
  private checkTimer: ReturnType<typeof setTimeout> | null = null;

  constructor(
    readonly key: string,
    readonly kind: "borrowed" | "side",
    private readonly session: HostSession,
    /** For a borrowed connection: the app's client it is, while it is that machine's. */
    private readonly borrowed: { client: ReinClient; alive: () => boolean } | null,
    /** The connection key it was opened over, for a side session. */
    readonly connection: string | null,
  ) {}

  /** Whether this is still its machine's controller. */
  private current(): boolean {
    return !this.closed && controllers.get(this.key) === this;
  }

  entry(): MachineProviders | undefined {
    return this.current() ? state.machines[this.key] : undefined;
  }

  private patch(next: Partial<MachineProviders>): void {
    const entry = this.entry();
    if (entry) setEntry(this.key, { ...entry, ...next });
  }

  busy(): boolean {
    const entry = this.entry();
    return Boolean(entry && (entry.updatingAll || Object.values(entry.updating).some(Boolean)));
  }

  /** Whether the borrowed client stopped being this machine's connection. */
  gone(): boolean {
    return this.borrowed !== null && !this.borrowed.alive();
  }

  /** Starts listening, reads the permissions and the first list. */
  async start(initial: { canUpdate: boolean | null; online: boolean }): Promise<void> {
    this.stops.push(this.session.onHarnessEvent((event) => this.apply(event)));
    this.stops.push(
      this.session.onStatus((snapshot) => {
        this.patch({ online: snapshot.status === "online" });
        if (snapshot.status === "offline" && this.gone()) this.end();
      }),
    );
    this.stops.push(this.session.onReady((info) => this.handshake(info)));
    this.checkTimer = setTimeout(() => {
      if (this.entry()?.phase === "connecting") this.patch({ phase: "unreachable" });
    }, CHECK_LIMIT_MS);
    if (this.kind === "side") {
      try {
        const info = await this.session.ready(READY_TIMEOUT_MS);
        if (!this.current()) return;
        this.patch({ canUpdate: canUpdateOf(info.selfUpdate), online: true });
      } catch {
        if (!this.current()) return;
        this.patch({ phase: "unreachable", online: false });
        this.dispose();
        return;
      }
    } else {
      this.patch(initial);
    }
    await this.load();
  }

  /**
   * A handshake: the permissions may have changed. After a reconnect,
   * whatever finished while the connection was down was not heard.
   */
  private handshake(info: ReadyInfo): void {
    if (!this.current()) return;
    this.patch({ canUpdate: canUpdateOf(info.selfUpdate), online: true });
    if (!info.reconnected) {
      // The app's client answered for the first time after this controller
      // started on it: its first read could not get through.
      if (this.kind === "borrowed" && this.entry()?.phase !== "ready") void this.load();
      return;
    }
    this.interrupt();
    void this.load();
  }

  /** Applies one streamed update event from this machine. */
  private apply(event: HarnessUpdateEvent): void {
    const entry = this.entry();
    if (!entry) return;
    if (event.type === "output") {
      const lines = [...(entry.output[event.harness] ?? []), event.line].slice(-MAX_OUTPUT_LINES);
      this.patch({ output: { ...entry.output, [event.harness]: lines } });
      return;
    }
    this.patch({
      updating: { ...entry.updating, [event.harness]: false },
      results: { ...entry.results, [event.harness]: { ok: event.ok, message: event.message } },
    });
    // The daemon re-detected the version; read it back.
    void this.load().finally(() => releaseIfIdle(this));
  }

  /** Reads this machine's versions again. Resolves whether the list was read. */
  async load(): Promise<boolean> {
    if (!this.entry()) return false;
    this.patch({ loading: true });
    // The front's list is the app's own (the sidebar counts it too), read
    // through the same client this controller borrowed.
    if (this.borrowed && this.borrowed.client === clientFor(getAppState().focus)) {
      const read = await loadHarnessVersions();
      const harness = getHarnessState();
      if (!this.entry()) return false;
      this.patch(
        read
          ? { phase: "ready", rows: harness.rows, error: null, loading: false }
          : {
              loading: false,
              phase: (this.entry()?.rows.length ?? 0) > 0 ? "ready" : "failed",
              error: harness.error ? errorText(harness.error) : null,
            },
      );
      return read;
    }
    try {
      const response = await this.session.request({ type: "list_harness_versions" });
      if (!this.entry()) return false;
      if (response.type !== "harness_versions") {
        this.patch({ loading: false });
        return false;
      }
      this.patch({ phase: "ready", rows: response.harnesses, error: null, loading: false });
      return true;
    } catch (error) {
      if (!this.entry()) return false;
      this.patch({
        loading: false,
        // A list read before stays; the error says it is not fresh.
        phase: (this.entry()?.rows.length ?? 0) > 0 ? "ready" : "failed",
        error: errorText(error),
      });
      return false;
    }
  }

  /** The harnesses rein can update here now. */
  updatable(): HarnessKind[] {
    return updatableOn(this.entry());
  }

  /** Updates one harness over this controller's own connection. */
  async update(harness: HarnessKind): Promise<void> {
    const entry = this.entry();
    if (!entry || entry.canUpdate === false || entry.updating[harness]) return;
    const { [harness]: _result, ...results } = entry.results;
    this.patch({
      updating: { ...entry.updating, [harness]: true },
      output: { ...entry.output, [harness]: [] },
      results,
    });
    try {
      await this.session.request({ type: "update_harness", harness });
    } catch (error) {
      const now = this.entry();
      if (!now) return;
      this.patch({
        updating: { ...now.updating, [harness]: false },
        results: { ...now.results, [harness]: { ok: false, message: errorText(error) } },
      });
      releaseIfIdle(this);
    }
  }

  /** Resolves once `harness` has no update running, the run was stopped, or the step limit passed. */
  private whenIdle(harness: HarnessKind, run: number): Promise<void> {
    return new Promise((resolve) => {
      const done = () => {
        listeners.delete(check);
        clearTimeout(timer);
        resolve();
      };
      const check = () => {
        if (this.run !== run || this.entry()?.updating[harness] !== true) done();
      };
      const timer = setTimeout(done, UPDATE_STEP_MS);
      listeners.add(check);
      check();
    });
  }

  /**
   * Updates each harness in turn: two package-manager installs never write
   * the same global prefix at once. Bound to this controller's connection
   * from the first install to the last.
   */
  async updateAll(): Promise<void> {
    const entry = this.entry();
    if (!entry || entry.updatingAll) return;
    const harnesses = this.updatable();
    if (harnesses.length === 0) return;
    this.run += 1;
    const run = this.run;
    this.patch({ updatingAll: true });
    try {
      for (const harness of harnesses) {
        if (this.run !== run || !this.entry()) break;
        if (this.entry()?.updating[harness] !== true) await this.update(harness);
        await this.whenIdle(harness, run);
      }
    } finally {
      if (this.run === run) this.patch({ updatingAll: false });
      releaseIfIdle(this);
    }
  }

  /**
   * The connection dropped or went: rows still updating are settled as
   * interrupted (their end was not heard), and an Update all stops.
   */
  interrupt(): void {
    this.run += 1;
    const entry = this.entry();
    if (!entry) return;
    const updating = Object.entries(entry.updating)
      .filter(([, on]) => on)
      .map(([harness]) => harness as HarnessKind);
    if (updating.length === 0 && !entry.updatingAll) return;
    const results = { ...entry.results };
    const stopped = { ...entry.updating };
    for (const harness of updating) {
      results[harness] = interrupted();
      stopped[harness] = false;
    }
    this.patch({ updating: stopped, updatingAll: false, results });
  }

  /**
   * The borrowed client went: what ran is interrupted, and this controller
   * ends. The new front's controller starts on the client change that
   * follows, not from inside the old client's teardown.
   */
  end(): void {
    this.interrupt();
    releaseIfIdle(this, { resync: false });
  }

  /** Stops listening and closes a side session. Leaves the entry to the caller. */
  dispose(): void {
    if (this.closed) return;
    this.run += 1;
    if (this.checkTimer) clearTimeout(this.checkTimer);
    for (const stop of this.stops.splice(0)) stop();
    this.session.close();
    if (controllers.get(this.key) === this) controllers.delete(this.key);
    this.closed = true;
  }

  /** Whether this controller is the one its machine wants now. */
  wanted(): boolean {
    if (watchers === 0 || this.gone()) return false;
    if (wantedKind(this.key) !== this.kind) return false;
    if (this.kind === "side") {
      const machine = getRemoteState().machines.find((candidate) => candidate.id === this.key);
      return machine !== undefined && connectionKey(machine) === this.connection;
    }
    return true;
  }
}

/**
 * The one cleanup path, after every way a run ends: closes a controller that
 * is idle and that no page needs, or that should now be the other kind.
 * The page then opens the right one.
 */
function releaseIfIdle(controller: Controller, options: { resync?: boolean } = {}): void {
  if (controllers.get(controller.key) !== controller) return;
  if (controller.busy() || controller.wanted()) return;
  retire(controller);
  if (watchers > 0 && options.resync !== false) syncProviderSessions();
}

/** Ends `controller`; its entry stays while a page shows that machine. */
function retire(controller: Controller): void {
  const key = controller.key;
  controller.dispose();
  if (watchers === 0 || wantedKind(key) === null) dropEntry(key);
}

/** Starts the controller `key` wants now, when there is none. */
async function startController(key: string, kind: "borrowed" | "side"): Promise<void> {
  const previous = state.machines[key];
  if (kind === "borrowed") {
    const ref = machineRef();
    if (!ref) return;
    const { machine, client } = ref;
    const controller = new Controller(
      key,
      kind,
      borrowedSession(client),
      { client, alive: () => clientFor(machine) === client },
      null,
    );
    controllers.set(key, controller);
    const app = getAppState();
    const online = client.getSnapshot().status === "online";
    setEntry(key, { ...blank(online), ...pickRun(previous) });
    await controller.start({ canUpdate: canUpdateOf(app.selfUpdate), online });
    return;
  }
  const machine = getRemoteState().machines.find((candidate) => candidate.id === key);
  if (!machine) return;
  // Shown as checking at once; the opener may load late.
  setEntry(key, { ...blank(false), ...pickRun(previous) });
  starting.add(key);
  let opener: Awaited<ReturnType<typeof sessionOpener>>;
  try {
    opener = await sessionOpener();
  } finally {
    starting.delete(key);
  }
  // A teardown, the page closing or another start came first.
  if (
    watchers === 0 ||
    controllers.has(key) ||
    wantedKind(key) !== "side" ||
    !state.machines[key]
  ) {
    return;
  }
  const session = opener.open(key, "providers");
  if (!session) {
    setEntry(key, { ...(state.machines[key] ?? blank(false)), phase: "unreachable" });
    return;
  }
  const controller = new Controller(key, kind, session, null, connectionKey(machine));
  controllers.set(key, controller);
  await controller.start({ canUpdate: null, online: false });
}

/**
 * Starts a controller for the machine in front and every reachable other
 * machine, and ends the idle ones nobody needs. A busy controller always
 * runs to its end, whatever changed meanwhile. Does nothing while no page
 * watches.
 */
export function syncProviderSessions(): void {
  if (watchers === 0) return;
  const wanted = new Map<string, "borrowed" | "side">();
  if (machineRef()) wanted.set(frontKey(), "borrowed");
  for (const machine of otherMachines(getRemoteState().machines)) {
    if (providersSkip(machine) === null) wanted.set(machine.id, "side");
  }
  for (const controller of [...controllers.values()]) {
    if (!controller.busy() && !controller.wanted()) retire(controller);
  }
  for (const key of Object.keys(state.machines)) {
    if (!wanted.has(key) && !controllers.has(key)) dropEntry(key);
  }
  for (const [key, kind] of wanted) {
    // Running, or being opened (the opener loads late).
    if (controllers.has(key) || starting.has(key)) continue;
    // Could not be reached: Retry asks again.
    if (state.machines[key]?.phase === "unreachable") continue;
    void startController(key, kind);
  }
}

/**
 * The page opened: controllers follow the account's machines until the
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
    for (const controller of [...controllers.values()]) releaseIfIdle(controller);
    for (const key of Object.keys(state.machines)) {
      if (!controllers.has(key)) dropEntry(key);
    }
  };
}

/** Tries a machine again after it could not be reached. */
export function retryMachine(key: string): void {
  const controller = controllers.get(key);
  if (controller?.busy()) return;
  controller?.dispose();
  dropEntry(key);
  syncProviderSessions();
}

/** Reads one machine's versions again. */
export function loadMachine(key: string): Promise<boolean> {
  return controllers.get(key)?.load() ?? Promise.resolve(false);
}

// A front that changed (a switch, a sign-in, a restart of the connection)
// moves the borrowed controller: one whose client went ends, and the page
// starts the new front's.
onClientChange(() => {
  for (const controller of [...controllers.values()]) {
    if (controller.gone()) controller.end();
    else releaseIfIdle(controller);
  }
  syncProviderSessions();
});

/** Leaving the account: every queue stops and every connection closes, watched or not. */
export function teardownFleetProviders(): void {
  for (const controller of [...controllers.values()]) {
    controller.interrupt();
    controller.dispose();
  }
  controllers.clear();
  starting.clear();
  state = initial;
  for (const listener of [...listeners]) listener();
}

onAccountTeardown(teardownFleetProviders);

// ---------------------------------------------------------------------------
// Updating
// ---------------------------------------------------------------------------

/** Updates one harness on machine `key`. */
export async function updateMachineHarness(key: string, harness: HarnessKind): Promise<void> {
  await controllers.get(key)?.update(harness);
}

/** That machine's Update all. */
export async function updateAllOnMachine(key: string): Promise<void> {
  await controllers.get(key)?.updateAll();
}

/** The harnesses on `entry` rein can update now. */
export function updatableOn(entry: MachineProviders | undefined): HarnessKind[] {
  if (entry?.phase !== "ready" || entry.canUpdate === false || !entry.online) return [];
  return entry.rows.filter(harnessUpdatable).map((row) => row.harness);
}

/**
 * Whether a machine the page should hear from has not answered yet: its
 * first list is not in, and it has neither failed nor run out of time.
 */
export function fleetChecking(): boolean {
  // The machine in front counts once there is a connection to it to read.
  const keys = machineRef() ? [frontKey()] : [];
  for (const machine of otherMachines(getRemoteState().machines)) {
    if (providersSkip(machine) === null) keys.push(machine.id);
  }
  return keys.some((key) => {
    const entry = state.machines[key];
    return !entry || entry.phase === "connecting";
  });
}

/** How many updates "Update all harnesses" would run, on which machines, and whether any is still checking. */
export function everywherePlan(): { count: number; machineIds: string[]; checking: boolean } {
  const machineIds: string[] = [];
  let count = 0;
  for (const [key, entry] of Object.entries(state.machines)) {
    if (!controllers.has(key)) continue;
    const updatable = updatableOn(entry);
    if (updatable.length === 0) continue;
    count += updatable.length;
    machineIds.push(key);
  }
  return { count, machineIds, checking: fleetChecking() };
}

/**
 * "Update all harnesses": every machine at the same time, each working
 * through its own list one harness at a time over its own connection. Waits
 * until every machine has answered or run out of time.
 */
export async function updateEverywhere(): Promise<void> {
  if (state.everywhere || fleetChecking()) return;
  patch({ everywhere: true });
  try {
    await Promise.all([...controllers.values()].map((controller) => controller.updateAll()));
  } finally {
    patch({ everywhere: false });
  }
}

/** Test hook. */
export function resetFleetProvidersForTests(): void {
  for (const controller of [...controllers.values()]) controller.dispose();
  controllers.clear();
  starting.clear();
  watchers = 0;
  state = initial;
  for (const listener of [...listeners]) listener();
}
