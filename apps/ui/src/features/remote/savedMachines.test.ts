// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";

import { signedOutElsewhere } from "@/lib/store/cache/instance";
import {
  type ActiveRemote,
  clearActiveRemote,
  forgetRemoteDescriptors,
  readActiveRemote,
  writeActiveRemote,
} from "./active";
import {
  clearRemovedMachines,
  onRemovedMachinesChange,
  removedMachines,
  removeMachineHere,
} from "./removedMachines";
import {
  clearSavedMachines,
  forgetSavedMachine,
  type SavedMachine,
  savedMachines,
  saveMachines,
} from "./savedMachines";
import { machineAdmittedNow, noteMachineSwitch, resetSwitchGate } from "./switchGate";
import { addVerified, forgetVerifiedForTests, verifiedMachines } from "./verified";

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
  forgetRemoteDescriptors();
  resetSwitchGate();
  clearRemovedMachines();
  forgetVerifiedForTests();
});

describe("a computer removed in another window", () => {
  it("is removed in this one, which hears of it at once", () => {
    const heard = vi.fn();
    const stop = onRemovedMachinesChange(heard);
    window.localStorage.setItem("rein.machines.removed", '["m_elsewhere"]');
    window.dispatchEvent(new StorageEvent("storage", { key: "rein.machines.removed" }));
    expect([...removedMachines()]).toEqual(["m_elsewhere"]);
    expect(heard).toHaveBeenCalledTimes(1);
    // Another key says nothing of it.
    window.dispatchEvent(new StorageEvent("storage", { key: "rein.other" }));
    expect(heard).toHaveBeenCalledTimes(1);
    stop();
  });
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

  describe("in a tab left open while another one signed out", () => {
    /** Everything in this device's storage, as every tab sees it. */
    const stored = () => ({ ...window.localStorage });

    beforeEach(() => {
      window.localStorage.setItem("rein.saved.forgotten", "elsewhere");
      expect(signedOutElsewhere()).toBe(true);
    });

    it("writes no computer back, and still uses the one it switched to", () => {
      const before = stored();
      saveMachines(OWNER, [saved("atlas")]);
      writeActiveRemote(saved("atlas").descriptor);
      addVerified(OWNER.deviceId, "atlas", "key-atlas");
      removeMachineHere("orion");
      noteMachineSwitch("studio", false);
      expect(stored()).toEqual(before);

      expect(readActiveRemote()?.machineId).toBe("atlas");
      expect(verifiedMachines()?.machines).toEqual({ atlas: "key-atlas" });
      expect(removedMachines()).toEqual(new Set(["orion"]));
      expect(machineAdmittedNow("studio")).toBe(false);
      clearActiveRemote();
      expect(readActiveRemote()).toBeNull();
    });

    it("neither reads nor clears what the next account keeps", () => {
      const NEXT = { ...OWNER, userId: "u_2" };
      window.localStorage.removeItem("rein.saved.forgotten");
      saveMachines(NEXT, [saved("private")]);
      writeActiveRemote(saved("private").descriptor);
      window.localStorage.setItem("rein.saved.forgotten", "elsewhere");
      const before = stored();

      // Another owner's record goes otherwise, and an empty list clears it.
      expect(savedMachines(OWNER, CHECKS)).toEqual([]);
      saveMachines(OWNER, []);
      forgetSavedMachine("private");
      clearSavedMachines();
      expect(readActiveRemote()).toBeNull();
      clearActiveRemote();
      expect(stored()).toEqual(before);
    });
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
