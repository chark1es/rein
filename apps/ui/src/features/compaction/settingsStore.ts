/**
 * Settings → Labs → Compaction checkpoints (ADR-245): the machine's switch,
 * mirrored for Settings → Labs the way the rewind switch is.
 */

import { useSyncExternalStore } from "react";

import type { ProtoError } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { getClient, pushToast } from "@/lib/store/appStore";

export type CompactionSettingsState = {
  /** Whether checkpoints are on for this machine; `null` until loaded. */
  checkpoints: boolean | null;
  loading: boolean;
  saving: boolean;
  error: ProtoError | null;
};

const initialState: CompactionSettingsState = {
  checkpoints: null,
  loading: false,
  saving: false,
  error: null,
};

let state: CompactionSettingsState = initialState;
const listeners = new Set<() => void>();

function update(patch: Partial<CompactionSettingsState>): void {
  state = { ...state, ...patch };
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function snapshot(): CompactionSettingsState {
  return state;
}

/** Re-renders the caller when the switch changes. */
export function useCompactionSettings(): CompactionSettingsState {
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}

/** Clears the store between tests. */
export function resetCompactionSettingsForTests(): void {
  state = initialState;
  listeners.clear();
}

/** Reads the machine's switch. */
export async function loadCompactionSettings(): Promise<void> {
  if (state.loading) return;
  update({ loading: true });
  try {
    const response = await getClient().request({ type: "get_compaction_settings" });
    if (response.type === "compaction_settings") {
      update({ loading: false, checkpoints: response.settings.checkpoints, error: null });
    } else {
      update({ loading: false });
    }
  } catch (error) {
    update({ loading: false, error: toProtoError(error) });
  }
}

/** Turns compaction checkpoints on or off for this machine. */
export async function setCompactionCheckpoints(enabled: boolean): Promise<boolean> {
  update({ saving: true, error: null });
  try {
    const response = await getClient().request({
      type: "set_compaction_checkpoints",
      enabled,
    });
    if (response.type === "compaction_settings") {
      update({ saving: false, checkpoints: response.settings.checkpoints });
      return response.settings.checkpoints === enabled;
    }
    update({ saving: false });
    return false;
  } catch (error) {
    const proto = toProtoError(error);
    update({ saving: false, error: proto });
    pushToast({
      variant: "error",
      title: i18n.t("settings:labs.compactionCheckpointsFailed"),
      description: errorWords(proto).message,
    });
    return false;
  }
}
