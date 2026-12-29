import { describe, expect, it } from "vitest";
import type { ConnectDevice } from "@/gen";
import {
  accountDeviceCount,
  computerOfRow,
  entryHolds,
  entryLastSeen,
  groupDevices,
  removedWith,
} from "./deviceGroups";

function device(id: string, kind: ConnectDevice["kind"], extra: Partial<ConnectDevice> = {}) {
  return {
    id,
    kind,
    name: id,
    machine_id: null,
    proof_public_key: `key-${id}`,
    noise_static_public_key: null,
    platform: "windows",
    created_at: new Date(0).toISOString(),
    last_seen: null,
    revoked_at: null,
    scopes: [],
    ...extra,
  } satisfies ConnectDevice;
}

// One PC: the daemon it signed in (ADR-096) and the desktop app on it.
const daemon = device("daemon", "daemon", {
  name: "STUDIO-PC",
  machine_id: "machine-1",
  last_seen: "2026-12-08T03:00:00Z",
});
const app = device("app", "desktop", {
  name: "STUDIO-PC",
  host_machine_id: "machine-1",
  last_seen: "2026-12-08T04:11:48.5Z",
});
const phone = device("phone", "mobile", { name: "Pixel 9", platform: "android" });

describe("the account's devices, one entry per computer (ADR-100)", () => {
  it("folds the desktop app into the computer it runs on", () => {
    const entries = groupDevices([app, daemon, phone]);
    expect(entries.map((entry) => entry.device.id)).toEqual(["daemon", "phone"]);
    expect(entries[0]?.apps.map((candidate) => candidate.id)).toEqual(["app"]);
    expect(accountDeviceCount([app, daemon, phone], [])).toBe(2);
  });

  it("groups the app under the current daemon even if an old install is listed last", () => {
    const old = { ...daemon, id: "old" };
    const machines = [{ id: "machine-1", daemon_device_id: daemon.id }];
    expect(groupDevices([daemon, app, old], machines)).toEqual([
      { device: daemon, apps: [app] },
      { device: old, apps: [] },
    ]);
  });

  it("counts a desktop separately until the replacement daemon appears", () => {
    const machines = [{ id: "machine-1", daemon_device_id: "new" }];
    expect(accountDeviceCount([daemon, app], machines)).toBe(2);
    expect(groupDevices([daemon, app], machines).map((entry) => entry.device.id)).toEqual([
      "daemon",
      "app",
    ]);
  });

  it("keeps an app whose computer isn't listed, and leaves revoked devices out", () => {
    const revokedDaemon = { ...daemon, revoked_at: "2026-12-08T05:00:00Z" };
    const entries = groupDevices([revokedDaemon, app, phone]);
    expect(entries.map((entry) => entry.device.id)).toEqual(["app", "phone"]);
    // An app from an older relay names no computer and stays its own entry.
    const older = device("older", "desktop");
    expect(groupDevices([daemon, older]).map((entry) => entry.apps.length)).toEqual([0, 0]);
  });

  it("knows this device inside a computer's entry, and when it was last seen", () => {
    const [computer] = groupDevices([daemon, app]);
    if (!computer) throw new Error("no entry");
    expect(entryHolds(computer, "app")).toBe(true);
    expect(entryHolds(computer, "daemon")).toBe(true);
    expect(entryHolds(computer, "phone")).toBe(false);
    expect(entryHolds(computer, null)).toBe(false);
    expect(entryLastSeen(computer)).toBe("2026-12-08T04:11:48.5Z");
  });

  it("removes the app with its computer, never a computer with its app", () => {
    const all = [daemon, app, phone];
    expect([...removedWith(all, "daemon")].sort()).toEqual(["app", "daemon"]);
    expect([...removedWith(all, "app")]).toEqual(["app"]);
    expect([...removedWith(all, "phone")]).toEqual(["phone"]);
  });
});

describe("which daemon row is its computer (ADR-141)", () => {
  it("is the row the machine names as its current daemon, never an old install's", () => {
    const old = device("daemon-old", "daemon", { machine_id: "machine-1" });
    const machines = [{ id: "machine-1", daemon_device_id: "daemon" }];
    expect(computerOfRow(daemon, machines)).toBe("machine-1");
    expect(computerOfRow(old, machines)).toBeNull();
    // Not a daemon, a machine not in the list, or one with no daemon yet.
    expect(computerOfRow(app, machines)).toBeNull();
    expect(computerOfRow(daemon, [])).toBeNull();
    expect(computerOfRow(daemon, [{ id: "machine-1", daemon_device_id: null }])).toBeNull();
  });
});
