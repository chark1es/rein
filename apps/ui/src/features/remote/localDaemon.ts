import { isDemoMode } from "@/features/demo/demoMode";
import { setLocalComputerMachine } from "@/features/remote/connect";
import { shellKind } from "@/features/remote/remoteStore";
import { readBootConfig } from "@/lib/client/config";
import { currentConnectionReady, onConnectionReady } from "@/lib/store/appStore";

/** Whether this app talks to its own computer's daemon over loopback. */
export function attachedToLocalDaemon(): boolean {
  if (shellKind() !== "desktop" || isDemoMode()) return false;
  const config = readBootConfig();
  return !config.mock && !config.remote && !config.secure;
}

/**
 * Tells the connect client which machine this computer's own daemon is
 * signed in as (its hello's `daemon_machine_id`, read from the daemon's own
 * stored session), so the app's next token refresh groups it with that
 * computer (ADR-100): a computer that signed in before ADR-100 shows once
 * without signing in again. Only while the app talks to its own daemon over
 * loopback; a remote computer is not the one the app runs on.
 *
 * Also seeds immediately from the current trusted connection if a handshake
 * already completed before this watcher subscribed.
 */
export function watchLocalComputerMachine(
  hooks: {
    onReady: (listener: (ready: { daemonMachineId: string | null }) => void) => () => void;
    currentReady?: () => { daemonMachineId: string | null } | null;
    attached: () => boolean;
    report: (machineId: string | null) => void;
  } = {
    onReady: onConnectionReady,
    currentReady: currentConnectionReady,
    attached: attachedToLocalDaemon,
    report: setLocalComputerMachine,
  },
): () => void {
  const report = (daemonMachineId: string | null) => {
    hooks.report(hooks.attached() ? daemonMachineId : null);
  };
  const existing = hooks.currentReady?.();
  if (existing) report(existing.daemonMachineId);
  return hooks.onReady(({ daemonMachineId }) => {
    report(daemonMachineId);
  });
}

let watchingLocalMachine = false;

/** Starts the desktop local-daemon identity watcher once (idempotent). */
export function startLocalComputerMachineWatch(): void {
  if (watchingLocalMachine || shellKind() !== "desktop" || isDemoMode()) return;
  watchingLocalMachine = true;
  watchLocalComputerMachine();
}

export function resetLocalComputerMachineWatchForTests(): void {
  watchingLocalMachine = false;
}
