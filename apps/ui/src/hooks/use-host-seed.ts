import { useRemote } from "@/features/remote/remoteStore";
import type { HostSummary, MachineSummary } from "@/gen";
import { machineSeed } from "@/lib/entities";
import { mainHost } from "@/lib/host-switch";

/** Connect and the daemon assign different IDs. Match by kind and name
 * as for host switches, keeping the daemon's identity on ambiguous matches. */
export function hostSeed(host: HostSummary, machines: readonly MachineSummary[]) {
  if (!machines.length) return machineSeed(host.host_id);
  const wsl = host.platform.startsWith("wsl:");
  let match: string | undefined;
  for (const machine of machines) {
    for (const item of machine.hosts) {
      if ((item.kind === "wsl") !== wsl || item.name !== host.name) continue;
      if (match !== undefined) return machineSeed(host.host_id);
      match = mainHost(machine)?.id === item.id ? machine.id : item.id;
    }
  }
  return machineSeed(match ?? host.host_id);
}

export function useHostSeed(host: HostSummary | undefined, fallback: string) {
  return useRemote((state) => (host ? hostSeed(host, state.machines) : machineSeed(fallback)));
}
