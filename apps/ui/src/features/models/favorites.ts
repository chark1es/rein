import { useSyncExternalStore } from "react";

import { isModelPlaceholder } from "@/lib/models";

/**
 * Starred models, on this device only: the model picker's Favorites tab, initially in
 * the order they were starred. The first nine get Ctrl/Cmd+1…9 while the
 * picker is open.
 *
 * A favourite names the provider it was starred under (a harness kind, or
 * `acp:<agent id>`), because two harnesses may list the same model id.
 */
export type ModelFavorite = { provider: string; model: string };

const KEY = "rein.modelFavorites.v1";
const NONE: ModelFavorite[] = [];

let cache: ModelFavorite[] | null = null;
const listeners = new Set<() => void>();

function read(): ModelFavorite[] {
  if (cache) return cache;
  let parsed: unknown = null;
  try {
    parsed = JSON.parse(localStorage.getItem(KEY) ?? "null");
  } catch {
    parsed = null;
  }
  // A star on the old `default` placeholder row is no model, so it is
  // dropped on read (and with the next write).
  cache = Array.isArray(parsed)
    ? parsed.filter(
        (entry): entry is ModelFavorite =>
          typeof entry === "object" &&
          entry !== null &&
          typeof (entry as ModelFavorite).provider === "string" &&
          typeof (entry as ModelFavorite).model === "string" &&
          !isModelPlaceholder((entry as ModelFavorite).model),
      )
    : NONE;
  return cache;
}

function write(next: ModelFavorite[]): void {
  cache = next;
  try {
    localStorage.setItem(KEY, JSON.stringify(next));
  } catch {
    // Storage can be full or blocked; the stars still hold for this session.
  }
  for (const listener of listeners) listener();
}

export function isFavorite(list: readonly ModelFavorite[], provider: string, model: string) {
  return list.some((entry) => entry.provider === provider && entry.model === model);
}

/** Stars the model, or removes the star it has. A placeholder is never starred. */
export function toggleFavorite(provider: string, model: string): void {
  const list = read();
  if (isModelPlaceholder(model) && !isFavorite(list, provider, model)) return;
  write(
    isFavorite(list, provider, model)
      ? list.filter((entry) => !(entry.provider === provider && entry.model === model))
      : [...list, { provider, model }],
  );
}

/** Keep the same order in the picker and its numbered shortcuts. */
export function moveFavorite(entry: ModelFavorite, step: -1 | 1) {
  const list = read().slice();
  const index = list.findIndex(
    (row) => row.model === entry.model && row.provider === entry.provider,
  );
  if (index < 0 || !list[index + step]) return;
  list.splice(index, 1);
  list.splice(index + step, 0, entry);
  write(list);
}

export function useModelFavorites(): readonly ModelFavorite[] {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      const onStorage = (event: StorageEvent) => {
        if (event.key !== KEY) return;
        cache = null;
        listener();
      };
      window.addEventListener("storage", onStorage);
      return () => {
        listeners.delete(listener);
        window.removeEventListener("storage", onStorage);
      };
    },
    read,
    () => NONE,
  );
}

/** Test hook: forget the cached list so the next read comes from storage. */
export function resetFavoritesForTest(): void {
  cache = null;
}
