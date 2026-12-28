import { useEffect, useSyncExternalStore } from "react";
import {
  frontComputerKey,
  perComputer,
  useComputerClient,
  useFrontComputerKey,
} from "@/features/settingsScope/perComputer";
import type {
  AcpAgent,
  AcpAgentProbe,
  AcpAgentSpec,
  HarnessUpdateEvent,
  HarnessUpdateOutcome,
  HarnessUpdateReason,
  HarnessVersionInfo,
  ProtoError,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientProto, ReinRequestError, toProtoError } from "@/lib/client/errors";
import { onHarnessFrame, onHarnessSetupFrame } from "@/lib/client/frames";
import { onClientChange, onMachineReady } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { ensureHarnessActivity, followHarnessClient } from "./harnessActivity";

export type HarnessResult = {
  ok: boolean;
  /** rein's own sentence (the daemon's, in English); the log keeps it under the translated words. */
  message: string;
  /** This app lost track of the update (its connection dropped); not a failure. */
  interrupted?: boolean;
  /** How an update ended, from a daemon that says (ADR-161). */
  outcome?: HarnessUpdateOutcome;
  /** Why it did not update, as a code this app words itself (ADR-161). */
  reason?: HarnessUpdateReason;
};

export type HarnessState = {
  rows: HarnessVersionInfo[];
  /**
   * The client the last read of `rows` (or its error) came from: a machine's
   * controller in Settings → Harnesses follows this list only while it is
   * that machine's (ADR-138).
   */
  source: ReinClient | null;
  loaded: boolean;
  loading: boolean;
  error: ProtoError | null;
  /** Local ACP commands configured on this daemon. */
  agents: AcpAgent[];
  /**
   * The client `agents` (and the probes) came from. Every edit, removal and
   * probe of them goes to that client; a switch to another computer clears
   * them and reads that one's instead.
   */
  agentsSource: ReinClient | null;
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
  source: null,
  loaded: false,
  loading: false,
  error: null,
  agents: [],
  agentsSource: null,
  agentsLoaded: false,
  agentsLoading: false,
  agentsError: null,
  probes: {},
  probing: {},
  probeErrors: {},
};

type Listener = () => void;

/**
 * Update methods rein runs itself (ADR-043, ADR-161). A method a newer daemon
 * adds is not runnable here until this view knows it.
 */
const RUNNABLE_METHODS: ReadonlySet<HarnessVersionInfo["method"]["kind"]> = new Set([
  "self_update",
  "npm",
  "bun",
  "pnpm",
  "yarn",
  "homebrew",
]);

/** Whether rein can run this harness's update method itself. */
export function harnessRunnable(row: HarnessVersionInfo): boolean {
  return RUNNABLE_METHODS.has(row.method.kind);
}

/** Whether rein can run this harness's update itself (Update now). */
export function harnessUpdatable(row: HarnessVersionInfo): boolean {
  return row.update_available && harnessRunnable(row);
}

/**
 * Whether a missing harness can be installed from here (ADR-161):
 * `available` when its machine runs a vendor installer for it, `unknown`
 * when it knows none, `older` when its daemon predates the offer and must be
 * updated first. `null` for a harness that is installed.
 */
export function harnessInstallOffer(
  row: HarnessVersionInfo,
): "available" | "unknown" | "older" | null {
  if (row.installed !== null || row.version_timed_out === true) return null;
  if (!row.install) return "older";
  return row.install.kind === "available" ? "available" : "unknown";
}

/** Harnesses whose installed copy is older than the registry's. */
export function harnessUpdateCount(value: HarnessState): number {
  return value.rows.filter((row) => row.update_available).length;
}

function protoMessage(error: unknown): string {
  const proto = toProtoError(error);
  return proto.hint ? `${proto.message} ${proto.hint}` : proto.message;
}

/**
 * The store for one computer (ADR-159): Settings makes one per connected
 * computer through `storeForComputer`; the module's own exports below are the
 * instance for the computer in front.
 */
export function createHarnessStore(
  clientOf: () => ReinClient,
  front = true,
  /** Whether this store's computer is in front now: its handshakes drive the sidebar's pill. */
  inFront: () => boolean = () => front,
) {
  let state = initialState;
  const listeners = new Set<Listener>();
  let unsubscribeFrames: (() => void) | null = null;

  function patch(next: Partial<HarnessState>): void {
    state = { ...state, ...next };
    for (const listener of listeners) listener();
  }

  function getHarnessState(): HarnessState {
    return state;
  }

  /** Hears every change to this list, for stores that follow it. */
  function subscribeHarnesses(listener: Listener): () => void {
    listeners.add(listener);
    return () => listeners.delete(listener);
  }

  /**
   * Says whether a finished update on the computer in front is read back by
   * someone else: Settings → Harnesses' controller for that machine reads this
   * list again itself (ADR-138), so it is not read twice.
   */
  let finishFollowed: () => boolean = () => false;

  function setFinishFollowed(check: () => boolean): void {
    finishFollowed = check;
  }

  // biome-ignore lint/correctness/noComponentHookFactories: made once per computer's store (ADR-159), never per render
  function useHarnesses<T>(selector: (value: HarnessState) => T): T {
    return useSyncExternalStore(
      (listener) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      () => selector(state),
      () => selector(state),
    );
  }

  /**
   * An update on the computer in front finished. Its run belongs to Settings →
   * Harnesses (ADR-138); the list here is read again, so every screen that
   * counts updates sees the new version, whoever started it.
   */
  function applyHarnessEvent(event: HarnessUpdateEvent): void {
    if (event.type !== "finished") return;
    // The daemon re-detected the version and dropped its cache; read it back,
    // unless the machine's controller does.
    if (state.loaded && !finishFollowed()) void loadHarnessVersions();
  }

  /**
   * Bumped when the computer in front changes: an agent list or probe asked of
   * the last one answers about that computer, so its late reply is dropped.
   */
  let agentsEpoch = 0;

  /**
   * Another computer came to the front: the ACP agents and their probes shown
   * are the last one's, so they are cleared, and read again from the new one
   * if they were read before.
   */
  function agentsFollowFront(): void {
    if (state.agentsSource === null && !state.agentsLoading && !state.agentsLoaded) return;
    if (state.agentsSource === clientOf() && !state.agentsLoading) return;
    const wanted = state.agentsLoaded || state.agentsLoading;
    agentsEpoch += 1;
    patch({
      agents: [],
      agentsSource: null,
      agentsLoaded: false,
      agentsLoading: false,
      agentsError: null,
      probes: {},
      probing: {},
      probeErrors: {},
    });
    if (wanted) void loadAcpAgents();
  }

  /** Subscribes to update results once, however many screens ask. */
  function ensureHarnessEvents(): void {
    // Update frames and front changes are the computer in front's; another
    // computer's store (Settings, ADR-159) only reads its own lists.
    if (!front || unsubscribeFrames) return;
    // The sidebar's pill follows a run started from this page too (ADR-161).
    ensureHarnessActivity();
    unsubscribeFrames = onHarnessFrame(applyHarnessEvent);
    // Another computer came to the front (ADR-115): the versions shown are
    // the last one's, so once read they are read again from it, and so are
    // its ACP agents.
    const stopClient = onClientChange(() => {
      if (state.loaded) void loadHarnessVersions();
      agentsFollowFront();
    });
    const stopFrames = unsubscribeFrames;
    unsubscribeFrames = () => {
      stopFrames();
      stopClient();
    };
  }

  /** Reloads the versions; resolves whether the list was refreshed. */
  async function loadHarnessVersions(): Promise<boolean> {
    patch({ loading: true, error: null });
    // Read inside the `try`: no client yet (or none any more) is a failed
    // read, never an unhandled rejection.
    let client: ReinClient | null = null;
    try {
      client = clientOf();
      // The sidebar's pill follows the front client's handshakes (ADR-161).
      if (inFront()) followHarnessClient(client);
      const response = await client.request({ type: "list_harness_versions" });
      if (response.type !== "harness_versions") {
        patch({ loading: false });
        return false;
      }
      patch({
        rows: response.harnesses,
        source: client,
        loaded: true,
        loading: false,
        error: null,
      });
      return true;
    } catch (error) {
      patch({ source: client, loaded: true, loading: false, error: toProtoError(error) });
      return false;
    }
  }

  /** Loads the list once per mount; the Settings nav and the panel both call it. */
  // biome-ignore lint/correctness/noComponentHookFactories: made once per computer's store (ADR-159), never per render
  function useHarnessVersions(): void {
    useEffect(() => {
      ensureHarnessEvents();
      if (!state.loaded && !state.loading) void loadHarnessVersions();
    }, []);
  }

  /** Loads the configured local ACP agents once per mount, and again after a switch. */
  // biome-ignore lint/correctness/noComponentHookFactories: made once per computer's store (ADR-159), never per render
  function useAcpAgents(): void {
    useEffect(() => {
      ensureHarnessEvents();
      if (!state.agentsLoaded && !state.agentsLoading) void loadAcpAgents();
    }, []);
  }

  /** The client the agents shown came from; the one in front before any were read. */
  function agentsClient(): ReinClient {
    return state.agentsSource ?? clientOf();
  }

  async function loadAcpAgents(): Promise<void> {
    const epoch = agentsEpoch;
    patch({ agentsLoading: true, agentsError: null });
    // Read inside the `try`, as for the versions.
    let client: ReinClient | null = null;
    try {
      client = clientOf();
      const response = await client.request({ type: "list_acp_agents" });
      // Another computer came to the front meanwhile: this is the last one's.
      if (epoch !== agentsEpoch) return;
      if (response.type !== "acp_agents") return;
      patch({
        agents: response.agents,
        agentsSource: client,
        agentsLoaded: true,
        agentsLoading: false,
        agentsError: null,
      });
    } catch (error) {
      if (epoch !== agentsEpoch) return;
      patch({
        agentsSource: client,
        agentsLoaded: true,
        agentsLoading: false,
        agentsError: toProtoError(error),
      });
    }
  }

  async function addAcpAgent(agent: AcpAgentSpec): Promise<string | null> {
    try {
      const response = await agentsClient().request({ type: "add_acp_agent", agent });
      if (response.type !== "acp_agent") return null;
      await loadAcpAgents();
      return null;
    } catch (error) {
      return protoMessage(error);
    }
  }

  async function updateAcpAgent(id: string, agent: AcpAgentSpec): Promise<string | null> {
    try {
      const response = await agentsClient().request({ type: "update_acp_agent", id, agent });
      if (response.type !== "acp_agent") return null;
      forgetProbe(id);
      await loadAcpAgents();
      return null;
    } catch (error) {
      return protoMessage(error);
    }
  }

  async function removeAcpAgent(id: string): Promise<string | null> {
    try {
      await agentsClient().request({ type: "remove_acp_agent", id });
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
  async function loadAcpAgentSpec(id: string): Promise<AcpAgentSpec> {
    const response = await agentsClient().request({ type: "get_acp_agent", id });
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
  async function probeAcpAgent(id: string): Promise<string | null> {
    // One probe per agent: a second start would run the command twice, and the
    // later answer could describe the older handshake.
    if (state.probing[id] === true) return null;
    const generation = probeGeneration(id);
    const epoch = agentsEpoch;
    patch({ probing: { ...state.probing, [id]: true } });
    try {
      // The daemon bounds its own handshake at 30 s. The client's default
      // timeout is 10 s, which would abandon a slow but healthy probe.
      const response = await agentsClient().request(
        { type: "probe_acp_agent", id },
        { timeoutMs: 45_000 },
      );
      // Another computer came to the front: its agents were read afresh.
      if (epoch !== agentsEpoch) return null;
      // The agent was edited or removed while this handshake ran; its answer
      // belongs to no configuration that exists now.
      if (probeGeneration(id) !== generation) {
        patch({ probing: { ...state.probing, [id]: false } });
        return null;
      }
      if (response.type !== "acp_agent_probe") {
        // Settle like any other failed check so automatic probing stops.
        throw new ReinRequestError(clientProto("internal", "unreadable"));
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
      if (epoch !== agentsEpoch) return null;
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

  function resetHarnessStoreForTests(overrides: Partial<HarnessState> = {}): void {
    unsubscribeFrames?.();
    unsubscribeFrames = null;
    probeGenerations.clear();
    agentsEpoch += 1;
    state = { ...initialState, ...overrides };
    for (const listener of listeners) listener();
  }

  return {
    getHarnessState,
    subscribeHarnesses,
    setFinishFollowed,
    useHarnesses,
    applyHarnessEvent,
    ensureHarnessEvents,
    loadHarnessVersions,
    useHarnessVersions,
    useAcpAgents,
    agentsClient,
    loadAcpAgents,
    addAcpAgent,
    updateAcpAgent,
    removeAcpAgent,
    loadAcpAgentSpec,
    probeAcpAgent,
    resetHarnessStoreForTests,
  };
}

export type HarnessStore = ReturnType<typeof createHarnessStore>;

/**
 * One harness store per computer (ADR-159), kept across changes of the
 * computer in front: Settings' section for a computer and the app's own
 * screens read the same list for it, so an update finished while it was in
 * front is in the list Settings shows once it is behind another, and no
 * computer's list is ever shown under another one.
 */
const stores = perComputer((key, clientOf) => {
  // Update frames and front changes are wired once, below, for whichever
  // store is in front: this one takes none of its own.
  const store = createHarnessStore(clientOf, false, () => key === frontComputerKey());
  store.setFinishFollowed(() => key === frontComputerKey() && frontFinishFollowed());
  store.subscribeHarnesses(() => {
    if (key === frontComputerKey()) for (const listener of [...frontListeners]) listener();
  });
  return store;
});

/** A computer's own harness store, for its current client. */
export function harnessStoreOf(key: MachineKey): HarnessStore {
  return stores.of(key);
}

/** A computer's own harness store, re-rendering onto a new one when its client is replaced. */
export function useHarnessStoreOf(key: MachineKey): HarnessStore {
  useComputerClient(key);
  return stores.of(key);
}

/** The computer in front's own store, following a new front and a new client. */
function useFrontStore(): HarnessStore {
  return useHarnessStoreOf(useFrontComputerKey());
}

const frontListeners = new Set<Listener>();
let frontFinishFollowed: () => boolean = () => false;
/** Whether a screen asked for the versions or the agents, so a new front reads its own. */
let versionsWanted = false;
let agentsWanted = false;
let stopFrontEvents: (() => void) | null = null;

/** Update frames go to the computer in front's store; a new front reads its own lists. */
function ensureFrontEvents(): void {
  // The sidebar's pill follows a run started from this page too (ADR-161).
  ensureHarnessActivity();
  if (stopFrontEvents) return;
  const stopFrames = onHarnessFrame((event) => stores.front().applyHarnessEvent(event));
  // Another computer came to the front (ADR-115): its own store is shown now,
  // and read again, as the front's list always was.
  const stopClient = onClientChange(() => {
    const store = stores.front();
    const state = store.getHarnessState();
    if (versionsWanted && !state.loading) void store.loadHarnessVersions();
    if (agentsWanted && !state.agentsLoading) void store.loadAcpAgents();
    for (const listener of [...frontListeners]) listener();
  });
  // An install or a sign-in elsewhere (the Welcome page) changes what is
  // installed; a new thread offers only the harnesses this list names.
  const stopSetup = onHarnessSetupFrame((event) => {
    if (event.type !== "finished") return;
    const store = stores.front();
    if (versionsWanted && store.getHarnessState().loaded) void store.loadHarnessVersions();
  });
  // A first read that failed because the computer was not connected yet is
  // asked again once it is: nothing else would, short of opening Settings.
  let stopReady: () => void = () => undefined;
  try {
    stopReady = onMachineReady(() => {
      const store = stores.front();
      const state = store.getHarnessState();
      if (versionsWanted && state.error && !state.loading) void store.loadHarnessVersions();
      if (agentsWanted && state.agentsError && !state.agentsLoading) void store.loadAcpAgents();
    });
  } catch {
    // A test that replaces the app store has no handshakes to hear.
  }
  stopFrontEvents = () => {
    stopFrames();
    stopClient();
    stopSetup();
    stopReady();
  };
}

/**
 * The computer in front's store, as the app's own screens use it: every call
 * goes to that computer's entry of the map, and the hooks follow it when
 * another computer comes to the front.
 */
export const frontHarnessStore: HarnessStore = {
  getHarnessState: () => stores.front().getHarnessState(),
  subscribeHarnesses: (listener) => {
    frontListeners.add(listener);
    return () => frontListeners.delete(listener);
  },
  setFinishFollowed: (check) => {
    frontFinishFollowed = check;
  },
  useHarnesses: <T>(selector: (value: HarnessState) => T): T =>
    useFrontStore().useHarnesses(selector),
  applyHarnessEvent: (event) => stores.front().applyHarnessEvent(event),
  ensureHarnessEvents: ensureFrontEvents,
  loadHarnessVersions: () => {
    versionsWanted = true;
    return stores.front().loadHarnessVersions();
  },
  useHarnessVersions: () => {
    const store = useFrontStore();
    useEffect(() => {
      ensureFrontEvents();
      versionsWanted = true;
      const state = store.getHarnessState();
      if (!state.loaded && !state.loading) void store.loadHarnessVersions();
    }, [store]);
  },
  useAcpAgents: () => {
    const store = useFrontStore();
    useEffect(() => {
      ensureFrontEvents();
      agentsWanted = true;
      const state = store.getHarnessState();
      if (!state.agentsLoaded && !state.agentsLoading) void store.loadAcpAgents();
    }, [store]);
  },
  loadAcpAgents: () => {
    agentsWanted = true;
    return stores.front().loadAcpAgents();
  },
  agentsClient: () => stores.front().agentsClient(),
  addAcpAgent: (agent) => stores.front().addAcpAgent(agent),
  updateAcpAgent: (id, agent) => stores.front().updateAcpAgent(id, agent),
  removeAcpAgent: (id) => stores.front().removeAcpAgent(id),
  loadAcpAgentSpec: (id) => stores.front().loadAcpAgentSpec(id),
  probeAcpAgent: (id) => stores.front().probeAcpAgent(id),
  resetHarnessStoreForTests: (overrides) => {
    stopFrontEvents?.();
    stopFrontEvents = null;
    versionsWanted = false;
    agentsWanted = false;
    stores.forget();
    stores.front().resetHarnessStoreForTests(overrides);
  },
};

export const {
  getHarnessState,
  subscribeHarnesses,
  setFinishFollowed,
  useHarnesses,
  applyHarnessEvent,
  ensureHarnessEvents,
  loadHarnessVersions,
  useHarnessVersions,
  useAcpAgents,
  loadAcpAgents,
  addAcpAgent,
  updateAcpAgent,
  removeAcpAgent,
  loadAcpAgentSpec,
  probeAcpAgent,
  resetHarnessStoreForTests,
} = frontHarnessStore;
