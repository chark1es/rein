import { describe, expect, it } from "vitest";

import type { SelfUpdate } from "@/gen";

import {
  aboutToAnswer,
  collectUpdateTargets,
  compareVersions,
  type FleetMachine,
  fleetTargetVersion,
  isBehind,
  machineBehind,
  machinesToConfirm,
  machineTarget,
  proveRestart,
  runActive,
  runFromStage,
  skipReason,
  versionStops,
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
    removed: false,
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
      [{ probe: { version: "2.1.0", selfUpdate: null } }, "olderDaemon"],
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
        "olderDaemon",
      ],
      [
        {
          probe: {
            version: "2.1.0",
            selfUpdate: { ...updatable, method: "none", blocked: "desktop_not_attached" },
          },
        },
        "desktopApp",
      ],
      [
        {
          probe: {
            version: "2.1.0",
            selfUpdate: { ...updatable, method: "none", blocked: "service_no_restart" },
          },
        },
        "olderDaemon",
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

describe("per-machine targets (ADR-138)", () => {
  const offering = (version: string, available: string | null): FleetMachine["probe"] => ({
    version,
    selfUpdate: { ...updatable, ...(available ? { available_version: available } : {}) },
  });

  it("holds each machine to the newest of this app's target and its own release", () => {
    // A phone on 2.5 and a desktop on 2.5 whose feed offers 2.6.
    expect(machineTarget(machine({ probe: offering("2.5.0", "2.6.0") }), "2.5.0")).toBe("2.6.0");
    // This app knows of a newer release than the machine's feed.
    expect(machineTarget(machine({ probe: offering("2.5.0", "2.5.1") }), "2.6.0")).toBe("2.6.0");
    // An older daemon says nothing: this app's target, as before.
    expect(machineTarget(machine({ probe: offering("2.5.0", null) }), "2.5.0")).toBe("2.5.0");
    expect(machineTarget(machine({ probe: null }), "2.5.0")).toBe("2.5.0");
  });

  it("offers a machine its own newer release when this app is older", () => {
    const desktop = machine({ probe: offering("2.5.0", "2.6.0") });
    expect(machineBehind(desktop, "2.5.0")).toBe(true);
    expect(collectUpdateTargets([desktop], "2.5.0").targets).toEqual([
      { machineId: "m-orion", name: "orion", fromVersion: "2.5.0" },
    ]);
    // Same machine, older daemon: current, as today.
    const older = machine({ probe: offering("2.5.0", null) });
    expect(machineBehind(older, "2.5.0")).toBe(false);
    expect(collectUpdateTargets([older], "2.5.0")).toEqual({ targets: [], skipped: [] });
    // A machine newer than this app with nothing newer offered is current.
    expect(machineBehind(machine({ probe: offering("2.6.0", null) }), "2.5.0")).toBe(false);
    // This app's own machine updates with the app, never from here.
    expect(
      machineBehind(machine({ hostedByThisApp: true, probe: offering("2.5.0", "2.6.0") }), "2.5.0"),
    ).toBe(false);
  });

  it("skips a machine whose own release did not apply there before", () => {
    const stuck = machine({
      probe: {
        version: "2.5.0",
        selfUpdate: { ...updatable, available_version: "2.6.0", not_applied_version: "2.6.0" },
      },
    });
    expect(skipReason(stuck, "2.5.0")).toBe("didNotApply");
    expect(collectUpdateTargets([stuck], "2.5.0").skipped).toEqual([
      { machineId: "m-orion", name: "orion", reason: "didNotApply" },
    ]);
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

describe("the line of versions", () => {
  const on = (name: string, version: string | null, over: Partial<FleetMachine> = {}) =>
    machine({
      machineId: name,
      name,
      probe: version === null ? null : { version, selfUpdate: updatable },
      ...over,
    });
  const read = (machines: FleetMachine[], target: string) =>
    versionStops(machines, target).stops.map((stop) => [
      stop.from === stop.to ? stop.to : `${stop.from}-${stop.to}`,
      stop.machines.map((entry) => entry.name),
    ]);

  it("stands each machine on its version, oldest first, and ends where all should be", () => {
    const fleet = [on("orion", "2.7.0"), on("vega", "2.10.0"), on("rigel", "2.7.0")];
    expect(read(fleet, "2.11.0")).toEqual([
      ["2.7.0", ["orion", "rigel"]],
      ["2.10.0", ["vega"]],
      ["2.11.0", []],
    ]);
    const { stops } = versionStops(fleet, "2.11.0");
    expect(stops.map((stop) => stop.newest)).toEqual([false, false, true]);
  });

  it("draws only the newest target when update feeds differ, regardless of host order", () => {
    const newer = on("vega", "2.7.0", {
      probe: { version: "2.7.0", selfUpdate: { ...updatable, available_version: "2.9.0" } },
    });
    const older = on("orion", "2.6.0");
    const expected = [
      ["2.6.0", ["orion"]],
      ["2.7.0", ["vega"]],
      ["2.9.0", []],
    ];
    expect(read([older, newer], "2.8.0")).toEqual(expected);
    expect(read([newer, older], "2.8.0")).toEqual(expected);
  });

  it("adds no empty end when a machine is already there, or past it", () => {
    expect(read([on("orion", "2.8.0")], "2.8.0")).toEqual([["2.8.0", ["orion"]]]);
    expect(read([on("orion", "2.9.0")], "2.8.0")).toEqual([["2.9.0", ["orion"]]]);
  });

  it("folds the oldest versions into one stop when there are many", () => {
    const fleet = ["2.1.0", "2.2.0", "2.3.0", "2.4.0", "2.5.0", "2.6.0"].map((v) => on(v, v));
    expect(read(fleet, "2.6.0")).toEqual([
      ["2.1.0-2.3.0", ["2.1.0", "2.2.0", "2.3.0"]],
      ["2.4.0", ["2.4.0"]],
      ["2.5.0", ["2.5.0"]],
      ["2.6.0", ["2.6.0"]],
    ]);
  });

  it("names a machine nobody has heard from, and leaves out one that is off or removed", () => {
    const { stops, unheard } = versionStops(
      [
        on("quiet", null),
        on("off", "2.0.0", { turnedOff: true }),
        on("left", null, { removed: true }),
      ],
      "2.8.0",
    );
    expect(stops).toEqual([]);
    expect(unheard.map((entry) => entry.name)).toEqual(["quiet"]);
  });
});

describe("aboutToAnswer", () => {
  const entry = (machineId: string, reason: "loading" | "offline") => ({
    machineId,
    name: machineId,
    reason,
  });

  it("holds back a machine from before it is asked until it has answered", () => {
    const skipped = [entry("orion", "loading"), entry("mars", "offline")];
    // The first draw: the page asks right after it. An offline one is never asked.
    expect([...aboutToAnswer(skipped, {}, {})]).toEqual(["orion"]);
    expect([...aboutToAnswer(skipped, { orion: true }, { orion: {} })]).toEqual(["orion"]);
    // Asked, and it said nothing: that is worth its row.
    expect([...aboutToAnswer(skipped, {}, { orion: {} })]).toEqual([]);
  });
});
