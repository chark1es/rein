/**
 * Settings → General: which rein every computer runs, as a line from the
 * oldest to the newest with each computer's face standing on its version
 * (ADR-232), "Update all", and each computer's progress while it runs. This
 * app's own update stays in About and runs last.
 */
import "./fleetVersions.css";
import { FlagIcon } from "lucide-react";
import { useTranslation } from "react-i18next";
import { HostFace } from "@/components/agent/HostFace";
import { LoadingState, Skeleton } from "@/components/ui/skeleton";
import { keyForMachine } from "@/features/remote/machineStatus";
import { useRemote } from "@/features/remote/remoteStore";
import type { MachineSummary } from "@/gen";
import { machineSeed } from "@/lib/entities";
import { formatList } from "@/lib/i18n";
import { getState, useApp } from "@/lib/store/appStore";
import {
  HarnessRunNotice,
  HostUpdateConfirm,
  HostVersionCell,
  UpdateAllButton,
  useFleet,
} from "./HostUpdates";
import {
  aboutToAnswer,
  collectUpdateTargets,
  type FleetMachine,
  machineBehind,
  machineTarget,
  versionStops,
} from "./hostUpdateLogic";
import { useHostUpdates } from "./hostUpdateStore";
import { skipText } from "./hostUpdateText";

export function FleetVersions({ desktop }: { desktop: boolean }) {
  const machines = useRemote((state) => state.machines);
  // Signed out, or no machine on the account: nothing to compare.
  if (machines.length === 0) return null;
  return <Fleet machines={machines} desktop={desktop} />;
}

function Standing({ machine }: { machine: FleetMachine }) {
  const color = useApp(
    (state) => state.machines[keyForMachine(getState(), machine.machineId)]?.color ?? null,
  );
  return (
    <li>
      <HostFace
        seed={machineSeed(machine.machineId)}
        color={color}
        mood={machine.online || machine.hostedByThisApp ? "awake" : "asleep"}
      />
      <span className="q-host-name" title={machine.name}>
        {machine.name}
      </span>
    </li>
  );
}

function Fleet({ machines, desktop }: { machines: MachineSummary[]; desktop: boolean }) {
  const { t } = useTranslation("settings");
  const { list, target } = useFleet(machines);
  const runs = useHostUpdates((state) => state.runs);
  const probing = useHostUpdates((state) => state.probing);
  const probed = useHostUpdates((state) => state.probed);
  const { targets, skipped } = collectUpdateTargets(list, target);
  const waiting = aboutToAnswer(skipped, probing, probed);
  const checking = waiting.size > 0 || Object.keys(probing).length > 0;
  // A machine removed on this device is not counted: nothing here updates it.
  const behindMachines = list.filter(
    (machine) => !machine.removed && machineBehind(machine, target),
  );
  const behind = behindMachines.length;
  // Each machine is held to its own newest release (ADR-138); one version
  // names them only when they share it.
  const versions = new Set(behindMachines.map((machine) => machineTarget(machine, target)));
  const running = list.filter((machine) => runs[machine.machineId] !== undefined);
  const { stops, unheard: silent } = versionStops(list, target);
  const unheard = silent.filter((machine) => !waiting.has(machine.machineId));
  const summary =
    behind > 0
      ? versions.size === 1
        ? t("hostUpdate.behind", { count: behind, version: [...versions][0] })
        : t("hostUpdate.behindMixed", { count: behind })
      : checking
        ? null
        : t("hostUpdate.current", { version: target });
  const rest =
    running.length > 0
      ? []
      : skipped.filter((entry) => !QUIET.has(entry.reason) && !waiting.has(entry.machineId));
  return (
    <div className="q-group q-settings-visual">
      <div className="q-group-head">
        <h2>{t("hosts.machines")}</h2>
        <UpdateAllButton list={list} target={target} />
      </div>
      <div className="q-fv-frame">
        <p className="desc">
          {summary === null ? (
            <LoadingState label={t("hostUpdate.checkingMachines")} inline>
              <Skeleton width={180} height={9} />
            </LoadingState>
          ) : (
            summary
          )}
          {desktop && targets.length > 0 ? ` ${t("hostUpdate.thisAppLast")}` : null}
          {unheard.length > 0
            ? ` ${t("hostUpdate.unheard", {
                machines: formatList(unheard.map((machine) => machine.name)),
              })}`
            : null}
        </p>
        {stops.length > 0 ? (
          <ol className="q-fv q-settings-plot">
            {stops.map((stop) => (
              <li key={stop.to} data-newest={stop.newest || undefined}>
                {stop.machines.length === 0 ? (
                  <div className="goal">
                    <FlagIcon size={20} aria-hidden />
                  </div>
                ) : (
                  <ul>
                    {stop.machines.map((machine) => (
                      <Standing key={machine.machineId} machine={machine} />
                    ))}
                  </ul>
                )}
                <span className="v q-num">
                  {stop.from === stop.to
                    ? stop.to
                    : t("hostUpdate.range", { from: stop.from, to: stop.to })}
                </span>
              </li>
            ))}
          </ol>
        ) : null}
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
      {rest.map((entry) => (
        <div key={entry.machineId} className="q-field q-field-sub">
          <div className="lab">
            <div className="t">{entry.name}</div>
          </div>
          <div className="ctl">
            <span className="q-muted">{skipText(entry.reason)}</span>
          </div>
        </div>
      ))}
      <HarnessRunNotice />
      <HostUpdateConfirm />
    </div>
  );
}

/** Reasons that say nothing to do about the version; the map shows them. */
const QUIET: ReadonlySet<string> = new Set(["offline", "turnedOff", "removed"]);
