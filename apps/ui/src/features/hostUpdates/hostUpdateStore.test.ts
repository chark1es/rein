import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ClientRequest, HostUpdateEvent, MachineSummary, SelfUpdate } from "@/gen";
import { CLIENT_VERSION } from "@/lib/client/client";
import type { ConnectionSnapshot, ReadyInfo } from "@/lib/client/types";
import { ensureNamespaces } from "@/lib/i18n";

const remote = vi.hoisted(() => ({
  machines: [] as MachineSummary[],
  activeMachineId: null as string | null,
  /** Machines rein-connect does not link this device to. */
  unlinked: new Set<string>(),
  device: { id: "dev_phone" },
  /** This device's allowlist (codes it compared); every machine unless a test says. */
  verified: null as null | { deviceId: string; machines: Record<string, string> },
}));
const app = vi.hoisted(() => ({
  update: null as null | {
    currentVersion: string;
    availableVersion: string | null;
    downloadedVersion: string | null;
    status: string;
  },
  restarts: 0,
  /** Holds on this app's restart. */
  held: 0,
  order: [] as string[],
  wslPrimary: null as string | null,
  /** The page's own client is an encrypted one (a saved remote). */
  secure: false,
  daemonMachineId: null as string | null,
  /** The page's own client is connected, to a daemon on this version. */
  serverVersion: null as string | null,
  /**
   * What the page's own connection says its daemon offers, kept current by
   * its pushed `host_update_available` frames (ADR-138).
   */
  available: null as string | null,
  /** When the page's own connection last said what it offers (hello or push). */
  selfUpdateAt: null as number | null,
  /** The machines the last harness phase was kept to. */
  harnessOnly: null as ReadonlySet<string> | null,
  /** What the harness phase returns. */
  harnessResult: null as unknown,
  /** Leaving the account. */
  teardowns: [] as Array<() => void>,
}));

vi.mock("@/features/remote/remoteStore", () => ({
  onAccountTeardown: (teardown: () => void) => {
    app.teardowns.push(teardown);
    return () => undefined;
  },
  getRemoteState: () => ({
    ...remote,
    verified: remote.verified ?? {
      deviceId: "dev_phone",
      machines: Object.fromEntries(remote.machines.map((machine) => [machine.id, "key"])),
    },
  }),
  machineLink: (_state: unknown, id: string) => (remote.unlinked.has(id) ? "unlinked" : "linked"),
  remoteDescriptorFor: (id: string) => ({ machineId: id, daemonNoiseKey: "key" }),
  remoteUsesFixtures: () => false,
  shellKind: () => "desktop",
  useRemote: () => null,
}));
vi.mock("@/lib/client/config", () => ({
  DEFAULT_WS_URL: "ws://127.0.0.1:47800/ws",
  readBootConfig: () =>
    app.wslPrimary
      ? {
          wslPrimary: app.wslPrimary,
          token: "wsl:Ubuntu:jrn_a",
          daemonUrl: "ws://127.0.0.1:47801/ws",
        }
      : { secure: app.secure, token: "t", daemonUrl: null },
}));
const primaryClient = vi.hoisted(() => vi.fn());
vi.mock("@/features/wsl/wslClient", () => ({
  createWslPrimaryClient: primaryClient,
}));
vi.mock("@/lib/store/appStore", () => ({
  getState: () => ({
    connection: { status: app.serverVersion ? "online" : "offline" },
    serverVersion: app.serverVersion,
    selfUpdate: app.serverVersion
      ? {
          method: "daemon",
          blocked: null,
          allowed: true,
          busy: false,
          not_applied_version: null,
          ...(app.available ? { available_version: app.available } : {}),
        }
      : null,
    selfUpdateAt: app.selfUpdateAt,
    daemonMachineId: app.daemonMachineId,
  }),
  useApp: () => null,
}));
// "Update all" runs every machine's harness updates after rein (ADR-161).
vi.mock("@/features/harnesses/fleetHarnessStore", () => ({
  THIS_MACHINE: "@this",
  frontKey: () => "@this",
  eligibleHarnessMachines: () => ["@this", ...remote.machines.map((machine) => machine.id)],
  updateHarnessesEverywhere: async (only: ReadonlySet<string>, current: () => boolean) => {
    if (!current()) return { machines: [], unresolved: [] };
    app.order.push("harnesses");
    app.harnessOnly = only;
    // Nothing runs on this app's own machine unless a test says.
    return app.harnessResult ?? { machines: [], unresolved: [], localBusy: false };
  },
}));
vi.mock("@/features/updates/appUpdateStore", () => ({
  getAppUpdateView: () => ({ update: app.update }),
  holdAppRestart: () => {
    app.held += 1;
    let released = false;
    return () => {
      if (!released) app.held -= 1;
      released = true;
    };
  },
  requestAppRestart: async () => {
    // Update all lets go of its hold before its own restart.
    if (app.held > 0) return { kind: "skipped" };
    app.order.push("local");
    app.restarts += 1;
    return { kind: "restarting" };
  },
  // Update all's own restart: the store's checks of this computer are
  // under test in the harness store's tests, against its daemon.
  restartWhenFree: async () => {
    if (app.held > 0) return { kind: "skipped" };
    app.order.push("local");
    app.restarts += 1;
    return { kind: "restarting" };
  },
}));

import {
  addMachineBack,
  clearRemovedMachines,
  removeMachineHere,
} from "@/features/remote/removedMachines";
import { type HostSession, type SessionPurpose, setSessionOpenerForTests } from "./hostSessions";
import { skipReason } from "./hostUpdateLogic";
import {
  answerConfirmation,
  fleet,
  getHostUpdates,
  patchHostUpdatesForTests,
  probeMachines,
  probeSignature,
  type RunOptions,
  resetHostUpdatesForTests,
  runOnSession,
  setLoopbackForTests,
  updateAll,
  updateAllPlan,
  updateMachine,
} from "./hostUpdateStore";
import { confirmText, confirmTitle } from "./hostUpdateText";

await ensureNamespaces(["settings"]);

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
    journalId: null,
    snapshotRequired: false,
    resumedFrom: null,
    followedThreads: null,
    daemonBootId: null,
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
  /** Refusals the next commits get, in order. */
  commitRefusals: unknown[] = [];
  closed = false;
  /** What its hello says about continuing turns after a restart (ADR-117). */
  continueAfterRestart: boolean | null = null;
  /** The newer release its own feed offers, as its hello says (ADR-138). */
  available: string | null = null;
  constructor(
    readonly name: string,
    public version: string,
  ) {}
  ready = () =>
    Promise.resolve({
      ...ready(this.version),
      continueAfterRestart: this.continueAfterRestart,
      ...(this.available
        ? { selfUpdate: { ...updatable, available_version: this.available } }
        : {}),
    });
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
    if (body.type === "cancel_host_update") {
      return { type: "host_update", refused: null };
    }
    const refused = this.commitRefusals.shift() ?? null;
    if (refused === null) app.order.push(this.name);
    return { type: "host_update", refused };
  }
  onHostUpdate(listener: (event: HostUpdateEvent) => void) {
    this.updates.add(listener);
    return () => this.updates.delete(listener);
  }
  onHarnessEvent() {
    return () => {};
  }
  onHarnessSetupEvent() {
    return () => {};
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
  commits(): ClientRequest[] {
    return this.sent.filter((body) => body.type === "commit_host_update");
  }
  cancelled(): boolean {
    return this.sent.some((body) => body.type === "cancel_host_update");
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

const alone: RunOptions = { consented: false, confirmWork: async () => false };

beforeEach(() => {
  resetHostUpdatesForTests();
  clearRemovedMachines();
  // This app's own machine is none of the fleet's, unless a test says so.
  setLoopbackForTests(async () => ({ machineId: "m-here", version: "2.2.0" }));
  app.update = null;
  app.restarts = 0;
  app.held = 0;
  app.order = [];
  app.secure = false;
  app.wslPrimary = null;
  app.daemonMachineId = null;
  app.serverVersion = null;
  app.available = null;
  app.selfUpdateAt = null;
  app.harnessOnly = null;
  app.harnessResult = null;
  remote.machines = [];
  remote.activeMachineId = null;
  remote.unlinked = new Set();
  remote.verified = null;
});

afterEach(() => {
  setSessionOpenerForTests(null);
  setLoopbackForTests(null);
});

describe("runOnSession", () => {
  it("reports each stage, commits when ready and proves the update by the reconnect", async () => {
    const machine = new FakeMachine("orion", "2.1.0");
    const seen: string[] = [];
    const done = runOnSession(machine, alone, (run) => seen.push(run.kind));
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
    const done = runOnSession(machine, alone, () => {});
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
    expect(await runOnSession(refused, alone, () => {})).toEqual({
      kind: "failed",
      failure: { kind: "daemon", failure: { kind: "busy" }, detail: null },
    });

    const failing = new FakeMachine("orion", "2.1.0");
    const done = runOnSession(failing, alone, () => {});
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
  const opened: Array<[string, SessionPurpose]> = [];
  function fleetOf(...machines: FakeMachine[]) {
    remote.machines = machines.map((machine) => summary(`m-${machine.name}`, machine.name));
    const byId = new Map(machines.map((machine) => [`m-${machine.name}`, machine]));
    opened.length = 0;
    setSessionOpenerForTests({
      open: (id, purpose) => {
        opened.push([id, purpose]);
        return byId.get(id) ?? null;
      },
    });
  }

  function downloaded(version: string) {
    app.update = {
      currentVersion: "2.1.0",
      availableVersion: version,
      downloadedVersion: version,
      status: "downloaded",
    };
  }

  const prepared = (machine: FakeMachine) =>
    until(() => machine.sent.some((body) => body.type === "prepare_host_update"));

  it("offers a machine its own newer release when this app has none (ADR-138)", async () => {
    // A phone or the web: no updater of its own, so its target is its own
    // version, the same as the desktop's. The desktop's feed has a newer one.
    app.update = null;
    const desktop = new FakeMachine("orion", CLIENT_VERSION);
    desktop.available = "99.0.0";
    const older = new FakeMachine("atlas", CLIENT_VERSION);
    fleetOf(desktop, older);
    await probeMachines(true);
    expect(updateAllPlan().targets).toEqual([
      { machineId: "m-orion", name: "orion", fromVersion: CLIENT_VERSION },
    ]);
    const run = updateMachine("m-orion");
    await prepared(desktop);
    desktop.emit({ stage: "ready_to_install", target_version: "99.0.0" });
    await until(() => desktop.commits().length === 1);
    desktop.restart("99.0.0");
    await run;
    expect(getHostUpdates().runs["m-orion"]).toEqual({ kind: "updated", version: "99.0.0" });
    // The older daemon that says nothing was never touched.
    expect(older.sent.some((body) => body.type === "prepare_host_update")).toBe(false);
  });

  it("the machine in use offers a release its daemon found after this app connected", async () => {
    // A phone on the same version as its one desktop, connected before the
    // desktop's feed check ended: nothing to offer yet.
    app.update = null;
    const desktop = new FakeMachine("orion", CLIENT_VERSION);
    fleetOf(desktop);
    remote.activeMachineId = "m-orion";
    app.serverVersion = CLIENT_VERSION;
    await probeMachines();
    expect(opened).toEqual([]);
    expect(updateAllPlan().targets).toEqual([]);
    // The daemon's check ends and it says so on the open connection.
    app.available = "99.0.0";
    expect(updateAllPlan().targets).toEqual([
      { machineId: "m-orion", name: "orion", fromVersion: CLIENT_VERSION },
    ]);
  });

  it("a forced refresh asks the machine in use too, for an older daemon that pushes nothing", async () => {
    app.update = null;
    const desktop = new FakeMachine("orion", CLIENT_VERSION);
    fleetOf(desktop);
    remote.activeMachineId = "m-orion";
    app.serverVersion = CLIENT_VERSION;
    // A refresh that is not forced leaves it to its own connection.
    await probeMachines();
    expect(opened).toEqual([]);
    // Its hello said nothing newer; a probe now finds the release.
    desktop.available = "99.0.0";
    await probeMachines(true);
    expect(opened).toEqual([["m-orion", "probe"]]);
    expect(updateAllPlan().targets.map((target) => target.machineId)).toEqual(["m-orion"]);
  });

  it("a withdrawal pushed after a forced probe stops offering the release", async () => {
    app.update = null;
    const desktop = new FakeMachine("orion", CLIENT_VERSION);
    fleetOf(desktop);
    remote.activeMachineId = "m-orion";
    app.serverVersion = CLIENT_VERSION;
    app.selfUpdateAt = Date.now() - 1_000;
    desktop.available = "99.0.0";
    await probeMachines(true);
    expect(updateAllPlan().targets.map((target) => target.machineId)).toEqual(["m-orion"]);
    // Its desktop app quit: the daemon pushes that it offers nothing now.
    // The most recent answer wins, not the highest version.
    app.available = null;
    app.selfUpdateAt = Date.now() + 1_000;
    expect(updateAllPlan().targets).toEqual([]);
    // A later probe that finds it again wins in turn.
    await new Promise((resolve) => setTimeout(resolve, 5));
    app.selfUpdateAt = Date.now() - 1;
    await probeMachines(true);
    expect(updateAllPlan().targets.map((target) => target.machineId)).toEqual(["m-orion"]);
  });

  it("a forced probe that times out leaves the machine in use reachable while its connection answers", async () => {
    app.update = null;
    const desktop = new FakeMachine("orion", CLIENT_VERSION);
    fleetOf(desktop);
    remote.activeMachineId = "m-orion";
    app.serverVersion = CLIENT_VERSION;
    app.available = "99.0.0";
    app.selfUpdateAt = Date.now();
    // The side session's handshake never comes in time.
    desktop.ready = () => Promise.reject(new Error("timeout"));
    await probeMachines(true);
    expect(opened).toEqual([["m-orion", "probe"]]);
    expect(getHostUpdates().unreachable["m-orion"]).toBeUndefined();
    expect(updateAllPlan().targets.map((target) => target.machineId)).toEqual(["m-orion"]);
    // Once the app's own connection is down too, the failed probe counts.
    app.serverVersion = null;
    await probeMachines(true);
    expect(getHostUpdates().unreachable["m-orion"]).toBe(true);
  });

  it("an up-to-date answer stops offering a release the machine said before", async () => {
    app.update = null;
    const desktop = new FakeMachine("orion", CLIENT_VERSION);
    desktop.available = "99.0.0";
    fleetOf(desktop);
    await probeMachines(true);
    expect(updateAllPlan().targets).toHaveLength(1);
    // The release was pulled: the machine's own check says there is none.
    const run = updateMachine("m-orion");
    await prepared(desktop);
    desktop.emit({ stage: "up_to_date" });
    await run;
    expect(getHostUpdates().runs["m-orion"]?.kind).toBe("upToDate");
    expect(getHostUpdates().probes["m-orion"]?.selfUpdate?.available_version).toBeUndefined();
    expect(updateAllPlan().targets).toEqual([]);
  });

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

  it("tells the person running turns pause when the machine continues them", async () => {
    const machine = new FakeMachine("orion", "2.1.0");
    machine.running = 2;
    machine.continueAfterRestart = true;
    fleetOf(machine);
    const run = updateMachine("m-orion");
    await until(() => getHostUpdates().confirm !== null);
    const machines = getHostUpdates().confirm?.machines ?? [];
    expect(machines).toEqual([
      { machineId: "m-orion", name: "orion", running: 2, continues: true },
    ]);
    expect(confirmTitle(machines)).toBe("Update and restart?");
    expect(confirmText(machines)).toBe(
      "Updating restarts rein on orion (2 running). Running turns pause, and any harness install still running stops. When it’s back, most continue on their own; the rest wait for you to press Continue.",
    );
    answerConfirmation(false);
    await run;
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
    // Meanwhile the person's own "Restart to update" is held.
    expect(app.held).toBe(1);
    orion.restart("2.2.0");
    vega.restart("2.2.0");
    await all;
    expect(app.order.slice(0, 2).sort()).toEqual(["orion", "vega"]);
    // ADR-161: then every machine's harnesses, and this app last.
    expect(app.order.slice(2)).toEqual(["harnesses", "local"]);
    expect(app.held).toBe(0);
    expect(current.sent.some((body) => body.type === "prepare_host_update")).toBe(false);
  });

  /** ADR-161: a second Update all joins the first instead of returning at once. */
  it("joins a running Update all", async () => {
    const orion = new FakeMachine("orion", "2.1.0");
    fleetOf(orion);
    await probeMachines(true);
    const first = updateAll();
    const second = updateAll();
    expect(second).toBe(first);
    await until(() => orion.sent.some((body) => body.type === "prepare_host_update"));
    orion.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    await until(() => orion.commits().length === 1);
    orion.restart("2.2.0");
    await first;
    expect(app.order.filter((step) => step === "harnesses")).toHaveLength(1);
    // Kept to the machines eligible when it started.
    expect([...(app.harnessOnly ?? [])].sort()).toEqual(["@this", "m-orion"]);
  });

  /** ADR-161: leaving the account mid-run sends nothing more and restarts nothing. */
  it("stops before the harnesses and this app's restart when the account is left", async () => {
    downloaded("2.2.0");
    const orion = new FakeMachine("orion", "2.1.0");
    fleetOf(orion);
    await probeMachines(true);
    const all = updateAll();
    await until(() => orion.sent.some((body) => body.type === "prepare_host_update"));
    for (const teardown of app.teardowns) teardown();
    // GPT r2 P2-7: what was not committed is withdrawn, never committed.
    await until(() => orion.cancelled());
    orion.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    await tick();
    expect(orion.commits()).toEqual([]);
    expect(await all).toBe("cancelled");
    expect(app.order).not.toContain("harnesses");
    expect(app.order).not.toContain("local");
    expect(app.held).toBe(0);
  });

  /** ADR-161: what the harness phase did not update stays on the machines table. */
  it("keeps the harnesses Update all did not update, and the machines it did not hear", async () => {
    const orion = new FakeMachine("orion", "2.1.0");
    fleetOf(orion);
    await probeMachines(true);
    app.harnessResult = {
      machines: [
        {
          key: "m-orion",
          results: {
            codex: { ok: false, message: "x", outcome: "failed", reason: "permission_denied" },
            opencode: { ok: true, message: "Updated." },
          },
        },
      ],
      unresolved: ["@this"],
      localBusy: false,
    };
    const all = updateAll();
    await until(() => orion.sent.some((body) => body.type === "prepare_host_update"));
    orion.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    await until(() => orion.commits().length === 1);
    orion.restart("2.2.0");
    await all;
    expect(getHostUpdates().harnessRun).toEqual({
      problems: [
        {
          machineId: "m-orion",
          name: "orion",
          harness: "codex",
          result: { ok: false, message: "x", outcome: "failed", reason: "permission_denied" },
        },
      ],
      unresolved: [null],
      stillRunning: [],
      hostFailed: [],
      restartWaiting: false,
    });
  });

  /**
   * GPT r3 P2-2: a machine's rein update failed (its watcher did not start,
   * so it kept serving), the harness phase went fine and this app's update
   * is downloaded. Restarting now would erase the failed row unread.
   */
  it("leaves this app's restart to the person when a machine's rein update failed", async () => {
    downloaded("2.2.0");
    const orion = new FakeMachine("orion", "2.1.0");
    const vega = new FakeMachine("vega", "2.1.0");
    fleetOf(orion, vega);
    await probeMachines(true);
    const all = updateAll();
    for (const machine of [orion, vega]) await prepared(machine);
    orion.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    vega.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    await until(() => orion.commits().length === 1 && vega.commits().length === 1);
    orion.restart("2.2.0");
    vega.emit({
      stage: "failed",
      failure: { kind: "install_failed" },
      detail: "the restart watcher did not start",
    });
    expect(await all).toBe("done");
    expect(app.order).toContain("harnesses");
    expect(app.restarts).toBe(0);
    expect(getHostUpdates().runs["m-vega"]).toMatchObject({
      kind: "failed",
      failure: { kind: "daemon", failure: { kind: "install_failed" } },
    });
    expect(getHostUpdates().harnessRun).toMatchObject({
      problems: [],
      hostFailed: ["vega"],
      restartWaiting: true,
    });
  });

  /**
   * GPT r2 P2-6: restarting this app at once would close the summary of what
   * did not update before anyone read it. The restart waits for the person.
   */
  it("leaves this app's restart to the person when an agent did not update", async () => {
    downloaded("2.2.0");
    const orion = new FakeMachine("orion", "2.2.0");
    fleetOf(orion);
    await probeMachines(true);
    app.harnessResult = {
      machines: [
        {
          key: "m-orion",
          results: {
            codex: { ok: false, message: "x", outcome: "failed", reason: "permission_denied" },
          },
        },
      ],
      unresolved: [],
      localBusy: false,
    };
    expect(await updateAll()).toBe("done");
    expect(app.restarts).toBe(0);
    expect(getHostUpdates().harnessRun).toMatchObject({
      problems: [{ machineId: "m-orion", harness: "codex" }],
      restartWaiting: true,
    });
  });

  /**
   * GPT r2 P2-7: signed out and into another account while this app still
   * asks its loopback daemon which machine it is. The old run reaches no
   * machine of either account.
   */
  it("sends nothing when the account changes during the loopback lookup", async () => {
    downloaded("2.2.0");
    const orion = new FakeMachine("orion", "2.1.0");
    fleetOf(orion);
    const probe = { version: "2.1.0", selfUpdate: updatable, at: Date.now() };
    patchHostUpdatesForTests({ probes: { "m-orion": probe } });
    let answer: (hello: { machineId: string; version: string }) => void = () => {};
    setLoopbackForTests(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    const all = updateAll();
    await tick();
    for (const teardown of app.teardowns) teardown();
    // The new account's machine is known and behind.
    const nova = new FakeMachine("nova", "2.1.0");
    fleetOf(nova);
    patchHostUpdatesForTests({ probes: { "m-nova": probe } });
    answer({ machineId: "m-here", version: "2.2.0" });
    expect(await all).toBe("cancelled");
    expect(opened).toEqual([]);
    expect(nova.sent).toEqual([]);
    expect(orion.sent).toEqual([]);
    expect(app.order).toEqual([]);
    expect(app.restarts).toBe(0);
  });

  it("stops turns only on the machines the person agreed about", async () => {
    const orion = new FakeMachine("orion", "2.1.0");
    const vega = new FakeMachine("vega", "2.1.0");
    orion.running = 1;
    fleetOf(orion, vega);
    await probeMachines(true);
    downloaded("2.2.0");
    const all = updateAll();
    await until(() => getHostUpdates().confirm !== null);
    expect(getHostUpdates().confirm?.machines.map((entry) => entry.machineId)).toEqual(["m-orion"]);
    answerConfirmation(true);
    // Work starts on vega while it downloads: its commit is refused, and the
    // person is asked about vega before its turns stop.
    vega.commitRefusals.push({ kind: "active_turns", count: 1 });
    for (const machine of [orion, vega]) {
      await prepared(machine);
      machine.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    }
    await until(() => orion.commits().length === 1 && vega.commits().length === 1);
    expect(orion.commits()[0]).toMatchObject({ stop_running_turns: true });
    expect(vega.commits()[0]).toMatchObject({ stop_running_turns: false });
    await until(() => getHostUpdates().confirm !== null);
    expect(getHostUpdates().confirm?.machines).toEqual([
      { machineId: "m-vega", name: "vega", running: 1 },
    ]);
    answerConfirmation(true);
    await until(() => vega.commits().length === 2);
    expect(vega.commits()[1]).toMatchObject({ stop_running_turns: true });
    orion.restart("2.2.0");
    vega.restart("2.2.0");
    expect(await all).toBe("done");
    expect(app.restarts).toBe(1);
  });

  it("asks before it ends a machine's open terminals", async () => {
    const orion = new FakeMachine("orion", "2.1.0");
    orion.running = 1;
    fleetOf(orion);
    await probeMachines(true);
    downloaded("2.2.0");
    const all = updateAll();
    await until(() => getHostUpdates().confirm !== null);
    answerConfirmation(true);
    // The yes was about its turn: only the machine knows of its terminals.
    orion.commitRefusals.push({ kind: "active_turns", count: 2, terminals: 2 });
    await prepared(orion);
    orion.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    await until(() => orion.commits().length === 1 && getHostUpdates().confirm !== null);
    expect(orion.commits()[0]).toMatchObject({ stop_running_turns: true, stop_terminals: false });
    expect(getHostUpdates().confirm?.machines).toEqual([
      { machineId: "m-orion", name: "orion", running: 0, terminals: 2 },
    ]);
    answerConfirmation(true);
    await until(() => orion.commits().length === 2);
    expect(orion.commits()[1]).toMatchObject({ stop_running_turns: true, stop_terminals: true });
    orion.restart("2.2.0");
    expect(await all).toBe("done");
  });

  it("a no about a machine whose turns started meanwhile cancels the rest and this app's restart", async () => {
    const orion = new FakeMachine("orion", "2.1.0");
    const vega = new FakeMachine("vega", "2.1.0");
    fleetOf(orion, vega);
    await probeMachines(true);
    downloaded("2.2.0");
    const all = updateAll();
    vega.commitRefusals.push({ kind: "active_turns", count: 2 });
    await prepared(vega);
    await prepared(orion);
    vega.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    await until(() => getHostUpdates().confirm !== null);
    answerConfirmation(false);
    // Orion was still downloading: its preparation is cancelled there too.
    await until(() => vega.cancelled() && orion.cancelled());
    expect(await all).toBe("cancelled");
    expect(orion.commits()).toEqual([]);
    expect(app.restarts).toBe(0);
    expect(getHostUpdates().runs).toEqual({});
  });

  it("declining the first question cancels Update all, this app's restart included", async () => {
    const orion = new FakeMachine("orion", "2.1.0");
    orion.running = 1;
    fleetOf(orion);
    await probeMachines(true);
    downloaded("2.2.0");
    const all = updateAll();
    await until(() => getHostUpdates().confirm !== null);
    answerConfirmation(false);
    expect(await all).toBe("cancelled");
    expect(app.restarts).toBe(0);
    expect(app.held).toBe(0);
    expect(orion.sent.some((body) => body.type === "prepare_host_update")).toBe(false);
  });

  it("uses the WSL bridge to identify this computer and load remote update rows", async () => {
    setLoopbackForTests(null);
    app.wslPrimary = "Ubuntu";
    fleetOf(new FakeMachine("orion", "2.1.0"), new FakeMachine("atlas", "2.1.0"));
    let notify: (info: ReadyInfo) => void;
    const stop = vi.fn();
    primaryClient.mockReturnValueOnce({
      onReady(fn: typeof notify) {
        notify = fn;
        return () => {};
      },
      start() {
        notify({ ...ready("2.2.0"), daemonMachineId: "m-atlas" });
      },
      stop,
    });
    await probeMachines(true);
    expect(primaryClient).toHaveBeenCalledExactlyOnceWith(
      "Ubuntu",
      "ws://127.0.0.1:47801/ws",
      "wsl:Ubuntu:jrn_a",
    );
    expect(stop).toHaveBeenCalledOnce();
    expect(getHostUpdates().localMachine).toBe("m-atlas");
    expect(fleet(remote.machines)).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ machineId: "m-atlas", hostedByThisApp: true }),
        expect.objectContaining({
          machineId: "m-orion",
          thisAppUnknown: false,
          probe: expect.objectContaining({ version: "2.1.0" }),
        }),
      ]),
    );
  });

  it("this app's machine is known from its loopback daemon with a saved remote, and never a target", async () => {
    const orion = new FakeMachine("orion", "2.1.0");
    const atlas = new FakeMachine("atlas", "2.1.0");
    fleetOf(orion, atlas);
    // The page shows orion through a saved remote; atlas runs this app.
    app.secure = true;
    app.daemonMachineId = "m-orion";
    app.serverVersion = "2.1.0";
    remote.activeMachineId = "m-orion";
    setLoopbackForTests(async () => ({ machineId: "m-atlas", version: "2.1.0" }));
    downloaded("2.2.0");
    const all = updateAll();
    await until(() => getHostUpdates().localMachine === "m-atlas");
    const facts = fleet(remote.machines);
    expect(facts.find((machine) => machine.machineId === "m-atlas")?.hostedByThisApp).toBe(true);
    expect(facts.find((machine) => machine.machineId === "m-orion")?.hostedByThisApp).toBe(false);
    expect(facts.find((machine) => machine.machineId === "m-atlas")?.probe?.version).toBe("2.1.0");
    await until(() => getHostUpdates().runs["m-orion"] !== undefined || app.restarts > 0);
    expect(await updateMachine("m-atlas")).toBe("done");
    expect(opened.some(([id]) => id === "m-atlas")).toBe(false);
    expect(atlas.sent).toEqual([]);
    // Orion, the machine on screen, is updated on a session of its own.
    expect(opened).toContainEqual(["m-orion", "update"]);
    await prepared(orion);
    orion.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    await until(() => orion.commits().length === 1);
    // Switching machines meanwhile changes nothing for the run.
    remote.activeMachineId = "m-atlas";
    orion.restart("2.2.0");
    expect(await all).toBe("done");
    expect(getHostUpdates().runs["m-orion"]).toEqual({ kind: "updated", version: "2.2.0" });
  });

  it("updates no machine while this app's loopback daemon has not said which machine it is", async () => {
    const orion = new FakeMachine("orion", "2.1.0");
    const atlas = new FakeMachine("atlas", "2.1.0");
    fleetOf(orion, atlas);
    // atlas runs this app, but its daemon is still starting; the page's own
    // handshake does not stand in for it.
    let answer: { machineId: string; version: string } | null = null;
    setLoopbackForTests(async () => answer);
    app.daemonMachineId = "m-atlas";
    await probeMachines(true);
    downloaded("2.2.0");
    const facts = fleet(remote.machines);
    expect(facts.every((machine) => machine.thisAppUnknown && !machine.hostedByThisApp)).toBe(true);
    expect(await updateMachine("m-atlas")).toBe("done");
    expect(await updateAll()).toBe("done");
    expect(opened.filter(([, purpose]) => purpose === "update")).toEqual([]);
    expect(atlas.sent).toEqual([]);
    expect(getHostUpdates().runs).toEqual({});

    // Once it answers, the other machines are updated and atlas never is.
    answer = { machineId: "m-atlas", version: "2.1.0" };
    const all = updateAll();
    await prepared(orion);
    orion.emit({ stage: "ready_to_install", target_version: "2.2.0" });
    await until(() => orion.commits().length === 1);
    orion.restart("2.2.0");
    expect(await all).toBe("done");
    expect(opened.filter(([, purpose]) => purpose === "update")).toEqual([["m-orion", "update"]]);
  });

  it("probes a machine when it comes online or changes connection, and keeps its version when it goes away", async () => {
    const orion = new FakeMachine("orion", "2.1.0");
    const vega = new FakeMachine("vega", "2.0.0");
    fleetOf(orion, vega);
    const vegaSummary = remote.machines[1] as MachineSummary;
    remote.machines[1] = { ...vegaSummary, online: false };
    await probeMachines();
    expect(Object.keys(getHostUpdates().probes).filter((id) => id !== "m-here")).toEqual([
      "m-orion",
    ]);
    const before = probeSignature(remote.machines);
    remote.machines[1] = { ...vegaSummary, online: true };
    expect(probeSignature(remote.machines)).not.toBe(before);
    // Within the minute: only the machine that came online is asked.
    opened.length = 0;
    await probeMachines();
    expect(opened).toEqual([["m-vega", "probe"]]);
    expect(getHostUpdates().probes["m-vega"]?.version).toBe("2.0.0");

    // Another connection to the same machine is probed again.
    remote.machines[0] = { ...(remote.machines[0] as MachineSummary), addresses: ["10.0.0.2"] };
    opened.length = 0;
    await probeMachines();
    expect(opened).toEqual([["m-orion", "probe"]]);

    // A probe that fails keeps the last version, and says offline.
    vega.ready = () => Promise.reject(new Error("timeout"));
    opened.length = 0;
    await probeMachines(true);
    expect(opened.map(([id]) => id).sort()).toEqual(["m-orion", "m-vega"]);
    expect(getHostUpdates().probes["m-vega"]?.version).toBe("2.0.0");
    expect(getHostUpdates().unreachable["m-vega"]).toBe(true);
  });

  it("probes and pairs a linked machine the account vouches for, with no code compared here", async () => {
    const atlas = new FakeMachine("atlas", "2.1.0");
    const orion = new FakeMachine("orion", "2.1.0");
    const stray = new FakeMachine("stray", "2.1.0");
    const viewer = new FakeMachine("viewer", "2.0.0");
    viewer.ready = () =>
      Promise.resolve({
        ...ready("2.0.0"),
        continueAfterRestart: null,
        selfUpdate: { ...updatable, allowed: false },
      });
    fleetOf(atlas, orion, stray, viewer);
    // The allowlist was begun with Atlas and the viewer; Orion joined later,
    // linked and vouched for by the account (ADR-097). The stray one is
    // vouched for but not linked to this device.
    remote.machines = remote.machines.map((machine) =>
      machine.id === "m-orion" || machine.id === "m-stray"
        ? { ...machine, account_trusted: true }
        : machine,
    );
    remote.verified = {
      deviceId: "dev_phone",
      machines: { "m-atlas": "key", "m-viewer": "key" },
    };
    remote.unlinked = new Set(["m-stray"]);
    await probeMachines(true);
    expect(opened.map(([id]) => id).sort()).toEqual(["m-atlas", "m-orion", "m-viewer"]);
    const paired = Object.fromEntries(
      fleet(remote.machines).map((machine) => [machine.machineId, machine.paired]),
    );
    expect(paired).toEqual({
      "m-atlas": true,
      "m-orion": true,
      "m-stray": false,
      "m-viewer": true,
    });
    // A session without the admin scope still says its version; it is only
    // not offered the install.
    expect(getHostUpdates().probes["m-viewer"]?.version).toBe("2.0.0");
    const viewerRow = fleet(remote.machines).find((machine) => machine.machineId === "m-viewer");
    expect(viewerRow && skipReason(viewerRow, "2.1.0")).toBe("noPermission");
    expect(updateAllPlan().targets.map((target) => target.machineId)).not.toContain("m-viewer");
  });

  it("leaves a machine removed on this device out until it is added back, cached probe or not", async () => {
    downloaded("2.2.0");
    const orion = new FakeMachine("orion", "2.1.0");
    fleetOf(orion);
    remote.machines = remote.machines.map((machine) => ({ ...machine, account_trusted: true }));
    // Probed while it was still here: the probe stays cached.
    await probeMachines(true);
    expect(getHostUpdates().probes["m-orion"]?.version).toBe("2.1.0");
    removeMachineHere("m-orion");
    const row = fleet(remote.machines).find((machine) => machine.machineId === "m-orion");
    expect(row?.removed).toBe(true);
    expect(row && skipReason(row, "2.2.0")).toBe("removed");
    expect(updateAllPlan().targets).toEqual([]);
    expect(probeSignature(remote.machines)).toBe("");
    opened.length = 0;
    await probeMachines(true);
    expect(opened).toEqual([]);
    await updateAll();
    await updateMachine("m-orion");
    expect(orion.sent.some((body) => body.type === "prepare_host_update")).toBe(false);
    // Add back: probed and offered again.
    addMachineBack("m-orion");
    expect(probeSignature(remote.machines)).not.toBe("");
    expect(updateAllPlan().targets.map((target) => target.machineId)).toEqual(["m-orion"]);
  });

  it("a finished update leaves the row after a while", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const orion = new FakeMachine("orion", "2.1.0");
      fleetOf(orion);
      const run = updateMachine("m-orion");
      await prepared(orion);
      orion.emit({ stage: "ready_to_install", target_version: "2.2.0" });
      await until(() => orion.commits().length === 1);
      orion.restart("2.2.0");
      await run;
      expect(getHostUpdates().runs["m-orion"]?.kind).toBe("updated");
      vi.advanceTimersByTime(10_000);
      expect(getHostUpdates().runs["m-orion"]).toBeUndefined();
    } finally {
      vi.useRealTimers();
    }
  });
});
