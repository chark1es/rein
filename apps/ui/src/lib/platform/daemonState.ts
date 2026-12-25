/**
 * The desktop shell's word on the local daemon (ADR-220).
 *
 * The shell starts `reind` again whenever it exits, except when the daemon
 * says starting it cannot help: its data was saved by a newer rein (an older
 * build was reinstalled), or its thread history is damaged (ADR-263; rein
 * leaves the file as it is). Then the shell stops trying and reports why, here,
 * through the `daemon_state` command (for a page that loads afterwards) and
 * the `rein://daemon-state` event. The view shows it as a toast that stays
 * until the daemon runs again. Web and mobile have no local daemon: nothing
 * happens there, and an older shell without the command is ignored.
 */

import { i18n } from "@/lib/i18n";
import { dismissToast, pushToast } from "@/lib/toast";

import { secretShell } from "./secrets";
import { listenOnShell, tauriInternals } from "./tauri";

/** Why the local daemon cannot run (the shell's `DaemonFailure`). */
export type DaemonFailure = "newer_data" | "damaged_data";

/** The shell's `DaemonStatePayload`, field for field. */
export type DaemonState = {
  failure: DaemonFailure | null;
  /** The data folder, when the person has to look in it. */
  folder?: string;
};

export const EVENT_DAEMON_STATE = "rein://daemon-state";

const TOAST_ID = "local-daemon-failure";

/** Shows or clears the notice for `state`. */
export function showDaemonState(state: DaemonState | null | undefined): void {
  if (state?.failure === "newer_data") {
    pushToast({
      id: TOAST_ID,
      variant: "error",
      title: i18n.t("shell:localDaemon.newerDataTitle"),
      description: i18n.t("shell:localDaemon.newerDataBody"),
      ttlMs: Number.POSITIVE_INFINITY,
    });
  } else if (state?.failure === "damaged_data") {
    pushToast({
      id: TOAST_ID,
      variant: "error",
      title: i18n.t("shell:localDaemon.damagedDataTitle"),
      description: state.folder
        ? i18n.t("shell:localDaemon.damagedDataBodyIn", { folder: state.folder })
        : i18n.t("shell:localDaemon.damagedDataBody"),
      ttlMs: Number.POSITIVE_INFINITY,
    });
  } else {
    dismissToast(TOAST_ID);
  }
}

/** Follows the shell's daemon state; returns a stop function. */
export function startDaemonStateNotice(): () => void {
  const shell = tauriInternals();
  if (!shell || secretShell() !== "desktop") return () => undefined;
  let stopped = false;
  let unlisten: (() => void) | null = null;
  void listenOnShell<DaemonState>(EVENT_DAEMON_STATE, (state) => {
    if (!stopped) showDaemonState(state);
  })
    .then((stop) => {
      if (stopped) stop();
      else unlisten = stop;
    })
    .catch(() => undefined);
  shell
    .invoke<DaemonState>("daemon_state")
    .then((state) => {
      if (!stopped && state.failure) showDaemonState(state);
    })
    // A shell from before ADR-220 has no such command.
    .catch(() => undefined);
  return () => {
    stopped = true;
    unlisten?.();
  };
}
