/**
 * Updating other machines in Settings (ADR-095): a machine's version,
 * "Update all", and the question before running work stops.
 */

import { useEffect, useMemo } from "react";
import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { Skeleton } from "@/components/ui/skeleton";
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

/**
 * A machine's version: the version, a run's progress, and the action that
 * fits (Update, Retry, Dismiss) or why there is none.
 */
export function HostVersionCell({ machine, target }: { machine: FleetMachine; target: string }) {
  const probing = useHostUpdates((state) => state.probing[machine.machineId] === true);
  const run = useHostUpdates((state) => state.runs[machine.machineId]);
  const version = machine.probe?.version ?? null;
  const action = <HostVersionAction machine={machine} target={target} />;

  if (run && (runActive(run) || run.kind === "failed")) {
    return (
      <span className="q-host-ver">
        {version ? <span className="q-num q-muted">{version}</span> : null}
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
      <span className="q-num q-muted">{version}</span>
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
function HostVersionAction({ machine, target }: { machine: FleetMachine; target: string }) {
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

/** The room of "Update all" while there is nothing to update, or nobody knows yet. */
export function UpdateAllRoom() {
  const { t } = useTranslation("settings");
  return (
    <span className="q-btn secondary invisible" aria-hidden>
      {t("hostUpdate.updateAll")}
    </span>
  );
}

/**
 * "Update all", shown when at least one machine can be updated from here. That is
 * known late: with `keepRoom` its place is there before it, so its heading and what
 * stands under it do not move (ADR-299).
 */
export function UpdateAllButton({
  list,
  target,
  keepRoom = false,
}: {
  list: FleetMachine[];
  target: string;
  keepRoom?: boolean;
}) {
  const { t } = useTranslation("settings");
  const batch = useHostUpdates((state) => state.batch);
  const { targets } = collectUpdateTargets(list, target);
  if (targets.length === 0 && !batch) return keepRoom ? <UpdateAllRoom /> : null;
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
  terminals: "hostUpdate.harnessRun.restartTerminals",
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
