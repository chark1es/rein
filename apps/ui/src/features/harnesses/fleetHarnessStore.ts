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

import { frontSkip, type MachineSkip, machineSkip } from "@/features/remote/machineReach";
import { getRemoteState, onAccountTeardown } from "@/features/remote/remoteStore";
import type {
  HarnessKind,
  HarnessSetupEvent,
  HarnessUpdateEvent,
  HarnessVersionInfo,
  MachineSummary,
  SelfUpdate,
} from "@/gen";
import { neverDispatched, type ReinClient } from "@/lib/client/client";
import { clientSource, ReinRequestError, toProtoError } from "@/lib/client/errors";
import type { ReadyInfo } from "@/lib/client/types";
import { HARNESS_LABELS } from "@/lib/entities";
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
import { setActivityMachine } from "./harnessActivity";
import { clearHarnessLogs, logFinished, logLine, logStarted, logsOn } from "./harnessLogs";
import {
  getHarnessState,
  type HarnessResult,
  harnessUpdatable,
  loadHarnessVersions,
  setFinishFollowed,
  subscribeHarnesses,
} from "./harnessStore";

/** How long a machine's handshake may take before it counts as unreachable. */
const READY_TIMEOUT_MS = 12_000;
/**
 * The longest a machine may stay "checking" before the page stops waiting
 * for it: the handshake, then the list request.
 */
export const CHECK_LIMIT_MS = 30_000;
/**
 * When the daemon's log first says an update is still running
 * (`INSTALL_NOTICE_AFTER` in crates/rein-daemon/src/harness_versions.rs). It
 * does not stop the install then (ADR-227); daemons older than that stopped
 * it at this point and sent a `finished` saying so.
 */
export const DAEMON_INSTALL_NOTICE_MS = 15 * 60_000;
/**
 * The daemon's own ceiling on one update (`INSTALL_CEILING` in
 * crates/rein-daemon/src/harness_versions.rs): past it the daemon stops the
 * install and sends a `finished` saying so.
 */
export const DAEMON_INSTALL_LIMIT_MS = 2 * 60 * 60_000;
/**
 * Longest this app waits for any word (a log line or the `finished`) from an
 * update that has said nothing yet: longer than the notice, which a working
 * daemon always sends by then. This wait covers a lost connection and a
 * `finished` that never came. Past it the row says so, the rest of that
 * machine's queue stops, and the connection is released when nothing needs
 * it (a lost network must not keep it retrying for ever).
 */
export const UPDATE_STEP_MS = DAEMON_INSTALL_NOTICE_MS + 2 * 60_000;
/**
 * Once an update has said something, the daemon is working on it and its own
 * ceiling ends it: each line it logs gives the wait that long again, so a
 * slow install that keeps working is never called silent here.
 */
export const UPDATE_LIVE_MS = DAEMON_INSTALL_LIMIT_MS + 2 * 60_000;
/**
 * The daemon's own limit on one vendor install (`INSTALL_TIMEOUT` in
 * crates/rein-harness/src/setup.rs): it stops the installer then.
 */
export const DAEMON_VENDOR_INSTALL_LIMIT_MS = 15 * 60_000;
/**
 * Longest this app waits for one vendor install's `finished` before it asks
 * the machine where the install is (ADR-161): longer than the daemon's own
 * limit. A finish frame can be dropped on a live connection.
 */
export const INSTALL_STEP_MS = DAEMON_VENDOR_INSTALL_LIMIT_MS + 2 * 60_000;
/** How often the machine is asked again while it still reports the install running. */
const INSTALL_RECHECKS = 2;
const INSTALL_RECHECK_MS = 2 * 60_000;
/** Output kept per harness. */
const MAX_OUTPUT_LINES = 200;

/**
 * The key of the machine in front when it is on no account (a direct
 * pairing, or a desktop not signed in): it has no machine id.
 */
export const THIS_MACHINE = "@this";

/** Why a machine on the account is not asked for its harnesses. */
export type ProvidersSkip = MachineSkip;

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
  /** Asked of the daemon, its `finished` not heard yet. */
  updating: Partial<Record<HarnessKind, boolean>>;
  /** Waiting in this machine's install queue for its turn. */
  queued: Partial<Record<HarnessKind, boolean>>;
  output: Partial<Record<HarnessKind, string[]>>;
  results: Partial<Record<HarnessKind, HarnessResult>>;
  /** That machine's Update all works through its list. */
  updatingAll: boolean;
  /** An install of a missing harness runs there (ADR-161). */
  installing: Partial<Record<HarnessKind, boolean>>;
  /** Whether `output` and `results` describe an install or an update. */
  lastRun: Partial<Record<HarnessKind, "update" | "install">>;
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
 * Why `machine` is not asked for its harnesses, or `null` when it is: the
 * one eligibility rule of remote work (`machineSkip`). The machine in front
 * is always asked, through the app's own connection.
 */
export function providersSkip(machine: MachineSummary): ProvidersSkip | null {
  return machineSkip(machine);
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

/**
 * The machines Settings' scope names (ADR-159): only they get a controller,
 * so one chosen computer is the only one asked. `null` leaves every reachable
 * machine wanted (the phone's providers list, outside Settings).
 */
let scopeIds: ReadonlySet<string> | null = null;

/** Limits controllers to the machines the Settings scope names, or lifts the limit. */
export function setProviderScope(ids: ReadonlySet<string> | null): void {
  scopeIds = ids;
  syncProviderSessions();
}

/**
 * Machines an app-wide "Update all" is running on, by how many runs: they
 * keep their sessions whatever Settings' scope is until the run ends.
 */
const pinned = new Map<string, number>();

/** Whether Settings' scope names `key`: what a Settings page plans and starts. */
function inSettingsScope(key: string): boolean {
  return scopeIds === null || scopeIds.has(key);
}

/** Whether `key` should be connected: in Settings' scope, or pinned by work. */
function inScope(key: string): boolean {
  return inSettingsScope(key) || pinned.has(key);
}

/** Keeps `keys` reachable for a run started outside Settings; returns the release. */
function pinForRun(keys: readonly string[]): () => void {
  for (const key of keys) pinned.set(key, (pinned.get(key) ?? 0) + 1);
  syncProviderSessions();
  let released = false;
  return () => {
    if (released) return;
    released = true;
    for (const key of keys) {
      const count = (pinned.get(key) ?? 1) - 1;
      if (count > 0) pinned.set(key, count);
      else pinned.delete(key);
    }
    syncProviderSessions();
  };
}

/**
 * What kind of connection a machine can have now, by reach and permission
 * alone: the machine in front over the app's client, or one the eligibility
 * rule lets this device reach (on the account, enabled, not removed here).
 */
function reachableKind(key: string): "borrowed" | "side" | null {
  if (key === frontKey()) return "borrowed";
  const machine = getRemoteState().machines.find((candidate) => candidate.id === key);
  if (!machine || providersSkip(machine) !== null) return null;
  return "side";
}

/**
 * What kind of connection a machine's controller should have now, if any:
 * one it can have, within Settings' scope or pinned by work it has running
 * or queued.
 */
function wantedKind(key: string): "borrowed" | "side" | null {
  if (!inScope(key)) return null;
  return reachableKind(key);
}

/**
 * Whether machine `key` takes new installs now: the machine in front, or
 * one the eligibility rule lets this device reach. A machine removed on this
 * device, turned off or gone offline takes none, though what was asked of it
 * is still followed.
 */
function takesWork(key: string): boolean {
  // Reach and permission only: the Settings scope decides what a Settings
  // page plans and starts (`everywherePlan`, `updateEverywhere`), never what
  // a run already queued or running goes on to do.
  if (key === frontKey()) {
    // `machine` is undefined for a front on no account: the desktop's own
    // daemon over loopback before its hello named its machine, a direct
    // pairing, or a desktop not signed in (`THIS_MACHINE`). Nothing on the
    // account can switch those off, so they take work (`frontSkip`).
    const machine = getRemoteState().machines.find((candidate) => candidate.id === key);
    return frontSkip(machine) === null;
  }
  return reachableKind(key) === "side";
}

// ---------------------------------------------------------------------------
// Controllers
// ---------------------------------------------------------------------------

/** Every machine's controller, by machine id (`THIS_MACHINE` for the front off-account). */
const controllers = new Map<string, Controller>();
/**
 * Machines whose side session is being opened (the opener loads late), each
 * with the number of its open. The last page leaving or the account's
 * teardown cancels them all; an open that finds its number gone stops, and
 * the next mount starts afresh.
 */
const starting = new Map<string, number>();
let opens = 0;
/**
 * Side connections that could not be reached, by machine: the connection
 * key each failed over. The mark holds only for that machine over that same
 * side connection, until Retry; the machine coming to the front, or reached
 * over another connection, is asked afresh.
 */
const failedSide = new Map<string, string | null>();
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
    queued: {},
    output: {},
    results: {},
    updatingAll: false,
    installing: {},
    lastRun: {},
  };
}

/**
 * What outlives a controller (a reconnect, a switch, a Retry): the rows it
 * last read, shown until the new one answers, and how their updates ended.
 */
function pickRun(key: string, entry: MachineProviders | undefined): Partial<MachineProviders> {
  if (!entry) return fromLogs(key);
  return {
    rows: entry.rows,
    output: entry.output,
    results: entry.results,
    lastRun: entry.lastRun,
  };
}

/**
 * The runs kept for machine `key` after its last controller closed
 * (`harnessLogs`): a page opened from the sidebar pill shows their logs.
 */
function fromLogs(key: string): Partial<MachineProviders> {
  const kept = logsOn(key);
  const output: MachineProviders["output"] = {};
  const results: MachineProviders["results"] = {};
  const lastRun: MachineProviders["lastRun"] = {};
  for (const [harness, log] of Object.entries(kept) as Array<
    [HarnessKind, NonNullable<(typeof kept)[HarnessKind]>]
  >) {
    output[harness] = log.lines;
    lastRun[harness] = log.kind;
    if (log.result) results[harness] = log.result;
  }
  return { output, results, lastRun };
}

/** The result a `finished` update frame carries. */
export function updateResult(
  event: Extract<HarnessUpdateEvent, { type: "finished" }>,
): HarnessResult {
  return {
    ok: event.ok,
    message: event.message,
    ...(event.outcome ? { outcome: event.outcome } : {}),
    ...(event.reason ? { reason: event.reason } : {}),
  };
}

/** Marks machine `key` unreachable over the side connection `connection`. */
function markUnreachable(key: string, connection: string | null): void {
  failedSide.set(key, connection);
  const entry = state.machines[key];
  setEntry(key, {
    ...(entry ?? blank(false)),
    phase: "unreachable",
    online: false,
    loading: false,
  });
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

function harnessName(harness: HarnessKind): string {
  return HARNESS_LABELS[harness];
}

/** A result for an install this app lost track of. */
function installInterrupted(): HarnessResult {
  return {
    ok: false,
    interrupted: true,
    message: i18n.t("settings:harnesses.installInterrupted"),
  };
}

/** A result for an install the machine still reported running when this app stopped asking. */
function installStillRunning(): HarnessResult {
  return {
    ok: false,
    interrupted: true,
    message: i18n.t("settings:harnesses.installStillRunning"),
  };
}

/** A result for a row whose turn in the queue never came: the connection went first. */
function notStarted(): HarnessResult {
  return {
    ok: false,
    interrupted: true,
    message: i18n.t("settings:harnesses.notStarted"),
  };
}

/**
 * A result for a row whose turn never came because its machine stopped taking
 * installs from this device first (removed here, turned off, offline).
 */
function notStartedSkipped(): HarnessResult {
  return { ok: false, interrupted: true, message: i18n.t("settings:harnesses.notStartedSkipped") };
}

/** A result for a row that said nothing for its whole wait (`UPDATE_STEP_MS`, `UPDATE_LIVE_MS`). */
function timedOut(): HarnessResult {
  return { ok: false, interrupted: true, message: i18n.t("settings:harnesses.timedOut") };
}

/** A result for a row whose turn never came because the one before it timed out. */
function timedOutRest(): HarnessResult {
  return { ok: false, interrupted: true, message: i18n.t("settings:harnesses.timedOutRest") };
}

/**
 * An older daemon refuses a harness that is already updating (a newer one
 * joins it): that update runs, and its `finished` ends this one too.
 */
function alreadyUpdating(error: unknown): boolean {
  const proto = toProtoError(error);
  return proto.code === "conflict" && /already updating/i.test(proto.message);
}

/**
 * Whether the daemon itself answered the request with a refusal. Anything
 * else (a dropped connection, a timeout, no socket) leaves its outcome
 * unknown or says it never went: the install may be running there.
 */
function daemonRefused(error: unknown): boolean {
  return error instanceof ReinRequestError && clientSource(error.proto) === null;
}

/** One harness waiting in a machine's install queue. */
type Pending = {
  harness: HarnessKind;
  /** How many of its updates had finished when it was asked for. */
  finishes: number;
};

class Controller {
  private readonly stops: Array<() => void> = [];
  private closed = false;
  /** Bumped by each interruption, so a stale queue stops. */
  private run = 0;
  private checkTimer: ReturnType<typeof setTimeout> | null = null;
  /**
   * This machine's one install queue: Update now, its Update all and Update
   * all harnesses all add to it, and it runs one harness at a time.
   */
  private readonly queue: Pending[] = [];
  /** The loop working through `queue`, and the run it belongs to. */
  private draining: { run: number; done: Promise<void> } | null = null;
  /** Finished updates per harness, heard on this connection. */
  private readonly finishes = new Map<HarnessKind, number>();
  /** Told of every update log line, by harness: a running step's wait restarts. */
  private readonly heard = new Set<(harness: HarnessKind) => void>();
  /** The read of the versions after the last finish, which the next turn waits for. */
  private settling: Promise<unknown> = Promise.resolve();
  /** The Update all that owns `updatingAll`. */
  private allToken = 0;
  /** The Update all running here, which a second one joins. */
  private allRun: Promise<void> | null = null;
  /** Installs waiting for their `finished`, with the timer that stops waiting. */
  private readonly installWaits = new Map<HarnessKind, ReturnType<typeof setTimeout>>();
  /** Installs the machine is being asked about now: one question at a time each. */
  private readonly reconciling = new Set<HarnessKind>();
  /**
   * Installs the machine said still run: the next question waits for the
   * recheck timer, whatever a list read shows meanwhile (an installer can
   * put its executable in place before it finishes).
   */
  private readonly rechecking = new Set<HarnessKind>();
  /**
   * Installs the machine still said ran past every recheck, whose end this
   * app never heard: Check again asks the machine about them once more
   * (ADR-161). A real finish, a new start or a settled answer ends it.
   */
  private readonly unresolved = new Set<HarnessKind>();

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
    this.holdWhileBusy();
  }

  /**
   * The pin this machine holds while it has an install running or queued:
   * it stays wanted and connected, whatever Settings' scope and whoever
   * started the run, until its queue drains and every install it sent has
   * finished (`letGo`).
   */
  private held: (() => void) | null = null;

  private holdWhileBusy(): void {
    if (this.held || this.closed || !this.busy()) return;
    this.held = pinForRun([this.key]);
  }

  /** Lets go of the pin once nothing is running or queued here. */
  letGo(): void {
    if (!this.held || this.busy()) return;
    const release = this.held;
    this.held = null;
    release();
  }

  busy(): boolean {
    const entry = this.entry();
    return Boolean(
      entry &&
        (entry.updatingAll ||
          this.queue.length > 0 ||
          Object.values(entry.updating).some(Boolean) ||
          Object.values(entry.installing).some(Boolean)),
    );
  }

  /** Whether this controller reads the front's list again after its updates finish. */
  readsFinishesOfFront(): boolean {
    return this.current() && this.followsApp();
  }

  /** Whether this machine takes new installs now (`takesWork`) over this controller. */
  takesWork(): boolean {
    return this.current() && !this.gone() && takesWork(this.key);
  }

  /** Whether the borrowed client stopped being this machine's connection. */
  gone(): boolean {
    return this.borrowed !== null && !this.borrowed.alive();
  }

  /** Starts listening, reads the permissions and the first list. */
  async start(initial: { canUpdate: boolean | null; online: boolean }): Promise<void> {
    this.stops.push(this.session.onHarnessEvent((event) => this.apply(event)));
    this.stops.push(this.session.onHarnessSetupEvent((event) => this.applySetup(event)));
    this.stops.push(
      this.session.onStatus((snapshot) => {
        this.patch({ online: snapshot.status === "online" });
        if (snapshot.status === "offline") this.stoppedRetrying();
      }),
    );
    this.stops.push(this.session.onReady((info) => this.handshake(info)));
    if (this.borrowed) {
      // Any read of the app's list from this machine's client (the sidebar,
      // a client change, Check again) is this controller's list too.
      this.stops.push(subscribeHarnesses(() => this.follow()));
    }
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
        this.dispose();
        markUnreachable(this.key, this.connection);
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
    // Installs may still run there, or have ended unheard: ask.
    const installing = Object.entries(this.entry()?.installing ?? {})
      .filter(([, on]) => on)
      .map(([harness]) => harness as HarnessKind);
    this.interrupt(undefined, { keepInstalls: true });
    void this.reconcileInstalls(installing, INSTALL_RECHECKS);
    void this.load().finally(() => releaseIfIdle(this));
  }

  /**
   * The connection stopped and will not retry by itself (`offline`: it was
   * stopped, refused for good, or waits for a sign-in). What ran is settled
   * as interrupted. A side session closes and its machine offers Retry,
   * with the rows it last read; the app's own client ends this controller
   * when it is no longer that machine's, and otherwise waits for it.
   */
  private stoppedRetrying(): void {
    if (!this.current()) return;
    if (this.gone()) {
      this.end();
      return;
    }
    this.interrupt();
    if (this.kind === "side") {
      this.dispose();
      if (watchers === 0) dropEntry(this.key);
      else markUnreachable(this.key, this.connection);
      return;
    }
    releaseIfIdle(this);
  }

  /** Applies one streamed update event from this machine. */
  private apply(event: HarnessUpdateEvent): void {
    const entry = this.entry();
    if (!entry) return;
    const lastRun = { ...entry.lastRun, [event.harness]: "update" as const };
    if (event.type === "output") {
      const lines = [...(entry.output[event.harness] ?? []), event.line].slice(-MAX_OUTPUT_LINES);
      this.patch({ output: { ...entry.output, [event.harness]: lines }, lastRun });
      this.keep((machine) => logLine(machine, event.harness, "update", event.line));
      for (const hear of [...this.heard]) hear(event.harness);
      return;
    }
    this.finishes.set(event.harness, (this.finishes.get(event.harness) ?? 0) + 1);
    const result = updateResult(event);
    this.patch({
      updating: { ...entry.updating, [event.harness]: false },
      results: { ...entry.results, [event.harness]: result },
      lastRun,
    });
    this.keep((machine) => logFinished(machine, event.harness, "update", result));
    // A machine that takes no more installs sends nothing next; unless a
    // page shows it or the app's own list follows it, its versions need no
    // read either.
    if (!this.stillTakesWork() && !this.wanted() && !this.followsApp()) {
      releaseIfIdle(this);
      return;
    }
    // The daemon re-detected the version; read it back before the next turn.
    const settling = this.load();
    this.settling = settling;
    void settling.finally(() => releaseIfIdle(this));
  }

  /**
   * Applies one install event from this machine, whoever started it: the
   * row shows it running, its output and how it ended, and the versions are
   * read again once it ends. Sign-ins are the Welcome page's.
   */
  private applySetup(event: HarnessSetupEvent): void {
    const entry = this.entry();
    if (!entry || event.type === "prompt" || event.step !== "install") return;
    const harness = event.harness;
    if (event.type === "started") {
      const { [harness]: _result, ...results } = entry.results;
      this.patch({
        installing: { ...entry.installing, [harness]: true },
        lastRun: { ...entry.lastRun, [harness]: "install" },
        output: { ...entry.output, [harness]: [] },
        results,
      });
      this.keep((machine) => logStarted(machine, harness, "install"));
      this.waitForInstall(harness);
      return;
    }
    if (event.type === "output") {
      const lines = [...(entry.output[harness] ?? []), event.line].slice(-MAX_OUTPUT_LINES);
      this.patch({ output: { ...entry.output, [harness]: lines } });
      this.keep((machine) => logLine(machine, harness, "install", event.line));
      return;
    }
    this.stopWaitingForInstall(harness);
    const result = { ok: event.outcome === "done", message: event.message };
    this.patch({
      installing: { ...entry.installing, [harness]: false },
      lastRun: { ...entry.lastRun, [harness]: "install" },
      results: { ...entry.results, [harness]: result },
    });
    this.keep((machine) => logFinished(machine, harness, "install", result));
    const settling = this.load();
    this.settling = settling;
    void settling.finally(() => releaseIfIdle(this));
  }

  /**
   * Install: asks the machine to run its vendor installer for a missing
   * harness (ADR-161). Its progress arrives as setup events; only the
   * daemon's own refusal ends it here. With no answer the install may be
   * running there: the row says this app lost track of it.
   */
  async install(harness: HarnessKind): Promise<void> {
    const entry = this.entry();
    if (!entry || entry.canUpdate === false || !this.takesWork()) return;
    if (entry.installing[harness] === true) return;
    const { [harness]: _result, ...results } = entry.results;
    this.patch({
      installing: { ...entry.installing, [harness]: true },
      lastRun: { ...entry.lastRun, [harness]: "install" },
      output: { ...entry.output, [harness]: [] },
      results,
    });
    this.keep((machine) => logStarted(machine, harness, "install"));
    try {
      await this.session.request({ type: "install_harness", harness });
      // Its `finished` may be dropped on a live connection: a bounded wait,
      // then the machine is asked where the install is.
      if (this.entry()?.installing[harness] === true) this.waitForInstall(harness);
    } catch (error) {
      const now = this.entry();
      if (!now) return;
      const result = daemonRefused(error)
        ? { ok: false, message: errorText(error) }
        : installInterrupted();
      this.patch({
        installing: { ...now.installing, [harness]: false },
        results: { ...now.results, [harness]: result },
      });
      releaseIfIdle(this);
    }
  }

  /**
   * Writes to the kept logs for a machine whose frames the sidebar's
   * activity does not follow: a side machine, or a borrowed client that is
   * no longer in front (it stays connected behind the new front, ADR-115).
   * The front's own are its frames' (`harnessActivity`).
   */
  private keep(write: (machine: string) => void): void {
    if (this.current() && (this.kind === "side" || !this.followsApp())) write(this.key);
  }

  /** Starts (or restarts) the bounded wait for `harness`'s install to finish. */
  private waitForInstall(
    harness: HarnessKind,
    rechecks = INSTALL_RECHECKS,
    ms = INSTALL_STEP_MS,
  ): void {
    this.stopWaitingForInstall(harness);
    this.installWaits.set(
      harness,
      setTimeout(() => {
        this.installWaits.delete(harness);
        void this.reconcileInstalls([harness], rechecks);
      }, ms),
    );
  }

  private stopWaitingForInstall(harness: HarnessKind): void {
    const timer = this.installWaits.get(harness);
    if (timer) clearTimeout(timer);
    this.installWaits.delete(harness);
    this.rechecking.delete(harness);
    this.unresolved.delete(harness);
  }

  /**
   * Check again: asks the machine once about installs left unresolved, even
   * though this app no longer shows them running. One question at a time
   * each, as for every reconcile.
   */
  recheckUnresolved(): Promise<void> {
    if (this.unresolved.size === 0) return Promise.resolve();
    return this.reconcileInstalls([...this.unresolved]);
  }

  /**
   * Asks the machine where installs this app lost the end of are: still
   * running there (keep waiting, a bounded number of times), installed now
   * (done), or neither (lost track). With no answer, the versions decide.
   */
  async reconcileInstalls(harnesses: HarnessKind[], rechecks = 0): Promise<void> {
    const waiting = harnesses.filter(
      (harness) =>
        (this.entry()?.installing[harness] === true || this.unresolved.has(harness)) &&
        !this.reconciling.has(harness),
    );
    if (waiting.length === 0) return;
    for (const harness of waiting) this.reconciling.add(harness);
    try {
      await this.askWhereInstallsAre(waiting, rechecks);
    } finally {
      for (const harness of waiting) this.reconciling.delete(harness);
    }
  }

  private async askWhereInstallsAre(waiting: HarnessKind[], rechecks: number): Promise<void> {
    let setup: Array<{
      harness: HarnessKind;
      installed: boolean;
      version?: string;
      running?: string;
    }> | null = null;
    try {
      const response = await this.session.request({ type: "get_harness_setup" });
      if (response.type === "harness_setup") setup = response.harnesses;
    } catch {
      setup = null;
    }
    if (!this.current()) return;
    if (setup === null) await this.load({ reconcile: false });
    const entry = this.entry();
    if (!entry) return;
    const installing = { ...entry.installing };
    const results = { ...entry.results };
    for (const harness of waiting) {
      if (installing[harness] !== true && !this.unresolved.has(harness)) continue;
      const info = setup?.find((candidate) => candidate.harness === harness);
      if (info?.running === "install" && rechecks > 0) {
        this.waitForInstall(harness, rechecks - 1, INSTALL_RECHECK_MS);
        this.rechecking.add(harness);
        continue;
      }
      this.rechecking.delete(harness);
      if (info?.running === "install") {
        // The machine still says it runs, past every recheck: never taken
        // for done, whatever is on disk. Its own `finished` still lands on
        // the row; Check again asks afresh (ADR-161).
        installing[harness] = false;
        results[harness] = installStillRunning();
        // Asked again by Check again: the log already says so.
        if (!this.unresolved.has(harness)) {
          this.keep((machine) =>
            logFinished(machine, harness, "install", results[harness] as HarnessResult),
          );
        }
        this.unresolved.add(harness);
        continue;
      }
      if (this.unresolved.has(harness) && setup === null) {
        // No answer to Check again: it stays unresolved.
        continue;
      }
      this.unresolved.delete(harness);
      const row = entry.rows.find((candidate) => candidate.harness === harness);
      const installed = info ? info.installed : row?.installed != null;
      const version = info?.version ?? row?.installed ?? null;
      installing[harness] = false;
      results[harness] = installed
        ? {
            ok: true,
            message: version
              ? i18n.t("settings:harnesses.installedVersion", {
                  harness: harnessName(harness),
                  version,
                })
              : i18n.t("settings:harnesses.installedPlain", { harness: harnessName(harness) }),
          }
        : installInterrupted();
      this.keep((machine) =>
        logFinished(machine, harness, "install", results[harness] as HarnessResult),
      );
    }
    this.patch({ installing, results });
    // This read is the reconcile's own: it asks nothing more.
    if (setup !== null) void this.load({ reconcile: false }).finally(() => releaseIfIdle(this));
    else releaseIfIdle(this);
  }

  /** Whether this controller reads through the app's own list now. */
  private followsApp(): boolean {
    return this.borrowed !== null && this.borrowed.client === clientFor(getAppState().focus);
  }

  /**
   * Takes the app's list when its last read came from this machine's client:
   * what every view and plan of this machine reads is this controller's.
   */
  private follow(): void {
    if (!this.borrowed) return;
    const harness = getHarnessState();
    const entry = this.entry();
    if (!entry || harness.loading || harness.source !== this.borrowed.client) return;
    if (harness.error) {
      const error = errorText(harness.error);
      // A list read before stays; the error says it is not fresh.
      const phase = entry.rows.length > 0 ? "ready" : "failed";
      if (entry.error !== error || entry.phase !== phase) this.patch({ phase, error });
      return;
    }
    if (entry.rows !== harness.rows || entry.phase !== "ready" || entry.error !== null) {
      this.patch({ phase: "ready", rows: harness.rows, error: null });
    }
  }

  /**
   * Reads this machine's versions again. Resolves whether the list was read.
   * `reconcile: false` for a reconcile's own read, which must not start
   * another.
   */
  async load(options: { reconcile?: boolean } = {}): Promise<boolean> {
    if (!this.entry()) return false;
    const reconcile = options.reconcile !== false;
    this.patch({ loading: true });
    // The front's list is the app's own (the sidebar counts it too), read
    // through the same client this controller borrowed.
    if (this.followsApp()) {
      const read = await loadHarnessVersions();
      if (!this.entry()) return false;
      this.follow();
      this.patch({ loading: false });
      if (reconcile) this.reconcileInstalled();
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
      if (reconcile) this.reconcileInstalled();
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

  /**
   * A list read says a harness this app still shows installing is
   * installed: its `finished` may have been lost, so the machine is asked.
   */
  private reconcileInstalled(): void {
    const entry = this.entry();
    if (!entry) return;
    const done = entry.rows
      .filter(
        (row) =>
          entry.installing[row.harness] === true &&
          row.installed !== null &&
          !this.rechecking.has(row.harness),
      )
      .map((row) => row.harness);
    if (done.length > 0) void this.reconcileInstalls(done, INSTALL_RECHECKS);
  }

  /** The harnesses rein can update here now. */
  updatable(): HarnessKind[] {
    return updatableOn(this.entry());
  }

  /** Update now: `harness` joins this machine's install queue. */
  update(harness: HarnessKind): Promise<void> {
    return this.enqueue([harness]);
  }

  /**
   * Adds harnesses to this machine's install queue, leaving out any already
   * waiting or running, and resolves once the queue has run dry or stopped.
   */
  private enqueue(harnesses: HarnessKind[]): Promise<void> {
    const entry = this.entry();
    if (!entry || entry.canUpdate === false || !this.takesWork()) return Promise.resolve();
    const added = harnesses.filter(
      (harness) =>
        entry.updating[harness] !== true &&
        !this.queue.some((pending) => pending.harness === harness),
    );
    if (added.length > 0) {
      const queued = { ...entry.queued };
      const results = { ...entry.results };
      for (const harness of added) {
        this.queue.push({ harness, finishes: this.finishes.get(harness) ?? 0 });
        queued[harness] = true;
        delete results[harness];
      }
      this.patch({ queued, results });
    }
    if (this.queue.length === 0) return this.draining?.done ?? Promise.resolve();
    return this.drain();
  }

  /**
   * Whether this machine still takes installs (`takesWork`). When it does
   * not, the harnesses still waiting are dropped and say they were not
   * started; an install already sent is still followed to its `finished`.
   */
  private stillTakesWork(): boolean {
    if (this.takesWork()) return true;
    const waiting = this.queue.splice(0).map((pending) => pending.harness);
    const entry = this.entry();
    if (entry && waiting.length > 0) {
      const results = { ...entry.results };
      for (const harness of waiting) results[harness] = notStartedSkipped();
      this.patch({ queued: {}, results });
    }
    return false;
  }

  /** The loop over the queue for the current run, started when there is none. */
  private drain(): Promise<void> {
    if (this.draining?.run === this.run) return this.draining.done;
    const run = this.run;
    // A stopped loop may still be settling: the next starts after it.
    const previous = this.draining?.done ?? Promise.resolve();
    const done: Promise<void> = previous
      .then(() => this.work(run))
      .finally(() => {
        if (this.draining?.done === done) this.draining = null;
        releaseIfIdle(this);
      });
    this.draining = { run, done };
    return done;
  }

  /** Takes the queue one harness at a time until it is empty or the run stops. */
  private async work(run: number): Promise<void> {
    while (this.run === run && this.entry()) {
      const next = this.queue[0];
      if (!next) return;
      // The versions read after the last finish say whether this one still
      // needs it.
      await this.settling.catch(() => undefined);
      if (this.run !== run || this.queue[0] !== next) continue;
      // Removed on this device or turned off since it was queued: nothing
      // more goes to it.
      if (!this.stillTakesWork()) return;
      this.queue.shift();
      const entry = this.entry();
      if (!entry) return;
      const { [next.harness]: _queued, ...queued } = entry.queued;
      this.patch({ queued });
      const row = entry.rows.find((candidate) => candidate.harness === next.harness);
      // Finished meanwhile (another device, or a run this one lost track
      // of), or up to date now: nothing to install.
      if ((this.finishes.get(next.harness) ?? 0) !== next.finishes) continue;
      if (!row || !harnessUpdatable(row)) continue;
      if (entry.updating[next.harness] !== true && !(await this.send(next.harness))) continue;
      await this.whenIdle(next.harness, run);
    }
  }

  /**
   * Asks the daemon to update `harness`. Resolves whether it runs there now
   * (started, or already running). Only the daemon's own refusal is shown on
   * the row and lets the queue go on to the next harness. With no answer
   * (the connection dropped before the acknowledgement, or it timed out)
   * the install may be running there: the queue stops at once, so nothing
   * more is sent on the next connection, the row says this app lost track of
   * it (a late `finished` still settles it), and the harnesses still waiting
   * say they were not started.
   */
  private async send(harness: HarnessKind): Promise<boolean> {
    const entry = this.entry();
    if (!entry) return false;
    const { [harness]: _result, ...results } = entry.results;
    this.patch({
      updating: { ...entry.updating, [harness]: true },
      lastRun: { ...entry.lastRun, [harness]: "update" },
      output: { ...entry.output, [harness]: [] },
      results,
    });
    this.keep((machine) => logStarted(machine, harness, "update"));
    try {
      await this.session.request({ type: "update_harness", harness });
      return true;
    } catch (error) {
      const now = this.entry();
      if (!now) return false;
      // Still running there: its `finished` settles the row.
      if (alreadyUpdating(error)) return true;
      if (!daemonRefused(error)) {
        const unsent = neverDispatched(error);
        this.interrupt({
          running: (kind) => (kind === harness && unsent ? notStarted() : interrupted()),
          waiting: notStarted,
        });
        return false;
      }
      this.patch({
        updating: { ...now.updating, [harness]: false },
        results: { ...now.results, [harness]: { ok: false, message: errorText(error) } },
      });
      return false;
    }
  }

  /**
   * Resolves once `harness` has no update running or the run was stopped.
   * Past the step limit with no word from it, the update is settled as timed
   * out and the run stops (`timedOut`): nothing waits on a `finished` that
   * may never come. Each log line of it restarts that wait, to the daemon's
   * own ceiling (`UPDATE_LIVE_MS`), so a slow install that is still working
   * (the daemon says so at `DAEMON_INSTALL_NOTICE_MS`) is never cut off.
   */
  private whenIdle(harness: HarnessKind, run: number): Promise<void> {
    return new Promise((resolve) => {
      const expire = () => {
        done();
        if (this.run === run) this.timedOut(harness);
      };
      let timer = setTimeout(expire, UPDATE_STEP_MS);
      const hear = (kind: HarnessKind) => {
        if (kind !== harness) return;
        clearTimeout(timer);
        timer = setTimeout(expire, UPDATE_LIVE_MS);
      };
      const done = () => {
        listeners.delete(check);
        this.heard.delete(hear);
        clearTimeout(timer);
        resolve();
      };
      const check = () => {
        if (this.run !== run || this.entry()?.updating[harness] !== true) done();
      };
      this.heard.add(hear);
      listeners.add(check);
      check();
    });
  }

  /**
   * `harness` said nothing within the step limit: its row says so and offers
   * Check again, the rest of the queue stops, and the connection goes once
   * nothing needs it. A `finished` heard later still settles the row.
   */
  private timedOut(harness: HarnessKind): void {
    this.interrupt({
      running: (kind) => (kind === harness ? timedOut() : interrupted()),
      waiting: timedOutRest,
    });
    releaseIfIdle(this);
  }

  /**
   * Update all: every harness rein can update here joins the queue, which
   * runs them one at a time. Resolves once the queue has run dry or stopped.
   */
  updateAll(): Promise<void> {
    const entry = this.entry();
    if (!entry || !this.takesWork()) return this.allRun ?? Promise.resolve();
    const harnesses = this.updatable();
    // One already runs: a second Update all (this page, the machines table,
    // Update all harnesses) joins it, and what became updatable since joins
    // its queue (ADR-161).
    if (this.allRun) {
      if (harnesses.length > 0) void this.enqueue(harnesses);
      return this.allRun;
    }
    if (harnesses.length === 0) return Promise.resolve();
    this.allToken += 1;
    const token = this.allToken;
    this.patch({ updatingAll: true });
    const run = this.enqueue(harnesses).finally(() => {
      if (this.allToken === token) this.patch({ updatingAll: false });
      if (this.allRun === run) this.allRun = null;
      releaseIfIdle(this);
    });
    this.allRun = run;
    return run;
  }

  /**
   * Resolves `true` once nothing runs or waits here, or `false` when `limit`
   * ms passed first: the work may still run there.
   */
  whenSettled(limit: number): Promise<boolean> {
    return new Promise((resolve) => {
      const done = (settled: boolean) => {
        listeners.delete(check);
        clearTimeout(timer);
        resolve(settled);
      };
      const check = () => {
        if (!this.current() || !this.busy()) done(true);
      };
      const timer = setTimeout(() => done(false), limit);
      listeners.add(check);
      check();
    });
  }

  /**
   * Whether any install or update runs or waits on this machine now,
   * whoever started it (ADR-161): this controller's own work, then what the
   * daemon itself counts. `null` when that is unknown (no answer, or a
   * daemon too old to say).
   */
  async installsRunning(): Promise<boolean | null> {
    if (!this.current()) return null;
    if (this.busy()) return true;
    try {
      const response = await this.session.request({ type: "list_harness_versions" });
      // An install that began while the count was on its way (its start
      // frame came first) counts too, whatever the count says.
      if (!this.current()) return null;
      if (this.busy()) return true;
      if (response.type !== "harness_versions") return null;
      const running = response.installs_running;
      return running === undefined ? null : running > 0;
    } catch {
      return null;
    }
  }

  /**
   * The connection dropped or went: rows still updating are settled as
   * interrupted (their end was not heard), the queue stops, and the
   * harnesses still waiting say they were not started.
   */
  interrupt(
    results: { running: (harness: HarnessKind) => HarnessResult; waiting: () => HarnessResult } = {
      running: interrupted,
      waiting: notStarted,
    },
    options: { keepInstalls?: boolean } = {},
  ): void {
    this.run += 1;
    this.allToken += 1;
    const waiting = this.queue.splice(0).map((pending) => pending.harness);
    const entry = this.entry();
    if (!entry) return;
    const updating = Object.entries(entry.updating)
      .filter(([, on]) => on)
      .map(([harness]) => harness as HarnessKind);
    const installing = options.keepInstalls
      ? []
      : Object.entries(entry.installing)
          .filter(([, on]) => on)
          .map(([harness]) => harness as HarnessKind);
    if (
      updating.length === 0 &&
      installing.length === 0 &&
      waiting.length === 0 &&
      !entry.updatingAll
    ) {
      return;
    }
    const stopped = { ...entry.updating };
    const ended = { ...entry.results };
    for (const harness of updating) {
      ended[harness] = results.running(harness);
      stopped[harness] = false;
    }
    // An install's end was not heard either; a reload says where it is.
    for (const harness of installing) {
      ended[harness] = installInterrupted();
      this.stopWaitingForInstall(harness);
    }
    for (const harness of waiting) ended[harness] = results.waiting();
    for (const harness of [...updating, ...installing, ...waiting]) {
      const result = ended[harness];
      const kind = installing.includes(harness) ? "install" : "update";
      if (result) this.keep((machine) => logFinished(machine, harness, kind, result));
    }
    this.patch({
      updating: stopped,
      installing: options.keepInstalls ? entry.installing : {},
      queued: {},
      updatingAll: false,
      results: ended,
    });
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
    this.queue.splice(0);
    const held = this.held;
    this.held = null;
    if (this.checkTimer) clearTimeout(this.checkTimer);
    for (const timer of this.installWaits.values()) clearTimeout(timer);
    this.installWaits.clear();
    this.rechecking.clear();
    this.unresolved.clear();
    for (const stop of this.stops.splice(0)) stop();
    this.session.close();
    if (controllers.get(this.key) === this) controllers.delete(this.key);
    this.closed = true;
    // Let go after the sync that ended it, never inside it.
    if (held) queueMicrotask(held);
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
  // Done working: the pin its work held goes (and with it, outside the
  // scope, the controller itself, below or through the resync it causes).
  controller.letGo();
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
    setEntry(key, { ...blank(online), ...pickRun(key, previous) });
    await controller.start({ canUpdate: canUpdateOf(app.selfUpdate), online });
    return;
  }
  const machine = getRemoteState().machines.find((candidate) => candidate.id === key);
  if (!machine) return;
  // Shown as checking at once; the opener may load late.
  setEntry(key, { ...blank(false), ...pickRun(key, previous) });
  opens += 1;
  const open = opens;
  starting.set(key, open);
  let opener: Awaited<ReturnType<typeof sessionOpener>>;
  try {
    opener = await sessionOpener();
  } catch {
    if (starting.get(key) !== open) return;
    starting.delete(key);
    if (state.machines[key]) markUnreachable(key, connectionKey(machine));
    return;
  }
  // Cancelled (the last page left, a teardown) or replaced by a newer open.
  if (starting.get(key) !== open) return;
  starting.delete(key);
  // The page closed, another start came first, or the machine changed.
  if (watchers === 0 || controllers.has(key) || wantedKind(key) !== "side") return;
  if (!state.machines[key]) setEntry(key, { ...blank(false), ...pickRun(key, previous) });
  const session = opener.open(key, "providers");
  if (!session) {
    markUnreachable(key, connectionKey(machine));
    return;
  }
  const controller = new Controller(key, kind, session, null, connectionKey(machine));
  controllers.set(key, controller);
  await controller.start({ canUpdate: null, online: false });
}

/** Whether machine `key`'s side connection, as the account lists it now, is the one that failed. */
function sideFailed(key: string): boolean {
  if (state.machines[key]?.phase !== "unreachable" || !failedSide.has(key)) return false;
  const machine = getRemoteState().machines.find((candidate) => candidate.id === key);
  return machine !== undefined && failedSide.get(key) === connectionKey(machine);
}

/**
 * The machines this page asks, and how: the machine in front over the app's
 * own client, and every reachable other one, within the Settings scope. One
 * set for which controllers run, which the page waits for, and what Update
 * all plans (ADR-159).
 */
function wantedMachines(): Map<string, "borrowed" | "side"> {
  const wanted = new Map<string, "borrowed" | "side">();
  if (machineRef() && inScope(frontKey())) wanted.set(frontKey(), "borrowed");
  for (const machine of otherMachines(getRemoteState().machines)) {
    if (providersSkip(machine) === null && inScope(machine.id)) wanted.set(machine.id, "side");
  }
  return wanted;
}

/**
 * Starts a controller for the machine in front and every reachable other
 * machine, and ends the idle ones nobody needs. A busy controller always
 * runs to its end, whatever changed meanwhile. Does nothing while no page
 * watches.
 */
export function syncProviderSessions(): void {
  if (watchers === 0) return;
  const wanted = wantedMachines();
  for (const controller of [...controllers.values()]) {
    if (!controller.busy() && !controller.wanted()) retire(controller);
  }
  for (const key of Object.keys(state.machines)) {
    if (!wanted.has(key) && !controllers.has(key)) dropEntry(key);
  }
  for (const [key, kind] of wanted) {
    // Running, or being opened (the opener loads late).
    if (controllers.has(key) || starting.has(key)) continue;
    // This side connection could not be reached: Retry asks again. The
    // machine in front, or the same machine over another connection, is
    // asked afresh.
    if (kind === "side" && sideFailed(key)) continue;
    failedSide.delete(key);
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
    // Opens still waiting for the opener are cancelled; the next page starts
    // its own and asks every machine afresh.
    starting.clear();
    failedSide.clear();
    for (const controller of [...controllers.values()]) releaseIfIdle(controller);
    for (const key of Object.keys(state.machines)) {
      if (!controllers.has(key)) dropEntry(key);
    }
  };
}

/**
 * Tries a machine again after it could not be reached. The rows it last
 * read, and how their updates ended, stay on the page until it answers.
 */
export function retryMachine(key: string): void {
  const controller = controllers.get(key);
  if (controller?.busy()) return;
  controller?.dispose();
  failedSide.delete(key);
  const previous = state.machines[key];
  if (previous) setEntry(key, { ...blank(false), ...pickRun(key, previous) });
  syncProviderSessions();
}

/**
 * Reads one machine's versions again: Check again. A machine with no
 * controller now (its first attempt could not reach it) is tried again.
 */
export async function loadMachine(key: string): Promise<boolean> {
  const controller = controllers.get(key);
  if (controller) {
    const read = await controller.load();
    await controller.recheckUnresolved();
    return read;
  }
  retryMachine(key);
  return Promise.resolve(false);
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
  clearHarnessLogs();
  everywhere.clear();
  controllers.clear();
  starting.clear();
  failedSide.clear();
  state = initial;
  for (const listener of [...listeners]) listener();
}

onAccountTeardown(teardownFleetProviders);

// A finished update on the machine in front is read back by its controller,
// which follows the app's list, so the list is not read twice.
setFinishFollowed(() =>
  [...controllers.values()].some((controller) => controller.readsFinishesOfFront()),
);

// The sidebar's activity keeps the front machine's logs under its key.
setActivityMachine(() => frontKey());

// ---------------------------------------------------------------------------
// Updating
// ---------------------------------------------------------------------------

/** Updates one harness on machine `key`. */
export async function updateMachineHarness(key: string, harness: HarnessKind): Promise<void> {
  await controllers.get(key)?.update(harness);
}

/** Installs one missing harness on machine `key` (ADR-161). */
export async function installMachineHarness(key: string, harness: HarnessKind): Promise<void> {
  await controllers.get(key)?.install(harness);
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
  // The machines asked, and no other: one outside the Settings scope, or the
  // machine in front with no connection to read, is never waited for.
  return [...wantedMachines().keys()].some((key) => {
    const entry = state.machines[key];
    return !entry || entry.phase === "connecting";
  });
}

/** How many updates "Update all harnesses" would run, on which machines, and whether any is still checking. */
export function everywherePlan(): { count: number; machineIds: string[]; checking: boolean } {
  const machineIds: string[] = [];
  let count = 0;
  for (const [key, entry] of Object.entries(state.machines)) {
    // The page plans only within its scope, a pinned machine's work aside.
    if (!inSettingsScope(key) || !controllers.get(key)?.takesWork()) continue;
    const updatable = updatableOn(entry);
    if (updatable.length === 0) continue;
    count += updatable.length;
    machineIds.push(key);
  }
  return { count, machineIds, checking: fleetChecking() };
}

/** One machine's part of an "Update all harnesses". */
export type MachineHarnessRun = {
  /** Its controller key (machine id, or `THIS_MACHINE`). */
  key: string;
  /** How each harness it was asked to update ended, as far as this app heard. */
  results: Partial<Record<HarnessKind, HarnessResult>>;
};

/** What an "Update all harnesses" did. */
export type EverywhereResult = {
  machines: MachineHarnessRun[];
  /** Machines that had not answered by the deadline, so nothing was sent to them. */
  unresolved: string[];
  /**
   * Machines whose harness work had not settled when the wait ended: it may
   * still run there (`updateHarnessesEverywhere`).
   */
  stillRunning?: string[];
  /**
   * Whether work runs or waits on this app's own machine right before the
   * wait ended (`updateHarnessesEverywhere`'s `localKey`): `null` when that
   * is unknown, absent when not asked.
   */
  localBusy?: boolean | null;
};

/** "Update all harnesses" calls running now; the flag shows while any does. */
const everywhere = new Set<symbol>();

/** The machines an "Update all harnesses" may reach now, by controller key. */
export function eligibleHarnessMachines(): string[] {
  const keys = machineRef() ? [frontKey()] : [];
  for (const machine of otherMachines(getRemoteState().machines)) {
    if (providersSkip(machine) === null) keys.push(machine.id);
  }
  return keys;
}

/** Machine `key`'s latest result per harness: its row's, else its kept log's. */
function resultsOf(key: string): MachineHarnessRun["results"] {
  const entry = state.machines[key];
  const kept = logsOn(key);
  const results: MachineHarnessRun["results"] = {};
  for (const harness of new Set([
    ...(Object.keys(entry?.results ?? {}) as HarnessKind[]),
    ...(Object.keys(kept) as HarnessKind[]),
  ])) {
    const result = entry?.results[harness] ?? kept[harness]?.result;
    if (result) results[harness] = result;
  }
  return results;
}

/** Of `keys`, the machines whose first list is not in (or never came). */
function unanswered(keys: ReadonlyArray<string>): string[] {
  return keys.filter((key) => state.machines[key]?.phase !== "ready");
}

/**
 * "Update all harnesses": every machine at the same time, each working
 * through its own list one harness at a time over its own connection. It
 * runs on the machines that have answered; one already running joins (its
 * machines' queues take what became updatable since). `only` keeps it to
 * those machines. Resolves with each machine's results once all of them
 * have settled.
 */
export async function updateEverywhere(only?: ReadonlySet<string>): Promise<EverywhereResult> {
  // The page's own button waits for every machine to answer first (it is
  // off meanwhile); "Update all" names its machines and runs on time.
  if (only === undefined && fleetChecking()) {
    return { machines: [], unresolved: unanswered(eligibleHarnessMachines()) };
  }
  const token = Symbol("everywhere");
  everywhere.add(token);
  patch({ everywhere: true });
  // The run holds its machines until its summary is read: one outside
  // Settings' scope keeps its connection and its results until then.
  let unpin: (() => void) | null = null;
  try {
    // Planned and sent by the same rule: a machine turned off or gone offline
    // since the page drew gets nothing new.
    // The Settings page's own button starts work only within its scope; a
    // run named by the app (`only`) keeps its own machines.
    const eligible = [...controllers.values()].filter(
      (controller) =>
        controller.takesWork() &&
        (only === undefined ? inSettingsScope(controller.key) : only.has(controller.key)) &&
        controller.entry()?.phase === "ready",
    );
    unpin = pinForRun(eligible.map((controller) => controller.key));
    const asked = new Map(eligible.map((controller) => [controller.key, controller.updatable()]));
    // Which machines had not answered, as of now: one that answers while
    // the others update is still named, not dropped from the report.
    const unresolved = unanswered(only ? [...only] : eligibleHarnessMachines());
    // A result already there is an earlier run's: only one this run wrote
    // is its own.
    const before = new Map(
      eligible.map((controller) => [controller.key, resultsOf(controller.key)]),
    );
    await Promise.all(eligible.map((controller) => controller.updateAll()));
    const machines = eligible.map((controller) => {
      const now = resultsOf(controller.key);
      const earlier = before.get(controller.key) ?? {};
      const results: MachineHarnessRun["results"] = {};
      for (const harness of asked.get(controller.key) ?? []) {
        const result = now[harness];
        if (result && result !== earlier[harness]) results[harness] = result;
      }
      return { key: controller.key, results };
    });
    return { machines, unresolved };
  } finally {
    unpin?.();
    everywhere.delete(token);
    if (everywhere.size === 0) patch({ everywhere: false });
  }
}

/**
 * "Update all" in the machines table, after rein itself (ADR-161): the
 * harness updates of `only` (the machines eligible when it started). T3
 * Code's "update everything" stages its servers, runs providers, then
 * commits the servers; rein keeps its own order (see the ADR). Opens
 * the controllers for the time it runs and waits for each machine to
 * answer, up to `CHECK_LIMIT_MS`; past that it runs on the machines that
 * did and names the rest. It resolves only once every harness run on those
 * machines has settled (one started from the Harnesses page included), so
 * this app is not restarted under one; a machine whose work outlasts the
 * wait is named in `stillRunning`. `localKey` is this app's own machine:
 * whether work runs there right at the end is in `localBusy`, for the
 * restart that follows. `stillCurrent` is asked before anything is sent:
 * false (the account was left) sends nothing.
 */
export async function updateHarnessesEverywhere(
  only?: ReadonlySet<string>,
  stillCurrent: () => boolean = () => true,
  localKey?: string | null,
): Promise<EverywhereResult> {
  const release = watchProviders();
  const keys = only ? [...only] : eligibleHarnessMachines();
  // Settings' scope never takes a machine out of this run.
  const unpin = pinForRun(keys);
  try {
    const deadline = Date.now() + CHECK_LIMIT_MS;
    while (
      keys.some((key) => {
        const entry = state.machines[key];
        return !entry || entry.phase === "connecting";
      }) &&
      Date.now() < deadline
    ) {
      await new Promise((resolve) => setTimeout(resolve, 250));
      if (!stillCurrent()) return { machines: [], unresolved: [] };
    }
    if (!stillCurrent()) return { machines: [], unresolved: [] };
    const result = await updateEverywhere(new Set(keys));
    const waited = [...controllers.values()].filter((controller) => keys.includes(controller.key));
    const settled = await Promise.all(
      waited.map((controller) => controller.whenSettled(UPDATE_STEP_MS)),
    );
    const stillRunning = waited
      .filter((_controller, index) => !settled[index])
      .map((controller) => controller.key);
    if (localKey === undefined) return { ...result, stillRunning };
    const local = localKey === null ? undefined : controllers.get(localKey);
    const localBusy = local ? await local.installsRunning() : null;
    return { ...result, stillRunning, localBusy };
  } finally {
    unpin();
    release();
  }
}

/** Test hook. */
export function resetFleetProvidersForTests(): void {
  scopeIds = null;
  pinned.clear();
  for (const controller of [...controllers.values()]) controller.dispose();
  controllers.clear();
  clearHarnessLogs();
  everywhere.clear();
  starting.clear();
  failedSide.clear();
  watchers = 0;
  state = initial;
  for (const listener of [...listeners]) listener();
}
