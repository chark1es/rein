import { useSyncExternalStore } from "react";

import { DEFAULT_WS_URL, readBootConfig } from "@/lib/client/config";
import { i18n } from "@/lib/i18n";
import {
  type AppUpdateBridge,
  type AppUpdateState,
  appUpdateBridge,
} from "@/lib/platform/appUpdate";
import { store as appStore, getState as getAppState, getClient } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";

import { readyVersion } from "./appUpdateLogic";

const AUTO_KEY = "rein.update.auto";
/**
 * The install hold of a restart under way, kept across the relaunch: the
 * next start gives it back (ADR-161).
 */
const HOLD_KEY = "rein.update.restartHold";

export type AppUpdateView = {
  /** The shell can update itself here (desktop only). */
  supported: boolean;
  /** The shell's last reported state. */
  update: AppUpdateState | null;
  /** A command the person started and the shell has not answered yet. */
  pending: "check" | "download" | "install" | null;
  /** The restart confirmation is open (when turns may be running here). */
  confirming: boolean;
  /**
   * Turns running on this computer when the confirmation opened, as the
   * local daemon reported them; `null` when it could not say.
   */
  runningCount: number | null;
  /**
   * Agent installs and updates running or waiting on this computer when the
   * confirmation opened, which the restart stops halfway and which do not
   * resume (ADR-161); 0 when none, `null` when it could not say.
   */
  runningInstalls: number | null;
  /** Terminals open on this computer when the question was asked. */
  openTerminals: number;
  /**
   * "Update all" is updating other machines: this app's own restart waits
   * for it, because it would end the batch halfway (ADR-095).
   */
  restartHeld: boolean;
};

const initialView: AppUpdateView = {
  supported: false,
  update: null,
  pending: null,
  confirming: false,
  runningCount: null,
  runningInstalls: null,
  openTerminals: 0,
  restartHeld: false,
};

type Listener = () => void;

let view = initialView;
let bridge: AppUpdateBridge | null = null;
let started = false;
/** The download already announced with a toast, so it is announced once. */
let announced: string | null = null;
/** A restart click is asking the local daemon what is running. */
let checkingRestart = false;
/** Holds on this app's restart; it may restart when none is left. */
let holds = 0;
const listeners = new Set<Listener>();

function patch(next: Partial<AppUpdateView>): void {
  view = { ...view, ...next };
  for (const listener of listeners) listener();
}

export function getAppUpdateView(): AppUpdateView {
  return view;
}

export function useAppUpdate<T>(selector: (value: AppUpdateView) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(view),
    () => selector(view),
  );
}

/**
 * Applies a state from the shell. The first time a download completes during
 * this session, a toast offers the restart.
 *
 * Events and command replies can arrive out of order (a manual check's reply
 * can land after the download it started already reported `downloaded`), so
 * a state older than the one shown is dropped.
 */
export function applyUpdateState(next: AppUpdateState): void {
  if (view.update && next.revision < view.update.revision) return;
  const before = view.update ? readyVersion(view.update) : null;
  patch({ update: next });
  const ready = readyVersion(next);
  if (view.supported && ready && ready !== before && ready !== announced) {
    announced = ready;
    pushToast({
      title: i18n.t("shell:update.ready", { version: ready }),
      description: i18n.t("shell:update.toastBody"),
      variant: "info",
      ttlMs: 12_000,
      action: { label: i18n.t("shell:update.toastAction"), onClick: requestAppRestart },
    });
  }
}

function readStoredAuto(): boolean {
  try {
    return window.localStorage.getItem(AUTO_KEY) !== "off";
  } catch {
    return true;
  }
}

/** Connects the store to the shell once. Does nothing on web and mobile. */
export async function startAppUpdates(): Promise<void> {
  if (started) return;
  started = true;
  const active = await appUpdateBridge();
  if (!active) return;
  let unlisten: (() => void) | null = null;
  try {
    // Listen before asking for the state, so a state the shell emits while
    // the reply is on its way is not lost. The revision orders the two: the
    // older one is dropped. No toast until `supported` is set below.
    unlisten = await active.onState(applyUpdateState);
    // The saved choice wins over the shell's default before its first check.
    const state = await active.setAuto(readStoredAuto());
    bridge = active;
    applyUpdateState(state);
    // A download that finished before this page loaded is not news.
    announced = view.update ? readyVersion(view.update) : null;
    patch({ supported: true });
    releaseLeftHold();
  } catch {
    // A shell without the updater commands behaves like a web build.
    unlisten?.();
    bridge = null;
    patch({ supported: false, update: null });
  }
}

async function run(
  action: "check" | "download" | "install",
  call: (active: AppUpdateBridge) => Promise<AppUpdateState>,
): Promise<void> {
  if (!bridge || view.pending) return;
  if (action === "install" && view.restartHeld) return;
  patch({ pending: action });
  try {
    applyUpdateState(await call(bridge));
  } catch {
    // The shell reports its own failures in the state; a failed call leaves
    // the last state in place.
  } finally {
    patch({ pending: null });
  }
}

export function checkForAppUpdates(): Promise<void> {
  return run("check", (active) => active.check());
}

/** Retries a failed download. */
export function downloadAppUpdate(): Promise<void> {
  return run("download", (active) => active.download());
}

/** Restarts into the downloaded update without asking. */
export function installAppUpdate(): Promise<void> {
  const expected = view.update?.downloadedVersion ?? undefined;
  return run("install", (active) => active.install(expected));
}

/** How long the restart check waits for the local daemon's answer. */
const RUNNING_QUERY_TIMEOUT_MS = 2_000;

/**
 * Whether this page talks to this computer's daemon, the one the desktop
 * shell started and an update restart stops: the plain loopback socket, on
 * whichever port the shell put it (ADR-261), not a remote or paired machine or
 * the WSL distribution that stands in for this computer.
 */
function viewingLocalDaemon(): boolean {
  const config = readBootConfig();
  if (config.remote || config.secure || config.wslPrimary) return false;
  try {
    const url = new URL(config.daemonUrl ?? DEFAULT_WS_URL);
    return ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname);
  } catch {
    return false;
  }
}

/**
 * Turns running on this computer's daemon right now, which a restart stops
 * whichever machine is on screen. Asks the daemon itself, subagent child
 * threads included, rather than trusting the thread list on screen (a failed
 * or partial load leaves that list empty). `null` when that is unknown: the
 * page shows another machine, the local daemon is not connected, or it did
 * not answer in time.
 */
export async function localRunningTurnCount(): Promise<number | null> {
  if (!viewingLocalDaemon()) return null;
  if (getAppState().connection.status !== "online") return null;
  try {
    const response = await getClient().request(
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
      { timeoutMs: RUNNING_QUERY_TIMEOUT_MS },
    );
    if (response.type !== "threads") return null;
    return response.threads.filter((thread) => thread.active_turn_id).length;
  } catch {
    return null;
  }
}

/**
 * Terminals open on this computer, whose shell or command the restart ends. 0
 * when the daemon does not say: the turns were counted by the same daemon, and
 * an unknown there already asks.
 */
async function localOpenTerminalCount(): Promise<number> {
  try {
    const response = await getClient().request(
      { type: "terminal_list", thread_id: null },
      { timeoutMs: RUNNING_QUERY_TIMEOUT_MS },
    );
    if (response.type !== "terminals") return 0;
    return response.terminals.filter((terminal) => terminal.alive).length;
  } catch {
    return 0;
  }
}

/** Why this app's restart waits for the person (ADR-161). */
export type RestartBlock =
  /** Turns run on this computer. */
  | "turns"
  /** Agent installs or updates run or wait on this computer. */
  | "installs"
  /** Terminals are open on this computer (ADR-258). */
  | "terminals"
  /** Neither could be ruled out: no answer, or a daemon too old to hold installs. */
  | "unknown";

/** What a restart check did. */
export type RestartCheck =
  /** The install was asked for: the app restarts unless the shell reports a failure. */
  | { kind: "restarting" }
  /**
   * The shell refused or failed the install (it answers only then) and the
   * download is still there: the restart can be tried again.
   */
  | { kind: "failed" }
  /** Something the restart would stop may run here; nothing was stopped. */
  | { kind: "blocked"; reason: RestartBlock; count: number | null }
  /** Nothing to do now: no shell, a command already pending, or the restart is held. */
  | { kind: "skipped" };

/**
 * How often a held restart takes its hold again while the shell still checks,
 * downloads and stops reind, well inside the daemon's one-minute expiry
 * (`RESTART_HOLD_TTL`): a slow download never lets an install in (ADR-161).
 */
const HOLD_RENEW_MS = 20_000;

/** A hold on this computer's installs, released when the restart did not happen. */
type InstallHold =
  | { held: true; id: string; renew: () => void; release: () => void }
  | { held: false; running: number | null };

/**
 * Closes this computer's daemon to new agent installs and updates for the
 * restart, in the same step as their count (ADR-161): an install another
 * device starts after this is refused there, so the restart never stops one
 * halfway. `running` is what refused it, or `null` when that is unknown (no
 * answer, or a daemon too old to hold them).
 */
async function holdLocalInstalls(): Promise<InstallHold> {
  if (!viewingLocalDaemon() || getAppState().connection.status !== "online") {
    return { held: false, running: null };
  }
  const client = getClient();
  const holdId = `restart-${Date.now()}-${Math.random().toString(36).slice(2)}`;
  // The same id again renews the hold on the daemon; an answer is not needed.
  // A release waits for a renewal on its way, so none lands after it.
  let renewing: Promise<unknown> = Promise.resolve();
  let released = false;
  const renew = () => {
    if (released) return;
    renewing = client
      .request(
        { type: "hold_installs_for_restart", hold_id: holdId },
        { timeoutMs: RUNNING_QUERY_TIMEOUT_MS },
      )
      .catch(() => undefined);
  };
  const release = () => {
    released = true;
    void renewing.then(() =>
      client
        .request({ type: "release_install_hold", hold_id: holdId }, { timeoutMs: 2_000 })
        .catch(() => undefined),
    );
  };
  try {
    const response = await client.request(
      { type: "hold_installs_for_restart", hold_id: holdId },
      { timeoutMs: RUNNING_QUERY_TIMEOUT_MS },
    );
    if (response.type !== "install_hold") return { held: false, running: null };
    if (!response.held) return { held: false, running: response.installs_running };
    return { held: true, id: holdId, renew, release };
  } catch {
    // The hold may have landed after the timeout: give it back (it also
    // ends by itself after a minute).
    release();
    return { held: false, running: null };
  }
}

function rememberHold(id: string | null): void {
  try {
    if (id) window.localStorage.setItem(HOLD_KEY, id);
    else window.localStorage.removeItem(HOLD_KEY);
  } catch {
    // Without storage the hold ends by itself after a minute.
  }
}

/** How long a hold lasts on the daemon (`RESTART_HOLD_TTL`). */
const HOLD_TTL_MS = 60_000;

/**
 * Gives back the install hold the restart before this start took, once this
 * computer's daemon is connected. The daemon the restart stopped has no hold
 * any more; one it left running (not this app's own) would refuse installs
 * until the hold ran out.
 */
function releaseLeftHold(): void {
  let id: string | null = null;
  try {
    id = window.localStorage.getItem(HOLD_KEY);
    window.localStorage.removeItem(HOLD_KEY);
  } catch {
    return;
  }
  if (!id) return;
  const holdId = id;
  let done = false;
  let stop: () => void = () => undefined;
  const send = () => {
    if (done) return;
    // Another machine on screen: not the daemon that holds it.
    if (!viewingLocalDaemon()) done = true;
    else if (getAppState().connection.status === "online") {
      done = true;
      getClient()
        .request({ type: "release_install_hold", hold_id: holdId }, { timeoutMs: 2_000 })
        .catch(() => undefined);
    }
    if (done) stop();
  };
  send();
  if (done) return;
  stop = appStore.subscribe(send);
  // After that the hold has ended by itself.
  setTimeout(() => {
    done = true;
    stop();
  }, HOLD_TTL_MS);
}

/**
 * Restarts into the downloaded update when nothing it would stop runs on
 * this computer: no turn (asked first), then no install, with new installs
 * held closed until the restart (ADR-161). With `ask`, anything in the way
 * opens the confirmation instead, which says what the restart stops.
 * `valid` is read again after every wait: once it says no (the account that
 * asked was left), nothing more happens and a hold taken is given back.
 */
async function restartIfFree(ask: boolean, valid: () => boolean): Promise<RestartCheck> {
  if (!bridge || view.pending || checkingRestart || view.restartHeld || !valid()) {
    return { kind: "skipped" };
  }
  checkingRestart = true;
  let turns: number | null = null;
  let terminals = 0;
  let hold: InstallHold | null = null;
  try {
    turns = await localRunningTurnCount();
    if (turns !== null) terminals = await localOpenTerminalCount();
    // Taken whatever the turns are: with turns running it still counts the
    // installs, so the question can name both (and is given back below).
    if (bridge && !view.pending && !view.restartHeld && valid()) hold = await holdLocalInstalls();
  } finally {
    checkingRestart = false;
  }
  const release = hold?.held ? hold.release : () => undefined;
  if (!bridge || view.pending || view.restartHeld || !hold || !valid()) {
    release();
    return { kind: "skipped" };
  }
  // A refusal that counts nothing is no answer.
  const installs = hold.held ? 0 : hold.running || null;
  if (turns !== 0 || !hold.held || terminals > 0) {
    // Nothing restarts: installs may start again.
    release();
    const reason: RestartBlock =
      turns === null
        ? "unknown"
        : turns > 0
          ? "turns"
          : installs === null
            ? "unknown"
            : installs > 0
              ? "installs"
              : "terminals";
    if (ask) {
      patch({
        confirming: true,
        runningCount: turns,
        runningInstalls: installs,
        openTerminals: terminals,
      });
    }
    return {
      kind: "blocked",
      reason,
      count:
        reason === "installs"
          ? installs
          : reason === "turns"
            ? turns
            : reason === "terminals"
              ? terminals
              : null,
    };
  }
  // The shell may check and download a newer release before it stops reind:
  // the hold is kept until it answers.
  const renewing = setInterval(hold.renew, HOLD_RENEW_MS);
  // A daemon this app does not own (a service, a cargo install) keeps
  // running through the restart, and so would the hold: the relaunched app
  // gives it back.
  rememberHold(hold.id);
  try {
    await installAppUpdate();
  } finally {
    rememberHold(null);
    clearInterval(renewing);
    // Still here: the restart did not happen, so installs may start again.
    release();
  }
  // A rejected call leaves the last state, a refusal reports its own; either
  // way a download still there keeps "Restart to update" on offer.
  if (view.update?.downloadedVersion) return { kind: "failed" };
  return { kind: "restarting" };
}

/**
 * "Restart to update": asks first unless the local daemon says no turn and
 * no agent install runs on this computer, because the restart stops them.
 * When that cannot be known, it asks too.
 */
export function requestAppRestart(): Promise<RestartCheck> {
  return restartIfFree(true, () => true);
}

/**
 * Update all's own restart (ADR-161): restarts only when nothing it would
 * stop runs on this computer, and otherwise says why without asking.
 * `valid` says whether the batch that asked still counts (its account is
 * still signed in); it is checked after each wait.
 */
export function restartWhenFree(valid: () => boolean = () => true): Promise<RestartCheck> {
  return restartIfFree(false, valid);
}

export function setRestartConfirming(open: boolean): void {
  patch({ confirming: open && !view.restartHeld });
}

/**
 * Holds this app's restart until the returned release is called: "Restart
 * to update" (the pill, About, the toast) does nothing meanwhile, and an
 * open restart question closes. "Update all" holds it while other machines
 * update, so this app restarts last whoever clicks what.
 */
export function holdAppRestart(): () => void {
  holds += 1;
  patch({ restartHeld: true, confirming: false });
  let released = false;
  return () => {
    if (released) return;
    released = true;
    holds -= 1;
    if (holds === 0) patch({ restartHeld: false });
  };
}

export async function setAutoCheck(enabled: boolean): Promise<void> {
  if (view.update) patch({ update: { ...view.update, autoCheck: enabled } });
  try {
    window.localStorage.setItem(AUTO_KEY, enabled ? "on" : "off");
  } catch {
    // Storage can be blocked; the shell still honours this session's choice.
  }
  try {
    await bridge?.setAuto(enabled);
  } catch {
    // The toggle is advisory; the next launch re-sends it.
  }
}

/** Test hook: connect a bridge without the shell. */
export function connectAppUpdateBridgeForTests(next: AppUpdateBridge | null): void {
  bridge = next;
  started = true;
  patch({ supported: next !== null });
}

export function resetAppUpdateStoreForTests(): void {
  view = initialView;
  bridge = null;
  started = false;
  announced = null;
  checkingRestart = false;
  holds = 0;
  for (const listener of listeners) listener();
}
