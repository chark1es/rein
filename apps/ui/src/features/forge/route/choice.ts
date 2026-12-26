import { useSyncExternalStore } from "react";

import type { ForgeRepoRef } from "@/gen";
import type { MachineKey } from "@/lib/store/machines";
import { storedSetting } from "@/lib/storedSetting";

export const ROUTES_KEY = "rein.pr-routes.v1";

/** The computer picked for one repository's pull requests. */
export type RouteChoice = {
  machine: MachineKey;
  /** Its name when it was picked, for saying which one is missing. */
  name: string;
};

type Choices = Record<string, RouteChoice>;

/** Names one repository in this device's storage, on every computer alike. */
export function repoKey(repo: ForgeRepoRef): string {
  const base = repo.base_url.replace(/\/+$/, "").toLowerCase();
  return `${repo.forge}:${base}/${repo.owner}/${repo.repo}`;
}

export function parseChoices(raw: string | null): Choices {
  try {
    const value: unknown = JSON.parse(raw ?? "null");
    if (!value || typeof value !== "object" || Array.isArray(value)) return {};
    return Object.fromEntries(
      Object.entries(value).filter((entry): entry is [string, RouteChoice] => {
        const choice = entry[1] as Partial<RouteChoice> | null;
        return (
          typeof choice?.machine === "string" &&
          choice.machine !== "" &&
          typeof choice.name === "string"
        );
      }),
    );
  } catch {
    return {};
  }
}

const listeners = new Set<() => void>();

const setting = storedSetting<Choices>({
  key: ROUTES_KEY,
  read: () => {
    try {
      return parseChoices(window.localStorage.getItem(ROUTES_KEY));
    } catch {
      return {};
    }
  },
  write: (value) => window.localStorage.setItem(ROUTES_KEY, JSON.stringify(value)),
  onChange: () => {
    for (const listener of listeners) listener();
  },
});

/** Test hook: reads storage again, as a new page would. */
export const reloadChoices = () => setting.reload();

/** Saves the computer for `repo`; `null` goes back to the one in front. */
export function chooseRoute(repo: ForgeRepoRef, choice: RouteChoice | null): void {
  const key = repoKey(repo);
  setting.update(({ [key]: _before, ...rest }) => (choice ? { ...rest, [key]: choice } : rest));
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useRouteChoice(repo: ForgeRepoRef | null): RouteChoice | null {
  const choices = useSyncExternalStore(subscribe, setting.get, setting.get);
  return repo ? (choices[repoKey(repo)] ?? null) : null;
}
