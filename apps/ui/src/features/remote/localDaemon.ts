import { isDemoMode } from "@/features/demo/demoMode";
import { setLocalComputerMachine } from "@/features/remote/connect";
import { shellKind } from "@/features/remote/remoteStore";
import { readBootConfig } from "@/lib/client/config";
import { currentConnectionReady, getState, onConnectionReady } from "@/lib/store/appStore";
import { LOCAL_MACHINE } from "@/lib/store/machines";

/**
 * Whether this app talks to its own computer's daemon over loopback, and that
 * connection is the one in front. Bringing a computer added over SSH to the
 * front clears the account's active machine (ADR-142), so the boot config
 * alone would call it local: what is in front decides, every time it is
 * asked, through focus changes and reconnects. Only this device's own
 * daemon may approve its sign-in by itself or be reported as this computer.
 */
export function attachedToLocalDaemon(): boolean {
  if (shellKind() !== "desktop" || isDemoMode()) return false;
  const config = readBootConfig();
  if (config.mock || config.remote || config.secure) return false;
  const focus = getState().focus;
  return focus === null || focus === LOCAL_MACHINE;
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
