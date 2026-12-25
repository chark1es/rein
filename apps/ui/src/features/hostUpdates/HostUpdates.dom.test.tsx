// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { SelfUpdate } from "@/gen";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";

// "Update all" also updates every machine's harnesses (ADR-161); not under test here.
vi.mock("@/features/harnesses/fleetHarnessStore", () => ({
  THIS_MACHINE: "@this",
  eligibleHarnessMachines: () => [],
  updateHarnessesEverywhere: async () => ({ machines: [], unresolved: [] }),
}));
vi.mock("@/lib/store/appStore", () => ({
  getState: () => ({ connection: { status: "offline" }, serverVersion: null, selfUpdate: null }),
  useApp: () => null,
}));
vi.mock("@/features/remote/remoteStore", () => ({
  onAccountTeardown: () => () => undefined,
  getRemoteState: () => ({ machines: [], activeMachineId: null }),
  machineLink: () => "unknown",
  remoteUsesFixtures: () => false,
  shellKind: () => "web",
  useRemote: () => null,
}));
const update = vi.hoisted(() => vi.fn());
vi.mock("./hostUpdateStore", async (original) => {
  const real = await original<typeof import("./hostUpdateStore")>();
  return { ...real, updateMachine: update };
});

import { HarnessRunNotice, HostUpdateConfirm, HostVersionCell } from "./HostUpdates";
import type { FleetMachine } from "./hostUpdateLogic";
import {
  getHostUpdates,
  patchHostUpdatesForTests,
  resetHostUpdatesForTests,
} from "./hostUpdateStore";

await ensureNamespaces(["settings"]);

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

beforeEach(() => {
  setLocalePreference("en");
  resetHostUpdatesForTests();
  update.mockReset();
});
afterEach(cleanup);

describe("HostVersionCell", () => {
  it("offers Update on a machine behind this app", () => {
    render(<HostVersionCell machine={machine()} target="2.2.0" />);
    expect(screen.getByText("2.1.0")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Update rein on orion" }));
    expect(update).toHaveBeenCalledWith("m-orion");
  });

  it("offers Update when the machine's own feed has a newer release than this app (ADR-138)", () => {
    // A phone on 2.1.0 and a desktop on 2.1.0 whose feed offers 2.2.0.
    render(
      <HostVersionCell
        machine={machine({
          probe: { version: "2.1.0", selfUpdate: { ...updatable, available_version: "2.2.0" } },
        })}
        target="2.1.0"
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Update rein on orion" }));
    expect(update).toHaveBeenCalledWith("m-orion");
  });

  it("offers no Update while this app does not know which machine is its own", () => {
    render(<HostVersionCell machine={machine({ thisAppUnknown: true })} target="2.2.0" />);
    expect(screen.getByText("Not checked yet")).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("shows only the version of a current machine", () => {
    render(<HostVersionCell machine={machine()} target="2.1.0" />);
    expect(screen.getByText("2.1.0")).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("says why a machine behind this app cannot be updated from here", () => {
    render(
      <HostVersionCell
        machine={machine({
          probe: {
            version: "2.1.0",
            selfUpdate: { ...updatable, method: "none", blocked: "no_service" },
          },
        })}
        target="2.2.0"
      />,
    );
    // An older daemon; a newer one started by hand updates from here (ADR-161).
    expect(
      screen.getByText("Too old to update from here. Run reind update there once"),
    ).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("renders each stage of a run, and Retry after a failure", () => {
    const { rerender } = render(<HostVersionCell machine={machine()} target="2.2.0" />);
    const stages: Array<[Parameters<typeof patchHostUpdatesForTests>[0], string]> = [
      [{ runs: { "m-orion": { kind: "checking" } } }, "Checking"],
      [{ runs: { "m-orion": { kind: "downloading", percent: 40 } } }, "Downloading 40%"],
      [{ runs: { "m-orion": { kind: "installing", version: "2.2.0" } } }, "Installing 2.2.0"],
      [{ runs: { "m-orion": { kind: "restarting", version: "2.2.0" } } }, "Restarting"],
    ];
    for (const [state, text] of stages) {
      patchHostUpdatesForTests(state);
      rerender(<HostVersionCell machine={machine()} target="2.2.0" />);
      expect(screen.getByRole("status").textContent).toBe(text);
      expect(screen.queryByRole("button")).toBeNull();
    }
    patchHostUpdatesForTests({
      runs: {
        "m-orion": { kind: "failed", failure: { kind: "stillOld", version: "2.1.0" } },
      },
    });
    rerender(<HostVersionCell machine={machine()} target="2.2.0" />);
    expect(screen.getByRole("status").textContent).toBe("Failed: it came back on 2.1.0");
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(update).toHaveBeenCalledWith("m-orion");
  });

  it("offers Retry only where Update would be offered, and Dismiss otherwise", () => {
    const failed = { kind: "failed", failure: { kind: "stillOld", version: "2.3.0" } } as const;
    patchHostUpdatesForTests({ runs: { "m-orion": failed } });
    // It came back newer than the target: nothing to retry.
    const { rerender } = render(
      <HostVersionCell
        machine={machine({ probe: { version: "2.3.0", selfUpdate: updatable } })}
        target="2.2.0"
      />,
    );
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
    // Still behind, but it lost the admin scope or was turned off meanwhile.
    for (const blocked of [
      machine({ probe: { version: "2.1.0", selfUpdate: { ...updatable, allowed: false } } }),
      machine({ turnedOff: true }),
    ]) {
      rerender(<HostVersionCell machine={blocked} target="2.2.0" />);
      expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
      expect(screen.getByRole("button", { name: "Dismiss" })).toBeTruthy();
    }
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(getHostUpdates().runs["m-orion"]).toBeUndefined();
    expect(update).not.toHaveBeenCalled();
  });

  it("says a machine updated, and still offers Update once the target moved on", () => {
    const updated = machine({ probe: { version: "2.2.0", selfUpdate: updatable } });
    patchHostUpdatesForTests({ runs: { "m-orion": { kind: "updated", version: "2.2.0" } } });
    const { rerender } = render(<HostVersionCell machine={updated} target="2.2.0" />);
    expect(screen.getByRole("status").textContent).toBe("Updated to 2.2.0");
    expect(screen.queryByRole("button")).toBeNull();
    // This app found 2.3.0 since: the finished run does not hide Update.
    rerender(<HostVersionCell machine={updated} target="2.3.0" />);
    expect(screen.getByRole("status").textContent).toBe("Updated to 2.2.0");
    fireEvent.click(screen.getByRole("button", { name: "Update rein on orion" }));
    expect(update).toHaveBeenCalledWith("m-orion");
  });

  it("keeps a machine's last version beside Offline when it went away", () => {
    render(<HostVersionCell machine={machine({ unreachable: true })} target="2.2.0" />);
    expect(screen.getByText("2.1.0")).toBeTruthy();
    expect(screen.getByText("Offline")).toBeTruthy();
  });

  it("says when the update did not apply there instead of offering it again", () => {
    render(
      <HostVersionCell
        machine={machine({
          probe: { version: "2.1.0", selfUpdate: { ...updatable, not_applied_version: "2.2.0" } },
        })}
        target="2.2.0"
      />,
    );
    expect(screen.getByText("Update did not apply there")).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });
});

describe("HostUpdateConfirm", () => {
  it("names the machines and their running turns", () => {
    patchHostUpdatesForTests({
      confirm: {
        machines: [
          { machineId: "a", name: "orion", running: 2 },
          { machineId: "b", name: "vega", running: null },
        ],
      },
    });
    render(<HostUpdateConfirm />);
    expect(
      screen.getByText(
        "Updating restarts rein on orion (2 running) and vega, and the turns and harness installs running there stop.",
      ),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: "Update and restart" })).toBeTruthy();
  });

  it("says that open terminals end", () => {
    patchHostUpdatesForTests({
      confirm: {
        machines: [
          { machineId: "a", name: "orion", running: 2, terminals: 1 },
          { machineId: "b", name: "vega", running: 0, terminals: 3 },
        ],
      },
    });
    render(<HostUpdateConfirm />);
    expect(
      screen.getByText(
        "Updating restarts rein on orion (2 running, 1 open terminal) and vega (3 open terminals). The turns and harness installs running there stop, and its open terminals end with what runs in them.",
      ),
    ).toBeTruthy();
  });
});

describe("HarnessRunNotice", () => {
  /**
   * Opus r3 nit: when the only reason to wait is an agent install on this
   * computer, the notice says so, and that restarting stops it.
   */
  it("says what on this computer keeps the restart waiting", () => {
    patchHostUpdatesForTests({
      harnessRun: {
        problems: [],
        unresolved: [],
        stillRunning: [],
        hostFailed: [],
        restartWaiting: true,
        restartBlock: "installs",
      },
    });
    render(<HarnessRunNotice />);
    expect(
      screen.getByText(
        "An agent install is still running on this computer, and restarting stops it.",
      ),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: "Restart to update" })).toBeTruthy();
  });

  /** Opus r4 nit: unknown covers uncounted turns as well as installs. */
  it("says nothing on this computer could be counted when that is the reason", () => {
    patchHostUpdatesForTests({
      harnessRun: {
        problems: [],
        unresolved: [],
        stillRunning: [],
        hostFailed: [],
        restartWaiting: true,
        restartBlock: "unknown",
      },
    });
    render(<HarnessRunNotice />);
    expect(
      screen.getByText(
        "rein couldn't tell what's running on this computer. Restarting stops any thread or agent install that is.",
      ),
    ).toBeTruthy();
  });

  it("keeps a machine whose rein update failed in view", () => {
    patchHostUpdatesForTests({
      harnessRun: {
        problems: [],
        unresolved: [],
        stillRunning: [],
        hostFailed: ["vega"],
        restartWaiting: true,
      },
    });
    render(<HarnessRunNotice />);
    expect(screen.getByText("rein didn't update on vega; the table says why.")).toBeTruthy();
  });
});
