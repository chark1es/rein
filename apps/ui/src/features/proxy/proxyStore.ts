import { useEffect, useSyncExternalStore } from "react";
import {
  perComputer,
  useComputerClient,
  useFrontComputerKey,
} from "@/features/settingsScope/perComputer";
import type {
  HarnessKind,
  ProtoError,
  ProxyAccessKey,
  ProxyEvent,
  ProxyHarnessOverride,
  ProxyLimits,
  ProxyModel,
  ProxyModelCatalog,
  ProxyProfile,
  ProxyProfileDraft,
  ProxyProfileId,
  ProxyProfilePatch,
  ProxyTestReport,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { toProtoError } from "@/lib/client/errors";
import { onProxyFrame } from "@/lib/client/frames";
import { onClientChange, useApp } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";

export type ProxyState = {
  profiles: ProxyProfile[];
  /** A profile list has been read, even when the daemon reported none. */
  loaded: boolean;
  /**
   * The latest finished read of this computer's profiles succeeded: Probe and
   * Apply act on them only then (a read on its way keeps the last answer).
   */
  profilesRead: boolean;
  loading: boolean;
  error: ProtoError | null;
  selectedId: ProxyProfileId | null;
  /** One catalogue per profile and access key, by {@link proxyCatalogKey}. */
  catalogs: Record<string, ProxyModelCatalog>;
  catalogLoading: boolean;
  catalogError: ProtoError | null;
  reports: Record<ProxyProfileId, ProxyTestReport>;
  testing: Record<ProxyProfileId, boolean>;
  limits: Record<ProxyProfileId, ProxyLimits>;
  limitsLoading: boolean;
  saveError: ProtoError | null;
  overridesSaving: Record<string, boolean>;
  /** Overrides changed since the last "Apply and restart", per profile. */
  overridesDirty: Record<string, boolean>;
  applying: Record<string, boolean>;
  /** What the last apply restarted, per profile. */
  applied: Record<string, { restarted: number; interrupted: number }>;
};

const initialState: ProxyState = {
  profiles: [],
  loaded: false,
  profilesRead: false,
  loading: false,
  error: null,
  selectedId: null,
  catalogs: {},
  catalogLoading: false,
  catalogError: null,
  reports: {},
  testing: {},
  limits: {},
  limitsLoading: false,
  saveError: null,
  overridesSaving: {},
  overridesDirty: {},
  applying: {},
  applied: {},
};

type Listener = () => void;

/**
 * Where one access key's catalogue is kept: a proxy can list different
 * models for different keys. `accessKey` is the key's id, or `null` for a
 * profile without keys.
 */
export function proxyCatalogKey(profileId: ProxyProfileId, accessKey: string | null): string {
  return accessKey ? `${profileId}#${accessKey}` : profileId;
}

const NO_KEYS: ProxyAccessKey[] = [];

/**
 * Whether the daemon stores several access keys per profile. A daemon from
 * before access keys sends no `access_keys` and keeps one key (`has_api_key`).
 */
export function supportsAccessKeys(profile: ProxyProfile): boolean {
  return profile.access_keys !== undefined;
}

/** A profile's access keys; none from a daemon that predates them. */
export function accessKeysOf(profile: ProxyProfile): ProxyAccessKey[] {
  return profile.access_keys ?? NO_KEYS;
}

/** The key a profile's catalogue is read with when none is named: its first. */
export function firstAccessKey(profile: ProxyProfile): string | null {
  return accessKeysOf(profile)[0]?.id ?? null;
}

/** The key a harness toggle uses: its choice when that key still exists, else the first. */
export function harnessAccessKey(
  profile: ProxyProfile,
  override: ProxyHarnessOverride | undefined,
): string | null {
  const chosen = override?.access_key;
  if (chosen && accessKeysOf(profile).some((key) => key.id === chosen)) return chosen;
  return firstAccessKey(profile);
}

/** A profile patch that changes nothing; spread the fields to change over it. */
export function proxyPatch(values: Partial<ProxyProfilePatch> = {}): ProxyProfilePatch {
  return {
    name: null,
    base_url: null,
    management_key: null,
    clear_management_key: false,
    api_key: null,
    clear_api_key: false,
    default: null,
    add_access_keys: [],
    update_access_keys: [],
    remove_access_keys: [],
    ...values,
  };
}

function storeCatalog(catalogs: ProxyState["catalogs"], catalog: ProxyModelCatalog) {
  return {
    ...catalogs,
    [proxyCatalogKey(catalog.profile_id, catalog.access_key ?? null)]: catalog,
  };
}

function overrideIn(
  profiles: readonly ProxyProfile[],
  harness: HarnessKind,
): { profile: ProxyProfile; override: ProxyHarnessOverride } | null {
  for (const profile of profiles) {
    const override = profile.harnesses.find(
      (candidate) => candidate.harness === harness && candidate.enabled,
    );
    if (override) return { profile, override };
  }
  return null;
}

/** Models a harness is routed to, read from the given profiles and catalogues. */
export function proxyModelsIn(
  profiles: readonly ProxyProfile[],
  catalogs: ProxyState["catalogs"],
  harness: HarnessKind,
): ProxyModel[] {
  const active = overrideIn(profiles, harness);
  if (!active) return [];
  const key = harnessAccessKey(active.profile, active.override);
  return catalogs[proxyCatalogKey(active.profile.id, key)]?.models ?? [];
}

/** Whether an edit changes what a probe would find: the address or a key. */
function changesConnection(values: ProxyProfilePatch): boolean {
  return Boolean(
    values.base_url ||
      values.management_key ||
      values.clear_management_key ||
      values.api_key ||
      values.clear_api_key ||
      values.add_access_keys?.length ||
      values.remove_access_keys?.length ||
      values.update_access_keys?.some((update) => update.key),
  );
}

/**
 * The store for one computer (ADR-159): Settings makes one per connected
 * computer through `storeForComputer`; the module's own exports below are the
 * instance for the computer in front.
 */
export function createProxyStore(clientOf: () => ReinClient) {
  let state = initialState;
  const listeners = new Set<Listener>();

  function setState(next: ProxyState): void {
    state = next;
    for (const listener of listeners) listener();
  }

  function patch(next: Partial<ProxyState>): void {
    setState({ ...state, ...next });
  }

  function getProxyState(): ProxyState {
    return state;
  }

  // biome-ignore lint/correctness/noComponentHookFactories: made once per computer's store (ADR-159), never per render
  function useProxy<T>(selector: (value: ProxyState) => T): T {
    return useSyncExternalStore(
      (listener) => {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      () => selector(state),
      () => selector(state),
    );
  }

  /** Profiles first, then the chosen profile's catalogue and limits. */
  async function loadProxyProfiles(): Promise<void> {
    patch({ loading: true, error: null });
    try {
      const response = await clientOf().request({ type: "list_proxy_profiles" });
      if (response.type !== "proxy_profiles") {
        // Not an answer, but the read is over: nothing stays loading for it.
        patch({ loaded: true, loading: false });
        return;
      }
      const selected =
        state.selectedId && response.profiles.some((profile) => profile.id === state.selectedId)
          ? state.selectedId
          : (response.profiles.find((profile) => profile.default)?.id ??
            response.profiles[0]?.id ??
            null);
      setState({
        ...state,
        profiles: response.profiles,
        loaded: true,
        profilesRead: true,
        loading: false,
        error: null,
        selectedId: selected,
      });
      if (selected) {
        void loadProxyModels(selected);
        void loadProxyLimits(selected);
      }
      // Each routed harness lists the catalogue of the key its toggle uses.
      const asked = new Set<string>();
      for (const profile of response.profiles) {
        if (profile.id === selected)
          asked.add(proxyCatalogKey(profile.id, firstAccessKey(profile)));
      }
      for (const profile of response.profiles) {
        for (const override of profile.harnesses) {
          if (!override.enabled) continue;
          const accessKey = harnessAccessKey(profile, override);
          const id = proxyCatalogKey(profile.id, accessKey);
          if (asked.has(id)) continue;
          asked.add(id);
          void loadProxyModels(profile.id, accessKey ? { accessKey } : {});
        }
      }
    } catch (error) {
      // Mark the attempt so the composer's lazy hook does not hammer a daemon
      // that answered with an error; Settings offers an explicit retry.
      patch({ loaded: true, profilesRead: false, loading: false, error: toProtoError(error) });
    }
  }

  function selectProxyProfile(profileId: ProxyProfileId): void {
    patch({ selectedId: profileId, catalogError: null });
    void loadProxyModels(profileId);
    void loadProxyLimits(profileId);
  }

  /**
   * Reads the model catalogue one access key sees on a profile (its first key
   * when `accessKey` is left out). The daemon answers from its persisted copy;
   * `refresh` asks it to read the proxy again.
   */
  async function loadProxyModels(
    profileId: ProxyProfileId,
    options: { refresh?: boolean; accessKey?: string | null } = {},
  ): Promise<void> {
    patch({ catalogLoading: true, catalogError: null });
    try {
      const response = await clientOf().request({
        type: "list_proxy_models",
        profile_id: profileId,
        refresh: options.refresh ?? false,
        ...(options.accessKey ? { access_key: options.accessKey } : {}),
      });
      if (response.type !== "proxy_models") return;
      patch({
        catalogs: storeCatalog(state.catalogs, response.catalog),
        catalogLoading: false,
        catalogError: null,
      });
    } catch (error) {
      patch({ catalogLoading: false, catalogError: toProtoError(error) });
    }
  }

  async function loadProxyLimits(profileId: ProxyProfileId): Promise<void> {
    patch({ limitsLoading: true });
    try {
      const response = await clientOf().request({
        type: "list_proxy_limits",
        profile_id: profileId,
      });
      if (response.type !== "proxy_limits") return;
      patch({ limits: { ...state.limits, [profileId]: response.limits }, limitsLoading: false });
    } catch {
      patch({ limitsLoading: false });
    }
  }

  async function addProxyProfile(draft: ProxyProfileDraft): Promise<ProxyProfile | null> {
    patch({ saveError: null });
    try {
      const response = await clientOf().request({ type: "add_proxy_profile", profile: draft });
      if (response.type !== "proxy_profile") return null;
      const profiles = [...state.profiles, response.profile].sort(
        (left, right) =>
          Number(right.default) - Number(left.default) || left.name.localeCompare(right.name),
      );
      patch({ profiles, selectedId: response.profile.id });
      // The probe reads the models too, once it has answered.
      void testProxyProfile(response.profile.id);
      return response.profile;
    } catch (error) {
      patch({ saveError: toProtoError(error) });
      return null;
    }
  }

  async function updateProxyProfile(
    profileId: ProxyProfileId,
    values: ProxyProfilePatch,
  ): Promise<boolean> {
    patch({ saveError: null });
    try {
      const response = await clientOf().request({
        type: "update_proxy_profile",
        profile_id: profileId,
        patch: values,
      });
      if (response.type !== "proxy_profile") return false;
      patch({
        profiles: state.profiles.map((profile) =>
          profile.id === profileId ? response.profile : profile,
        ),
      });
      if (changesConnection(values)) {
        // The last report is about an address or a key it no longer has.
        const { [profileId]: _stale, ...reports } = state.reports;
        patch({ reports });
        void testProxyProfile(profileId);
      }
      return true;
    } catch (error) {
      patch({ saveError: toProtoError(error) });
      return false;
    }
  }

  async function removeProxyProfile(profileId: ProxyProfileId): Promise<void> {
    try {
      await clientOf().request({ type: "remove_proxy_profile", profile_id: profileId });
      const profiles = state.profiles.filter((profile) => profile.id !== profileId);
      patch({
        profiles,
        selectedId: state.selectedId === profileId ? (profiles[0]?.id ?? null) : state.selectedId,
      });
    } catch (error) {
      patch({ saveError: toProtoError(error) });
    }
  }

  /** Each profile's newest probe: an older one still running answers too late. */
  const probes = new Map<ProxyProfileId, number>();

  async function testProxyProfile(profileId: ProxyProfileId): Promise<void> {
    const probe = (probes.get(profileId) ?? 0) + 1;
    probes.set(profileId, probe);
    const newest = () => probes.get(profileId) === probe;
    patch({ testing: { ...state.testing, [profileId]: true }, saveError: null });
    try {
      const response = await clientOf().request({
        type: "test_proxy_profile",
        profile_id: profileId,
      });
      if (response.type !== "proxy_tested" || !newest()) return;
      // A probe is the moment someone checks the proxy; read every key's
      // models fresh rather than showing the catalogues from before.
      const profile = state.profiles.find((candidate) => candidate.id === profileId);
      const keys = profile ? accessKeysOf(profile).map((key) => key.id) : [];
      if (keys.length === 0) void loadProxyModels(profileId, { refresh: true });
      for (const accessKey of keys) void loadProxyModels(profileId, { refresh: true, accessKey });
      patch({
        reports: { ...state.reports, [profileId]: response.report },
        profiles: state.profiles.map((profile) =>
          profile.id === profileId
            ? { ...profile, capabilities: response.report.capabilities }
            : profile,
        ),
      });
    } catch (error) {
      if (newest()) patch({ saveError: toProtoError(error) });
    } finally {
      if (newest()) patch({ testing: { ...state.testing, [profileId]: false } });
    }
  }

  /**
   * Optimistic harness toggle. The UI flips immediately, the daemon is the
   * source of truth, and a failure restores the previous row.
   */
  async function setHarnessOverride(
    profileId: ProxyProfileId,
    harness: HarnessKind,
    enabled: boolean,
  ): Promise<void> {
    const profile = state.profiles.find((candidate) => candidate.id === profileId);
    if (!profile) return;
    const key = `${profileId}:${harness}`;
    const previous = profile.harnesses;
    const existing = previous.find((override) => override.harness === harness);
    const optimistic: ProxyHarnessOverride = {
      harness,
      enabled,
      access_key: existing?.access_key ?? null,
      verified: existing?.verified ?? false,
      note: existing?.note ?? null,
      config_path: existing?.config_path ?? "",
      preview: existing?.preview ?? [],
    };
    patch({
      profiles: state.profiles.map((candidate) =>
        candidate.id === profileId
          ? {
              ...candidate,
              harnesses: existing
                ? candidate.harnesses.map((override) =>
                    override.harness === harness ? optimistic : override,
                  )
                : [...candidate.harnesses, optimistic],
            }
          : candidate,
      ),
      overridesSaving: { ...state.overridesSaving, [key]: true },
      saveError: null,
    });
    try {
      const response = await clientOf().request({
        type: "set_proxy_harness_override",
        profile_id: profileId,
        harness,
        enabled,
      });
      if (response.type === "proxy_profile") {
        patch({
          profiles: state.profiles.map((candidate) =>
            candidate.id === profileId ? response.profile : candidate,
          ),
          overridesDirty: { ...state.overridesDirty, [profileId]: true },
        });
      }
    } catch (error) {
      patch({
        profiles: state.profiles.map((candidate) =>
          candidate.id === profileId ? { ...candidate, harnesses: previous } : candidate,
        ),
        saveError: toProtoError(error),
      });
    } finally {
      patch({ overridesSaving: { ...state.overridesSaving, [key]: false } });
    }
  }

  /**
   * Chooses the access key a harness uses, keeping its toggle as it is.
   * Optimistic like {@link setHarnessOverride}; running sessions keep their
   * old key until "Apply and restart".
   */
  async function setHarnessAccessKey(
    profileId: ProxyProfileId,
    harness: HarnessKind,
    accessKey: string,
  ): Promise<void> {
    const profile = state.profiles.find((candidate) => candidate.id === profileId);
    const existing = profile?.harnesses.find((override) => override.harness === harness);
    if (!profile || !existing) return;
    const key = `${profileId}:${harness}`;
    const previous = profile.harnesses;
    const replace = (harnesses: ProxyHarnessOverride[]) =>
      state.profiles.map((candidate) =>
        candidate.id === profileId ? { ...candidate, harnesses } : candidate,
      );
    patch({
      profiles: replace(
        previous.map((override) =>
          override.harness === harness ? { ...override, access_key: accessKey } : override,
        ),
      ),
      overridesSaving: { ...state.overridesSaving, [key]: true },
      saveError: null,
    });
    try {
      const response = await clientOf().request({
        type: "set_proxy_harness_override",
        profile_id: profileId,
        harness,
        enabled: existing.enabled,
        access_key: accessKey,
      });
      if (response.type === "proxy_profile") {
        patch({
          profiles: state.profiles.map((candidate) =>
            candidate.id === profileId ? response.profile : candidate,
          ),
          overridesDirty: existing.enabled
            ? { ...state.overridesDirty, [profileId]: true }
            : state.overridesDirty,
        });
        if (!state.catalogs[proxyCatalogKey(profileId, accessKey)]) {
          void loadProxyModels(profileId, { accessKey });
        }
      }
    } catch (error) {
      patch({ profiles: replace(previous), saveError: toProtoError(error) });
    } finally {
      patch({ overridesSaving: { ...state.overridesSaving, [key]: false } });
    }
  }

  /**
   * "Apply and restart": the daemon interrupts any live turn of a routed
   * harness and drops its session, so the next message uses the new routing.
   */
  async function applyProxyOverrides(profileId: ProxyProfileId): Promise<void> {
    patch({ applying: { ...state.applying, [profileId]: true }, saveError: null });
    try {
      const response = await clientOf().request({
        type: "apply_proxy_overrides",
        profile_id: profileId,
      });
      if (response.type === "proxy_applied") {
        patch({
          applied: {
            ...state.applied,
            [profileId]: {
              restarted: response.restarted.length,
              interrupted: response.interrupted.length,
            },
          },
          overridesDirty: { ...state.overridesDirty, [profileId]: false },
        });
      }
    } catch (error) {
      patch({ saveError: toProtoError(error) });
    } finally {
      patch({ applying: { ...state.applying, [profileId]: false } });
    }
  }

  function proxyOverrideFor(harness: HarnessKind): {
    profile: ProxyProfile;
    override: ProxyHarnessOverride;
  } | null {
    return overrideIn(state.profiles, harness);
  }

  /** Models offered to a harness: the catalogue of the key its toggle uses. */
  function proxyModelsFor(harness: HarnessKind): ProxyModel[] {
    return proxyModelsIn(state.profiles, state.catalogs, harness);
  }

  /**
   * Loads profiles lazily once the connection is online. Both the settings page
   * and the composer's model picker call this; the store deduplicates.
   */
  // biome-ignore lint/correctness/noComponentHookFactories: made once per computer's store (ADR-159), never per render
  function useProxyCatalog(): void {
    const status = useApp((view) => view.connection.status);
    const loading = useProxy((value) => value.loading);
    const loaded = useProxy((value) => value.loaded);
    useEffect(() => {
      if (status !== "online" || loading || loaded) return;
      void loadProxyProfiles();
    }, [status, loading, loaded]);
  }

  /** A proxy frame from this store's computer. */
  function applyProxyFrame(event: ProxyEvent): void {
    if (event.type === "profiles_changed") {
      setState({ ...state, profiles: event.profiles });
      return;
    }
    if (event.type === "profile_tested") {
      setState({
        ...state,
        reports: { ...state.reports, [event.profile_id]: event.report },
        profiles: state.profiles.map((profile) =>
          profile.id === event.profile_id
            ? { ...profile, capabilities: event.report.capabilities }
            : profile,
        ),
      });
      return;
    }
    if (event.type === "models_changed") {
      setState({ ...state, catalogs: storeCatalog(state.catalogs, event.catalog) });
      return;
    }
    setState({ ...state, limits: { ...state.limits, [event.profile_id]: event.limits } });
  }

  let watching = false;

  /**
   * For a store that follows the computer in front (as the module's own one
   * did): frames go here, and a new front or connection starts afresh.
   */
  function startProxyWatch(): void {
    if (watching) return;
    watching = true;
    onClientChange(() => {
      if (state.loaded || state.loading || state.profiles.length > 0) setState(initialState);
    });
    onProxyFrame(applyProxyFrame);
  }

  function resetProxyStoreForTests(overrides: Partial<ProxyState> = {}): void {
    state = { ...initialState, ...overrides };
    for (const listener of listeners) listener();
  }

  return {
    getProxyState,
    useProxy,
    loadProxyProfiles,
    selectProxyProfile,
    loadProxyModels,
    loadProxyLimits,
    addProxyProfile,
    updateProxyProfile,
    removeProxyProfile,
    testProxyProfile,
    setHarnessOverride,
    setHarnessAccessKey,
    applyProxyOverrides,
    proxyOverrideFor,
    proxyModelsFor,
    useProxyCatalog,
    startProxyWatch,
    applyProxyFrame,
    resetProxyStoreForTests,
  };
}

export type ProxyStore = ReturnType<typeof createProxyStore>;

/**
 * One CLIProxyAPI store per computer and connection (ADR-159), kept across
 * changes of the computer in front: Providers' section for a computer, the
 * composer and a model field's "routed through" line read the same profiles
 * for it, and changes not yet applied stay with it. No profile is ever shown
 * under another computer, and a new connection starts a new, empty store.
 */
const stores = perComputer((_key, clientOf) => createProxyStore(clientOf));

/** A computer's own proxy store, for its current client. */
export function proxyStoreOf(key: MachineKey): ProxyStore {
  return stores.of(key);
}

/** A computer's own proxy store, re-rendering onto a new one when its client is replaced. */
export function useProxyStoreOf(key: MachineKey): ProxyStore {
  useComputerClient(key);
  return stores.of(key);
}

function useFrontStore(): ProxyStore {
  return useProxyStoreOf(useFrontComputerKey());
}

/** Calls one of the computer in front's store functions. */
function front<K extends keyof ProxyStore>(name: K): ProxyStore[K] {
  return ((...args: unknown[]) =>
    (stores.front()[name] as (...values: unknown[]) => unknown)(...args)) as ProxyStore[K];
}

let watchingFront = false;

/**
 * The computer in front's store, as the app's own screens use it: every call
 * goes to that computer's entry of the map, and the hooks follow it when
 * another computer comes to the front or its client is replaced.
 */
export const frontProxyStore: ProxyStore = {
  getProxyState: front("getProxyState"),
  useProxy: <T>(selector: (value: ProxyState) => T): T => useFrontStore().useProxy(selector),
  loadProxyProfiles: front("loadProxyProfiles"),
  selectProxyProfile: front("selectProxyProfile"),
  loadProxyModels: front("loadProxyModels"),
  loadProxyLimits: front("loadProxyLimits"),
  addProxyProfile: front("addProxyProfile"),
  updateProxyProfile: front("updateProxyProfile"),
  removeProxyProfile: front("removeProxyProfile"),
  testProxyProfile: front("testProxyProfile"),
  setHarnessOverride: front("setHarnessOverride"),
  setHarnessAccessKey: front("setHarnessAccessKey"),
  applyProxyOverrides: front("applyProxyOverrides"),
  proxyOverrideFor: front("proxyOverrideFor"),
  proxyModelsFor: front("proxyModelsFor"),
  useProxyCatalog: () => useFrontStore().useProxyCatalog(),
  // Frames come over the app's own client, from the computer in front.
  startProxyWatch: () => {
    if (watchingFront) return;
    watchingFront = true;
    onProxyFrame((event) => stores.front().applyProxyFrame(event));
  },
  applyProxyFrame: front("applyProxyFrame"),
  resetProxyStoreForTests: (overrides) => {
    stores.forget();
    stores.front().resetProxyStoreForTests(overrides);
  },
};

export const {
  getProxyState,
  useProxy,
  loadProxyProfiles,
  selectProxyProfile,
  loadProxyModels,
  loadProxyLimits,
  addProxyProfile,
  updateProxyProfile,
  removeProxyProfile,
  testProxyProfile,
  setHarnessOverride,
  setHarnessAccessKey,
  applyProxyOverrides,
  proxyOverrideFor,
  proxyModelsFor,
  useProxyCatalog,
  startProxyWatch,
  resetProxyStoreForTests,
} = frontProxyStore;

/**
 * `proxyModelsFor` for a render, on the computer in front. It subscribes to
 * the profiles and catalogues it reads, so a component the React Compiler
 * memoises (ADR-215) sees routed models that load after its first render.
 */
export function useProxyModels(): (harness: HarnessKind) => ProxyModel[] {
  const profiles = useProxy((value) => value.profiles);
  const catalogs = useProxy((value) => value.catalogs);
  return (harness) => proxyModelsIn(profiles, catalogs, harness);
}
