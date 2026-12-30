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
 * A link that only blinks is neither: for `SCOPE_GRACE_MS` nothing is said, and
 * what was opened for a computer stays, with what was typed in it, for as long
 * as the computer is connected during this visit (ADR-297).
 * Under All, a computer seen during this visit that has since gone (switched
 * off on Hosts, say) stays named as one a change does not reach.
 */

import { useEffect, useMemo, useReducer, useSyncExternalStore } from "react";

import { machineName } from "@/hooks/use-inbox-input";
import { linkDownAt } from "@/lib/client/linkDown";
import { type AppState, connectedMachines, getState, sliceFor, useApp } from "@/lib/store/appStore";
import { type MachineKey, machineIdOf } from "@/lib/store/machines";

/** How long a computer may be reconnecting before a page says it is not reached. */
export const SCOPE_GRACE_MS = 10_000;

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
  /** Not online, but connecting or back in a moment: nothing says it is gone. */
  waiting?: boolean;
  /** Not online now, but it was during this visit: what it had open stays. */
  kept?: boolean;
};

export type ResolvedSettingsScope = {
  scope: SettingsScope;
  /**
   * Every connected computer, the one in front first, then any seen during
   * this Settings visit that has since gone (not online).
   */
  computers: ScopeComputer[];
  /**
   * Where reads and writes go: the computers in scope that are online, or were
   * a moment ago. A write names one that does not answer.
   */
  targets: ScopeComputer[];
  /** Computers in scope whose own section is shown: the targets, and any kept. */
  mounted: ScopeComputer[];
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
const known = new Map<MachineKey, { name: string; seed: string; online: boolean }>();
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
  const shown = computers.map((computer) => {
    const online = computer.online || known.get(computer.key)?.online === true;
    known.set(computer.key, { name: computer.name, seed: computer.seed, online });
    return online && !computer.online ? { ...computer, kept: true } : computer;
  });
  for (const [key, { name, seed }] of known) {
    // Gone altogether: its section goes with it, and another connection to it
    // starts afresh.
    if (!computers.some((computer) => computer.key === key)) {
      known.set(key, { name, seed, online: false });
      shown.push({ key, name, seed, online: false, front: false });
    }
  }
  return shown;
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
 * targets only it, and only while it is reachable or its page is still open.
 */
export function resolveSettingsScope(
  scope: SettingsScope,
  computers: readonly ScopeComputer[],
): ResolvedSettingsScope {
  if (scope.kind === "all") {
    const targets = computers.filter(
      (computer) => computer.online || (computer.waiting && computer.kept),
    );
    return {
      scope,
      computers: [...computers],
      targets,
      mounted: computers.filter((computer) => computer.online || computer.kept),
      skipped: computers.filter((computer) => !computer.online && !computer.waiting),
      representative: targets.find((computer) => computer.front) ?? targets[0] ?? null,
      unreachable: null,
    };
  }
  const chosen = computers.find((computer) => computer.key === scope.key);
  const open = chosen?.online || chosen?.kept ? [chosen] : [];
  return {
    scope,
    computers: [...computers],
    targets: open,
    mounted: open,
    skipped: [],
    representative: open[0] ?? null,
    unreachable:
      chosen?.online || chosen?.waiting
        ? null
        : { key: scope.key, name: chosen?.name ?? scope.name },
  };
}

/**
 * One string per connected computer's name and reach, so a selector stays
 * stable. The reach is when it counts as not reached; empty while it is online.
 */
function computersSignature(state: AppState): string {
  return scopeComputers(state)
    .map(({ key, name, seed }) =>
      [key, name, seed, linkDownAt(sliceFor(key, state)?.connection, SCOPE_GRACE_MS) ?? ""].join(
        "\u0001",
      ),
    )
    .join("\u0000");
}

/** The computers of a signature, and when the next one stops being waited for. */
function parseSignature(
  signature: string,
  focus: MachineKey | null,
): { computers: ScopeComputer[]; next: number | null } {
  if (signature === "") return { computers: [], next: null };
  const now = Date.now();
  let next: number | null = null;
  const computers = signature.split("\u0000").map((entry) => {
    const [key = "", name = "", seed = "", downAt = ""] = entry.split("\u0001");
    const computer = { key, name, seed, online: downAt === "", front: key === focus };
    const at = Number(downAt);
    if (computer.online || at <= now) return computer;
    if (Number.isFinite(at)) next = Math.min(next ?? at, at);
    return { ...computer, waiting: true };
  });
  return { computers, next };
}

/** The scope this Settings page edits, resolved against the connected computers. */
export function useResolvedSettingsScope(): ResolvedSettingsScope {
  const scope = useSettingsScopeChoice();
  const signature = useApp(computersSignature);
  const focus = useApp((state) => state.focus);
  const [waited, endWait] = useReducer((count: number) => count + 1, 0);
  // biome-ignore lint/correctness/useExhaustiveDependencies: a wait that ended reads the clock again
  const { computers, next } = useMemo(
    () => parseSignature(signature, focus),
    [signature, focus, waited],
  );
  useEffect(() => {
    if (next === null) return;
    const timer = setTimeout(endWait, Math.max(0, next - Date.now()));
    return () => clearTimeout(timer);
  }, [next]);
  return useMemo(
    () => resolveSettingsScope(scope, withKnownComputers(computers)),
    [scope, computers],
  );
}
