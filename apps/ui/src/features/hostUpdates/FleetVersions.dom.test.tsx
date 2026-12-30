// @vitest-environment jsdom

import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ensureNamespaces } from "@/lib/i18n";
import type { FleetMachine } from "./hostUpdateLogic";

const app = vi.hoisted(() => ({
  state: { connection: { status: "connecting" }, machines: {} },
}));
const remote = vi.hoisted(() => ({ state: {} as Record<string, unknown> }));
const fleet = vi.hoisted(() => ({ list: [] as unknown[] }));

vi.mock("@/lib/store/appStore", () => ({
  getState: () => app.state,
  useApp: (select: (state: unknown) => unknown) => select(app.state),
}));
vi.mock("@/features/remote/remoteStore", () => ({
  useRemote: (select: (state: unknown) => unknown) => select(remote.state),
}));
vi.mock("@/features/remote/machineStatus", () => ({
  keyForMachine: (_state: unknown, id: string) => id,
}));
vi.mock("./hostUpdateStore", () => ({
  targetVersion: () => "2.2.0",
  updateAll: () => undefined,
  useHostUpdates: (select: (state: unknown) => unknown) =>
    select({ runs: {}, probing: {}, probed: {}, batch: false }),
}));
vi.mock("./HostUpdates", async () => {
  const { collectUpdateTargets } = await import("./hostUpdateLogic");
  return {
    HarnessRunNotice: () => null,
    HostUpdateConfirm: () => null,
    HostVersionCell: () => null,
    UpdateAllRoom: () => <span data-testid="room" />,
    UpdateAllButton: (props: { list: FleetMachine[]; target: string; keepRoom?: boolean }) =>
      collectUpdateTargets(props.list, props.target).targets.length > 0 ? (
        <button type="button">Update all</button>
      ) : props.keepRoom ? (
        <span data-testid="room" />
      ) : null,
    useFleet: () => ({ list: fleet.list, target: "2.2.0" }),
  };
});

const { FleetVersions } = await import("./FleetVersions");
await ensureNamespaces(["settings"]);

const selfUpdate = {
  method: "daemon" as const,
  blocked: null,
  allowed: true,
  busy: false,
  not_applied_version: null,
};
const on = (name: string, version: string | null, over: Partial<FleetMachine> = {}) =>
  ({
    machineId: name,
    name,
    online: true,
    turnedOff: false,
    removed: false,
    paired: true,
    hostedByThisApp: false,
    thisAppUnknown: false,
    probe: version === null ? null : { version, selfUpdate },
    unreachable: false,
    running: false,
    ...over,
  }) satisfies FleetMachine;

/** Who stands in each column, first the one beside the line. */
const columns = () =>
  [...document.querySelectorAll<HTMLElement>(".q-fv > li")].map((column) =>
    [...column.querySelectorAll(".q-host-name")].map((name) => name.textContent),
  );

beforeEach(() => {
  app.state.connection.status = "connecting";
  remote.state = {
    phase: "signed_in",
    machines: [{}, {}],
    lastSyncAt: 1,
    error: null,
    activeMachineId: "atlas",
  };
});
afterEach(cleanup);

describe("Settings → General → Machines", () => {
  it("draws every computer before any version is known, and moves it as answers come, in any order", () => {
    // The app still connects to atlas, and orion was not asked yet.
    fleet.list = [on("atlas", null, { online: false }), on("orion", null)];
    const { rerender } = render(<FleetVersions desktop={false} />);
    expect(columns()).toEqual([["atlas", "orion"]]);
    expect(screen.getByTestId("room")).toBeTruthy();
    // Neither said to be up to date nor to be behind.
    expect(document.querySelector(".desc")?.textContent).toBe("");
    expect(document.querySelector("[data-unheard] [data-slot='skeleton']")).not.toBeNull();

    // orion first.
    fleet.list = [on("atlas", null, { online: false }), on("orion", "2.1.0")];
    rerender(<FleetVersions desktop={false} />);
    expect(columns()).toEqual([["atlas"], ["orion"], []]);
    expect(screen.getByRole("button", { name: "Update all" })).toBeTruthy();

    app.state.connection.status = "online";
    fleet.list = [on("atlas", "2.2.0"), on("orion", "2.1.0")];
    rerender(<FleetVersions desktop={false} />);
    expect(columns()).toEqual([["orion"], ["atlas"]]);
  });

  it("leaves one that cannot be asked beside the line, and says so to a screen reader", () => {
    app.state.connection.status = "online";
    fleet.list = [on("atlas", "2.2.0"), on("buildbox", null, { online: false })];
    render(<FleetVersions desktop={false} />);
    expect(columns()).toEqual([["buildbox"], ["atlas"]]);
    const beside = document.querySelector("[data-unheard]") as HTMLElement;
    expect(beside.querySelector("[data-slot='skeleton']")).toBeNull();
    expect(within(beside).getByText("Waiting for version information from buildbox.")).toBeTruthy();
    expect(document.querySelector(".desc")?.textContent).toMatch(/^Every machine reachable/);
  });

  it("stands before the account has named its computers, and goes when it has none", () => {
    remote.state = { ...remote.state, machines: [], lastSyncAt: null };
    const { rerender } = render(<FleetVersions desktop={false} />);
    expect(screen.getByRole("heading", { name: "Machines" })).toBeTruthy();
    expect(document.querySelectorAll(".q-fv")).toHaveLength(1);
    remote.state = { ...remote.state, lastSyncAt: 1 };
    rerender(<FleetVersions desktop={false} />);
    expect(screen.queryByRole("heading", { name: "Machines" })).toBeNull();
  });
});
