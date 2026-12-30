// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from "vitest";

import { type ActiveRemote, clearActiveRemote, writeActiveRemote } from "./active";
import {
  clearSavedMachines,
  forgetSavedMachine,
  type SavedMachine,
  savedMachines,
  saveMachines,
} from "./savedMachines";
import { noteMachineSwitch, resetSwitchGate } from "./switchGate";

const OWNER = { userId: "u_1", deviceId: "d_phone", connectUrl: "https://connect.example" };
const CHECKS = { removed: new Set<string>(), verified: null };

function saved(id: string, accountTrusted = true): SavedMachine {
  const descriptor: ActiveRemote = {
    connectUrl: OWNER.connectUrl,
    machineId: id,
    machineName: `${id} name`,
    daemonNoiseKey: `key-${id}`,
    addresses: ["100.101.5.4:47800"],
    online: true,
    relay: true,
  };
  return { descriptor, accountTrusted };
}

const ids = (machines: SavedMachine[]) => machines.map(({ descriptor }) => descriptor.machineId);

beforeEach(() => {
  window.localStorage.clear();
  clearActiveRemote();
  resetSwitchGate();
});

describe("the computers kept for the next launch (ADR-297)", () => {
  it("gives back what the last account read kept", () => {
    saveMachines(OWNER, [saved("atlas"), saved("orion")]);
    expect(savedMachines(OWNER, CHECKS)).toEqual([saved("atlas"), saved("orion")]);
  });

  it("belongs to one account, device and rein-connect, and goes with any other", () => {
    for (const other of [
      { ...OWNER, userId: "u_2" },
      { ...OWNER, deviceId: "d_new" },
      { ...OWNER, connectUrl: "https://elsewhere.example" },
    ]) {
      saveMachines(OWNER, [saved("atlas")]);
      expect(savedMachines(other, CHECKS)).toEqual([]);
      expect(savedMachines(OWNER, CHECKS)).toEqual([]);
    }
  });

  it("leaves out one removed here, or last seen switched off", () => {
    saveMachines(OWNER, [saved("atlas"), saved("orion"), saved("studio")]);
    noteMachineSwitch("orion", false);
    expect(ids(savedMachines(OWNER, { ...CHECKS, removed: new Set(["studio"]) }))).toEqual([
      "atlas",
    ]);
  });

  it("needs the compared code, for that same key, where the account does not vouch for it", () => {
    saveMachines(OWNER, [saved("orion", false)]);
    expect(savedMachines(OWNER, CHECKS)).toEqual([]);
    const verified = (key: string, deviceId = OWNER.deviceId) => ({
      ...CHECKS,
      verified: { deviceId, machines: { orion: key } },
    });
    expect(ids(savedMachines(OWNER, verified("key-orion")))).toEqual(["orion"]);
    expect(savedMachines(OWNER, verified("key-old"))).toEqual([]);
    expect(savedMachines(OWNER, verified("key-orion", "d_other"))).toEqual([]);
  });

  it("never offers an older key than the computer in use has", () => {
    saveMachines(OWNER, [saved("atlas")]);
    writeActiveRemote({ ...saved("atlas").descriptor, daemonNoiseKey: "key-new" });
    expect(savedMachines(OWNER, CHECKS)).toEqual([]);
  });

  it("drops one computer, or all of them", () => {
    saveMachines(OWNER, [saved("atlas"), saved("orion")]);
    forgetSavedMachine("atlas");
    expect(ids(savedMachines(OWNER, CHECKS))).toEqual(["orion"]);
    clearSavedMachines();
    expect(savedMachines(OWNER, CHECKS)).toEqual([]);
  });

  it("reads a damaged record as nothing", () => {
    window.localStorage.setItem("rein.remote.computers", "{not json");
    expect(savedMachines(OWNER, CHECKS)).toEqual([]);
    window.localStorage.setItem(
      "rein.remote.computers",
      JSON.stringify({ ...OWNER, machines: [null, { descriptor: { machineId: "atlas" } }] }),
    );
    expect(savedMachines(OWNER, CHECKS)).toEqual([]);
  });
});
