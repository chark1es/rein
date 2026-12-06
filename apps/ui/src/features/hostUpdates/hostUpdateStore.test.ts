import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ClientRequest, HostUpdateEvent, MachineSummary, SelfUpdate } from "@/gen";
import type { ConnectionSnapshot, ReadyInfo } from "@/lib/client/types";

const remote = vi.hoisted(() => ({
  machines: [] as MachineSummary[],
  activeMachineId: null as string | null,
}));
const app = vi.hoisted(() => ({
  update: null as null | {
    currentVersion: string;
    availableVersion: string | null;
    downloadedVersion: string | null;
    status: string;
  },
  restarts: 0,
  order: [] as string[],
}));

vi.mock("@/features/remote/remoteStore", () => ({
  getRemoteState: () => remote,
  machineVerified: () => "unknown",
  shellKind: () => "desktop",
  useRemote: () => null,
}));
vi.mock("@/features/remote/active", () => ({ readActiveRemote: () => null }));
vi.mock("@/lib/store/appStore", () => ({
  getState: () => ({
    connection: { status: "offline" },
    serverVersion: null,
    selfUpdate: null,
    daemonMachineId: null,
  }),
  useApp: () => null,
}));
vi.mock("@/features/updates/appUpdateStore", () => ({
  getAppUpdateView: () => ({ update: app.update }),
  requestAppRestart: async () => {
    app.order.push("local");
    app.restarts += 1;
  },
}));

import { type HostSession, setSessionOpenerForTests } from "./hostSessions";
import {
  answerConfirmation,
  getHostUpdates,
  resetHostUpdatesForTests,
  runOnSession,
  updateAll,
  updateMachine,
} from "./hostUpdateStore";

const updatable: SelfUpdate = {
  method: "daemon",
  blocked: null,
  allowed: true,
  busy: false,
  not_applied_version: null,
};

function summary(id: string, name: string): MachineSummary {
  return {
    id,
    name,
    online: true,
    last_seen: null,
    daemon_device_id: null,
    hosts: [{ id: `h-${id}`, name, kind: "host", distro: null, enabled: true }],
    addresses: [],
  };
}

function ready(version: string): ReadyInfo {
  return {
    reconnected: false,
    hosts: [],
    localHostId: "h",
    daemonTimezone: "",
    threadLifecycle: 5,
    serverVersion: version,
    selfUpdate: updatable,
    deviceId: "d",
    daemonMachineId: null,
  };
}

/** A machine that answers like a daemon, scripted per test. */
class FakeMachine implements HostSession {
  updates = new Set<(event: HostUpdateEvent) => void>();
  readies = new Set<(info: ReadyInfo) => void>();
  statuses = new Set<(snapshot: ConnectionSnapshot) => void>();
  sent: ClientRequest[] = [];
  running = 0;
  prepareRefused: unknown = null;
  closed = false;
  constructor(
    readonly name: string,
    public version: string,
  ) {}
  ready = () => Promise.resolve(ready(this.version));
  // biome-ignore lint/suspicious/noExplicitAny: the fake answers loosely.
  async request(body: any): Promise<any> {
    this.sent.push(body);
    if (body.type === "list_threads") {
      return {
        type: "threads",
        threads: Array.from({ length: this.running }, () => ({ active_turn_id: "t" })),
      };
    }
    if (body.type === "prepare_host_update") {
      return { type: "host_update", refused: this.prepareRefused };
    }
    app.order.push(this.name);
    return { type: "host_update", refused: null };
  }
  onHostUpdate(listener: (event: HostUpdateEvent) => void) {
    this.updates.add(listener);
    return () => this.updates.delete(listener);
  }
  onReady(listener: (info: ReadyInfo) => void) {
    this.readies.add(listener);
    return () => this.readies.delete(listener);
  }
  onStatus(listener: (snapshot: ConnectionSnapshot) => void) {
    this.statuses.add(listener);
    return () => this.statuses.delete(listener);
  }
  close() {
    this.closed = true;
  }
  requestId(): string {
    const prepare = this.sent.find((body) => body.type === "prepare_host_update");
    return prepare && "request_id" in prepare ? prepare.request_id : "";
  }
  emit(state: HostUpdateEvent["state"]) {
    for (const listener of [...this.updates]) {
      listener({ request_id: this.requestId(), from_version: this.version, state });
    }
  }
  restart(version: string) {
    for (const listener of [...this.statuses]) {
      listener({
        status: "degraded",
        attempt: 1,
        transport: "relay",
        lastConnectedAt: null,
        lastEventAt: null,
        latencyMs: null,
        error: null,
      });
    }
    this.version = version;
    for (const listener of [...this.readies]) listener(ready(version));
  }
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

async function until(check: () => boolean) {
  for (let index = 0; index < 50 && !check(); index += 1) await tick();
  expect(check()).toBe(true);
}

beforeEach(() => {
  resetHostUpdatesForTests();
  app.update = null;
  app.restarts = 0;
  app.order = [];
  remote.machines = [];
  remote.activeMachineId = null;
});

afterEach(() => setSessionOpenerForTests(null));

describe("runOnSession", () => {
  it("reports each stage, commits when ready and proves the update by the reconnect", async () => {
    const machine = new FakeMachine("orion", "2.1.0");
    const seen: string[] = [];
    const done = runOnSession(machine, false, (run) => seen.push(run.kind));
    await tick();
    machine.emit({ stage: "checking" });
    machine.emit({ stage: "downloading", percent: 50 });
    machine.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    await until(() => machine.sent.some((body) => body.type === "commit_host_update"));
    const commit = machine.sent.find((body) => body.type === "commit_host_update");
    expect(commit).toMatchObject({ request_id: machine.requestId(), stop_running_turns: false });
    machine.emit({ stage: "restarting", target_version: "2.2.0" });
    machine.restart("2.2.0");
    expect(await done).toEqual({ kind: "updated", version: "2.2.0" });
    expect(seen).toEqual([
      "checking",
      "checking",
      "downloading",
      "installing",
      "restarting",
      "restarting",
      "updated",
    ]);
  });

  it("fails when the machine comes back on its old version", async () => {
    const machine = new FakeMachine("orion", "2.1.0");
    const done = runOnSession(machine, false, () => {});
    await tick();
    machine.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    await until(() => machine.sent.some((body) => body.type === "commit_host_update"));
    machine.restart("2.1.0");
    expect(await done).toEqual({
      kind: "failed",
      failure: { kind: "stillOld", version: "2.1.0" },
    });
  });

  it("ends on a refusal or a failure frame without committing", async () => {
    const refused = new FakeMachine("orion", "2.1.0");
    refused.prepareRefused = { kind: "busy" };
    expect(await runOnSession(refused, false, () => {})).toEqual({
      kind: "failed",
      failure: { kind: "daemon", failure: { kind: "busy" }, detail: null },
    });

    const failing = new FakeMachine("orion", "2.1.0");
    const done = runOnSession(failing, false, () => {});
    await tick();
    failing.emit({
      stage: "failed",
      failure: { kind: "not_applied", version: "2.2.0" },
      detail: null,
    });
    expect((await done).kind).toBe("failed");
    expect(failing.sent.some((body) => body.type === "commit_host_update")).toBe(false);
  });
});

describe("updating machines", () => {
  function fleetOf(...machines: FakeMachine[]) {
    remote.machines = machines.map((machine) => summary(`m-${machine.name}`, machine.name));
    const byId = new Map(machines.map((machine) => [`m-${machine.name}`, machine]));
    setSessionOpenerForTests({ open: (id) => byId.get(id) ?? null });
  }

  it("asks before stopping running turns, and a no changes nothing", async () => {
    const machine = new FakeMachine("orion", "2.1.0");
    machine.running = 2;
    fleetOf(machine);
    const run = updateMachine("m-orion");
    await until(() => getHostUpdates().confirm !== null);
    expect(getHostUpdates().confirm?.machines).toEqual([
      { machineId: "m-orion", name: "orion", running: 2 },
    ]);
    answerConfirmation(false);
    await run;
    expect(machine.sent.some((body) => body.type === "prepare_host_update")).toBe(false);
    expect(getHostUpdates().runs).toEqual({});
  });

  it("a yes tells the machine the person agreed to stop its turns", async () => {
    const machine = new FakeMachine("orion", "2.1.0");
    machine.running = 1;
    fleetOf(machine);
    const run = updateMachine("m-orion");
    await until(() => getHostUpdates().confirm !== null);
    answerConfirmation(true);
    await until(() => machine.sent.some((body) => body.type === "prepare_host_update"));
    machine.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    await until(() => machine.sent.some((body) => body.type === "commit_host_update"));
    expect(machine.sent.find((body) => body.type === "commit_host_update")).toMatchObject({
      stop_running_turns: true,
    });
    machine.restart("2.2.0");
    await run;
    expect(getHostUpdates().runs["m-orion"]).toEqual({ kind: "updated", version: "2.2.0" });
  });

  it("Update all updates the other machines first and this app last", async () => {
    app.update = {
      currentVersion: "2.1.0",
      availableVersion: "2.2.0",
      downloadedVersion: "2.2.0",
      status: "downloaded",
    };
    const orion = new FakeMachine("orion", "2.1.0");
    const vega = new FakeMachine("vega", "2.0.0");
    const current = new FakeMachine("atlas", "2.2.0");
    fleetOf(orion, vega, current);
    // The probe the hosts page runs: every machine says its version.
    const { probeMachines } = await import("./hostUpdateStore");
    await probeMachines(true);
    const all = updateAll();
    for (const machine of [orion, vega]) {
      await until(() => machine.sent.some((body) => body.type === "prepare_host_update"));
      machine.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    }
    await until(() => app.order.length === 2);
    expect(app.restarts).toBe(0);
    orion.restart("2.2.0");
    vega.restart("2.2.0");
    await all;
    expect(app.order.slice(0, 2).sort()).toEqual(["orion", "vega"]);
    expect(app.order[2]).toBe("local");
    expect(current.sent.some((body) => body.type === "prepare_host_update")).toBe(false);
  });
});
