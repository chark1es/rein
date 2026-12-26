/**
 * Whether a shared project's new thread picks its computer by free memory
 * and CPU, and what each computer is for that choice.
 *
 * Kept on this device, like the computer a project last started on
 * (ADR-134): computers are named by this device's own keys. Off until the
 * person turns it on, and while it is off no computer is asked anything.
 */

import { useSyncExternalStore } from "react";
import type { MachineKey } from "@/lib/store/machines";
import { storedSetting } from "@/lib/storedSetting";

/**
 * - `prefer`: chosen first while it has room;
 * - `normal`: chosen when it has the most room;
 * - `manual`: never chosen automatically, only by the person.
 */
export type MachinePreference = "prefer" | "normal" | "manual";

export const MACHINE_PREFERENCES: readonly MachinePreference[] = ["prefer", "normal", "manual"];

export type AutoMachineSettings = {
  automatic: boolean;
  /** Only the computers that are not `normal`. */
  machines: Readonly<Record<MachineKey, Exclude<MachinePreference, "normal">>>;
};

const STORAGE_KEY = "rein.newThread.autoMachine";

/** Reads stored settings; anything missing or malformed is off or normal. */
export function coerceAutoMachine(value: unknown): AutoMachineSettings {
  if (typeof value !== "object" || value === null) return { automatic: false, machines: {} };
  const { automatic, machines } = value as { automatic?: unknown; machines?: unknown };
  const kept =
    typeof machines === "object" && machines !== null && !Array.isArray(machines)
      ? Object.entries(machines as Record<string, unknown>).filter(
          (entry): entry is [string, "prefer" | "manual"] =>
            entry[1] === "prefer" || entry[1] === "manual",
        )
      : [];
  return { automatic: automatic === true, machines: Object.fromEntries(kept) };
}

const listeners = new Set<() => void>();

const stored = storedSetting<AutoMachineSettings>({
  key: STORAGE_KEY,
  read: () => {
    try {
      return coerceAutoMachine(JSON.parse(window.localStorage.getItem(STORAGE_KEY) ?? "null"));
    } catch {
      return coerceAutoMachine(null);
    }
  },
  write: (value) => window.localStorage.setItem(STORAGE_KEY, JSON.stringify(value)),
  onChange: () => {
    for (const listener of [...listeners]) listener();
  },
});

export function autoMachineSettings(): AutoMachineSettings {
  return stored.get();
}

export function preferenceOf(
  settings: AutoMachineSettings,
  machine: MachineKey,
): MachinePreference {
  return settings.machines[machine] ?? "normal";
}

export function setAutomaticMachine(automatic: boolean): void {
  stored.update((latest) => ({ ...latest, automatic }));
}

export function setMachinePreference(machine: MachineKey, preference: MachinePreference): void {
  stored.update((latest) => {
    const { [machine]: _was, ...machines } = latest.machines;
    return {
      ...latest,
      machines: preference === "normal" ? machines : { ...machines, [machine]: preference },
    };
  });
}

export function subscribeAutoMachine(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useAutoMachineSettings(): AutoMachineSettings {
  return useSyncExternalStore(subscribeAutoMachine, autoMachineSettings, autoMachineSettings);
}

/** Test hook: reads storage again. */
export function reloadAutoMachineForTests(): void {
  stored.reload();
}
