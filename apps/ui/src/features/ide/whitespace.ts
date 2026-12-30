import { useSyncExternalStore } from "react";

import { storedSetting } from "@/lib/storedSetting";

const KEY = "rein.diffHideWhitespace";
const listeners = new Set<() => void>();

const setting = storedSetting<boolean>({
  key: KEY,
  parse: (stored) => stored === "true",
  format: String,
  onChange: () => {
    for (const listener of listeners) listener();
  },
});

/** Shows or hides whitespace-only changes in the diff pane, on this device. */
export function setHideWhitespace(next: boolean): void {
  setting.update(() => next);
}

export function useHideWhitespace(): boolean {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    setting.get,
    () => false,
  );
}
