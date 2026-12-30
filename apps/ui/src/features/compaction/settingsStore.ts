/**
 * Settings → Labs → Compaction checkpoints (ADR-245): the machine's switch,
 * mirrored for Settings → Labs the way the rewind switch is.
 */

import { useSyncExternalStore } from "react";

import type { ProtoError } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { getClient, pushToast } from "@/lib/store/appStore";
import { createFrontState } from "@/lib/store/frontState";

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

const front = createFrontState(initialState);

/** Re-renders the caller when the switch changes. */
export function useCompactionSettings(): CompactionSettingsState {
  return useSyncExternalStore(front.subscribe, front.read, front.read);
}

/** Clears the store between tests. */
export function resetCompactionSettingsForTests(): void {
  front.reset();
}

/** Reads the machine's switch. */
export async function loadCompactionSettings(): Promise<void> {
  const { read, update } = front.here();
  if (read().loading) return;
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
  const { update } = front.here();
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
