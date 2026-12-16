// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import type { ConnectClient } from "@/features/remote/connect";
import { setConnectClient } from "@/features/remote/session";
import type { ConnectDevice, MachineSummary } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { ReinRequestError } from "@/lib/client/errors";
import { emitRelayMachineRenamed, onRelayMachineRenamed } from "@/lib/client/relayPresence";
import { ensureNamespaces } from "@/lib/i18n";
import { type AppState, store } from "@/lib/store/appStore";
import { clearActiveRemote, readActiveRemote, writeActiveRemote } from "./active";
import {
  COMPUTER_NAME_MAX,
  checkComputerName,
  isOlderRelayAnswer,
  type RenameRoute,
  renameComputer,
  renameRoute,
} from "./computerName";
import {
  applyComputerName,
  initializeRemote,
  refresh,
  refreshMachines,
  remoteStore,
} from "./remoteStore";

await ensureNamespaces(["settings"]);

// Install the real onComputerNamed listener and let the initial account read
// settle before setting up any signed-in fixtures.
initializeRemote();
await vi.waitFor(() => expect(remoteStore.getState().phase).toBe("signed_out"));

const initial = remoteStore.getState();
const initialApp = store.getState();

afterEach(() => {
  setConnectClient(null);
  clearActiveRemote();
  remoteStore.setState(initial);
  store.setState(initialApp);
});

function daemonRow(id: string, machineId: string, name: string): ConnectDevice {
  return {
    id,
    kind: "daemon",
    name,
    machine_id: machineId,
    platform: "linux",
    last_seen: null,
    created_at: "2026-12-01T00:00:00Z",
    scopes: [],
  } as unknown as ConnectDevice;
}

function phoneRow(): ConnectDevice {
  return {
    id: "phone",
    kind: "mobile",
    name: "Phone",
    machine_id: null,
    platform: "ios",
    last_seen: null,
    created_at: "2026-12-01T00:00:00Z",
    scopes: [],
  } as unknown as ConnectDevice;
}

function machine(id: string, name = id): MachineSummary {
  return {
    id,
    name,
    online: true,
    last_seen: null,
    // Its current daemon is `d1` for `m1`, as `daemonRow` names it.
    daemon_device_id: id.replace(/^m/, "d"),
    hosts: [],
    addresses: [],
  };
}

describe("a computer's name (ADR-141)", () => {
  it("checks a name with the daemon's rules", () => {
    expect(checkComputerName("  Big box ")).toEqual({ ok: true, name: "Big box" });
    expect(checkComputerName("   ")).toEqual({ ok: true, name: null });
    // Characters, not UTF-16 units, and at most 120 bytes, which is what
    // rein-connect keeps: 40 Chinese characters fit and 41 don't, though
    // they are well under 64 characters.
    expect(checkComputerName("x".repeat(COMPUTER_NAME_MAX))).toMatchObject({ ok: true });
    expect(checkComputerName("x".repeat(COMPUTER_NAME_MAX + 1))).toEqual({
      ok: false,
      reason: "tooLong",
    });
    expect(checkComputerName("界".repeat(40))).toMatchObject({ ok: true });
    expect(checkComputerName("界".repeat(41))).toEqual({ ok: false, reason: "tooLong" });
    expect(checkComputerName("😀".repeat(30))).toMatchObject({ ok: true });
    expect(checkComputerName("😀".repeat(31))).toEqual({ ok: false, reason: "tooLong" });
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
      devices: [daemonRow("d1", "m1", "m1"), daemonRow("d2", "m2", "m2"), phoneRow()],
    });
    applyComputerName("m1", "Studio");
    const state = remoteStore.getState();
    expect(state.machines.map((row) => row.name)).toEqual(["Studio", "m2"]);
    expect(state.linkedMachines[0]?.name).toBe("Studio");
    // Its daemon's row under Settings → Devices, and only that row.
    expect(state.devices.map((row) => row.name)).toEqual(["Studio", "m2", "Phone"]);
  });

  it("relabels only the current daemon's row when an old install's row shares its machine", () => {
    remoteStore.setState({
      ...initial,
      machines: [machine("m1", "atlas")],
      // `d_old` is a reinstalled computer's old daemon, never removed.
      devices: [daemonRow("d_old", "m1", "Old atlas"), daemonRow("d1", "m1", "atlas")],
    });
    applyComputerName("m1", "Studio");
    expect(remoteStore.getState().devices.map((row) => row.name)).toEqual(["Old atlas", "Studio"]);
  });

  it("lays a pushed name over the current daemon's row only when an account read lands", async () => {
    remoteStore.setState({
      ...initial,
      phase: "signed_in",
      machines: [machine("m1", "atlas")],
      devices: [daemonRow("d_old", "m1", "Old atlas"), daemonRow("d1", "m1", "atlas")],
    });
    let answerMe: (me: unknown) => void = () => undefined;
    const self = phoneRow();
    setConnectClient({
      device: self,
      me: vi.fn(
        () =>
          new Promise((resolve) => {
            answerMe = resolve;
          }),
      ),
      machines: vi.fn(() => Promise.resolve([machine("m1", "atlas")])),
      linkedMachines: vi.fn(() => Promise.resolve(null)),
      listPairings: vi.fn(() => Promise.resolve([])),
    } as unknown as ConnectClient);

    const reading = refresh();
    await Promise.resolve();
    applyComputerName("m1", "Studio");
    answerMe({
      user: { id: "u1", email: null, display_name: null, avatar_url: null },
      devices: [daemonRow("d_old", "m1", "Old atlas"), daemonRow("d1", "m1", "atlas"), self],
    });
    await reading;
    const names = remoteStore.getState().devices.map((row) => row.name);
    expect(names).toEqual(["Old atlas", "Studio", "Phone"]);
  });

  it("keeps a new name on the Devices list when an older account read lands", async () => {
    remoteStore.setState({
      ...initial,
      phase: "signed_in",
      machines: [machine("m1", "atlas")],
      devices: [daemonRow("d1", "m1", "atlas")],
    });
    let answerMe: (me: unknown) => void = () => undefined;
    const self = phoneRow();
    setConnectClient({
      device: self,
      me: vi.fn(
        () =>
          new Promise((resolve) => {
            answerMe = resolve;
          }),
      ),
      machines: vi.fn(() => Promise.resolve([machine("m1", "atlas")])),
      linkedMachines: vi.fn(() => Promise.resolve(null)),
      listPairings: vi.fn(() => Promise.resolve([])),
    } as unknown as ConnectClient);

    const reading = refresh();
    await Promise.resolve();
    applyComputerName("m1", "Studio");
    answerMe({
      user: { id: "u1", email: null, display_name: null, avatar_url: null },
      devices: [daemonRow("d1", "m1", "atlas"), self],
    });
    await reading;
    const state = remoteStore.getState();
    expect(state.devices.find((row) => row.id === "d1")?.name).toBe("Studio");
    expect(state.machines[0]?.name).toBe("Studio");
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

  it.each(["local", "machine:m1"])(
    "keeps the name saved on %s when a later account refresh still has the old copy",
    async (key) => {
      const self = phoneRow();
      const old = machine("m1", "atlas");
      const stale = daemonRow("d_old", "m1", "Previous install");
      const devices = [stale, daemonRow("d1", "m1", "atlas"), self];
      const user = { id: "u1", email: null, display_name: null, avatar_url: null };
      remoteStore.setState({
        ...initial,
        phase: "signed_in",
        user,
        machines: [old],
        linkedMachines: [old],
        devices,
      });
      store.setState({
        ...initialApp,
        focus: key,
        daemonMachineId: "m1",
        connection: { ...initialApp.connection, status: "online" },
        machines: {
          [key]: {
            key,
            name: "atlas",
            kind: key === "local" ? "local" : "account",
            machineId: key === "local" ? null : "m1",
            alwaysOn: null,
            renameable: true,
          },
        },
      });
      setConnectClient({
        device: self,
        connectUrl: "https://relay.test",
        me: async () => ({ user, devices }),
        machines: async () => [old],
        linkedMachines: async () => ({ supported: true, machines: [old] }),
        listPairings: async () => [],
      } as unknown as ConnectClient);
      if (key !== "local") {
        writeActiveRemote({
          machineId: old.id,
          machineName: old.name,
          connectUrl: "https://relay.test",
          daemonNoiseKey: "ab".repeat(32),
          addresses: [],
          online: true,
          relay: true,
        });
      }
      const request = vi.fn(async () => ({ type: "computer_name", name: "Studio", custom: true }));
      const route: RenameRoute = {
        kind: "daemon",
        key,
        client: { request } as unknown as ReinClient,
      };
      expect(await renameComputer({ key, machineId: "m1" }, " Studio ", "atlas", route)).toBe(true);
      expect(request).toHaveBeenCalledWith({ type: "set_computer_name", name: "Studio" });
      const expectSavedName = () => {
        const state = remoteStore.getState();
        expect(state.machines[0]?.name).toBe("Studio");
        expect(state.linkedMachines[0]?.name).toBe("Studio");
        expect(state.devices.map((row) => row.name)).toEqual([
          "Previous install",
          "Studio",
          "Phone",
        ]);
        if (key !== "local") expect(readActiveRemote()?.machineName).toBe("Studio");
      };
      // The daemon's answer updates the account lists before any refresh.
      expectSavedName();
      // The relay's copy can lag even a read started after the daemon answered.
      expect(await refresh()).toBe(true);
      expectSavedName();
      expect(await refreshMachines()).toBe(true);
      expect(remoteStore.getState().machines[0]?.name).toBe("Studio");
      if (key !== "local") expect(readActiveRemote()?.machineName).toBe("Studio");

      // Offline, the account is the route for a rename from another device.
      const app = store.getState();
      store.setState({ ...app, connection: { ...app.connection, status: "offline" } });
      old.name = "Home";
      expect(await refreshMachines()).toBe(true);
      expect(remoteStore.getState().machines[0]?.name).toBe("Home");
    },
  );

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
    // An older daemon: rein-connect renames it while this device is signed in,
    // and only the other devices show it.
    expect(renameRoute(ref, connected(false), true)).toEqual({
      kind: "relay",
      machineId: "m1",
      why: "olderComputer",
    });
    expect(renameRoute(ref, connected(false), false)).toEqual({
      kind: "none",
      why: "olderComputer",
    });
    // Not connected here but online elsewhere: it takes the name at once.
    expect(renameRoute(ref, connected(true, "offline"), true, () => null, true)).toEqual({
      kind: "relay",
      machineId: "m1",
      why: "elsewhere",
    });
    // Out of reach: it takes the name when it next connects.
    expect(renameRoute(ref, connected(true, "offline"), true, () => null, false)).toEqual({
      kind: "relay",
      machineId: "m1",
      why: "offline",
    });
    expect(renameRoute({ key: null, machineId: "m1" }, connected(true), false)).toEqual({
      kind: "none",
      why: "unreachable",
    });
  });

  it("tells an older rein-connect's bare 404 or 405 apart from a missing machine", async () => {
    // What the connect client builds from a bare status (connect.ts).
    const bare = (status: number) =>
      Object.assign(new Error(`HTTP ${status}`), { status, code: "connect_error", hint: null });
    expect(isOlderRelayAnswer(bare(404))).toBe(true);
    expect(isOlderRelayAnswer(bare(405))).toBe(true);
    expect(isOlderRelayAnswer({ status: 404 })).toBe(true);
    const missing = Object.assign(new Error("machine does not exist"), {
      status: 404,
      code: "machine_not_found",
      hint: null,
    });
    expect(isOlderRelayAnswer(missing)).toBe(false);
    expect(isOlderRelayAnswer(bare(500))).toBe(false);
    expect(isOlderRelayAnswer(null)).toBe(false);
  });

  describe("a computer that refuses the rename", () => {
    const forbidden = () =>
      new ReinRequestError({
        code: "forbidden",
        message: "renaming this computer needs the `admin` permission",
        hint: "",
      } as unknown as ConstructorParameters<typeof ReinRequestError>[0]);
    const daemonRoute = (request: ReturnType<typeof vi.fn>): RenameRoute => ({
      kind: "daemon",
      key: "local",
      client: { request } as unknown as ReinClient,
    });
    const ref = { key: "local", machineId: "m1" };

    it("is renamed through rein-connect when this device is signed in", async () => {
      remoteStore.setState({
        ...initial,
        phase: "signed_in",
        user: { id: "u1", email: null, display_name: null, avatar_url: null },
        machines: [machine("m1", "atlas")],
      } as never);
      const renameMachine = vi.fn(() => Promise.resolve({ machine_id: "m1", name: "Studio" }));
      setConnectClient({ renameMachine } as unknown as ConnectClient);
      const request = vi.fn(() => Promise.reject(forbidden()));
      await expect(renameComputer(ref, "Studio", "atlas", daemonRoute(request))).resolves.toBe(
        true,
      );
      expect(request).toHaveBeenCalledTimes(1);
      expect(renameMachine).toHaveBeenCalledTimes(1);
      expect(renameMachine).toHaveBeenCalledWith("m1", "Studio");
      expect(remoteStore.getState().machines[0]?.name).toBe("Studio");
    });

    it("says the computer refused when this device is signed out", async () => {
      remoteStore.setState({ ...initial, user: null });
      const renameMachine = vi.fn();
      setConnectClient({ renameMachine } as unknown as ConnectClient);
      const request = vi.fn(() => Promise.reject(forbidden()));
      await expect(renameComputer(ref, "Studio", "atlas", daemonRoute(request))).resolves.toBe(
        false,
      );
      expect(renameMachine).not.toHaveBeenCalled();
    });
  });
});
