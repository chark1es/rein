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
import { SwapText } from "@/components/common/SwapLabel";
import { LoadingAnnouncement, Skeleton } from "@/components/ui/skeleton";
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
  UpdateAllRoom,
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
import { targetVersion, useHostUpdates } from "./hostUpdateStore";
import { skipText } from "./hostUpdateText";

export function FleetVersions({ desktop }: { desktop: boolean }) {
  const machines = useRemote((state) => state.machines);
  // Signed in, and the account's first list is not in: it nearly always names one.
  const arriving = useRemote(
    (state) =>
      state.phase === "signed_in" &&
      state.machines.length === 0 &&
      state.lastSyncAt === null &&
      state.error === null,
  );
  if (arriving) return <FleetArriving desktop={desktop} />;
  // Signed out, or no machine on the account: nothing to compare.
  if (machines.length === 0) return null;
  return <Fleet machines={machines} desktop={desktop} />;
}

/** One row of faces is as tall whoever stands in it, so the group has its height already. */
function FleetArriving({ desktop }: { desktop: boolean }) {
  const { t } = useTranslation("settings");
  return (
    <div className="q-group q-settings-visual" aria-busy="true">
      <div className="q-group-head">
        <h2>{t("hosts.machines")}</h2>
        <UpdateAllRoom />
      </div>
      <div className="q-fv-frame">
        <Summary shown={null} count={1} target={targetVersion()} desktop={desktop} />
        <ol className="q-fv q-settings-plot" aria-hidden>
          <li data-unheard>
            <ul>
              <li>
                <Skeleton shape="circle" className="q-face" />
                <span className="q-host-name">{"\u00a0"}</span>
              </li>
            </ul>
            <span className="v q-num">
              <Skeleton width={36} height={9} />
            </span>
          </li>
        </ol>
      </div>
    </div>
  );
}

/**
 * What the versions come to, in the room of the longest thing it may say; `null`
 * while that is not known.
 */
function Summary({
  shown,
  count,
  target,
  desktop,
}: {
  shown: string | null;
  count: number;
  target: string;
  desktop: boolean;
}) {
  const { t } = useTranslation("settings");
  const behind = t("hostUpdate.behind", { count, version: target });
  const texts = [
    t("hostUpdate.current", { version: target }),
    desktop ? `${behind} ${t("hostUpdate.thisAppLast")}` : behind,
  ];
  return (
    <div className="desc">
      {shown === null ? <LoadingAnnouncement label={t("hostUpdate.checkingMachines")} /> : null}
      <SwapText texts={shown === null ? texts : [shown, ...texts]} on={shown === null ? null : 0} />
    </div>
  );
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
  // The machine in use answers through the app's own connection, not a probe.
  const active = useRemote((state) => state.activeMachineId);
  const connecting = useApp((state) => state.connection.status === "connecting");
  // A machine removed on this device is not counted: nothing here updates it.
  const behindMachines = list.filter(
    (machine) => !machine.removed && machineBehind(machine, target),
  );
  const behind = behindMachines.length;
  // Each machine is held to its own newest release (ADR-138); one version
  // names them only when they share it.
  const versions = new Set(behindMachines.map((machine) => machineTarget(machine, target)));
  const running = list.filter((machine) => runs[machine.machineId] !== undefined);
  const { stops, unheard } = versionStops(list, target);
  const asked = unheard.some(
    (machine) => waiting.has(machine.machineId) || (connecting && machine.machineId === active),
  );
  const checking = asked || waiting.size > 0 || Object.keys(probing).length > 0;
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
        <UpdateAllButton list={list} target={target} keepRoom />
      </div>
      <div className="q-fv-frame">
        <Summary
          shown={
            summary !== null && desktop && targets.length > 0
              ? `${summary} ${t("hostUpdate.thisAppLast")}`
              : summary
          }
          count={Math.max(behind, 1)}
          target={target}
          desktop={desktop}
        />
        {stops.length > 0 || unheard.length > 0 ? (
          <ol
            className="q-fv q-settings-plot"
            style={{
              gridTemplateColumns: columnWidths([
                ...(unheard.length > 0 ? [unheard.length] : []),
                ...stops.map((stop) => stop.machines.length),
              ]),
            }}
          >
            {/* Everyone stands here from the start: a version that comes in moves a
                face along the line, and nothing under it. */}
            {unheard.length > 0 ? (
              <li data-unheard>
                <ul>
                  {unheard.map((machine) => (
                    <Standing key={machine.machineId} machine={machine} />
                  ))}
                </ul>
                <span className="v q-num">
                  {asked ? <Skeleton width={36} height={9} /> : <span aria-hidden>—</span>}
                  <span className="sr-only">
                    {t("hostUpdate.unheard", {
                      machines: formatList(unheard.map((machine) => machine.name)),
                    })}
                  </span>
                </span>
              </li>
            ) : null}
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

/**
 * A column with more computers is wider, so up to four stand in one row on a phone
 * however their versions divide them: the chart is as tall before as after.
 */
function columnWidths(counts: readonly number[]): string {
  return counts.map((count) => `minmax(56px, ${Math.min(Math.max(count, 1), 4)}fr)`).join(" ");
}

/** Reasons that say nothing to do about the version; the map shows them. */
const QUIET: ReadonlySet<string> = new Set(["offline", "turnedOff", "removed"]);
