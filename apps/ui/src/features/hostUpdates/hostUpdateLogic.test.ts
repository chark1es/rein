import { describe, expect, it } from "vitest";

import type { SelfUpdate } from "@/gen";

import {
  collectUpdateTargets,
  compareVersions,
  type FleetMachine,
  fleetTargetVersion,
  isBehind,
  machinesToConfirm,
  proveRestart,
  runActive,
  runFromStage,
  skipReason,
} from "./hostUpdateLogic";

const updatable: SelfUpdate = {
  method: "daemon",
  blocked: null,
  allowed: true,
  busy: false,
  not_applied_version: null,
};

function machine(overrides: Partial<FleetMachine> = {}): FleetMachine {
  return {
    machineId: "m-orion",
    name: "orion",
    online: true,
    turnedOff: false,
    paired: true,
    hostedByThisApp: false,
    thisAppUnknown: false,
    probe: { version: "2.1.0", selfUpdate: updatable },
    unreachable: false,
    running: false,
    ...overrides,
  };
}

describe("versions", () => {
  it("compares by semver, a release after its pre-releases", () => {
    expect(compareVersions("2.10.0", "2.9.9")).toBe(1);
    expect(compareVersions("2.2.0", "2.2.0")).toBe(0);
    expect(compareVersions("2.2.0-mock", "2.2.0")).toBe(-1);
    expect(compareVersions("v2.3.0", "2.2.9")).toBe(1);
    expect(compareVersions("not a version", "2.2.0")).toBe(0);
    // Pre-releases by semver: numeric identifiers by value, below words.
    expect(compareVersions("2.3.0-rc.9", "2.3.0-rc.10")).toBe(-1);
    expect(compareVersions("2.3.0-rc.10", "2.3.0-rc.9")).toBe(1);
    expect(compareVersions("2.3.0-rc.10", "2.3.0-rc.10.1")).toBe(-1);
    expect(compareVersions("2.3.0-1", "2.3.0-alpha")).toBe(-1);
    expect(compareVersions("2.3.0-alpha", "2.3.0-beta")).toBe(-1);
    expect(compareVersions("2.3.0-rc.2", "2.3.0-rc.2")).toBe(0);
    expect(isBehind("2.3.0-rc.9", "2.3.0-rc.10")).toBe(true);
    expect(isBehind("2.1.0", "2.2.0")).toBe(true);
    expect(isBehind("2.2.0", "2.2.0")).toBe(false);
    expect(isBehind(null, "2.2.0")).toBe(false);
  });

  it("targets the newest of this app and the releases it knows of", () => {
    expect(fleetTargetVersion("2.2.0", [null, undefined])).toBe("2.2.0");
    expect(fleetTargetVersion("2.2.0", ["2.3.0", "2.2.5"])).toBe("2.3.0");
    expect(fleetTargetVersion("2.2.0", ["2.1.0"])).toBe("2.2.0");
  });
});

describe("collectUpdateTargets", () => {
  it("updates machines behind the target and skips current ones and this app's own", () => {
    const { targets, skipped } = collectUpdateTargets(
      [
        machine(),
        machine({
          machineId: "m-atlas",
          name: "atlas",
          probe: { version: "2.2.0", selfUpdate: updatable },
        }),
        machine({ machineId: "m-here", name: "here", hostedByThisApp: true }),
      ],
      "2.2.0",
    );
    expect(targets).toEqual([{ machineId: "m-orion", name: "orion", fromVersion: "2.1.0" }]);
    expect(skipped).toEqual([]);
  });

  it("updates nothing while this desktop app does not know which machine is its own", () => {
    const unknown = { thisAppUnknown: true };
    const { targets, skipped } = collectUpdateTargets(
      [
        machine(unknown),
        machine({ ...unknown, machineId: "m-vega", name: "vega", probe: null }),
        machine({
          ...unknown,
          machineId: "m-atlas",
          name: "atlas",
          probe: { version: "2.2.0", selfUpdate: updatable },
        }),
      ],
      "2.2.0",
    );
    expect(targets).toEqual([]);
    expect(skipped.map((entry) => [entry.machineId, entry.reason])).toEqual([
      ["m-orion", "loading"],
      ["m-vega", "loading"],
    ]);
  });

  it("names why a machine behind the target is skipped, like T3 Code", () => {
    const cases: Array<[Partial<FleetMachine>, string]> = [
      [{ turnedOff: true }, "turnedOff"],
      [{ online: false }, "offline"],
      [{ thisAppUnknown: true }, "loading"],
      [{ paired: false }, "noPermission"],
      [{ unreachable: true }, "offline"],
      [{ running: true }, "alreadyUpdating"],
      [{ probe: null }, "loading"],
      [{ probe: { version: "2.1.0", selfUpdate: null } }, "onThatMachine"],
      [
        { probe: { version: "2.1.0", selfUpdate: { ...updatable, allowed: false } } },
        "noPermission",
      ],
      [
        { probe: { version: "2.1.0", selfUpdate: { ...updatable, busy: true } } },
        "alreadyUpdating",
      ],
      [
        {
          probe: {
            version: "2.1.0",
            selfUpdate: { ...updatable, method: "none", blocked: "no_service" },
          },
        },
        "onThatMachine",
      ],
      [
        {
          probe: {
            version: "2.1.0",
            selfUpdate: { ...updatable, method: "none", blocked: "desktop_not_attached" },
          },
        },
        "onThatMachine",
      ],
      [
        {
          probe: {
            version: "2.1.0",
            selfUpdate: { ...updatable, method: "none", blocked: "service_no_restart" },
          },
        },
        "reinstallService",
      ],
      [
        {
          probe: {
            version: "2.1.0",
            selfUpdate: { ...updatable, method: "none", blocked: "dev_build" },
          },
        },
        "devBuild",
      ],
      [
        {
          probe: {
            version: "2.1.0",
            selfUpdate: { ...updatable, not_applied_version: "2.2.0" },
          },
        },
        "didNotApply",
      ],
    ];
    for (const [overrides, reason] of cases) {
      expect(skipReason(machine(overrides), "2.2.0"), JSON.stringify(overrides)).toBe(reason);
      const { targets, skipped } = collectUpdateTargets([machine(overrides)], "2.2.0");
      expect(targets).toEqual([]);
      expect(skipped).toEqual([{ machineId: "m-orion", name: "orion", reason }]);
    }
    expect(
      skipReason(
        machine({ probe: { version: "2.1.0", selfUpdate: { ...updatable, method: "desktop" } } }),
        "2.2.0",
      ),
    ).toBe(null);
    // A newer release than the one that did not apply is offered again.
    expect(
      skipReason(
        machine({
          probe: { version: "2.1.0", selfUpdate: { ...updatable, not_applied_version: "2.2.0" } },
        }),
        "2.3.0",
      ),
    ).toBe(null);
  });
});

describe("runs", () => {
  it("follows each stage and stays put on ready, where the commit takes over", () => {
    expect(runFromStage({ stage: "checking" })).toEqual({ kind: "checking" });
    expect(runFromStage({ stage: "downloading", percent: 40 })).toEqual({
      kind: "downloading",
      percent: 40,
    });
    expect(runFromStage({ stage: "ready_to_install", target_version: "2.2.0" })).toBe(null);
    expect(runFromStage({ stage: "installing", target_version: "2.2.0" })).toEqual({
      kind: "installing",
      version: "2.2.0",
    });
    expect(runFromStage({ stage: "up_to_date" })).toEqual({ kind: "upToDate" });
    expect(runFromStage({ stage: "failed", failure: { kind: "busy" }, detail: "x" })).toEqual({
      kind: "failed",
      failure: { kind: "daemon", failure: { kind: "busy" }, detail: "x" },
    });
    expect(runActive({ kind: "restarting", version: "2.2.0" })).toBe(true);
    expect(runActive({ kind: "upToDate" })).toBe(false);
    expect(runActive(undefined)).toBe(false);
  });

  it("proves an install only by the machine answering on the new version", () => {
    expect(proveRestart("2.2.0", "2.2.0")).toEqual({ kind: "updated", version: "2.2.0" });
    // Only the prepared version proves the update the person agreed to.
    expect(proveRestart("2.3.0", "2.2.0")).toEqual({
      kind: "failed",
      failure: { kind: "stillOld", version: "2.3.0" },
    });
    expect(proveRestart("v2.2.0", "2.2.0")).toEqual({ kind: "updated", version: "v2.2.0" });
    expect(proveRestart("nonsense", "2.2.0").kind).toBe("failed");
    expect(proveRestart("2.1.0", "2.2.0")).toEqual({
      kind: "failed",
      failure: { kind: "stillOld", version: "2.1.0" },
    });
  });

  it("asks about machines with running or unknown turns only", () => {
    expect(
      machinesToConfirm([
        { machineId: "a", name: "a", running: 0 },
        { machineId: "b", name: "b", running: 2 },
        { machineId: "c", name: "c", running: null },
      ]).map((entry) => entry.machineId),
    ).toEqual(["b", "c"]);
  });
});
