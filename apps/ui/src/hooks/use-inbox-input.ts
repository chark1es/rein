import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import type { MachineColor, ThreadSummary } from "@/gen";
import { i18n } from "@/lib/i18n";
import type { InboxInput } from "@/lib/inbox";
import { useApp } from "@/lib/store/appStore";
import {
  LOCAL_MACHINE,
  type MachineKey,
  machineIdOf,
  machineOfRow,
  mergedRows,
} from "@/lib/store/machines";

/**
 * What `inboxForState` reads, selected field by field so the list is rebuilt
 * only when one of them changes, not on every store update (ADR-114). Every
 * connected computer's threads are in it (ADR-115): the computer in front's
 * under their own ids, the others' under scoped ids.
 */
export function useInboxInput(): InboxInput {
  // The merged rows, not `elsewhere`: another computer's slice changes with
  // every event its open threads stream, its thread list does not, and
  // `mergedRows` keeps its answer while every list and host map is the same.
  const merged = useApp(mergedRows);
  const dropOverlay = useApp((state) => state.dropOverlay);
  const query = useApp((state) => state.ui.query);
  const filter = useApp((state) => state.ui.filter);
  return useMemo(
    () => ({ threads: merged.threads, dropOverlay, hosts: merged.hosts, ui: { query, filter } }),
    [merged, dropOverlay, query, filter],
  );
}

/** A row's computer, as line two names it. */
export type RowMachine = {
  key: MachineKey;
  name: string;
  /** Its rein-connect machine id, for its face: the same one Settings → Hosts shows. */
  seed: string;
  /** Its daemon's own host name, which a renamed computer no longer shows (ADR-141). */
  hostName?: string | null;
  /** Its colour (ADR-150), when it has one. */
  color?: MachineColor | null;
};

/**
 * Names each row's computer while more than one is connected (ADR-115); with
 * one, rows name none, as before.
 */
export function useRowMachine(): (thread: ThreadSummary) => RowMachine | null {
  const focus = useApp((state) => state.focus);
  const machines = useApp((state) => state.machines);
  const count = useApp((state) => Object.keys(state.elsewhere).length + (state.focus ? 1 : 0));
  // This device's own daemon wears its account machine's face.
  const own = useApp((state) =>
    state.focus === LOCAL_MACHINE
      ? state.daemonMachineId
      : (state.elsewhere[LOCAL_MACHINE]?.daemonMachineId ?? null),
  );
  // "This computer" is said in the app's language.
  const language = useTranslation().i18n.language;
  // biome-ignore lint/correctness/useExhaustiveDependencies: language re-words "This computer"
  return useMemo(() => {
    // One object per computer, kept while nothing it shows changes: a
    // memoised row compares it by identity (ADR-114).
    const known = new Map<MachineKey, RowMachine>();
    return (thread: ThreadSummary) => {
      if (count < 2) return null;
      const key = machineOfRow(thread.thread_id, focus);
      if (key === null) return null;
      let machine = known.get(key);
      if (!machine) {
        machine = {
          key,
          name: machineName(key, machines[key]?.name),
          seed: machineIdOf(key) ?? own ?? key,
          hostName: machines[key]?.hostName ?? null,
          color: machines[key]?.color ?? null,
        };
        known.set(key, machine);
      }
      return machine;
    };
  }, [count, focus, machines, own, language]);
}

/** A computer's name: Connect's, the daemon's own host name, or "This computer". */
export function machineName(key: MachineKey, name: string | undefined): string {
  if (name) return name;
  return key === LOCAL_MACHINE ? i18n.t("sidebar:machines.thisComputer") : key;
}
