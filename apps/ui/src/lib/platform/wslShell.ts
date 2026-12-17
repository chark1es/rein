/**
 * The desktop shell's WSL commands, as the view sees them (ADR-179).
 *
 * Only the Windows desktop app can detect WSL distributions, install headless
 * `reind` into them, and switch WSL-only mode. Elsewhere (`phone`, `web`,
 * macOS/Linux desktop where `available` is false, or demo mode) the bridge is
 * `null` or reports `available: false`.
 */

import { isDemoMode } from "@/features/demo/demoMode";
import { MOCK_ALLOWED, readBootConfig } from "@/lib/client/config";
import { secretShell } from "@/lib/platform/secrets";
import { listenOnShell, tauriInternals } from "@/lib/platform/tauri";

export type DistroInstallState =
  | "not_installed"
  | "installing"
  | "running"
  | "stopped"
  | "update_available"
  | "failed";

export type WslDistroStatus = {
  name: string;
  isDefault: boolean;
  running: boolean;
  wslVersion: number;
  state: DistroInstallState;
  installedVersion?: string;
  port?: number;
  systemd: boolean;
  error?: string;
  wsUrl?: string;
  token?: string;
  journalId?: string;
};

export type WslFallbackNotice =
  | { kind: "wsl_unavailable" }
  | { kind: "no_distros" }
  | { kind: "distro_missing"; distro: string }
  | { kind: "start_failed"; distro: string; detail: string };

export type WslStatusSnapshot = {
  available: boolean;
  wslOnly: boolean;
  wslOnlyDistro: string | null;
  activePrimaryDistro: string | null;
  restartRequired: boolean;
  fallbackNotice: WslFallbackNotice | null;
  desktopVersion: string;
  distros: WslDistroStatus[];
};

export type WslShell = {
  state(): Promise<WslStatusSnapshot>;
  installAll(): Promise<WslStatusSnapshot>;
  installDistro(distro: string): Promise<WslStatusSnapshot>;
  updateAll(): Promise<WslStatusSnapshot>;
  setWslOnly(enabled: boolean, distro: string | null): Promise<WslStatusSnapshot>;
  relaunch(): Promise<void>;
  translatePath(distro: string, path: string): Promise<string>;
  dismissFallback(): Promise<WslStatusSnapshot>;
  onState(listener: (snapshot: WslStatusSnapshot) => void): () => void;
  /** Native OS drag-and-drop paths delivered by the Tauri window (`rein://native-drop`). */
  onNativeDrop?(listener: (paths: string[]) => void): () => void;
};

const EVENT_WSL_STATE = "rein://wsl-state";
const EVENT_NATIVE_DROP = "rein://native-drop";

let override: WslShell | null = null;

/** Tests and dev fixtures supply a fake WSL shell here. */
export function setWslShellForTests(shell: WslShell | null): void {
  override = shell;
}

/** Whether `?wsl=mock` or `?wsl=fallback` is active in a dev/mock build. */
export function wslDevFixtureMode(): "mock" | "fallback" | null {
  if (!MOCK_ALLOWED || typeof window === "undefined") return null;
  if (!readBootConfig().mock) return null;
  const param = new URLSearchParams(window.location.search).get("wsl");
  if (param === "mock" || param === "fallback") return param;
  return null;
}

/** The desktop WSL shell bridge, or `null` outside the desktop shell. */
export function wslShell(): WslShell | null {
  if (override) return override;
  if (isDemoMode()) return null;
  if (typeof window === "undefined" || secretShell() !== "desktop") return null;
  const shell = tauriInternals();
  if (!shell) return null;
  return {
    state: () => shell.invoke<WslStatusSnapshot>("wsl_state"),
    installAll: () => shell.invoke<WslStatusSnapshot>("wsl_install_all"),
    installDistro: (distro) => shell.invoke<WslStatusSnapshot>("wsl_install_distro", { distro }),
    updateAll: () => shell.invoke<WslStatusSnapshot>("wsl_update_all"),
    setWslOnly: (enabled, distro) =>
      shell.invoke<WslStatusSnapshot>("wsl_set_only", { enabled, distro }),
    relaunch: () => shell.invoke<void>("wsl_relaunch"),
    translatePath: (distro, path) => shell.invoke<string>("wsl_translate_path", { distro, path }),
    dismissFallback: () => shell.invoke<WslStatusSnapshot>("wsl_dismiss_fallback"),
    onState: (listener) => {
      let disposed = false;
      let unlisten: (() => void) | null = null;
      void listenOnShell<WslStatusSnapshot>(EVENT_WSL_STATE, listener).then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      });
      return () => {
        disposed = true;
        unlisten?.();
      };
    },
    onNativeDrop: (listener) => {
      let disposed = false;
      let unlisten: (() => void) | null = null;
      void listenOnShell<string[]>(EVENT_NATIVE_DROP, listener).then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      });
      return () => {
        disposed = true;
        unlisten?.();
      };
    },
  };
}
