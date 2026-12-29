/**
 * The account's devices as a person counts them: one entry per computer
 * (ADR-100).
 *
 * Signing in on a desktop also signs its computer in (ADR-096), so
 * rein-connect holds two credentials for one PC: the desktop app's and the
 * daemon's. The relay marks the app with the computer it runs on
 * (`host_machine_id`), and the list folds the app into that computer's
 * entry. Removing the computer removes both (the relay does that); signing
 * the app out leaves the computer reachable, as ADR-096 says.
 */

import type { ConnectDevice, MachineSummary } from "@/gen";

/** One entry in the account's device list. */
export type DeviceEntry = {
  /** The device the row stands for: the computer's daemon, or the device. */
  device: ConnectDevice;
  /** The rein desktop apps running on this computer, folded into its row. */
  apps: ConnectDevice[];
};

/**
 * Groups live devices into entries: each computer's daemon takes the
 * desktop apps that run on it. A desktop app whose computer is not in the
 * list (revoked, or signed in elsewhere) stays an entry of its own. Order
 * follows the first device of each entry.
 */
export function groupDevices(
  devices: readonly ConnectDevice[],
  machines: readonly Pick<MachineSummary, "id" | "daemon_device_id">[] = [],
): DeviceEntry[] {
  const live = devices.filter((device) => !device.revoked_at);
  const computers = new Map<string, ConnectDevice>();
  for (const device of live) {
    if (device.kind !== "daemon" || !device.machine_id) continue;
    const owner = machines.find((machine) => machine.id === device.machine_id);
    if (!owner || owner.daemon_device_id === device.id) computers.set(device.machine_id, device);
  }
  const entries = new Map<string, DeviceEntry>();
  const order: string[] = [];
  const entryFor = (device: ConnectDevice): DeviceEntry => {
    let entry = entries.get(device.id);
    if (!entry) {
      entry = { device, apps: [] };
      entries.set(device.id, entry);
      order.push(device.id);
    }
    return entry;
  };
  for (const device of live) {
    const host =
      device.kind === "desktop" && device.host_machine_id
        ? computers.get(device.host_machine_id)
        : undefined;
    if (host) {
      entryFor(host).apps.push(device);
    } else {
      entryFor(device);
    }
  }
  return order.map((id) => entries.get(id) as DeviceEntry);
}

/** How many devices the account has, a computer with its app counted once. */
export function accountDeviceCount(
  devices: readonly ConnectDevice[],
  machines: readonly Pick<MachineSummary, "id" | "daemon_device_id">[],
): number {
  return groupDevices(devices, machines).length;
}

/** Whether `deviceId` is this entry's device or one of its apps. */
export function entryHolds(entry: DeviceEntry, deviceId: string | null | undefined): boolean {
  if (!deviceId) return false;
  return entry.device.id === deviceId || entry.apps.some((app) => app.id === deviceId);
}

/**
 * The devices that leave the list when `id` is removed: the device, and
 * when it is a computer, the desktop apps on it (the relay revokes them in
 * the same step).
 */
export function removedWith(
  devices: readonly ConnectDevice[],
  id: string,
  machines: readonly MachineSummary[] = [],
): Set<string> {
  const target = devices.find((device) => device.id === id);
  if (target?.kind !== "daemon" || !target.machine_id) return new Set([id]);
  const machine = machines.find((entry) => entry.id === target.machine_id);
  // Removing an old install leaves the new daemon and its apps alone.
  if (machine && machine.daemon_device_id !== id) return new Set([id]);
  return devicesOnMachine(devices, target.machine_id, id);
}

/** The current daemon, if any, and the desktop apps that leave with it. */
export function devicesOnMachine(
  devices: readonly ConnectDevice[],
  machineId: string,
  daemonId: string | null,
): Set<string> {
  const removed = new Set<string>();
  if (daemonId) removed.add(daemonId);
  for (const device of devices) {
    if (device.kind === "desktop" && device.host_machine_id === machineId) removed.add(device.id);
  }
  return removed;
}

/** The most recent time any device of the entry was seen. */
export function entryLastSeen(entry: DeviceEntry): string | null {
  let latest: string | null = null;
  for (const device of [entry.device, ...entry.apps]) {
    if (!device.last_seen) continue;
    if (latest === null || Date.parse(device.last_seen) > Date.parse(latest)) {
      latest = device.last_seen;
    }
  }
  return latest;
}

/**
 * The computer a daemon's row stands for, when that daemon is the
 * computer's current one (ADR-141): the machine's `daemon_device_id` is the
 * row's id. A reinstall leaves the old daemon's row with the same machine id
 * until it is removed; that row is an ordinary device, and renaming it must
 * not rename the computer that took its place. `null` for every other row.
 */
export function computerOfRow(
  device: Pick<ConnectDevice, "id" | "kind" | "machine_id">,
  machines: readonly Pick<MachineSummary, "id" | "daemon_device_id">[],
): string | null {
  const machineId = device.machine_id;
  if (device.kind !== "daemon" || !machineId) return null;
  return machines.some(
    (machine) => machine.id === machineId && machine.daemon_device_id === device.id,
  )
    ? machineId
    : null;
}
