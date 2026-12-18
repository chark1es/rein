// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";

import type { ConnectClient } from "@/features/remote/connect";
import { setConnectClient } from "@/features/remote/session";
import type { MachineSummary } from "@/gen";
import { CREDENTIALS_CHANGED_EVENT, type ReinClient } from "@/lib/client/client";
import { emitRelayPresence, onRelayPresence, type RelayPresence } from "@/lib/client/relayPresence";
import * as appStore from "@/lib/store/appStore";
import {
  announceSignIns,
  applyRelayPresence,
  refresh,
  refreshMachines,
  remoteStore,
} from "./remoteStore";

const initial = remoteStore.getState();

afterEach(() => {
  setConnectClient(null);
  remoteStore.setState(initial);
});

function machine(id: string, online: boolean): MachineSummary {
  return {
    id,
    name: id,
    online,
    last_seen: null,
    daemon_device_id: null,
    hosts: [],
    addresses: [],
  };
}

describe("relay presence pushes (ADR-092)", () => {
  it("reads a presence payload, old or new relay, and ignores anything else", () => {
    const seen: RelayPresence[] = [];
    const stop = onRelayPresence((presence) => seen.push(presence));
    emitRelayPresence({ machine_id: "m1", online: false, last_seen: "2026-12-06T14:02:00Z" });
    emitRelayPresence({
      machine_id: "m1",
      online: true,
      last_seen_at: "2026-12-06T14:05:00Z",
      online_since: "2026-12-06T14:05:00Z",
    });
    emitRelayPresence({ machine_id: 7, online: true });
    emitRelayPresence(null);
    stop();
    emitRelayPresence({ machine_id: "m1", online: true });
    expect(seen).toEqual([
      {
        machineId: "m1",
        online: false,
        lastSeenAt: Date.parse("2026-12-06T14:02:00Z"),
        onlineSince: null,
      },
      {
        machineId: "m1",
        online: true,
        lastSeenAt: Date.parse("2026-12-06T14:05:00Z"),
        onlineSince: Date.parse("2026-12-06T14:05:00Z"),
      },
    ]);
  });

  it("forwards online pushes even when the machine already looks online", () => {
    remoteStore.setState({ ...initial, machines: [machine("m1", false)] });
    const wakeForPresence = vi.fn();
    const lookup = vi
      .spyOn(appStore, "clientFor")
      .mockReturnValue({ wakeForPresence } as unknown as ReinClient);
    try {
      applyRelayPresence({ machineId: "m1", online: true, lastSeenAt: null, onlineSince: null });
      applyRelayPresence({ machineId: "m1", online: true, lastSeenAt: null, onlineSince: 123 });
      expect(lookup).toHaveBeenCalledWith("machine:m1");
      expect(wakeForPresence).toHaveBeenCalledTimes(2);
    } finally {
      lookup.mockRestore();
    }
  });

  it("forwards an accepted online poll even after a missed offline push", async () => {
    remoteStore.setState({ ...initial, phase: "signed_in", machines: [machine("m1", true)] });
    setConnectClient({
      machines: async () => [machine("m1", true)],
      linkedMachines: async () => null,
    } as unknown as ConnectClient);
    const wakeForPresence = vi.fn();
    const lookup = vi
      .spyOn(appStore, "clientFor")
      .mockReturnValue({ wakeForPresence } as unknown as ReinClient);
    try {
      expect(await refreshMachines()).toBe(true);
      expect(lookup).toHaveBeenCalledWith("machine:m1");
      expect(wakeForPresence).toHaveBeenCalledOnce();
    } finally {
      lookup.mockRestore();
    }
  });

  it("updates the machine row at once, in both lists, without waiting for a poll", () => {
    remoteStore.setState({
      ...initial,
      machines: [machine("m1", true), machine("m2", true)],
      linkedMachines: [machine("m1", true)],
    });
    applyRelayPresence({
      machineId: "m1",
      online: false,
      lastSeenAt: Date.parse("2026-12-06T14:02:00Z"),
      onlineSince: null,
    });
    const state = remoteStore.getState();
    expect(state.machines[0]).toMatchObject({
      online: false,
      last_seen: "2026-12-06T14:02:00.000Z",
      // The field diagnosis reads first moves too.
      last_seen_at: "2026-12-06T14:02:00.000Z",
    });
    expect(state.machines[1]?.online).toBe(true);
    expect(state.linkedMachines[0]?.online).toBe(false);
    // The push came over the relay socket, so rein-connect answers.
    expect(state.relayReachable).toBe(true);
  });

  it("ignores a push for a machine this device does not list", () => {
    remoteStore.setState({ ...initial, machines: [machine("m1", true)] });
    const before = remoteStore.getState();
    applyRelayPresence({ machineId: "other", online: false, lastSeenAt: null, onlineSince: null });
    expect(remoteStore.getState()).toBe(before);
  });

  it("remembers whether rein-connect answered the last machine read", async () => {
    remoteStore.setState({ ...initial, phase: "signed_in" });
    const unreachable = Object.assign(new Error("fetch failed"), { code: "network", hint: null });
    const client = {
      machines: vi.fn(() => Promise.reject(unreachable)),
      linkedMachines: vi.fn(() => Promise.reject(unreachable)),
    } as unknown as ConnectClient;
    setConnectClient(client);
    expect(await refreshMachines()).toBe(false);
    expect(remoteStore.getState().relayReachable).toBe(false);

    // A 4xx is an answer: rein-connect is up, it just refused.
    const refused = Object.assign(new Error("nope"), { code: "denied", hint: null, status: 403 });
    client.machines = vi.fn(() => Promise.reject(refused));
    expect(await refreshMachines()).toBe(false);
    expect(remoteStore.getState().relayReachable).toBe(true);

    client.machines = vi.fn(() => Promise.resolve([machine("m1", true)]));
    client.linkedMachines = vi.fn(() =>
      Promise.resolve({ machines: [machine("m1", true)], supported: true }),
    );
    expect(await refreshMachines()).toBe(true);
    expect(remoteStore.getState()).toMatchObject({ relayReachable: true });
  });

  it("tells the client when this device signs in, so a stopped client dials again", () => {
    const seen = vi.fn();
    window.addEventListener(CREDENTIALS_CHANGED_EVENT, seen);
    remoteStore.setState({ ...initial, phase: "signed_out" });
    announceSignIns();
    remoteStore.setState({ ...remoteStore.getState(), phase: "signing_in" });
    expect(seen).not.toHaveBeenCalled();
    remoteStore.setState({ ...remoteStore.getState(), phase: "signed_in" });
    expect(seen).toHaveBeenCalledTimes(1);
    // Staying signed in is not news.
    remoteStore.setState({ ...remoteStore.getState(), lastSyncAt: 1 });
    expect(seen).toHaveBeenCalledTimes(1);
    window.removeEventListener(CREDENTIALS_CHANGED_EVENT, seen);
  });

  it("keeps a push that arrived while an older machine read was in flight", async () => {
    remoteStore.setState({
      ...initial,
      phase: "signed_in",
      machines: [machine("m1", true)],
      linkedMachines: [machine("m1", true)],
    });
    let answer: (rows: MachineSummary[]) => void = () => undefined;
    const client = {
      machines: vi.fn(
        () =>
          new Promise<MachineSummary[]>((resolve) => {
            answer = resolve;
          }),
      ),
      linkedMachines: vi.fn(() => Promise.resolve(null)),
    } as unknown as ConnectClient;
    setConnectClient(client);

    const reading = refreshMachines();
    await Promise.resolve();
    applyRelayPresence({
      machineId: "m1",
      online: false,
      lastSeenAt: Date.parse("2026-12-06T14:02:00Z"),
      onlineSince: null,
    });
    // The read answers with presence from before the push.
    answer([{ ...machine("m1", true), last_seen_at: "2026-12-06T13:00:00Z" } as MachineSummary]);
    expect(await reading).toBe(true);
    expect(remoteStore.getState().machines[0]).toMatchObject({
      online: false,
      last_seen_at: "2026-12-06T14:02:00.000Z",
    });

    // A read that started after the push is newer evidence and stands.
    const later = refreshMachines();
    await Promise.resolve();
    answer([machine("m1", true)]);
    expect(await later).toBe(true);
    expect(remoteStore.getState().machines[0]?.online).toBe(true);
  });

  it("records whether rein-connect answered the account refresh too", async () => {
    remoteStore.setState({ ...initial, phase: "signed_in" });
    const unreachable = Object.assign(new Error("fetch failed"), { code: "network", hint: null });
    const device = { id: "dev_1" };
    const client = {
      device,
      me: vi.fn(() => Promise.reject(unreachable)),
      machines: vi.fn(() => Promise.resolve([machine("m1", true)])),
      linkedMachines: vi.fn(() => Promise.resolve(null)),
      listPairings: vi.fn(() => Promise.resolve([])),
    } as unknown as ConnectClient;
    setConnectClient(client);
    expect(await refresh()).toBe(false);
    expect(remoteStore.getState().relayReachable).toBe(false);

    client.me = vi.fn(() =>
      Promise.resolve({ user: { id: "u1" }, devices: [device] }),
    ) as unknown as ConnectClient["me"];
    expect(await refresh()).toBe(true);
    expect(remoteStore.getState().relayReachable).toBe(true);
  });

  it("never lets a slow account refresh undo a newer unreachable answer", async () => {
    remoteStore.setState({ ...initial, phase: "signed_in" });
    const unreachable = Object.assign(new Error("fetch failed"), { code: "network", hint: null });
    const device = { id: "dev_1" };
    let answerMe: (value: unknown) => void = () => undefined;
    const client = {
      device,
      me: vi.fn(() => new Promise((resolve) => (answerMe = resolve))),
      machines: vi
        .fn()
        .mockResolvedValueOnce([machine("m1", true)])
        .mockRejectedValueOnce(unreachable),
      linkedMachines: vi.fn(() => Promise.resolve(null)),
      listPairings: vi.fn(() => Promise.resolve([])),
    } as unknown as ConnectClient;
    setConnectClient(client);

    // The account refresh starts first and is slow; a later machine read fails.
    const slow = refresh();
    await vi.waitFor(() => expect(client.me).toHaveBeenCalled());
    expect(await refreshMachines()).toBe(false);
    expect(remoteStore.getState().relayReachable).toBe(false);

    answerMe({ user: { id: "u1" }, devices: [device] });
    expect(await slow).toBe(true);
    expect(remoteStore.getState().relayReachable).toBe(false);
  });
});
