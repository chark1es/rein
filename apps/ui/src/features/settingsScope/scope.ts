/**
 * Which computers a Settings page edits (ADR-159), after T3 Code's settings
 * scope: **All computers** (the default) or one connected computer.
 *
 * The scope belongs to Settings alone. It never changes the computer in
 * front: choosing a computer here only decides whose settings the
 * computer-backed pages read and write. It is kept while moving between
 * Settings pages and goes back to All computers when Settings is left.
 *
 * A computer chosen here that disconnects, or is switched off, reads as not
 * reachable: the scope never quietly widens to another computer or to All.
 * Under All, a computer seen during this visit that has since gone (switched
 * off on Hosts, say) stays named as one a change does not reach.
 */

import { useMemo, useSyncExternalStore } from "react";

import { machineName } from "@/hooks/use-inbox-input";
import { type AppState, connectedMachines, getState, sliceFor, useApp } from "@/lib/store/appStore";
import { type MachineKey, machineIdOf } from "@/lib/store/machines";

export type SettingsScope = { kind: "all" } | { kind: "computer"; key: MachineKey; name: string };

/** One connected computer, as the picker and the pages name it. */
export type ScopeComputer = {
  key: MachineKey;
  name: string;
  /** Its face's seed: the rein-connect machine id Settings → Hosts shows. */
  seed: string;
  /** Its connection is up, so a request reaches it now. */
  online: boolean;
  /** The computer in front, which the rest of the app uses. */
  front: boolean;
};

export type ResolvedSettingsScope = {
  scope: SettingsScope;
  /**
   * Every connected computer, the one in front first, then any seen during
   * this Settings visit that has since gone (not online).
   */
  computers: ScopeComputer[];
  /** Where reads and writes go: the online computers in scope. */
  targets: ScopeComputer[];
  /** Computers in scope that are not reached now; they keep their own values. */
  skipped: ScopeComputer[];
  /**
   * The computer whose values a control shows (the one in front when it is a
   * target, else the first target). It never decides where a write goes.
   */
  representative: ScopeComputer | null;
  /** A chosen computer that cannot be reached: the page reads and writes nothing. */
  unreachable: { key: MachineKey; name: string } | null;
};

const ALL: SettingsScope = { kind: "all" };
let current: SettingsScope = ALL;
const listeners = new Set<() => void>();

function emit(): void {
  for (const listener of listeners) listener();
}

export function getSettingsScope(): SettingsScope {
  return current;
}

/** Chooses the scope; Settings keeps it across its pages. */
export function setSettingsScope(next: SettingsScope): void {
  if (
    next.kind === current.kind &&
    (next.kind === "all" || (current.kind === "computer" && current.key === next.key))
  ) {
    return;
  }
  current = next;
  emit();
}

/** Leaving Settings: the next visit starts on All computers again. */
export function resetSettingsScope(): void {
  visiting = false;
  known.clear();
  setSettingsScope(ALL);
}

/** Computers seen during this Settings visit, by key. */
const known = new Map<MachineKey, { name: string; seed: string }>();
let visiting = false;

/**
 * Opens a Settings visit: computers seen from now on are remembered until it
 * ends, so one that goes away stays named. Returns the end of the visit.
 */
export function beginSettingsVisit(): () => void {
  visiting = true;
  // The page may have drawn before the visit began: remember what it showed.
  withKnownComputers(scopeComputers(getState()));
  return resetSettingsScope;
}

/**
 * The connected computers plus those seen this visit that have gone since,
 * which read as not online. Outside a visit, only the connected ones.
 */
function withKnownComputers(computers: ScopeComputer[]): ScopeComputer[] {
  if (!visiting) return computers;
  for (const computer of computers) {
    known.set(computer.key, { name: computer.name, seed: computer.seed });
  }
  const gone: ScopeComputer[] = [];
  for (const [key, info] of known) {
    if (!computers.some((computer) => computer.key === key)) {
      gone.push({ key, ...info, online: false, front: false });
    }
  }
  return gone.length === 0 ? computers : [...computers, ...gone];
}

export function useSettingsScopeChoice(): SettingsScope {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    getSettingsScope,
    getSettingsScope,
  );
}

/** The connected computers as the store has them now, the one in front first. */
export function scopeComputers(state: AppState): ScopeComputer[] {
  return connectedMachines(state).map((key) => ({
    key,
    name: machineName(key, state.machines[key]?.name),
    seed: machineIdOf(key) ?? sliceFor(key, state)?.daemonMachineId ?? key,
    online: sliceFor(key, state)?.connection.status === "online",
    front: key === state.focus,
  }));
}

/**
 * Resolves the chosen scope against the computers connected now. All
 * computers targets every online one and names the rest; one computer
 * targets only it, and only while it is reachable.
 */
export function resolveSettingsScope(
  scope: SettingsScope,
  computers: readonly ScopeComputer[],
): ResolvedSettingsScope {
  if (scope.kind === "all") {
    const targets = computers.filter((computer) => computer.online);
    return {
      scope,
      computers: [...computers],
      targets,
      skipped: computers.filter((computer) => !computer.online),
      representative: targets.find((computer) => computer.front) ?? targets[0] ?? null,
      unreachable: null,
    };
  }
  const chosen = computers.find((computer) => computer.key === scope.key);
  if (!chosen?.online) {
    return {
      scope,
      computers: [...computers],
      targets: [],
      skipped: [],
      representative: null,
      unreachable: { key: scope.key, name: chosen?.name ?? scope.name },
    };
  }
  return {
    scope,
    computers: [...computers],
    targets: [chosen],
    skipped: [],
    representative: chosen,
    unreachable: null,
  };
}

/** One string per connected computer's name and reach, so a selector stays stable. */
function computersSignature(state: AppState): string {
  return scopeComputers(state)
    .map(
      (computer) =>
        `${computer.key}\u0001${computer.name}\u0001${computer.seed}\u0001${computer.online ? 1 : 0}`,
    )
    .join("\u0000");
}

function parseSignature(signature: string, focus: MachineKey | null): ScopeComputer[] {
  if (signature === "") return [];
  return signature.split("\u0000").map((entry) => {
    const [key = "", name = "", seed = "", online = "0"] = entry.split("\u0001");
    return { key, name, seed, online: online === "1", front: key === focus };
  });
}

/** The scope this Settings page edits, resolved against the connected computers. */
export function useResolvedSettingsScope(): ResolvedSettingsScope {
  const scope = useSettingsScopeChoice();
  const signature = useApp(computersSignature);
  const focus = useApp((state) => state.focus);
  return useMemo(
    () => resolveSettingsScope(scope, withKnownComputers(parseSignature(signature, focus))),
    [scope, signature, focus],
  );
}
