import { hostEnabled } from "@/lib/host-switch";
import { type AppState, connectedMachines, sliceFor } from "@/lib/store/appStore";
import { scopedHostId } from "@/lib/store/machines";

/**
 * The hosts a new thread can start on now, as the merged list names them:
 * each connected computer's own daemon host while it is online and not
 * switched off (`CreateThread` runs on the daemon's own host only).
 */
export function startableHosts(state: AppState): string[] {
  // Before any computer is in front, the store's own fields are the only one.
  const keys = state.focus === null ? [null] : connectedMachines(state);
  return keys.flatMap((machine) => {
    const slice = sliceFor(machine, state);
    const own = slice?.localHostId;
    const host = own ? slice.hosts[own] : undefined;
    if (!own || !host?.online || !hostEnabled(host)) return [];
    return [machine === null || machine === state.focus ? own : scopedHostId(machine, own)];
  });
}
