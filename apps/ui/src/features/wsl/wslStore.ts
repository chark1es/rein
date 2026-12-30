/**
 * Client-side WSL store (ADR-179).
 *
 * Mirrors the desktop shell's `WslStatusSnapshot`, subscribes to live
 * `rein://wsl-state` events, exposes running non-primary WSL distributions to
 * `machineSync.ts` for direct loopback connections, and drives install,
 * update, WSL-only toggling and path translation.
 */

import { useSyncExternalStore } from "react";
import {
  type WslDistroStatus,
  type WslStatusSnapshot,
  wslDevFixtureMode,
  wslShell,
} from "@/lib/platform/wslShell";
import {
  invalidateWslEndpoint,
  resetWslClientsForTests,
  syncWslDistroEndpoints,
} from "./wslClient";
import { isWindowsPath, translateWindowsPathForWsl } from "./wslPaths";

export type WslStoreState = {
  snapshot: WslStatusSnapshot | null;
  loaded: boolean;
  busy: boolean;
  error: string | null;
};

let state: WslStoreState = {
  snapshot: null,
  loaded: false,
  busy: false,
  error: null,
};

const listeners = new Set<() => void>();
const computerListeners = new Set<() => void>();

let lastConnectableSignature = "";
const lastDistroEndpoints = new Map<string, string>();

// A serving daemon can be verified while a newer binary is waiting on disk.
function isDistroVerified(entry: WslDistroStatus): boolean {
  return entry.verified === true;
}

function endpointSignature(entry: WslDistroStatus): string {
  return `${isDistroVerified(entry) ? 1 : 0}|${entry.wsUrl ?? ""}|${entry.port ?? ""}|${entry.journalId ?? ""}`;
}

function reconcileDistroEndpoints(snapshot: WslStatusSnapshot | null): void {
  if (!snapshot?.available) {
    for (const key of [...lastDistroEndpoints.keys()]) {
      invalidateWslEndpoint(key);
    }
    syncWslDistroEndpoints([]);
    lastDistroEndpoints.clear();
    return;
  }

  syncWslDistroEndpoints(snapshot.distros);

  const seen = new Set<string>();
  for (const distro of snapshot.distros) {
    const key = distro.name.toLowerCase();
    seen.add(key);
    const nextSig = endpointSignature(distro);
    const prevSig = lastDistroEndpoints.get(key);
    lastDistroEndpoints.set(key, nextSig);
    // Invalidate live sockets (including `LOCAL_MACHINE` in WSL-only mode)
    // whenever a distro's verified state, port/URL, or journal changes.
    if (prevSig !== undefined && prevSig !== nextSig) {
      invalidateWslEndpoint(distro.name);
    }
  }
  for (const key of [...lastDistroEndpoints.keys()]) {
    if (!seen.has(key)) {
      lastDistroEndpoints.delete(key);
      invalidateWslEndpoint(key);
    }
  }
}

function connectableSignature(snapshot: WslStatusSnapshot | null): string {
  if (!snapshot?.available) return "";
  const primary = snapshot.activePrimaryDistro?.toLowerCase() ?? null;
  return snapshot.distros
    .filter(
      (d) =>
        isDistroVerified(d) &&
        Boolean(d.wsUrl && d.token) &&
        (primary === null || d.name.toLowerCase() !== primary),
    )
    .map((d) => `${d.name}:${d.wsUrl}:${d.token}`)
    .join("|");
}

function setState(patch: Partial<WslStoreState>): void {
  const prevSnapshot = state.snapshot;
  state = { ...state, ...patch };
  if (state.snapshot !== prevSnapshot) {
    reconcileDistroEndpoints(state.snapshot);
  }
  for (const listener of [...listeners]) listener();
  const sig = connectableSignature(state.snapshot);
  if (sig !== lastConnectableSignature) {
    lastConnectableSignature = sig;
    for (const listener of [...computerListeners]) listener();
  }
}

export function getWslState(): WslStoreState {
  return state;
}

export function useWsl<T = WslStoreState>(selector?: (s: WslStoreState) => T): T {
  const select = selector ?? ((s: WslStoreState) => s as unknown as T);
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => select(state),
    () => select(state),
  );
}

/**
 * Running WSL distributions with a loopback `wsUrl` and `token` that are NOT
 * already serving as `LOCAL_MACHINE` (WSL-only primary). `machineSync.ts`
 * keeps one direct loopback connection per entry.
 */
export function connectableWslDistros(): Array<WslDistroStatus & { wsUrl: string; token: string }> {
  const snap = state.snapshot;
  if (!snap?.available) return [];
  const primary = snap.activePrimaryDistro?.toLowerCase() ?? null;
  return snap.distros.filter(
    (d): d is WslDistroStatus & { wsUrl: string; token: string } =>
      isDistroVerified(d) &&
      Boolean(d.wsUrl && d.token) &&
      (primary === null || d.name.toLowerCase() !== primary),
  );
}

/** Subscribes to changes in the set of connectable WSL loopback distros. */
export function onWslComputersChange(listener: () => void): () => void {
  computerListeners.add(listener);
  return () => computerListeners.delete(listener);
}

/** Subscribes to every WSL store update (including fresh distro probes). */
export function onWslStoreChange(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/**
 * Trusted distro-side journal id reported directly by the desktop shell's
 * `wsl.exe` probe for `distro`, or `null` unless the distro currently has a
 * cryptographically verified listener (whether up-to-date `"running"` or
 * `"update_available"` awaiting an idle restart) with a non-empty journal id
 * (ADR-096, ADR-179).
 */
export function trustedWslJournalId(distro: string): string | null {
  const snap = state.snapshot;
  if (!snap?.available) return null;
  const entry = snap.distros.find((d) => d.name.toLowerCase() === distro.toLowerCase());
  if (!entry || !isDistroVerified(entry)) return null;
  const journalId = entry.journalId?.trim() ?? "";
  return journalId.length > 0 ? journalId : null;
}

let started = false;
let fixtureAsked = false;
let unsubscribeShell: (() => void) | null = null;

/** Starts listening to the desktop WSL shell and loads initial state. Idempotent. */
export function startWslStore(): void {
  if (started) return;
  if (!fixtureAsked && wslDevFixtureMode()) {
    // `?wsl=mock`, in a dev build only: its data loads first, then this starts on it.
    fixtureAsked = true;
    void import("./mockWslShell").then(({ installMockWslShell }) => {
      installMockWslShell();
      startWslStore();
    });
    return;
  }
  const shell = wslShell();
  if (!shell) {
    setState({ loaded: true });
    return;
  }
  started = true;
  void import("./wslSignIn").then(({ startWslAutoSignIn }) => startWslAutoSignIn());
  unsubscribeShell = shell.onState((snapshot) => {
    setState({ snapshot, loaded: true, error: null });
  });
  void refreshWslState();
}

export async function refreshWslState(): Promise<WslStatusSnapshot | null> {
  const shell = wslShell();
  if (!shell) {
    setState({ loaded: true });
    return null;
  }
  try {
    const snapshot = await shell.state();
    setState({ snapshot, loaded: true, error: null });
    return snapshot;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    setState({ loaded: true, error: message });
    return null;
  }
}

export async function installAllWsl(): Promise<WslStatusSnapshot | null> {
  const shell = wslShell();
  if (!shell) return null;
  setState({ busy: true, error: null });
  try {
    const snapshot = await shell.installAll();
    setState({ snapshot, loaded: true, busy: false, error: null });
    return snapshot;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    setState({ busy: false, error: message });
    return null;
  }
}

export async function installWslDistro(
  distro: string,
  confirmLegacyRestart = false,
): Promise<WslStatusSnapshot | null> {
  const shell = wslShell();
  if (!shell) return null;
  setState({ busy: true, error: null });
  try {
    const snapshot = confirmLegacyRestart
      ? await shell.installDistro(distro, true)
      : await shell.installDistro(distro);
    setState({ snapshot, loaded: true, busy: false, error: null });
    return snapshot;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    setState({ busy: false, error: message });
    return null;
  }
}

export async function updateAllWsl(): Promise<WslStatusSnapshot | null> {
  const shell = wslShell();
  if (!shell) return null;
  setState({ busy: true, error: null });
  try {
    const snapshot = await shell.updateAll();
    setState({ snapshot, loaded: true, busy: false, error: null });
    return snapshot;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    setState({ busy: false, error: message });
    return null;
  }
}

export async function setWslOnlyMode(
  enabled: boolean,
  distro: string | null,
): Promise<WslStatusSnapshot | null> {
  const shell = wslShell();
  if (!shell) return null;
  setState({ busy: true, error: null });
  try {
    const snapshot = await shell.setWslOnly(enabled, distro);
    setState({ snapshot, loaded: true, busy: false, error: null });
    return snapshot;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    setState({ busy: false, error: message });
    return null;
  }
}

export async function relaunchForWsl(): Promise<void> {
  const shell = wslShell();
  if (!shell) return;
  await shell.relaunch();
}

export async function dismissWslFallback(): Promise<void> {
  const shell = wslShell();
  if (!shell) {
    if (state.snapshot) {
      setState({ snapshot: { ...state.snapshot, fallbackNotice: null } });
    }
    return;
  }
  try {
    const snapshot = await shell.dismissFallback();
    setState({ snapshot });
  } catch {
    if (state.snapshot) {
      setState({ snapshot: { ...state.snapshot, fallbackNotice: null } });
    }
  }
}

/**
 * Translates a Windows path for `distro`, asking the desktop shell's `wslpath`
 * when available and falling back to pure translation (`C:\x` -> `/mnt/c/x`,
 * `\\wsl$\Distro\...` -> `/...`).
 */
export async function translatePathForWsl(distro: string, input: string): Promise<string> {
  if (!isWindowsPath(input)) return input;
  const shell = wslShell();
  if (shell) {
    try {
      const translated = await shell.translatePath(distro, input);
      if (translated) return translated;
    } catch {
      // Fall back to pure translation below.
    }
  }
  return translateWindowsPathForWsl(input, distro);
}

/** Test hook to reset store state between unit tests. */
export function resetWslStoreForTests(): void {
  unsubscribeShell?.();
  unsubscribeShell = null;
  started = false;
  lastConnectableSignature = "";
  lastDistroEndpoints.clear();
  resetWslClientsForTests();
  state = { snapshot: null, loaded: false, busy: false, error: null };
  for (const listener of [...listeners]) listener();
}
