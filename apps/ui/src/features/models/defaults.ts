import { useSyncExternalStore } from "react";
import { acpModelChoices } from "@/features/harnesses/acpChoices";
import type { HarnessState } from "@/features/harnesses/harnessStore";
import type { HarnessKind } from "@/gen";
import { HARNESS_LABELS } from "@/lib/entities";
import { isModelPlaceholder } from "@/lib/models";
import { LOCAL_MACHINE } from "@/lib/store/machines";
import { storedSetting } from "@/lib/storedSetting";
import type { ModelFavorite } from "./favorites";
import { listProgress, type ModelState } from "./modelStore";

export const BUILT_INS: HarnessKind[] = ["claude_code", "codex", "opencode", "antigravity"];
export type ModelScope = "primary" | "fallback" | `project:${string}`;
export type DefaultModel = ModelFavorite & { host: string; scope: ModelScope };
const KEY = "rein.modelDefaults.v1";
const empty: DefaultModel[] = [];

const listeners = new Set<() => void>();

function valid(row: Partial<DefaultModel> | null): row is DefaultModel {
  return (
    !!row &&
    typeof row.host === "string" &&
    !!row.host &&
    typeof row.scope === "string" &&
    (row.scope === "primary" || row.scope === "fallback" || /^project:.+/.test(row.scope)) &&
    typeof row.provider === "string" &&
    !!row.provider &&
    typeof row.model === "string" &&
    !isModelPlaceholder(row.model)
  );
}

function read() {
  try {
    const rows = JSON.parse(localStorage.getItem(KEY) ?? "[]");
    return Array.isArray(rows) ? rows.filter(valid) : empty;
  } catch {
    return empty;
  }
}

const defaults = storedSetting<DefaultModel[]>({
  key: KEY,
  read,
  write: (rows) => localStorage.setItem(KEY, JSON.stringify(rows)),
  onChange: () => {
    for (const listener of listeners) listener();
  },
});

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

// Hosts can have the same name (and host id) on different daemons.
export function modelHostKey(machine: string | null, host: string) {
  return host ? JSON.stringify([machine ?? LOCAL_MACHINE, host]) : "";
}

export function setDefaultModel(host: string, scope: ModelScope, choice: ModelFavorite | null) {
  if (!host || (choice && !valid({ ...choice, host, scope }))) return;
  defaults.update((current) => {
    const rows = current.filter((row) => row.host !== host || row.scope !== scope);
    if (choice) rows.push({ provider: choice.provider, model: choice.model, host, scope });
    const primary = rows.find((row) => row.host === host && row.scope === "primary");
    const hasProject = rows.some((row) => row.host === host && row.scope.startsWith("project:"));
    // Clearing the last default also returns its fallback to Automatic.
    return rows.filter(
      (row) =>
        row.host !== host ||
        row.scope !== "fallback" ||
        ((primary || hasProject) &&
          (row.provider !== primary?.provider || row.model !== primary.model)),
    );
  });
}

export function useDefaultModels(host: string) {
  return useSyncExternalStore(subscribe, defaults.get, () => empty).filter(
    (row) => row.host === host,
  );
}

/** Never switch to a fixed-directory agent automatically: it would replace the chosen folder. */
export function defaultProviders(
  installed: readonly HarnessKind[],
  models: ModelState,
  { agents, probes, probeErrors }: Pick<HarnessState, "agents" | "probes" | "probeErrors">,
) {
  // A reconnect can leave the previous computer's lists on screen briefly.
  // Only the current connection can confirm an automatic selection.
  function current(harness: HarnessKind, key: string, agentId: string | null) {
    const progress = listProgress(harness, agentId, models);
    const catalog =
      progress === "settled" || progress === "detecting" ? models.catalogs[key] : undefined;
    return { catalog, pending: progress === "waiting" || progress === "detecting" };
  }
  return [
    ...installed.map((harness) => {
      const { catalog, pending } = current(harness, harness, null);
      return {
        key: harness as string,
        harness,
        agentId: null,
        label: HARNESS_LABELS[harness],
        pending,
        ids: catalog?.status === "unavailable" ? [] : (catalog?.models.map((m) => m.id) ?? []),
      };
    }),
    ...agents
      .filter((agent) => agent.installed && agent.working_dir.kind !== "fixed_path")
      .map((agent) => {
        const key = `acp:${agent.id}`;
        const probe = probes[agent.id];
        const failed = !!probeErrors[agent.id] || !!probe?.error;
        const { catalog, pending } = current("acp", key, agent.id);
        const ids = acpModelChoices(
          probe,
          failed,
          catalog?.status === "ready" ? catalog.models : agent.models,
        );
        return {
          key,
          harness: "acp" as const,
          agentId: agent.id,
          label: agent.name,
          pending: pending && (!probe || failed),
          ids: catalog?.status === "unavailable" && (!probe || failed) ? [] : ids,
        };
      }),
  ];
}

/** Resolve against this computer's current catalogues on every refresh. Never send a stale id. */
export function resolveDefault(
  rows: readonly DefaultModel[],
  projectId: string | undefined,
  providers: ReturnType<typeof defaultProviders>,
  detecting: (key: string) => boolean,
) {
  const primary = rows.find((row) => row.scope === "primary");
  const project = projectId ? rows.find((row) => row.scope === `project:${projectId}`) : undefined;
  const wanted = project ?? primary;
  if (!wanted) return null;
  for (const row of [project, primary, rows.find((row) => row.scope === "fallback")]) {
    if (!row) continue;
    const provider = providers.find((p) => p.key === row.provider);
    if (provider?.ids.includes(row.model))
      return { wanted, applied: row, provider, pending: false };
    // A slower preferred provider should not lose the draft to a faster fallback.
    if (provider?.pending || detecting(row.provider))
      return { wanted, applied: null, provider: provider ?? null, pending: true };
  }
  return { wanted, applied: null, provider: null, pending: false };
}
