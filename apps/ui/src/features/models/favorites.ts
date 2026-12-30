import { useSyncExternalStore } from "react";

import { isModelPlaceholder } from "@/lib/models";
import { storedSetting } from "@/lib/storedSetting";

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

const listeners = new Set<() => void>();

/** A star on the old `default` placeholder row is no model, so it is dropped on read. */
function parse(stored: string | null): ModelFavorite[] {
  let parsed: unknown = null;
  try {
    parsed = JSON.parse(stored ?? "null");
  } catch {
    parsed = null;
  }
  return Array.isArray(parsed)
    ? parsed.filter(
        (entry): entry is ModelFavorite =>
          typeof entry === "object" &&
          entry !== null &&
          typeof (entry as ModelFavorite).provider === "string" &&
          typeof (entry as ModelFavorite).model === "string" &&
          !isModelPlaceholder((entry as ModelFavorite).model),
      )
    : NONE;
}

// Where storage is full or blocked, the stars still hold for this session.
const favorites = storedSetting<ModelFavorite[]>({
  key: KEY,
  parse,
  onChange: () => {
    for (const listener of listeners) listener();
  },
});

export function isFavorite(list: readonly ModelFavorite[], provider: string, model: string) {
  return list.some((entry) => entry.provider === provider && entry.model === model);
}

/** Stars the model, or removes the star it has. A placeholder is never starred. */
export function toggleFavorite(provider: string, model: string): void {
  const isStarred = isFavorite(favorites.get(), provider, model);
  if (isModelPlaceholder(model) && !isStarred) return;
  favorites.update((latest) => {
    if (isStarred) {
      return latest.filter((entry) => !(entry.provider === provider && entry.model === model));
    }
    return isFavorite(latest, provider, model) ? latest : [...latest, { provider, model }];
  });
}

/** Keep the same order in the picker and its numbered shortcuts. */
export function moveFavorite(entry: ModelFavorite, step: -1 | 1) {
  favorites.update((latest) => {
    const list = latest.slice();
    const index = list.findIndex(
      (row) => row.model === entry.model && row.provider === entry.provider,
    );
    if (index < 0 || !list[index + step]) return latest;
    list.splice(index, 1);
    list.splice(index + step, 0, entry);
    return list;
  });
}

export function useModelFavorites(): readonly ModelFavorite[] {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    favorites.get,
    () => NONE,
  );
}

/** Test hook: the next read comes from storage. */
export function resetFavoritesForTest(): void {
  favorites.reload();
}
