/**
 * The desktop shell's updater, as the view sees it.
 *
 * Checking, the background download, stopping the daemon, installing and the
 * relaunch all live in the Tauri shell (`apps/desktop/src-tauri/src/updates.rs`);
 * this module is only the typed doorway to it. The shell sends its whole state
 * in one `rein://update-state` event. Web and mobile have no shell updater, so
 * `appUpdateBridge()` returns `null` there and nothing renders (mobile updates
 * arrive through the stores).
 *
 * Screenshots and manual checks can use a stand-in with `?mock=1&appupdate=1`
 * in development builds (`appUpdateFixture.ts`).
 */

import { MOCK_ALLOWED } from "@/lib/client/config";

import { secretShell } from "./secrets";

export type AppUpdateStatusKind =
  | "disabled"
  | "idle"
  | "checking"
  | "up-to-date"
  | "available"
  | "downloading"
  | "downloaded"
  | "error";

export type AppUpdateErrorContext = "check" | "download" | "install";

/** The shell's `UpdateStatus`, field for field. */
export type AppUpdateState = {
  /** Whether this build can update itself. */
  enabled: boolean;
  status: AppUpdateStatusKind;
  currentVersion: string;
  availableVersion: string | null;
  downloadedVersion: string | null;
  releaseNotes: string | null;
  /** 0–100 while downloading; null when the size is unknown. */
  downloadPercent: number | null;
  /** Milliseconds since the epoch. */
  checkedAt: number | null;
  /** The shell's own sentence, for logs; the view words errors by context. */
  message: string | null;
  errorContext: AppUpdateErrorContext | null;
  canRetry: boolean;
  autoCheck: boolean;
  /** An install of this version ran, but the app relaunched on the old one. */
  notAppliedVersion: string | null;
  /** The administrator who decides how this app updates, when one does. */
  managedBy?: string | null;
  /** That administrator also decides `autoCheck`. */
  autoCheckLocked?: boolean;
  /** The administrator's policy could not be read, so updates are off. */
  policyUnreadable?: boolean;
  /**
   * Goes up by one with every change in the shell. Events and command replies
   * can arrive out of order; the view keeps the highest it has seen.
   */
  revision: number;
};

export type AppUpdateBridge = {
  state(): Promise<AppUpdateState>;
  check(): Promise<AppUpdateState>;
  /** Retries a download that failed. */
  download(): Promise<AppUpdateState>;
  /**
   * Stops the daemon, installs and relaunches. Resolves only when the
   * install did not happen; the returned state says why.
   */
  install(expectedVersion?: string): Promise<AppUpdateState>;
  setAuto(enabled: boolean): Promise<AppUpdateState>;
  onState(listener: (state: AppUpdateState) => void): Promise<() => void>;
};

type TauriInternals = {
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
  transformCallback<T>(callback: (payload: T) => void, once?: boolean): number;
};

const EVENT_STATE = "rein://update-state";

function internals(): TauriInternals | null {
  if (typeof window === "undefined") return null;
  const candidate = (window as unknown as { __TAURI_INTERNALS__?: TauriInternals })
    .__TAURI_INTERNALS__;
  return typeof candidate?.invoke === "function" &&
    typeof candidate.transformCallback === "function"
    ? candidate
    : null;
}

function desktopBridge(shell: TauriInternals): AppUpdateBridge {
  return {
    state: () => shell.invoke<AppUpdateState>("app_update_state"),
    check: () => shell.invoke<AppUpdateState>("app_update_check"),
    download: () => shell.invoke<AppUpdateState>("app_update_download"),
    install: (expectedVersion) =>
      shell.invoke<AppUpdateState>("app_update_install", {
        expectedVersion: expectedVersion ?? null,
      }),
    setAuto: (enabled) => shell.invoke<AppUpdateState>("app_update_set_auto", { enabled }),
    onState: async (listener) => {
      const handler = shell.transformCallback<{ payload: AppUpdateState }>((message) =>
        listener(message.payload),
      );
      const eventId = await shell.invoke<number>("plugin:event|listen", {
        event: EVENT_STATE,
        target: { kind: "Any" },
        handler,
      });
      return () => {
        void shell
          .invoke("plugin:event|unlisten", { event: EVENT_STATE, eventId })
          .catch(() => undefined);
      };
    },
  };
}

/** Whether this page asked for the development stand-in. */
export function wantsUpdateFixture(): boolean {
  if (!MOCK_ALLOWED || typeof window === "undefined") return false;
  const params = new URLSearchParams(window.location.search);
  return params.get("mock") === "1" && params.get("appupdate") === "1";
}

/** The shell updater, or `null` on web and mobile. */
export async function appUpdateBridge(): Promise<AppUpdateBridge | null> {
  if (typeof window === "undefined") return null;
  if (wantsUpdateFixture()) {
    const { fixtureBridge } = await import("./appUpdateFixture");
    return fixtureBridge();
  }
  if (secretShell() !== "desktop") return null;
  const shell = internals();
  return shell ? desktopBridge(shell) : null;
}

/** Which shell this page runs in, for the "how updates arrive" note. */
export function updateShell(): "desktop" | "mobile" | "web" {
  return secretShell();
}
