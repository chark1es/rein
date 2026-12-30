import { useEffect } from "react";

import { useLatest } from "@/hooks/use-latest";
import { clientFor, getClient, onClientChange, onMachineReady } from "@/lib/store/appStore";
import { LOCAL_MACHINE, type MachineKey } from "@/lib/store/machines";

import { onWorkspaceUpdate, type WorkspaceUpdate } from "./workspaceUpdates";

/**
 * Hears what `machine` (null: the one in front) says about `workspace` for as
 * long as it is connected, through whichever client it has by then.
 *
 * `onMissed` follows a new handshake: nothing is said twice, so what was read
 * before the connection dropped may be old. A daemon that sends no updates
 * (`hello.workspace_updates`) calls neither.
 */
export function useWorkspaceUpdates(
  machine: MachineKey | null,
  workspace: string,
  enabled: boolean,
  onUpdate: (update: WorkspaceUpdate) => void,
  onMissed: () => void,
): void {
  const latest = useLatest({ onUpdate, onMissed });
  useEffect(() => {
    if (!enabled || !workspace) return;
    const current = () => (machine === null ? getClient() : clientFor(machine));
    let bound: object | null = null;
    let release: (() => void) | null = null;
    const bind = () => {
      const client = current();
      if (client === bound) return;
      release?.();
      bound = client;
      release = client
        ? onWorkspaceUpdate(client, workspace, (update) => latest.current.onUpdate(update))
        : null;
    };
    bind();
    const offClient = onClientChange(bind);
    const offReady = onMachineReady((key) => {
      if (machine !== null && key !== machine) return;
      if (machine === null && key !== LOCAL_MACHINE) return;
      bind();
      if (current()?.workspaceUpdatesSupported) latest.current.onMissed();
    });
    return () => {
      offClient();
      offReady();
      release?.();
    };
  }, [machine, workspace, enabled]);
}
