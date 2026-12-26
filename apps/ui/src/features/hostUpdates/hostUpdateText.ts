/** The words for machine updates (ADR-095), in the active language. */

import { formatList, formatNumber, i18n } from "@/lib/i18n";

import { type HostRun, type RunFailure, type SkipReason, turnsContinue } from "./hostUpdateLogic";

export function skipText(reason: SkipReason): string {
  return i18n.t(`settings:hostUpdate.skip.${reason}`);
}

export function failureText(failure: RunFailure): string {
  const t = i18n.t.bind(i18n);
  switch (failure.kind) {
    case "unreachable":
      return t("settings:hostUpdate.failure.unreachable");
    case "didNotComeBack":
      return t("settings:hostUpdate.failure.didNotComeBack");
    case "stillOld":
      return t("settings:hostUpdate.failure.stillOld", { version: failure.version });
    case "cancelled":
      return t("settings:hostUpdate.failure.cancelled");
    case "daemon": {
      const inner = failure.failure;
      switch (inner.kind) {
        case "unavailable":
          return t("settings:hostUpdate.failure.unavailable");
        case "busy":
          return t("settings:hostUpdate.failure.busy");
        case "not_applied":
          return t("settings:hostUpdate.failure.notApplied", { version: inner.version });
        case "check_failed":
          return t("settings:hostUpdate.failure.checkFailed");
        case "download_failed":
          return t("settings:hostUpdate.failure.downloadFailed");
        case "install_failed":
          return t("settings:hostUpdate.failure.installFailed");
        case "not_prepared":
          return t("settings:hostUpdate.failure.notPrepared");
        case "active_turns":
          return t("settings:hostUpdate.failure.activeTurns");
        case "app_unresponsive":
          return t("settings:hostUpdate.failure.appUnresponsive");
      }
    }
  }
}

/** One line for a machine's run. */
export function runText(run: HostRun): string {
  const t = i18n.t.bind(i18n);
  switch (run.kind) {
    case "checking":
      return t("settings:hostUpdate.run.checking");
    case "downloading":
      return run.percent === null
        ? t("settings:hostUpdate.run.downloading")
        : t("settings:hostUpdate.run.downloadingPercent", {
            percent: formatNumber(run.percent / 100, { style: "percent" }),
          });
    case "installing":
      return t("settings:hostUpdate.run.installing", { version: run.version });
    case "restarting":
      return t("settings:hostUpdate.run.restarting");
    case "updated":
      return t("settings:hostUpdate.run.updated", { version: run.version });
    case "upToDate":
      return t("settings:hostUpdate.run.upToDate");
    case "failed":
      return t("settings:hostUpdate.run.failed", { reason: failureText(run.failure) });
  }
}

/** The body of the "stop running work?" question. */
export function confirmText(
  machines: ReadonlyArray<{
    name: string;
    running: number | null;
    terminals?: number;
    continues?: boolean;
  }>,
): string {
  const t = i18n.t.bind(i18n);
  const names = machines.map(({ name, running, terminals = 0 }) => {
    if (running === null) return t("settings:hostUpdate.confirmMachineUnknown", { name });
    if (terminals === 0) return t("settings:hostUpdate.confirmMachine", { name, count: running });
    const open = t("settings:hostUpdate.confirmTerminals", { count: terminals });
    return running === 0
      ? t("settings:hostUpdate.confirmMachineTerminals", { name, terminals: open })
      : t("settings:hostUpdate.confirmMachineBoth", { name, count: running, terminals: open });
  });
  return t(
    turnsContinue(machines)
      ? "settings:hostUpdate.confirmBodyContinue"
      : machines.some((machine) => machine.terminals)
        ? "settings:hostUpdate.confirmBodyTerminals"
        : "settings:hostUpdate.confirmBody",
    { machines: formatList(names, "conjunction", "long") },
  );
}

/** The update question's title: stop running work, or just restart (ADR-117). */
export function confirmTitle(machines: ReadonlyArray<{ continues?: boolean }>): string {
  return i18n.t(
    turnsContinue(machines)
      ? "settings:hostUpdate.confirmTitleContinue"
      : "settings:hostUpdate.confirmTitle",
  );
}
