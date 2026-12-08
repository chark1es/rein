import { useEffect, useSyncExternalStore } from "react";

import type { DictationSettings, ProtoError } from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { getClient, useApp } from "@/lib/store/appStore";

/**
 * The host's dictation settings: which text generator transcribes a
 * recording. Read with `view`; saving needs `admin` (the daemon checks).
 */
export type HostDictationState = {
  settings: DictationSettings | null;
  loaded: boolean;
  loading: boolean;
  error: ProtoError | null;
  saving: boolean;
  saveError: ProtoError | null;
};

const initialState: HostDictationState = {
  settings: null,
  loaded: false,
  loading: false,
  error: null,
  saving: false,
  saveError: null,
};

let state = initialState;
const listeners = new Set<() => void>();

function patch(next: Partial<HostDictationState>): void {
  state = { ...state, ...next };
  for (const listener of listeners) listener();
}

export function useHostDictation<T>(selector: (value: HostDictationState) => T): T {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => selector(state),
    () => selector(state),
  );
}

export function getHostDictationState(): HostDictationState {
  return state;
}

/** Exposed for tests; production never calls it. */
export function resetHostDictationForTests(next: Partial<HostDictationState> = {}): void {
  state = { ...initialState, ...next };
  for (const listener of listeners) listener();
}

export async function loadHostDictation(): Promise<void> {
  patch({ loading: true, error: null });
  try {
    const response = await getClient().request({ type: "get_dictation_settings" });
    if (response.type !== "dictation_settings") {
      patch({ loading: false, loaded: true });
      return;
    }
    patch({ settings: response.settings, loaded: true, loading: false });
  } catch (error) {
    patch({ loaded: true, loading: false, error: toProtoError(error) });
  }
}

export async function saveHostDictation(settings: DictationSettings): Promise<boolean> {
  patch({ saving: true, saveError: null });
  try {
    const response = await getClient().request({ type: "set_dictation_settings", settings });
    if (response.type !== "dictation_settings") {
      patch({ saving: false });
      return false;
    }
    patch({ settings: response.settings, saving: false });
    return true;
  } catch (error) {
    patch({ saving: false, saveError: toProtoError(error) });
    return false;
  }
}

/**
 * Reads the host's settings once the connection is up, and again after it
 * comes back: another device may have changed them meanwhile.
 */
export function useHostDictationData(): void {
  const online = useApp((app) => app.connection.status === "online");
  useEffect(() => {
    if (!online) return;
    if (!state.loading) void loadHostDictation();
  }, [online]);
}

/** Whether the host can transcribe: a generator and a model are picked. */
export function hostDictationReady(settings: DictationSettings | null): boolean {
  return Boolean(settings?.generator_id && settings.model);
}
