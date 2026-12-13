import { useEffect, useSyncExternalStore } from "react";

import type {
  AcpAgent,
  AcpAgentProbe,
  AcpAgentSpec,
  HarnessKind,
  HarnessUpdateEvent,
  HarnessVersionInfo,
  ProtoError,
} from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { onHarnessFrame } from "@/lib/client/frames";
import { getClient, onClientChange } from "@/lib/store/appStore";

/** Output kept per harness; an update prints a handful of lines, not thousands. */
const MAX_OUTPUT_LINES = 200;

export type HarnessResult = { ok: boolean; message: string };

export type HarnessState = {
  rows: HarnessVersionInfo[];
  loaded: boolean;
  loading: boolean;
  error: ProtoError | null;
  updating: Partial<Record<HarnessKind, boolean>>;
  output: Partial<Record<HarnessKind, string[]>>;
  results: Partial<Record<HarnessKind, HarnessResult>>;
  /** An Update all is working through its list. */
  updatingAll: boolean;
  /** Local ACP commands configured on this daemon. */
  agents: AcpAgent[];
  agentsLoaded: boolean;
  agentsLoading: boolean;
  agentsError: ProtoError | null;
  /** The last probe of each agent, by instance id. */
  probes: Record<string, AcpAgentProbe>;
  probing: Record<string, boolean>;
  /** Why an automatic probe failed, so the picker stops retrying it. */
  probeErrors: Record<string, string>;
};

const initialState: HarnessState = {
  rows: [],
  loaded: false,
  loading: false,
  error: null,
  updating: {},
  output: {},
  results: {},
  updatingAll: false,
  agents: [],
  agentsLoaded: false,
  agentsLoading: false,
  agentsError: null,
  probes: {},
  probing: {},
  probeErrors: {},
};

type Listener = () => void;

let state = initialState;
const listeners = new Set<Listener>();
let unsubscribeFrames: (() => void) | null = null;

function patch(next: Partial<HarnessState>): void {
  state = { ...state, ...next };
  for (const listener of listeners) listener();
}

export function getHarnessState(): HarnessState {
  return state;
}

export function useHarnesses<T>(selector: (value: HarnessState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(state),
  );
}

/** Whether rein can run this harness's update itself (Update now). */
export function harnessUpdatable(row: HarnessVersionInfo): boolean {
  const runnable =
    row.method.kind === "self_update" || row.method.kind === "npm" || row.method.kind === "bun";
  return row.update_available && runnable;
}

/** Harnesses whose installed copy is older than the registry's. */
export function harnessUpdateCount(value: HarnessState): number {
  return value.rows.filter((row) => row.update_available).length;
}

/** Applies one streamed update event. */
export function applyHarnessEvent(event: HarnessUpdateEvent): void {
  if (event.type === "output") {
    const lines = [...(state.output[event.harness] ?? []), event.line].slice(-MAX_OUTPUT_LINES);
    patch({ output: { ...state.output, [event.harness]: lines } });
    return;
  }
  patch({
    updating: { ...state.updating, [event.harness]: false },
    results: { ...state.results, [event.harness]: { ok: event.ok, message: event.message } },
  });
  // The daemon re-detected the version and dropped its cache; read it back.
  void loadHarnessVersions();
}

/** Subscribes to update output once, however many screens ask. */
export function ensureHarnessEvents(): void {
  if (unsubscribeFrames) return;
  unsubscribeFrames = onHarnessFrame(applyHarnessEvent);
  // Another computer came to the front (ADR-115): the versions shown are
  // the last one's, so once read they are read again from it.
  onClientChange(() => {
    if (state.loaded) void loadHarnessVersions();
  });
}

/** Reloads the versions; resolves whether the list was refreshed. */
export async function loadHarnessVersions(): Promise<boolean> {
  patch({ loading: true, error: null });
  try {
    const response = await getClient().request({ type: "list_harness_versions" });
    if (response.type !== "harness_versions") {
      patch({ loading: false });
      return false;
    }
    patch({ rows: response.harnesses, loaded: true, loading: false, error: null });
    return true;
  } catch (error) {
    patch({ loaded: true, loading: false, error: toProtoError(error) });
    return false;
  }
}

/** Loads the list once per mount; the Settings nav and the panel both call it. */
export function useHarnessVersions(): void {
  useEffect(() => {
    ensureHarnessEvents();
    if (!state.loaded && !state.loading) void loadHarnessVersions();
  }, []);
}

export async function updateHarness(harness: HarnessKind): Promise<void> {
  ensureHarnessEvents();
  const { [harness]: _result, ...results } = state.results;
  patch({
    updating: { ...state.updating, [harness]: true },
    output: { ...state.output, [harness]: [] },
    results,
  });
  try {
    await getClient().request({ type: "update_harness", harness });
  } catch (error) {
    const proto = toProtoError(error);
    patch({
      updating: { ...state.updating, [harness]: false },
      results: {
        ...state.results,
        [harness]: {
          ok: false,
          message: proto.hint ? `${proto.message} ${proto.hint}` : proto.message,
        },
      },
    });
  }
}

/** Longest an Update all waits for one harness before moving on. */
const UPDATE_ALL_STEP_MS = 10 * 60_000;

/** Resolves once `harness` has no update running (or after the step limit). */
function whenIdle(harness: HarnessKind): Promise<void> {
  return new Promise((resolve) => {
    const done = () => {
      listeners.delete(check);
      clearTimeout(timer);
      resolve();
    };
    const check = () => {
      if (state.updating[harness] !== true) done();
    };
    const timer = setTimeout(done, UPDATE_ALL_STEP_MS);
    listeners.add(check);
    check();
  });
}

/**
 * Updates each harness in turn, waiting for one to finish before starting the
 * next, so two package-manager installs never write the same global prefix at
 * once. A second call while one runs does nothing.
 */
export async function updateAllHarnesses(harnesses: HarnessKind[]): Promise<void> {
  if (state.updatingAll) return;
  patch({ updatingAll: true });
  try {
    for (const harness of harnesses) {
      if (state.updating[harness] !== true) await updateHarness(harness);
      await whenIdle(harness);
    }
  } finally {
    patch({ updatingAll: false });
  }
}

/** Loads the configured local ACP agents once per mount. */
export function useAcpAgents(): void {
  useEffect(() => {
    if (!state.agentsLoaded && !state.agentsLoading) void loadAcpAgents();
  }, []);
}

export async function loadAcpAgents(): Promise<void> {
  patch({ agentsLoading: true, agentsError: null });
  try {
    const response = await getClient().request({ type: "list_acp_agents" });
    if (response.type !== "acp_agents") return;
    patch({
      agents: response.agents,
      agentsLoaded: true,
      agentsLoading: false,
      agentsError: null,
    });
  } catch (error) {
    patch({ agentsLoaded: true, agentsLoading: false, agentsError: toProtoError(error) });
  }
}

function protoMessage(error: unknown): string {
  const proto = toProtoError(error);
  return proto.hint ? `${proto.message} ${proto.hint}` : proto.message;
}

export async function addAcpAgent(agent: AcpAgentSpec): Promise<string | null> {
  try {
    const response = await getClient().request({ type: "add_acp_agent", agent });
    if (response.type !== "acp_agent") return null;
    await loadAcpAgents();
    return null;
  } catch (error) {
    return protoMessage(error);
  }
}

export async function updateAcpAgent(id: string, agent: AcpAgentSpec): Promise<string | null> {
  try {
    const response = await getClient().request({ type: "update_acp_agent", id, agent });
    if (response.type !== "acp_agent") return null;
    forgetProbe(id);
    await loadAcpAgents();
    return null;
  } catch (error) {
    return protoMessage(error);
  }
}

export async function removeAcpAgent(id: string): Promise<string | null> {
  try {
    await getClient().request({ type: "remove_acp_agent", id });
    forgetProbe(id);
    await loadAcpAgents();
    return null;
  } catch (error) {
    return protoMessage(error);
  }
}

/**
 * Reads one configuration with its real environment values.
 *
 * Admin-only: the list masks values because a value can be a credential, so
 * only the edit form asks for this.
 */
export async function loadAcpAgentSpec(id: string): Promise<AcpAgentSpec> {
  const response = await getClient().request({ type: "get_acp_agent", id });
  if (response.type !== "acp_agent_spec") {
    // i18n-ignore-next-line: a reply of the wrong type is a bug, not a state
    throw new Error("the daemon returned no configuration");
  }
  return response.agent;
}

/**
 * Bumped whenever an agent's configuration changes.
 *
 * A probe captures the generation it started under. A result from before an
 * edit describes a command that no longer exists, so it is dropped instead of
 * filling the picker with the old models.
 */
const probeGenerations = new Map<string, number>();

function probeGeneration(id: string): number {
  return probeGenerations.get(id) ?? 0;
}

/**
 * Drops what a probe learned about an agent whose configuration changed.
 *
 * The in-flight flag is not cleared here: the running probe keeps its slot
 * until it settles, so Check cannot start a second handshake against the edited
 * command while the first one is still running.
 */
function forgetProbe(id: string): void {
  probeGenerations.set(id, probeGeneration(id) + 1);
  const { [id]: _probe, ...probes } = state.probes;
  const { [id]: _error, ...probeErrors } = state.probeErrors;
  patch({ probes, probeErrors });
}

/** Starts one agent once and records what it advertises. */
export async function probeAcpAgent(id: string): Promise<string | null> {
  // One probe per agent: a second start would run the command twice, and the
  // later answer could describe the older handshake.
  if (state.probing[id] === true) return null;
  const generation = probeGeneration(id);
  patch({ probing: { ...state.probing, [id]: true } });
  try {
    // The daemon bounds its own handshake at 30 s. The client's default
    // timeout is 10 s, which would abandon a slow but healthy probe.
    const response = await getClient().request(
      { type: "probe_acp_agent", id },
      { timeoutMs: 45_000 },
    );
    // The agent was edited or removed while this handshake ran; its answer
    // belongs to no configuration that exists now.
    if (probeGeneration(id) !== generation) {
      patch({ probing: { ...state.probing, [id]: false } });
      return null;
    }
    if (response.type !== "acp_agent_probe") {
      patch({ probing: { ...state.probing, [id]: false } });
      return null;
    }
    const { [id]: _error, ...probeErrors } = state.probeErrors;
    patch({
      probes: { ...state.probes, [id]: response.probe },
      probing: { ...state.probing, [id]: false },
      probeErrors,
    });
    // The list carries the probe result for view-scoped devices and the
    // installed/version row, so refresh it either way.
    await loadAcpAgents();
    return response.probe.error ?? null;
  } catch (error) {
    if (probeGeneration(id) !== generation) {
      patch({ probing: { ...state.probing, [id]: false } });
      return null;
    }
    const message = protoMessage(error);
    patch({
      probing: { ...state.probing, [id]: false },
      // Remember the failure: a device without admin cannot probe, and
      // retrying on every picker selection would just fail again.
      probeErrors: { ...state.probeErrors, [id]: message },
    });
    return message;
  }
}

export function resetHarnessStoreForTests(overrides: Partial<HarnessState> = {}): void {
  unsubscribeFrames?.();
  unsubscribeFrames = null;
  probeGenerations.clear();
  state = { ...initialState, ...overrides };
  for (const listener of listeners) listener();
}
