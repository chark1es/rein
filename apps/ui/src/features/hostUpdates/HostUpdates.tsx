/**
 * Updating other machines in Settings (ADR-095): the version cell of the
 * Machines table, "Update all", and the question before running work stops.
 */

import { useEffect, useMemo } from "react";
import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { harnessResultText } from "@/features/harnesses/harnessText";
import { useReachInputs } from "@/features/remote/machineReach";
import { useRemote } from "@/features/remote/remoteStore";
import { useAppUpdate } from "@/features/updates/appUpdateStore";
import type { MachineSummary } from "@/gen";
import { HARNESS_LABELS } from "@/lib/entities";
import { formatList } from "@/lib/i18n";
import { useApp } from "@/lib/store/appStore";
import { visibleInterval } from "@/lib/visibleInterval";
import {
  collectUpdateTargets,
  type FleetMachine,
  type HostRun,
  machineBehind,
  machineTarget,
  runActive,
  skipReason,
} from "./hostUpdateLogic";
import {
  answerConfirmation,
  dismissHarnessRun,
  dismissRun,
  fleet,
  getHostUpdates,
  probeMachines,
  probeSignature,
  resolveThisAppsMachine,
  restartAfterUpdateAll,
  targetVersion,
  updateAll,
  updateMachine,
  useHostUpdates,
} from "./hostUpdateStore";
import { confirmText, confirmTitle, runText, skipText } from "./hostUpdateText";

/**
 * The machines as the update logic sees them, kept in step with the relay's
 * list, the app's connection and the probes. A machine is probed when it
 * becomes reachable or changes connection, and again after a minute.
 */
export function useFleet(machines: MachineSummary[]): { list: FleetMachine[]; target: string } {
  const probes = useHostUpdates((state) => state.probes);
  const unreachable = useHostUpdates((state) => state.unreachable);
  const runs = useHostUpdates((state) => state.runs);
  const localMachine = useHostUpdates((state) => state.localMachine);
  const serverVersion = useApp((state) => state.serverVersion);
  const selfUpdate = useApp((state) => state.selfUpdate);
  const status = useApp((state) => state.connection.status);
  const appUpdate = useAppUpdate((view) => view.update);
  const activeId = useRemote((state) => state.activeMachineId);
  // A removal or Add back, a code compared, the account's links or devices:
  // the eligibility rule reads them too (`machineReach.ts`).
  const reach = useReachInputs();
  // biome-ignore lint/correctness/useExhaustiveDependencies: the store reads these; they only say when to read again.
  const list = useMemo(
    () => fleet(machines),
    [
      machines,
      reach,
      probes,
      unreachable,
      runs,
      localMachine,
      serverVersion,
      selfUpdate,
      status,
      activeId,
    ],
  );
  // biome-ignore lint/correctness/useExhaustiveDependencies: the target follows the app's own update state.
  const target = useMemo(() => targetVersion(), [appUpdate]);
  useEffect(() => {
    void resolveThisAppsMachine();
  }, []);
  // biome-ignore lint/correctness/useExhaustiveDependencies: these decide which machines a probe asks.
  const signature = useMemo(
    () => probeSignature(machines),
    [machines, activeId, localMachine, runs, reach],
  );
  useEffect(() => {
    if (signature === "") return;
    void probeMachines();
    // A probe goes stale after a minute; look again while the list is open
    // and on screen.
    return visibleInterval(() => void probeMachines(), 60_000);
  }, [signature]);
  return { list, target };
}

/** A run that ended without leaving anything to retry. */
function finishedRun(run: HostRun | undefined): boolean {
  return run !== undefined && (run.kind === "updated" || run.kind === "upToDate");
}

/** The Machines table's version cell: version, then an action or a reason. */
/**
 * A machine's version cell: its version, a run's progress, and the action
 * that fits (Update, Retry, Dismiss). `withAction={false}` leaves the action
 * out, for a phone card that shows it in the row's action line instead
 * (`HostVersionAction`).
 */
export function HostVersionCell({
  machine,
  target,
  withAction = true,
}: {
  machine: FleetMachine;
  target: string;
  withAction?: boolean;
}) {
  const probing = useHostUpdates((state) => state.probing[machine.machineId] === true);
  const run = useHostUpdates((state) => state.runs[machine.machineId]);
  const version = machine.probe?.version ?? null;
  const action = withAction ? <HostVersionAction machine={machine} target={target} /> : null;

  if (run && (runActive(run) || run.kind === "failed")) {
    return (
      <span className="q-host-ver">
        {version ? <span className="q-mono q-muted">{version}</span> : null}
        <span
          className={run.kind === "failed" ? "q-host-ver-st q-danger" : "q-host-ver-st"}
          role="status"
          aria-live="polite"
        >
          {runText(run)}
        </span>
        {action}
      </span>
    );
  }

  // A finished run says so beside the version, and never hides a later
  // Update: the target may have moved on since.
  const note =
    run && finishedRun(run) ? (
      <span className="q-host-ver-st q-muted" role="status" aria-live="polite">
        {runText(run)}
      </span>
    ) : null;

  if (version === null) {
    if (probing) return <Skeleton width={44} height={9} />;
    return note ?? <span className="q-muted">—</span>;
  }

  const behind = machineBehind(machine, target);
  const reason = behind ? skipReason(machine, target) : null;
  return (
    <span className="q-host-ver">
      <span className="q-mono q-muted">{version}</span>
      {note}
      {behind && reason !== null ? (
        <span className="q-host-ver-st q-muted">{skipText(reason)}</span>
      ) : (
        action
      )}
    </span>
  );
}

/** The button a machine's version offers now (Update, Retry or Dismiss), or nothing. */
export function HostVersionAction({ machine, target }: { machine: FleetMachine; target: string }) {
  const { t } = useTranslation("settings");
  const run = useHostUpdates((state) => state.runs[machine.machineId]);
  const version = machine.probe?.version ?? null;

  if (run && (runActive(run) || run.kind === "failed")) {
    if (run.kind !== "failed") return null;
    // Retry only what Update would offer now: a machine still behind with
    // nothing in the way. Otherwise the failure stays until it is dismissed.
    const retryable = machineBehind(machine, target) && skipReason(machine, target) === null;
    return retryable ? (
      <button
        type="button"
        className="q-btn secondary q-host-ver-btn"
        onClick={() => {
          dismissRun(machine.machineId);
          void updateMachine(machine.machineId);
        }}
      >
        {t("hostUpdate.run.retry")}
      </button>
    ) : (
      <button
        type="button"
        className="q-btn secondary q-host-ver-btn"
        onClick={() => dismissRun(machine.machineId)}
      >
        {t("hostUpdate.run.dismiss")}
      </button>
    );
  }

  if (version === null) return null;
  if (!machineBehind(machine, target) || skipReason(machine, target) !== null) return null;
  return (
    <button
      type="button"
      className="q-btn secondary q-host-ver-btn"
      aria-label={t("hostUpdate.updateLabel", { name: machine.name })}
      onClick={() => {
        dismissRun(machine.machineId);
        void updateMachine(machine.machineId);
      }}
    >
      {t("hostUpdate.update")}
    </button>
  );
}

/** "Update all", shown when at least one machine can be updated from here. */
export function UpdateAllButton({ list, target }: { list: FleetMachine[]; target: string }) {
  const { t } = useTranslation("settings");
  const batch = useHostUpdates((state) => state.batch);
  const { targets } = collectUpdateTargets(list, target);
  if (targets.length === 0 && !batch) return null;
  return (
    <button
      type="button"
      className="q-btn secondary"
      disabled={batch || targets.length === 0}
      onClick={() => void updateAll()}
    >
      {t("hostUpdate.updateAll")}
    </button>
  );
}

/**
 * After "Update all": each agent it did not update, on which machine and
 * why, and the machines it did not hear from in time (ADR-161). Shown on the
 * surface that started it until dismissed; View log is in Settings →
 * Harnesses, which keeps each run's log.
 */
/** What on this computer keeps Update all from restarting this app (ADR-161). */
const RESTART_BLOCK_TEXT = {
  installs: "hostUpdate.harnessRun.restartInstalls",
  unknown: "hostUpdate.harnessRun.restartUnknown",
  turns: "hostUpdate.harnessRun.restartTurns",
} as const;

export function HarnessRunNotice() {
  const { t } = useTranslation("settings");
  const run = useHostUpdates((state) => state.harnessRun);
  if (
    !run ||
    (run.problems.length === 0 &&
      run.unresolved.length === 0 &&
      run.stillRunning.length === 0 &&
      run.hostFailed.length === 0 &&
      !run.restartWaiting)
  ) {
    return null;
  }
  const thisMachine = t("hostUpdate.harnessRun.thisMachine");
  return (
    <div className="q-field q-field-sub" role="status">
      <div className="lab">
        <div className="t">{t("hostUpdate.harnessRun.title")}</div>
        {run.problems.map((problem) => (
          <div key={`${problem.machineId}:${problem.harness}`} className="s bad">
            {t("hostUpdate.harnessRun.problem", {
              harness: HARNESS_LABELS[problem.harness],
              machine: problem.name ?? thisMachine,
              why: harnessResultText(problem.result),
            })}
          </div>
        ))}
        {run.hostFailed.length > 0 ? (
          <div className="s bad">
            {t("hostUpdate.harnessRun.hostFailed", {
              machines: formatList(run.hostFailed.map((name) => name ?? thisMachine)),
            })}
          </div>
        ) : null}
        {run.unresolved.length > 0 ? (
          <div className="s">
            {t("hostUpdate.harnessRun.unresolved", {
              machines: formatList(run.unresolved.map((name) => name ?? thisMachine)),
            })}
          </div>
        ) : null}
        {run.stillRunning.length > 0 ? (
          <div className="s">
            {t("hostUpdate.harnessRun.stillRunning", {
              machines: formatList(run.stillRunning.map((name) => name ?? thisMachine)),
            })}
          </div>
        ) : null}
        {run.restartWaiting ? (
          <div className="s">{t("hostUpdate.harnessRun.restartWaiting")}</div>
        ) : null}
        {run.restartWaiting && run.restartBlock ? (
          <div className="s">{t(RESTART_BLOCK_TEXT[run.restartBlock])}</div>
        ) : null}
      </div>
      <div className="ctl">
        {run.restartWaiting ? (
          <button type="button" className="q-btn" onClick={() => void restartAfterUpdateAll()}>
            {t("hostUpdate.harnessRun.restart")}
          </button>
        ) : null}
        <button type="button" className="q-btn ghost" onClick={dismissHarnessRun}>
          {t("hostUpdate.harnessRun.dismiss")}
        </button>
      </div>
    </div>
  );
}

/**
 * Settings → About: how many other machines run an older rein, "Update all",
 * and each machine's progress while it runs. This app's own update stays in
 * the rows above and runs last.
 */
export function OtherMachinesField({ desktop }: { desktop: boolean }) {
  const machines = useRemote((state) => state.machines);
  // Signed out, or no machine on the account: nothing to update.
  if (machines.length === 0) return null;
  return <OtherMachines machines={machines} desktop={desktop} />;
}

function OtherMachines({ machines, desktop }: { machines: MachineSummary[]; desktop: boolean }) {
  const { t } = useTranslation("settings");
  const { list, target } = useFleet(machines);
  const runs = useHostUpdates((state) => state.runs);
  const probing = useHostUpdates((state) => Object.keys(state.probing).length > 0);
  const { targets, skipped } = collectUpdateTargets(list, target);
  // A machine removed on this device is not counted: nothing here updates it.
  const behindMachines = list.filter(
    (machine) => !machine.removed && machineBehind(machine, target),
  );
  const behind = behindMachines.length;
  // Each machine is held to its own newest release (ADR-138); one version
  // names them only when they share it.
  const versions = new Set(behindMachines.map((machine) => machineTarget(machine, target)));
  const running = list.filter((machine) => runs[machine.machineId] !== undefined);
  const summary =
    behind > 0
      ? versions.size === 1
        ? t("hostUpdate.behind", { count: behind, version: [...versions][0] })
        : t("hostUpdate.behindMixed", { count: behind })
      : probing
        ? null
        : t("hostUpdate.current", { version: target });
  return (
    <>
      <div className="q-field">
        <div className="lab">
          <div className="t">{t("hostUpdate.otherMachines")}</div>
          <div className="s">
            {summary === null ? (
              <LoadingState label={t("hostUpdate.checkingMachines")} inline>
                <Skeleton width={180} height={9} />
              </LoadingState>
            ) : (
              summary
            )}
            {desktop && targets.length > 0 ? ` ${t("hostUpdate.thisAppLast")}` : null}
          </div>
        </div>
        <div className="ctl">
          <UpdateAllButton list={list} target={target} />
        </div>
      </div>
      {running.map((machine) => (
        <div key={machine.machineId} className="q-field q-field-sub">
          <div className="lab">
            <div className="t">{machine.name}</div>
          </div>
          <div className="ctl">
            <HostVersionCell machine={machine} target={target} />
          </div>
        </div>
      ))}
      {running.length === 0
        ? skipped
            .filter(
              (entry) =>
                entry.reason !== "offline" &&
                entry.reason !== "turnedOff" &&
                entry.reason !== "removed",
            )
            .map((entry) => (
              <div key={entry.machineId} className="q-field q-field-sub">
                <div className="lab">
                  <div className="t">{entry.name}</div>
                </div>
                <div className="ctl">
                  <span className="q-muted">{skipText(entry.reason)}</span>
                </div>
              </div>
            ))
        : null}
      <HarnessRunNotice />
      <HostUpdateConfirm />
    </>
  );
}

/** Asks before restarting machines where turns run. Mount where updates start. */
export function HostUpdateConfirm() {
  const { t } = useTranslation("settings");
  const confirm = useHostUpdates((state) => state.confirm);
  return (
    <ConfirmDialog
      open={confirm !== null}
      title={confirm ? confirmTitle(confirm.machines) : t("hostUpdate.confirmTitle")}
      description={confirm ? confirmText(confirm.machines) : ""}
      confirmLabel={t("hostUpdate.confirmAction")}
      onOpenChange={(open) => {
        // The dialog reports the close before the confirm, so a "no" waits a
        // tick and stands only when nothing answered meanwhile.
        if (!open) {
          queueMicrotask(() => {
            if (getHostUpdates().confirm) answerConfirmation(false);
          });
        }
      }}
      onConfirm={() => answerConfirmation(true)}
    />
  );
}
