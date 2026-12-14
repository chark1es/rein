// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";

import type { ConnectClient } from "@/features/remote/connect";
import { setConnectClient } from "@/features/remote/session";
import type { MachineSummary } from "@/gen";
import { emitRelayMachineRenamed, onRelayMachineRenamed } from "@/lib/client/relayPresence";
import type { ReinClient } from "@/lib/client/client";
import type { AppState } from "@/lib/store/appStore";
import { checkComputerName, COMPUTER_NAME_MAX, renameRoute } from "./computerName";
import { applyComputerName, refreshMachines, remoteStore } from "./remoteStore";

const initial = remoteStore.getState();

afterEach(() => {
  setConnectClient(null);
  remoteStore.setState(initial);
});

function machine(id: string, name = id): MachineSummary {
  return {
    id,
    name,
    online: true,
    last_seen: null,
    daemon_device_id: null,
    hosts: [],
    addresses: [],
  };
}

describe("a computer's name (ADR-141)", () => {
  it("checks a name with the daemon's rules", () => {
    expect(checkComputerName("  Big box ")).toEqual({ ok: true, name: "Big box" });
    expect(checkComputerName("   ")).toEqual({ ok: true, name: null });
    // Characters, not bytes or UTF-16 units.
    expect(checkComputerName("界".repeat(COMPUTER_NAME_MAX))).toMatchObject({ ok: true });
    expect(checkComputerName("😀".repeat(COMPUTER_NAME_MAX))).toMatchObject({ ok: true });
    expect(checkComputerName("x".repeat(COMPUTER_NAME_MAX + 1))).toEqual({
      ok: false,
      reason: "tooLong",
    });
    expect(checkComputerName("two\nlines")).toEqual({ ok: false, reason: "lineBreak" });
  });

  it("reads a relay rename push and ignores anything malformed", () => {
    const seen: unknown[] = [];
    const stop = onRelayMachineRenamed((renamed) => seen.push(renamed));
    emitRelayMachineRenamed({ machine_id: "m1", name: "Studio" });
    emitRelayMachineRenamed({ machine_id: "m1", name: "  " });
    emitRelayMachineRenamed({ machine_id: 7, name: "x" });
    emitRelayMachineRenamed(null);
    stop();
    expect(seen).toEqual([{ machineId: "m1", name: "Studio" }]);
  });

  it("renames the machine in every list and in the saved one at once", () => {
    remoteStore.setState({
      ...initial,
      machines: [machine("m1"), machine("m2")],
      linkedMachines: [machine("m1")],
    });
    applyComputerName("m1", "Studio");
    const state = remoteStore.getState();
    expect(state.machines.map((row) => row.name)).toEqual(["Studio", "m2"]);
    expect(state.linkedMachines[0]?.name).toBe("Studio");
  });

  it("keeps a new name that arrived while an older machine read was in flight", async () => {
    remoteStore.setState({ ...initial, phase: "signed_in", machines: [machine("m1", "atlas")] });
    let answer: (rows: MachineSummary[]) => void = () => undefined;
    setConnectClient({
      machines: vi.fn(
        () =>
          new Promise<MachineSummary[]>((resolve) => {
            answer = resolve;
          }),
      ),
      linkedMachines: vi.fn(() => Promise.resolve(null)),
    } as unknown as ConnectClient);

    const reading = refreshMachines();
    await Promise.resolve();
    applyComputerName("m1", "Studio");
    answer([machine("m1", "atlas")]);
    expect(await reading).toBe(true);
    expect(remoteStore.getState().machines[0]?.name).toBe("Studio");

    // A read that started afterwards is newer and stands.
    const later = refreshMachines();
    await Promise.resolve();
    answer([machine("m1", "Desk")]);
    expect(await later).toBe(true);
    expect(remoteStore.getState().machines[0]?.name).toBe("Desk");
  });

  it("renames through the computer only while it is connected and renames itself", () => {
    const connected = (renameable: boolean, status = "online") =>
      ({
        focus: "local",
        connection: { status },
        elsewhere: {},
        machines: { local: { key: "local", name: "atlas", renameable } },
      }) as unknown as AppState;
    const ref = { key: "local", machineId: "m1" };
    const client = {} as ReinClient;
    expect(renameRoute(ref, connected(true), true, () => client)).toEqual({
      kind: "daemon",
      key: "local",
      client,
    });
    // An older daemon: rein-connect renames it while this device is signed in.
    expect(renameRoute(ref, connected(false), true)).toEqual({ kind: "relay", machineId: "m1" });
    expect(renameRoute(ref, connected(false), false)).toEqual({
      kind: "none",
      why: "olderComputer",
    });
    // Out of reach.
    expect(renameRoute(ref, connected(true, "offline"), true).kind).toBe("relay");
    expect(renameRoute({ key: null, machineId: "m1" }, connected(true), false)).toEqual({
      kind: "none",
      why: "unreachable",
    });
  });
});
