import { useSyncExternalStore } from "react";
import { storedSetting } from "@/lib/storedSetting";

const key = "rein.usage.groupLimitsByProvider";
const listeners = new Set<() => void>();

// Presentation is local to this device and independent of the machine being read.
const grouped = storedSetting<boolean>({
  key,
  parse: (stored) => stored !== "false",
  format: String,
  onChange: () => {
    for (const listener of listeners) listener();
  },
});

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useGroupLimitsByProvider(): boolean {
  return useSyncExternalStore(subscribe, grouped.get, () => true);
}

export function setGroupLimitsByProvider(value: boolean): void {
  grouped.update(() => value);
}
