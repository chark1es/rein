/**
 * Where the desktop's own daemon answers, asked before every connection
 * (ADR-261).
 *
 * Another account on this computer, or a `reind` inside WSL, can hold the
 * local daemon's port, and while the daemon is down any program can bind it.
 * The page's address names a port that was right at boot, so the page never
 * dials that itself: the shell checks that the daemon is this user's own and
 * hands out its address and token for one connection.
 */

import { isDemoMode } from "@/features/demo/demoMode";
import { secretShell } from "./secrets";
import { tauriInternals } from "./tauri";

/** The shell's `LocalConnection`, field for field. */
export type LocalConnection = { wsUrl: string; token: string };

/**
 * Asks the shell for the next connection's address, or null when this page is
 * not the desktop app's. The promise rejects while no daemon of this user
 * runs.
 */
export function localDaemonShell(): (() => Promise<LocalConnection>) | null {
  if (isDemoMode() || secretShell() !== "desktop") return null;
  const shell = tauriInternals();
  if (!shell) return null;
  return () => shell.invoke<LocalConnection>("local_connect_endpoint");
}
