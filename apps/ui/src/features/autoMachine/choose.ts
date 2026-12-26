/**
 * The automatic choice of a computer, between the project's folders or a
 * draft's places. Only ever made when a draft is opened from its project or
 * the person asks for it: a draft that is open never moves by itself.
 */

import type { LoadLevel } from "@/gen";
import { sliceFor } from "@/lib/store/appStore";
import type { MachineKey } from "@/lib/store/machines";
import { getHostLoads } from "../hostLoad/hostLoadStore";
import { capacityOf } from "./capacityStore";
import { pickMachine } from "./pick";
import { autoMachineSettings, preferenceOf } from "./settings";

const RANK: Record<LoadLevel, number> = { none: 0, elevated: 1, severe: 2 };

/** The computer's worst warning now. */
export function warningOf(machine: MachineKey): LoadLevel {
  const load = getHostLoads()[machine];
  if (!load) return "none";
  return [load.memory, load.disk, load.cpu].reduce((worst, level) =>
    RANK[level] > RANK[worst] ? level : worst,
  );
}

/**
 * The entry on the computer with the most room, or `usual` (the choice made
 * without this, ADR-134) while the setting is off, no computer it may choose
 * is online, or nothing sets them apart. The first entry of a computer is
 * its most recently used folder there.
 */
export function chooseByRoom<T extends { machine: MachineKey }>(
  entries: readonly T[],
  usual: T | null,
  online: (machine: MachineKey) => boolean = (machine) =>
    sliceFor(machine)?.connection.status === "online",
): T | null {
  const settings = autoMachineSettings();
  if (!settings.automatic) return usual;
  // The usual computer first: it wins when room does not decide.
  const byMachine = new Map<MachineKey, T>();
  for (const entry of usual ? [usual, ...entries] : entries) {
    if (!byMachine.has(entry.machine)) byMachine.set(entry.machine, entry);
  }
  const allowed = [...byMachine.values()].filter(
    ({ machine }) => online(machine) && preferenceOf(settings, machine) !== "manual",
  );
  const picked = pickMachine(
    allowed.map(({ machine }) => ({
      machine,
      capacity: capacityOf(machine),
      warning: warningOf(machine),
      preferred: preferenceOf(settings, machine) === "prefer",
    })),
  );
  return picked === null ? usual : (byMachine.get(picked) ?? usual);
}
