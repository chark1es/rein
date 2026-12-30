import type { MachineSummary } from "@/gen";
import { mainHost } from "@/lib/host-switch";

/**
 * The host id a computer on the account has, online or not. Connect has ids of
 * its own, so it is made from the name as the daemon does (`host_id_for`), and
 * from the computer's own name while it lists no host (`primary_host`).
 */
export function accountHost(machine: MachineSummary): string {
  const main = mainHost(machine);
  const slug = (name: string) =>
    name
      .replace(/[^A-Za-z0-9]+/g, "_")
      .replace(/^_|_$/g, "")
      .toLowerCase();
  return main?.kind === "wsl"
    ? `host_wsl_${slug(main.distro ?? main.name)}`
    : `host_${slug(main?.name ?? machine.name)}`;
}
