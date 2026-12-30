/**
 * The machine-wide thread settings (ADR-056), as Settings → Threads shows
 * them: settle after 1 to 90 inactive days or Never, settle on a merged pull
 * request, keep threads with a pull request, and the snooze options every
 * menu lists.
 *
 * The daemon owns and enforces them, and its sweep runs while every app is
 * closed, so this store only mirrors its answer. A daemon older than ADR-056
 * has none of this; the page says to update rein on that machine instead.
 */

import { useEffect, useSyncExternalStore } from "react";
import type { ScopedResource } from "@/features/settingsScope/resource";
import type { ProtoError, ThreadLifecycleSettings } from "@/gen";
import { errorWords, toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
import { DEFAULT_SNOOZE_PRESETS, type SnoozePresetSetting } from "@/lib/snooze";
import {
  getState as getAppState,
  getClient,
  noteContinueAfterRestart,
  pushToast,
  threadLifecycleSupported,
  useApp,
} from "@/lib/store/appStore";
import { createFrontState } from "@/lib/store/frontState";
import { frontOwner } from "@/lib/store/pageOwner";

/** T3's bounds for the inactivity window. */
export const AUTO_SETTLE_MIN_DAYS = 1;
export const AUTO_SETTLE_MAX_DAYS = 90;
/** What turning the switch back on restores (T3's default). */
export const AUTO_SETTLE_DEFAULT_DAYS = 7;

/** The highest subagent limit the daemon takes (ADR-273). */
export const SUBAGENT_LIMIT_MAX = 50;
/** What turning the limit on starts from. */
export const SUBAGENT_LIMIT_DEFAULT = 4;

export type LifecycleSettingsState = {
  /** The saved settings; `null` until the daemon has answered. */
  settings: ThreadLifecycleSettings | null;
  loading: boolean;
  saving: boolean;
  error: ProtoError | null;
};

const initialState: LifecycleSettingsState = {
  settings: null,
  loading: false,
  saving: false,
  error: null,
};

const front = createFrontState(initialState);

export function getLifecycleSettingsState(): LifecycleSettingsState {
  return front.read();
}

export function useLifecycleSettings(): LifecycleSettingsState {
  return useSyncExternalStore(front.subscribe, front.read, front.read);
}

/** Clears the store between tests. */
export function resetLifecycleSettingsForTests(): void {
  front.reset();
}

/**
 * The snooze options the menus list: the daemon's, or T3's defaults while
 * they load, when the daemon is older than snooze options, or when it is
 * older than ADR-056 and stores no thread settings at all.
 */
export function snoozePresetsFrom(
  settings: ThreadLifecycleSettings | null,
): readonly SnoozePresetSetting[] {
  return settings?.snooze_presets ?? DEFAULT_SNOOZE_PRESETS;
}

/** The snooze options right now, for a shortcut that has no component. */
export function currentSnoozePresets(): readonly SnoozePresetSetting[] {
  return snoozePresetsFrom(front.read().settings);
}

/** Whether the daemon stores snooze options (newer than the auto-settle settings alone). */
export function snoozePresetsStored(settings: ThreadLifecycleSettings | null): boolean {
  return settings?.snooze_presets !== undefined;
}

/**
 * Reads the daemon's thread settings each time the connection comes online
 * (a start, a reconnect, a sign-in or a host switch) and for each computer that
 * comes to the front, so the snooze options
 * every menu lists are the daemon's. The shell mounts it once.
 */
export function useLifecycleSettingsLoader(): void {
  const lifecycle = useApp((app) => threadLifecycleSupported(app));
  const online = useApp((app) => app.connection.status === "online");
  const owner = useApp(() => frontOwner());
  // biome-ignore lint/correctness/useExhaustiveDependencies: another computer in front has its own
  useEffect(() => {
    if (lifecycle && online) void loadLifecycleSettings();
  }, [lifecycle, online, owner]);
}

/** The configured snooze options, as the menus, the palette and the phone menu list them. */
export function useSnoozePresets(): readonly SnoozePresetSetting[] {
  const lifecycle = useApp((app) => threadLifecycleSupported(app));
  const current = useLifecycleSettings();
  return snoozePresetsFrom(lifecycle ? current.settings : null);
}

/** A typed count as a whole number from `min` to `max`; `null` for anything else. */
export function wholeWithin(value: number, min: number, max: number): number | null {
  if (!Number.isFinite(value)) return null;
  const whole = Math.round(value);
  return whole < min || whole > max ? null : whole;
}

/** Reads the machine's settings. */
export async function loadLifecycleSettings(): Promise<void> {
  const { read, update } = front.here();
  if (read().loading) return;
  update({ loading: true });
  try {
    const response = await getClient().request({ type: "get_thread_lifecycle_settings" });
    update({
      loading: false,
      error: null,
      ...(response.type === "thread_lifecycle_settings" ? { settings: response.settings } : {}),
    });
  } catch (error) {
    update({ loading: false, error: toProtoError(error) });
  }
}

/** Saves a change; the daemon answers with what it stored, which the page then shows. */
export async function saveLifecycleSettings(
  patch: Partial<Omit<ThreadLifecycleSettings, "thread_groups">>,
  failure: "autoSettle" | "snooze" = "autoSettle",
): Promise<boolean> {
  const { read, update } = front.here();
  const current = read().settings;
  if (!current) return false;
  const next: ThreadLifecycleSettings = { ...current, ...patch };
  update({ saving: true, error: null, settings: next });
  // The Thread groups switch is never sent here: it has a request of its own
  // (Settings → Labs), and the daemon keeps the stored value when it is left
  // out, so a copy read earlier, or on another computer, cannot undo it
  // (ADR-145). Nor is the switch in the answer applied: another computer
  // may be in front by the time it arrives, and the switch's own request,
  // the hello and the switch's broadcast already keep each computer's copy.
  const { thread_groups: _groups, ...withoutGroups } = next;
  try {
    const response = await getClient().request({
      type: "set_thread_lifecycle_settings",
      settings: withoutGroups,
    });
    if (response.type === "thread_lifecycle_settings") {
      update({ saving: false, settings: response.settings });
      noteContinueAfterRestart(response.settings.continue_after_restart);
      return true;
    }
    update({ saving: false, settings: current });
    return false;
  } catch (error) {
    const proto = toProtoError(error);
    update({ saving: false, error: proto, settings: current });
    pushToast({
      variant: "error",
      title:
        failure === "snooze"
          ? i18n.t("shell:threadActions.snoozeSettingsFailed")
          : i18n.t("shell:threadActions.autoSettleSettingsFailed"),
      description: errorWords(proto).message,
    });
    return false;
  }
}

/**
 * The same settings as Settings edits them (ADR-159): on every computer in
 * the Settings scope, each through its own client. A change stored on the
 * computer in front also updates the copy the menus read.
 */
export const lifecycleResource: ScopedResource<ThreadLifecycleSettings> = {
  id: "thread-lifecycle",
  supported: (slice) => slice.threadLifecycle >= 2,
  read: async (client) => {
    const response = await client.request({ type: "get_thread_lifecycle_settings" });
    if (response.type !== "thread_lifecycle_settings") throw new Error(response.type);
    return response.settings;
  },
  write: async (client, next) => {
    // Never the Thread groups switch: it has a request of its own (ADR-145).
    const { thread_groups: _groups, ...settings } = next;
    const response = await client.request({ type: "set_thread_lifecycle_settings", settings });
    if (response.type !== "thread_lifecycle_settings") throw new Error(response.type);
    return response.settings;
  },
  saved: (key, value) => {
    if (key !== getAppState().focus) return;
    front.here().update({ settings: value, error: null });
    noteContinueAfterRestart(value.continue_after_restart);
  },
};
