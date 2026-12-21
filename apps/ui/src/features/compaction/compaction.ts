/**
 * Compact now (ADR-245): `/compact [focus]` typed in a thread's composer, or
 * the `/` menu's Compact now, asks the thread's computer to compact the
 * conversation. A harness that compacts in place gets its own compaction
 * (queued like a message); any other gets a rein compaction, and its next
 * message starts a fresh session with the checkpoint.
 *
 * Also the machine's Labs switch for compaction checkpoints, mirrored for
 * Settings → Labs the way the rewind switch is.
 */

import { useSyncExternalStore } from "react";

import type { CompactionOwner, ProtoError, ThreadId } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { getClient, pushToast, threadTarget } from "@/lib/store/appStore";

/**
 * The focus of a `/compact` command: `""` for a bare `/compact`, the text
 * after it otherwise, and `null` for anything else.
 */
export function parseCompactCommand(text: string): string | null {
  const trimmed = text.trim();
  if (!trimmed.startsWith("/compact")) return null;
  const rest = trimmed.slice("/compact".length);
  if (rest !== "" && !/^\s/.test(rest)) return null;
  return rest.trim();
}

/**
 * Asks the thread's computer to compact it. Returns who compacts, or `null`
 * when it was refused (a toast says why).
 */
export async function compactThread(
  threadId: ThreadId,
  focus: string | null,
): Promise<CompactionOwner | null> {
  try {
    const { client, threadId: own } = threadTarget(threadId);
    if (!client) throw new Error(i18n.t("shell:errors.notConnected.message"));
    const trimmed = focus?.trim();
    const response = await client.request({
      type: "compact_thread",
      thread_id: own,
      ...(trimmed ? { focus: trimmed } : {}),
    });
    if (response.type !== "compact_started") return null;
    pushToast({
      variant: "success",
      title:
        response.owner === "rein"
          ? i18n.t("composer:compact.startedFresh")
          : i18n.t("composer:compact.started"),
    });
    return response.owner;
  } catch (error) {
    pushToast({
      variant: "error",
      title: i18n.t("composer:compact.failed"),
      description: errorWords(toProtoError(error)).message,
    });
    return null;
  }
}

// ---------------------------------------------------------------------------
// Settings → Labs → Compaction checkpoints.
// ---------------------------------------------------------------------------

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
