/**
 * The Welcome page's state (ADR-116): each harness as the daemon reports it,
 * the live output of a running install or sign-in, and the last result.
 *
 * The daemon owns every fact. This store only remembers what streamed in
 * since the page opened, and re-reads the list whenever a step finishes.
 */
import { useSyncExternalStore } from "react";

import type {
  HarnessKind,
  HarnessSetupEvent,
  HarnessSetupInfo,
  HarnessSetupOutcome,
  HarnessSetupStep,
  ProtoError,
} from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { onHarnessSetupFrame } from "@/lib/client/frames";
import { getClient } from "@/lib/store/appStore";

/** Lines kept per harness: enough to follow an installer, not a log. */
const MAX_OUTPUT_LINES = 120;

/** Longest a Set up all waits for one harness's step. */
const STEP_LIMIT_MS = 16 * 60_000;

export type SetupResult = {
  step: HarnessSetupStep;
  outcome: HarnessSetupOutcome;
  message: string;
};

export type WelcomeState = {
  rows: HarnessSetupInfo[];
  loaded: boolean;
  loading: boolean;
  error: ProtoError | null;
  /** The command of the step that runs (or last ran), as the daemon shows it. */
  commands: Partial<Record<HarnessKind, string>>;
  output: Partial<Record<HarnessKind, string[]>>;
  results: Partial<Record<HarnessKind, SetupResult>>;
  /** A request is on its way, before the daemon answered. */
  pending: Partial<Record<HarnessKind, boolean>>;
  /** Set up all is working through its list. */
  settingUpAll: boolean;
};

const initialState: WelcomeState = {
  rows: [],
  loaded: false,
  loading: false,
  error: null,
  commands: {},
  output: {},
  results: {},
  pending: {},
  settingUpAll: false,
};

let state = initialState;
const listeners = new Set<() => void>();
let unsubscribeFrames: (() => void) | null = null;

function patch(next: Partial<WelcomeState>): void {
  state = { ...state, ...next };
  for (const listener of listeners) listener();
}

export function getWelcomeState(): WelcomeState {
  return state;
}

export function resetWelcomeStoreForTests(next: Partial<WelcomeState> = {}): void {
  unsubscribeFrames?.();
  unsubscribeFrames = null;
  state = { ...initialState, ...next };
}

export function useWelcome<T>(selector: (value: WelcomeState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(state),
  );
}

/** What a harness needs next. */
export type HarnessNeed =
  | "running"
  | "install"
  | "install_manually"
  | "sign_in"
  | "sign_in_terminal"
  | "ready";

export function harnessNeed(row: HarnessSetupInfo): HarnessNeed {
  if (row.running) return "running";
  if (!row.installed) return row.install_command ? "install" : "install_manually";
  if (row.signed_in === false) {
    return row.sign_in.kind === "in_app" ? "sign_in" : "sign_in_terminal";
  }
  return "ready";
}

/**
 * Ready enough to start a thread: installed, and not known to be signed out.
 * A CLI that cannot say whether it is signed in (Antigravity, OpenCode)
 * counts as ready; its first turn tells.
 */
export function harnessReady(row: HarnessSetupInfo): boolean {
  return harnessNeed(row) === "ready";
}

function replaceRow(info: HarnessSetupInfo): void {
  const rows = state.rows.some((row) => row.harness === info.harness)
    ? state.rows.map((row) => (row.harness === info.harness ? info : row))
    : [...state.rows, info];
  patch({ rows });
}

function setRunning(harness: HarnessKind, step: HarnessSetupStep | undefined): void {
  const rows = state.rows.map((row) => {
    if (row.harness !== harness) return row;
    const { running: _running, prompt: _prompt, ...rest } = row;
    return step ? { ...rest, running: step } : rest;
  });
  patch({ rows });
}

/** Applies one streamed setup event. */
export function applyHarnessSetupEvent(event: HarnessSetupEvent): void {
  const harness = event.harness;
  switch (event.type) {
    case "started": {
      const { [harness]: _result, ...results } = state.results;
      patch({
        commands: { ...state.commands, [harness]: event.command },
        output: { ...state.output, [harness]: [] },
        results,
        pending: { ...state.pending, [harness]: false },
      });
      setRunning(harness, event.step);
      return;
    }
    case "output": {
      const lines = [...(state.output[harness] ?? []), event.line].slice(-MAX_OUTPUT_LINES);
      patch({ output: { ...state.output, [harness]: lines } });
      return;
    }
    case "prompt": {
      const rows = state.rows.map((row) =>
        row.harness === harness
          ? { ...row, running: "sign_in" as const, prompt: event.prompt }
          : row,
      );
      patch({ rows });
      return;
    }
    case "finished": {
      patch({
        results: {
          ...state.results,
          [harness]: { step: event.step, outcome: event.outcome, message: event.message },
        },
        pending: { ...state.pending, [harness]: false },
      });
      if (event.info) {
        replaceRow(event.info);
      } else {
        // An older daemon ends a cancel without the row. The step may have
        // got further than the row says (an installer that finished just
        // before the cancel), so read the list again rather than guess.
        setRunning(harness, undefined);
        void loadHarnessSetup();
      }
      return;
    }
  }
}

/** Subscribes to setup progress once, however many views ask. */
export function ensureWelcomeEvents(): void {
  if (unsubscribeFrames) return;
  unsubscribeFrames = onHarnessSetupFrame(applyHarnessSetupEvent);
}

/** Reads every harness from the daemon. */
export async function loadHarnessSetup(): Promise<void> {
  ensureWelcomeEvents();
  patch({ loading: true, error: null });
  try {
    const response = await getClient().request({ type: "get_harness_setup" });
    if (response.type === "harness_setup") {
      patch({ rows: response.harnesses, loaded: true, loading: false });
    } else {
      patch({ loaded: true, loading: false });
    }
  } catch (error) {
    patch({ loaded: true, loading: false, error: toProtoError(error) });
  }
}

function failed(harness: HarnessKind, step: HarnessSetupStep, error: unknown): void {
  const proto = toProtoError(error);
  patch({
    pending: { ...state.pending, [harness]: false },
    results: {
      ...state.results,
      [harness]: {
        step,
        outcome: "failed",
        message: proto.hint ? `${proto.message} ${proto.hint}` : proto.message,
      },
    },
  });
}

export async function installHarness(harness: HarnessKind): Promise<void> {
  ensureWelcomeEvents();
  patch({ pending: { ...state.pending, [harness]: true } });
  try {
    await getClient().request({ type: "install_harness", harness });
  } catch (error) {
    failed(harness, "install", error);
  }
}

export async function signInHarness(harness: HarnessKind, sameMachine: boolean): Promise<void> {
  ensureWelcomeEvents();
  patch({ pending: { ...state.pending, [harness]: true } });
  try {
    await getClient().request({ type: "sign_in_harness", harness, same_machine: sameMachine });
  } catch (error) {
    failed(harness, "sign_in", error);
  }
}

/** Sends the code the vendor's page showed. Resolves to an error message, or null. */
export async function submitSignInCode(harness: HarnessKind, code: string): Promise<string | null> {
  try {
    await getClient().request({ type: "submit_harness_sign_in_code", harness, code });
    return null;
  } catch (error) {
    return toProtoError(error).message;
  }
}

export async function cancelHarnessSetup(harness: HarnessKind): Promise<void> {
  try {
    await getClient().request({ type: "cancel_harness_setup", harness });
  } catch {
    // Already finished: the `finished` event says how.
    void loadHarnessSetup();
  }
}

/** Resolves once `harness` has no step running (or after the step limit). */
function whenIdle(harness: HarnessKind): Promise<void> {
  return new Promise((resolve) => {
    const busy = () =>
      state.pending[harness] === true ||
      state.rows.some((row) => row.harness === harness && row.running !== undefined);
    const done = () => {
      listeners.delete(check);
      clearTimeout(timer);
      resolve();
    };
    const check = () => {
      if (!busy()) done();
    };
    const timer = setTimeout(done, STEP_LIMIT_MS);
    listeners.add(check);
    check();
  });
}

/**
 * Set up all, as T3 Code does it: installs every missing harness at once,
 * then signs in the ones that need it one at a time, since each sign-in needs
 * the person. A second call while one runs does nothing.
 */
export async function setUpAllHarnesses(sameMachine: boolean): Promise<void> {
  if (state.settingUpAll) return;
  patch({ settingUpAll: true });
  try {
    const installs = state.rows.filter((row) => harnessNeed(row) === "install");
    await Promise.all(installs.map((row) => installHarness(row.harness)));
    await Promise.all(installs.map((row) => whenIdle(row.harness)));
    for (const harness of state.rows.map((row) => row.harness)) {
      const row = state.rows.find((candidate) => candidate.harness === harness);
      if (!row || harnessNeed(row) !== "sign_in") continue;
      await signInHarness(harness, sameMachine);
      await whenIdle(harness);
    }
  } finally {
    patch({ settingUpAll: false });
  }
}

/** Harnesses Set up all would act on. */
export function setUpAllCount(rows: readonly HarnessSetupInfo[]): number {
  return rows.filter((row) => {
    const need = harnessNeed(row);
    return need === "install" || need === "sign_in";
  }).length;
}
