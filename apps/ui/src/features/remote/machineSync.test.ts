import { describe, expect, it } from "vitest";
import type { MachineSummary } from "@/gen";
import { machinePresence } from "@/lib/store/machines";
import { trustWithdrawn } from "./machineReach";
import { frontMachineGone, type WantedInput, wantedAccountMachines } from "./machineSync";

function machine(id: string, patch: Partial<MachineSummary> = {}): MachineSummary {
  return {
    id,
    name: id,
    online: true,
    last_seen: null,
    daemon_device_id: `daemon-${id}`,
    hosts: [{ id: `host-${id}`, name: id, kind: "host", distro: null, enabled: true }],
    addresses: [],
    account_trusted: true,
    ...patch,
  } as MachineSummary;
}

function input(patch: Partial<WantedInput> = {}): WantedInput {
  return {
    signedIn: true,
    machines: [],
    deviceId: "device-phone",
    verified: null,
    link: () => "linked",
    keyOf: (id) => `key-${id}`,
    removed: new Set(),
    ownMachineId: null,
    ...patch,
  };
}

const ids = (machines: MachineSummary[]) => machines.map((entry) => entry.id);

describe("which computers stay connected (ADR-115)", () => {
  it("connects every enabled computer the account vouches for", () => {
    const machines = [machine("atlas"), machine("orion")];
    expect(ids(wantedAccountMachines(input({ machines })))).toEqual(["atlas", "orion"]);
  });

  it("connects none while signed out", () => {
    expect(wantedAccountMachines(input({ signedIn: false, machines: [machine("atlas")] }))).toEqual(
      [],
    );
  });

  it("leaves out a computer whose main host is switched off for the account (ADR-057)", () => {
    const off = machine("orion", {
      hosts: [{ id: "host-orion", name: "orion", kind: "host", distro: null, enabled: false }],
    });
    expect(ids(wantedAccountMachines(input({ machines: [machine("atlas"), off] })))).toEqual([
      "atlas",
    ]);
  });

  it("lists a computer once when it is also added over SSH (ADR-142)", () => {
    const machines = [machine("atlas"), machine("orion")];
    expect(ids(wantedAccountMachines(input({ machines, overSsh: new Set(["orion"]) })))).toEqual([
      "atlas",
    ]);
  });

  it("lists a computer once when it is already reached directly over WSL loopback (ADR-179)", () => {
    const machines = [machine("atlas"), machine("wsl-debian")];
    expect(
      ids(wantedAccountMachines(input({ machines, overWsl: new Set(["wsl-debian"]) }))),
    ).toEqual(["atlas"]);
  });

  it("leaves out a computer removed on this device", () => {
    const machines = [machine("atlas"), machine("orion")];
    expect(ids(wantedAccountMachines(input({ machines, removed: new Set(["orion"]) })))).toEqual([
      "atlas",
    ]);
  });

  it("never reaches the desktop's own daemon a second time through the account", () => {
    const machines = [machine("desk"), machine("orion")];
    expect(ids(wantedAccountMachines(input({ machines, ownMachineId: "desk" })))).toEqual([
      "orion",
    ]);
  });

  it("needs the account's word or a compared code, and a link", () => {
    const untrusted = machine("orion", { account_trusted: false });
    // Not vouched for and never compared: left for Settings → Hosts.
    expect(wantedAccountMachines(input({ machines: [untrusted] }))).toEqual([]);
    // Its code was compared for the key it publishes now.
    const verified = { deviceId: "device-phone", machines: { orion: "key-orion" } };
    expect(ids(wantedAccountMachines(input({ machines: [untrusted], verified })))).toEqual([
      "orion",
    ]);
    // Compared for an older key: not any more.
    const stale = { deviceId: "device-phone", machines: { orion: "key-old" } };
    expect(wantedAccountMachines(input({ machines: [untrusted], verified: stale }))).toEqual([]);
    // rein-connect would refuse the session.
    expect(
      wantedAccountMachines(input({ machines: [machine("atlas")], link: () => "unlinked" })),
    ).toEqual([]);
    // No daemon key published: nothing to dial.
    expect(
      wantedAccountMachines(input({ machines: [machine("atlas")], keyOf: () => null })),
    ).toEqual([]);
  });

  it("keeps the computer in front until the account says it went", () => {
    const base = {
      machineId: "orion",
      signedIn: true,
      machinesRead: true,
      machines: [machine("orion")],
      removed: new Set<string>(),
      ownMachineId: null,
      localConnected: true,
    };
    expect(frontMachineGone(base)).toBe(false);
    // Before the first read nothing is decided.
    expect(frontMachineGone({ ...base, machinesRead: false, machines: [] })).toBe(false);
    expect(frontMachineGone({ ...base, machines: [] })).toBe(true);
    expect(frontMachineGone({ ...base, removed: new Set(["orion"]) })).toBe(true);
    // The desktop's own daemon is connected directly already.
    expect(frontMachineGone({ ...base, ownMachineId: "orion" })).toBe(true);
    expect(frontMachineGone({ ...base, ownMachineId: "orion", localConnected: false })).toBe(false);
  });
});

describe("a computer in front whose trust the account takes back (ADR-297)", () => {
  const untrusted = machine("orion", { account_trusted: false });
  const compared = (key: string) => ({ deviceId: "device-phone", machines: { orion: key } });
  const gone = (patch: Partial<WantedInput>, subject = untrusted) =>
    frontMachineGone({
      machineId: "orion",
      signedIn: true,
      machinesRead: true,
      machines: [subject],
      removed: new Set(),
      ownMachineId: null,
      localConnected: true,
      distrusted: (candidate) => trustWithdrawn(input(patch), candidate),
    });

  it("goes when it is unlinked, or publishes a key nobody compared", () => {
    expect(gone({ link: () => "unlinked" }, machine("orion"))).toBe(true);
    expect(gone({ verified: compared("key-old") })).toBe(true);
    // Compared for this key, or vouched for by the account.
    expect(gone({ verified: compared("key-orion") })).toBe(false);
    expect(gone({ verified: compared("key-old") }, machine("orion"))).toBe(false);
  });

  it("stays while the answer says nothing about it", () => {
    expect(gone({ verified: null })).toBe(false);
    expect(gone({ verified: compared("key-orion"), link: () => "unknown" })).toBe(false);
    expect(gone({ verified: compared("key-old"), keyOf: () => null })).toBe(false);
  });
});

describe("a computer that is often offline (T3's rule)", () => {
  it("is asleep, not offline, while another computer is up", () => {
    expect(machinePresence("offline", false, true)).toBe("asleep");
    expect(machinePresence("connecting", false, true)).toBe("asleep");
    expect(machinePresence("degraded", false, true)).toBe("asleep");
    expect(machinePresence("degraded", true, true)).toBe("connecting");
  });

  it("is offline when nothing else is up, or when it is usually on", () => {
    expect(machinePresence("offline", false, false)).toBe("offline");
    expect(machinePresence("offline", true, true)).toBe("offline");
    expect(machinePresence("offline", null, true)).toBe("offline");
    expect(machinePresence("online", false, true)).toBe("online");
  });
});
